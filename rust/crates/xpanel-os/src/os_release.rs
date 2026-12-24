//! `os-release(5)` parser, release classification, and host detection.

use regex::Regex;
use std::collections::BTreeMap;
use std::io::ErrorKind;
use std::sync::OnceLock;
use xpanel_core::{ErrorCode, OsFamily, Result, XpanelError};

use crate::types::SupportedOsEntry;
use crate::validate::preview_str;
use crate::{OsRelease, SupportedOs, SupportedOsId};

pub const MAX_OS_RELEASE_CHARS: usize = 64 * 1024;
pub const OS_RELEASE_PATHS: &[&str] = &["/etc/os-release", "/usr/lib/os-release"];

pub fn supported_os_matrix() -> Vec<SupportedOsEntry> {
    vec![
        SupportedOsEntry {
            id: SupportedOsId::Ubuntu,
            name: "Ubuntu LTS".to_string(),
            versions: vec![
                "22.04".to_string(),
                "24.04".to_string(),
                "26.04".to_string(),
            ],
        },
        SupportedOsEntry {
            id: SupportedOsId::Debian,
            name: "Debian".to_string(),
            versions: vec!["12".to_string(), "13".to_string()],
        },
        SupportedOsEntry {
            id: SupportedOsId::Centos,
            name: "CentOS Stream".to_string(),
            versions: vec!["9".to_string(), "10".to_string()],
        },
        SupportedOsEntry {
            id: SupportedOsId::Almalinux,
            name: "AlmaLinux".to_string(),
            versions: vec!["8".to_string(), "9".to_string(), "10".to_string()],
        },
        SupportedOsEntry {
            id: SupportedOsId::Rocky,
            name: "Rocky Linux".to_string(),
            versions: vec!["8".to_string(), "9".to_string(), "10".to_string()],
        },
    ]
}

fn scan_double_quoted(src: &str, from: usize) -> Option<(String, usize)> {
    let bytes = src.as_bytes();
    let mut text = String::new();
    let mut i = from;
    while i < bytes.len() {
        let ch = src[i..].chars().next()?;
        if ch == '"' {
            return Some((text, i + 1));
        }
        if ch == '\\' {
            let next_idx = i + 1;
            if let Some(n) = src[next_idx..].chars().next()
                && matches!(n, '"' | '\\' | '$' | '`')
            {
                text.push(n);
                i = next_idx + n.len_utf8();
                continue;
            }
        }
        text.push(ch);
        i += ch.len_utf8();
    }
    None
}

fn parse_os_value(src: &str) -> Option<String> {
    let mut out = String::new();
    let mut i = 0usize;
    while i < src.len() {
        let c = src[i..].chars().next()?;
        if c == ' ' || c == '\t' {
            break;
        }
        if c == '"' {
            let (text, next) = scan_double_quoted(src, i + 1)?;
            out.push_str(&text);
            i = next;
        } else if c == '\'' {
            let rest = &src[i + 1..];
            let close = rest.find('\'')?;
            out.push_str(&rest[..close]);
            i = i + 1 + close + 1;
        } else if c == '\\' {
            let next_idx = i + 1;
            let n = src[next_idx..].chars().next()?;
            out.push(n);
            i = next_idx + n.len_utf8();
        } else {
            out.push(c);
            i += c.len_utf8();
        }
    }
    let rest = src[i..].trim();
    if rest.is_empty() || rest.starts_with('#') {
        Some(out)
    } else {
        None
    }
}

fn is_valid_key(k: &str) -> bool {
    let b = k.as_bytes();
    !b.is_empty()
        && (b[0].is_ascii_alphabetic() || b[0] == b'_')
        && b[1..]
            .iter()
            .all(|c| c.is_ascii_alphanumeric() || *c == b'_')
}

/// Parses `os-release(5)` content.
pub fn parse_os_release(text: &str) -> Result<OsRelease> {
    if text.chars().count() > MAX_OS_RELEASE_CHARS {
        let mut detail = BTreeMap::new();
        detail.insert(
            "length".to_string(),
            serde_json::Value::Number(text.chars().count().into()),
        );
        return Err(XpanelError::with_detail(
            ErrorCode::Validation,
            "os-release is too large",
            detail,
        ));
    }
    let mut fields = BTreeMap::new();
    let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
    for raw in normalized.split('\n') {
        let line = raw.trim_start();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some(eq) = line.find('=') else {
            continue;
        };
        if eq == 0 {
            continue;
        }
        let key = &line[..eq];
        if !is_valid_key(key) {
            continue;
        }
        if let Some(val) = parse_os_value(&line[eq + 1..]) {
            fields.insert(key.to_string(), val);
        }
    }
    let get = |k: &str| fields.get(k).cloned().unwrap_or_default();
    let raw_id = get("ID");
    let id = if raw_id.is_empty() {
        "linux".to_string()
    } else {
        raw_id
    };
    let id_like = get("ID_LIKE")
        .split_whitespace()
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string())
        .collect();
    Ok(OsRelease {
        id,
        id_like,
        version_id: get("VERSION_ID"),
        version_codename: get("VERSION_CODENAME"),
        name: get("NAME"),
        pretty_name: get("PRETTY_NAME"),
        platform_id: get("PLATFORM_ID"),
        fields,
    })
}

fn unsupported(r: &OsRelease, reason: &str) -> XpanelError {
    let mut detail = BTreeMap::new();
    detail.insert(
        "id".to_string(),
        serde_json::Value::String(preview_str(&r.id)),
    );
    detail.insert(
        "versionId".to_string(),
        serde_json::Value::String(preview_str(&r.version_id)),
    );
    detail.insert(
        "prettyName".to_string(),
        serde_json::Value::String(preview_str(&r.pretty_name)),
    );
    XpanelError::with_detail(
        ErrorCode::UnsupportedOs,
        format!("unsupported operating system: {reason}"),
        detail,
    )
}

fn classify_ubuntu(r: &OsRelease) -> Result<SupportedOs> {
    let codename = match r.version_id.as_str() {
        "22.04" => "jammy",
        "24.04" => "noble",
        "26.04" => "resolute",
        _ => {
            return Err(unsupported(
                r,
                "only Ubuntu 22.04, 24.04 and 26.04 LTS are supported",
            ));
        }
    };
    if !r.version_codename.is_empty() && r.version_codename != codename {
        return Err(unsupported(r, "Ubuntu codename does not match VERSION_ID"));
    }
    let major: u16 = r.version_id[..2].parse().unwrap_or(0);
    Ok(SupportedOs {
        family: OsFamily::Debian,
        id: SupportedOsId::Ubuntu,
        version_id: r.version_id.clone(),
        major,
        codename: codename.to_string(),
    })
}

/// Debian's stable releases name only the major version: `VERSION_ID="13"`. Testing and sid carry
/// no `VERSION_ID` and are refused.
fn classify_debian(r: &OsRelease) -> Result<SupportedOs> {
    let codename = match r.version_id.as_str() {
        "12" => "bookworm",
        "13" => "trixie",
        _ => return Err(unsupported(r, "only Debian 12 and 13 are supported")),
    };
    if !r.version_codename.is_empty() && r.version_codename != codename {
        return Err(unsupported(r, "Debian codename does not match VERSION_ID"));
    }
    Ok(SupportedOs {
        family: OsFamily::Debian,
        id: SupportedOsId::Debian,
        version_id: r.version_id.clone(),
        major: r.version_id.parse().unwrap_or(0),
        codename: codename.to_string(),
    })
}

fn classify_enterprise(r: &OsRelease, id: SupportedOsId) -> Result<SupportedOs> {
    static CENTOS_RE: OnceLock<Regex> = OnceLock::new();
    static EL_RE: OnceLock<Regex> = OnceLock::new();
    let re = if id == SupportedOsId::Centos {
        CENTOS_RE.get_or_init(|| Regex::new(r"^(9|10)$").unwrap())
    } else {
        EL_RE.get_or_init(|| Regex::new(r"^(8|9|10)(?:\.\d{1,3})?$").unwrap())
    };
    let Some(caps) = re.captures(&r.version_id) else {
        if id == SupportedOsId::Centos && r.version_id == "7" {
            return Err(unsupported(r, "CentOS Linux 7 is end-of-life"));
        }
        let msg = match id {
            SupportedOsId::Centos => "only CentOS Stream 9 and 10 are supported".to_string(),
            SupportedOsId::Almalinux => "only almalinux 8, 9 and 10 are supported".to_string(),
            SupportedOsId::Rocky => "only rocky 8, 9 and 10 are supported".to_string(),
            SupportedOsId::Ubuntu | SupportedOsId::Debian => unreachable!(),
        };
        return Err(unsupported(r, &msg));
    };
    let major: u16 = caps[1].parse().unwrap_or(0);
    if !r.platform_id.is_empty() && r.platform_id != format!("platform:el{major}") {
        return Err(unsupported(r, "PLATFORM_ID does not match VERSION_ID"));
    }
    Ok(SupportedOs {
        family: OsFamily::Rhel,
        id,
        version_id: r.version_id.clone(),
        major,
        codename: String::new(),
    })
}

/// Classifies a parsed `OsRelease` against the supported distribution matrix.
pub fn classify_release(r: &OsRelease) -> Result<SupportedOs> {
    match r.id.as_str() {
        "ubuntu" => classify_ubuntu(r),
        "centos" => classify_enterprise(r, SupportedOsId::Centos),
        "almalinux" => classify_enterprise(r, SupportedOsId::Almalinux),
        "rocky" => classify_enterprise(r, SupportedOsId::Rocky),
        "debian" => classify_debian(r),
        _ => Err(unsupported(r, "unknown distribution")),
    }
}

/// Reads `os-release(5)` using a custom reader callback (for deterministic testing).
pub fn read_os_release_with<F>(mut read_fn: F) -> Result<OsRelease>
where
    F: FnMut(&str) -> std::io::Result<Option<String>>,
{
    let mut errors = Vec::new();
    for &path in OS_RELEASE_PATHS {
        match read_fn(path) {
            Ok(Some(text)) => {
                if text.chars().count() > MAX_OS_RELEASE_CHARS {
                    return Err(XpanelError::new(
                        ErrorCode::UnsupportedOs,
                        "cannot identify the operating system: os-release is not readable text",
                    ));
                }
                return parse_os_release(&text);
            }
            Ok(None) => {
                errors.push(format!("{path}: missing"));
            }
            Err(err) => {
                if matches!(err.kind(), ErrorKind::NotFound) {
                    errors.push(format!("{path}: not found"));
                    continue;
                }
                // Check ENOTDIR raw OS error (20 on Linux)
                if err.raw_os_error() == Some(20) {
                    errors.push(format!("{path}: not a directory"));
                    continue;
                }
                return Err(XpanelError::new(
                    ErrorCode::UnsupportedOs,
                    format!(
                        "cannot identify the operating system: os-release could not be read ({path}: {err})"
                    ),
                ));
            }
        }
    }
    Err(XpanelError::new(
        ErrorCode::UnsupportedOs,
        format!(
            "cannot identify the operating system: no os-release file ({})",
            errors.join(", ")
        ),
    ))
}

/// Reads `/etc/os-release` (falling back to `/usr/lib/os-release` if absent) on the live host.
pub fn read_os_release() -> Result<OsRelease> {
    read_os_release_with(|path| match std::fs::read_to_string(path) {
        Ok(s) => Ok(Some(s)),
        Err(e) if e.kind() == ErrorKind::NotFound || e.raw_os_error() == Some(20) => Ok(None),
        Err(e) => Err(e),
    })
}

/// Concrete `OsDetector` implementation.
#[derive(Debug, Clone, Copy, Default)]
pub struct DefaultOsDetector;

impl crate::OsDetector for DefaultOsDetector {
    fn parse_os_release(&self, raw: &str) -> Result<OsRelease> {
        parse_os_release(raw)
    }

    fn classify_release(&self, release: &OsRelease) -> Result<SupportedOs> {
        classify_release(release)
    }
}
