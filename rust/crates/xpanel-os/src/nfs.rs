//! Server NFS exports (WHM File Sharing): one managed exports(5) file under `/etc/exports.d`,
//! re-exported with `exportfs -ra` and observed through the kernel export table. The admin's own
//! `/etc/exports` is never edited. Shares are account homes or the dedicated `/srv/shares` root.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use xpanel_core::{ErrorCode, Result, XpanelError};

/// The only file xPanel writes; exportfs(8) reads every `*.exports` file under `/etc/exports.d`.
pub const MANAGED_EXPORTS_PATH: &str = "/etc/exports.d/xpanel.exports";
/// exportfs(8): the kernel-facing table of currently exported directories.
pub const NFS_ETAB_PATH: &str = "/var/lib/nfs/etab";
pub const EXPORTFS_BIN: &str = "/usr/sbin/exportfs";
pub const NFS_SERVER_UNIT: &str = "nfs-server.service";
pub const MAX_SHARES: usize = 200;
pub const MAX_CLIENTS: usize = 64;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ShareClient {
    pub host: String,
    pub permission: String,
    pub squash_root: bool,
    pub subtree_check: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Share {
    pub id: String,
    pub path: String,
    pub clients: Vec<ShareClient>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ShareConfig {
    pub shares: Vec<Share>,
}

fn invalid(message: &str) -> XpanelError {
    XpanelError::new(ErrorCode::Validation, message)
}

/// An account home (`/home/...`, `/homeN/...`) or a path under `/srv/shares`, absolute and plain.
pub fn is_share_path(path: &str) -> bool {
    let rest = if let Some(r) = path.strip_prefix("/srv/shares/") {
        r
    } else if let Some(r) = path.strip_prefix("/home") {
        let digits = r.bytes().take_while(u8::is_ascii_digit).count();
        match r[digits..].strip_prefix('/') {
            Some(after) if digits <= 2 => after,
            _ => return false,
        }
    } else {
        return false;
    };
    path.len() <= 1024
        && !rest.is_empty()
        && !path.contains("//")
        && !path.ends_with('/')
        && !path.split('/').any(|p| p == "." || p == "..")
        && !path
            .chars()
            .any(|c| c.is_control() || c.is_whitespace() || c == '\\' || c == '"')
}

fn is_label(l: &str) -> bool {
    (1..=63).contains(&l.len())
        && !l.starts_with('-')
        && !l.ends_with('-')
        && l.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

fn is_ipv4(v: &str) -> bool {
    let parts: Vec<&str> = v.split('.').collect();
    parts.len() == 4
        && parts
            .iter()
            .all(|p| (1..=3).contains(&p.len()) && p.parse::<u8>().is_ok())
}

/// exports(5) machine specs: one host, an IPv4 address or CIDR, a wildcard FQDN, or everyone (`*`).
pub fn is_share_host(host: &str) -> bool {
    if host == "*" {
        return true;
    }
    if host.len() > 255 {
        return false;
    }
    if let Some((ip, prefix)) = host.split_once('/') {
        return is_ipv4(ip) && prefix.parse::<u8>().is_ok_and(|p| p <= 32) && prefix.len() <= 2;
    }
    if host.bytes().all(|b| b.is_ascii_digit() || b == b'.') {
        return is_ipv4(host);
    }
    match host.strip_prefix("*.") {
        Some(rest) => rest.split('.').all(is_label),
        None => host.split('.').all(is_label),
    }
}

/// `shr_` and 16 lowercase base-36 characters.
pub fn is_share_id(id: &str) -> bool {
    id.len() == 20
        && id.strip_prefix("shr_").is_some_and(|t| {
            t.bytes()
                .all(|b| b.is_ascii_digit() || b.is_ascii_lowercase())
        })
}

/// Strict share configuration: unique ids and paths, 1 to 64 unique clients per share.
pub fn parse_share_config(value: &Value) -> Result<ShareConfig> {
    let config: ShareConfig = serde_json::from_value(value.clone())
        .map_err(|_| invalid("a bounded list of shares is required"))?;
    if config.shares.len() > MAX_SHARES {
        return Err(invalid("a bounded list of shares is required"));
    }
    let mut ids = std::collections::BTreeSet::new();
    let mut paths = std::collections::BTreeSet::new();
    for share in &config.shares {
        if !is_share_id(&share.id)
            || !ids.insert(share.id.as_str())
            || !is_share_path(&share.path)
            || !paths.insert(share.path.as_str())
            || share.clients.is_empty()
            || share.clients.len() > MAX_CLIENTS
        {
            return Err(invalid(
                "each share needs an id, a path under /home or /srv/shares and 1 to 64 clients",
            ));
        }
        let mut hosts = std::collections::BTreeSet::new();
        for c in &share.clients {
            if !is_share_host(&c.host)
                || !hosts.insert(c.host.as_str())
                || !matches!(c.permission.as_str(), "ro" | "rw")
            {
                return Err(invalid(
                    "each client needs a host, ro or rw, and squash and subtree options",
                ));
            }
        }
    }
    Ok(config)
}

/// Canonical exports(5) content; sorted, so a re-render never rewrites unchanged policy.
pub fn render_managed_exports(config: &ShareConfig) -> String {
    let mut shares: Vec<&Share> = config.shares.iter().collect();
    shares.sort_by(|a, b| a.path.cmp(&b.path));
    let mut out = String::from("# Managed by xPanel. Do not edit; changes are overwritten.\n");
    for share in shares {
        let mut clients: Vec<&ShareClient> = share.clients.iter().collect();
        clients.sort_by(|a, b| a.host.cmp(&b.host));
        let specs: Vec<String> = clients
            .iter()
            .map(|c| {
                format!(
                    "{}({},{},{},sync)",
                    c.host,
                    c.permission,
                    if c.subtree_check {
                        "subtree_check"
                    } else {
                        "no_subtree_check"
                    },
                    if c.squash_root {
                        "root_squash"
                    } else {
                        "no_root_squash"
                    }
                )
            })
            .collect();
        // The directory is quoted so a space in a share root never splits the line.
        out.push_str(&format!("\"{}\" {}\n", share.path, specs.join(" ")));
    }
    out
}

/// Exported directories of `/var/lib/nfs/etab` (`dir<TAB>client(options)` lines).
pub fn parse_etab_paths(text: &str) -> std::collections::BTreeSet<String> {
    text.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .filter_map(|l| match l.strip_prefix('"') {
            Some(q) => q.split('"').next(),
            None => l.split_whitespace().next(),
        })
        .filter(|p| p.starts_with('/'))
        .map(str::to_owned)
        .collect()
}

/// What the kernel exports of the applied configuration (`managed`, `etab`: `None` when absent).
pub fn observe(config: &ShareConfig, managed: Option<&str>, etab: Option<&str>) -> Value {
    let Some(etab) = etab else {
        return json!({
            "state": "unavailable",
            "managedPresent": managed.is_some(),
            "shares": [],
            "foreignExports": [],
            "reason": "nfs_server_unavailable",
        });
    };
    let exported = parse_etab_paths(etab);
    let matches =
        config.shares.is_empty() || managed == Some(render_managed_exports(config).as_str());
    let shares: Vec<Value> = config
        .shares
        .iter()
        .map(|s| {
            let state = match (exported.contains(&s.path), matches) {
                (false, _) => "not-exported",
                (true, true) => "exported",
                (true, false) => "conflict",
            };
            json!({ "id": s.id, "path": s.path, "clients": s.clients, "exportState": state })
        })
        .collect();
    let foreign: Vec<&String> = exported
        .iter()
        .filter(|p| !config.shares.iter().any(|s| &s.path == *p))
        .collect();
    json!({
        "state": "read",
        "managedPresent": managed.is_some(),
        "shares": shares,
        "foreignExports": foreign,
        "reason": null,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn client(host: &str, permission: &str) -> ShareClient {
        ShareClient {
            host: host.into(),
            permission: permission.into(),
            squash_root: true,
            subtree_check: false,
        }
    }

    #[test]
    fn paths_and_hosts_follow_the_reviewed_grammar() {
        for ok in ["/home/alice/public", "/home2/bob/x", "/srv/shares/team"] {
            assert!(is_share_path(ok), "{ok}");
        }
        for bad in [
            "/etc",
            "/home",
            "/home/",
            "/srv/shares/",
            "/home/a/../b",
            "/home/a b",
            "/home/a/",
            "/homex/a",
            "/home123/a",
            "/srv/shares/\"x",
        ] {
            assert!(!is_share_path(bad), "{bad}");
        }
        for ok in [
            "*",
            "10.0.0.0/24",
            "192.0.2.7",
            "nfs.example.test",
            "*.example.test",
        ] {
            assert!(is_share_host(ok), "{ok}");
        }
        for bad in [
            "10.0.0.0/33",
            "256.1.1.1",
            "-a.test",
            "a b",
            "@netgroup",
            "h(rw)",
        ] {
            assert!(!is_share_host(bad), "{bad}");
        }
        assert!(is_share_id("shr_0123456789abcdef"));
        assert!(!is_share_id("shr_0123456789ABCDEF"));
    }

    #[test]
    fn renders_sorted_quoted_exports_and_observes_the_kernel_table() {
        let config = ShareConfig {
            shares: vec![
                Share {
                    id: "shr_bbbbbbbbbbbbbbbb".into(),
                    path: "/srv/shares/z".into(),
                    clients: vec![client("10.0.0.0/24", "rw"), client("*.lan.test", "ro")],
                },
                Share {
                    id: "shr_aaaaaaaaaaaaaaaa".into(),
                    path: "/home/alice/pub".into(),
                    clients: vec![client("192.0.2.7", "ro")],
                },
            ],
        };
        let rendered = render_managed_exports(&config);
        assert_eq!(
            rendered,
            "# Managed by xPanel. Do not edit; changes are overwritten.\n\
\"/home/alice/pub\" 192.0.2.7(ro,no_subtree_check,root_squash,sync)\n\
\"/srv/shares/z\" *.lan.test(ro,no_subtree_check,root_squash,sync) 10.0.0.0/24(rw,no_subtree_check,root_squash,sync)\n"
        );
        let etab = "/home/alice/pub\t192.0.2.7(ro,sync)\n/export/old\t*(ro)\n";
        let seen = observe(&config, Some(&rendered), Some(etab));
        assert_eq!(seen["state"], json!("read"));
        assert_eq!(seen["shares"][0]["exportState"], json!("not-exported"));
        assert_eq!(seen["shares"][1]["exportState"], json!("exported"));
        assert_eq!(seen["foreignExports"], json!(["/export/old"]));
        let drifted = observe(&config, Some("# edited\n"), Some(etab));
        assert_eq!(drifted["shares"][1]["exportState"], json!("conflict"));
        assert_eq!(
            observe(&config, None, None)["reason"],
            json!("nfs_server_unavailable")
        );
    }

    #[test]
    fn parsing_refuses_duplicates_and_unknown_fields() {
        let share = |id: &str, path: &str| json!({ "id": id, "path": path, "clients": [{ "host": "*", "permission": "ro", "squashRoot": true, "subtreeCheck": false }] });
        let ok = json!({ "shares": [share("shr_aaaaaaaaaaaaaaaa", "/srv/shares/a")] });
        assert_eq!(parse_share_config(&ok).unwrap().shares.len(), 1);
        for bad in [
            json!({ "shares": [share("shr_aaaaaaaaaaaaaaaa", "/srv/shares/a"), share("shr_bbbbbbbbbbbbbbbb", "/srv/shares/a")] }),
            json!({ "shares": [share("x", "/srv/shares/a")] }),
            json!({ "shares": [], "extra": 1 }),
            json!({ "shares": [{ "id": "shr_aaaaaaaaaaaaaaaa", "path": "/srv/shares/a", "clients": [] }] }),
        ] {
            assert!(parse_share_config(&bad).is_err(), "{bad}");
        }
    }
}
