//! What WordPress publishes about its files: the MD5 sums of each version of WordPress and of the
//! plugins in its directory, the files themselves, and the newest versions. The sums are kept, so
//! that a server asks once for each version.

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

use md5::Md5;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::Digest;
use xpanel_core::{ErrorCode, Result};

use crate::host_call::refused;
use crate::state_store::{atomic_write_json, read_json_if_exists};
use crate::waf_vendors::fetch;

const DIR: &str = "/var/lib/xpanel/svc/cleaner/originals";
const SUMS_MAX: u64 = 8 << 20;
const FILE_MAX: u64 = 2 << 20;
/// A version WordPress does not know is asked about again after this long.
const ASK_AGAIN: Duration = Duration::from_secs(7 * 86_400);
/// Sums are kept this long and then loaded again.
const HOLDS: Duration = Duration::from_secs(90 * 86_400);
const NEWEST_HOLDS: Duration = Duration::from_secs(12 * 3600);

/// The files of a program with their sums; none for a file whose content is not published.
pub(super) type Sums = BTreeMap<String, Vec<String>>;

/// A program whose publisher can be asked for the original of a file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", tag = "kind")]
pub(super) enum Software {
    WordPress { version: String, language: String },
    Plugin { slug: String, version: String },
}

/// Letters, digits, dots, dashes and underscores: a version or a name as it stands in an address.
pub(super) fn is_plain(text: &str) -> bool {
    let plain = |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_');
    !text.is_empty() && text.len() <= 100 && !text.contains("..") && text.bytes().all(plain)
}

impl Software {
    fn name(&self) -> String {
        match self {
            // No part holds the sign between them, so that two programs never share a name.
            Self::WordPress { version, language } => format!("wordpress@{version}@{language}"),
            Self::Plugin { slug, version } => format!("plugin@{slug}@{version}"),
        }
    }

    fn is_safe(&self) -> bool {
        match self {
            Self::WordPress { version, language } => is_plain(version) && is_plain(language),
            Self::Plugin { slug, version } => is_plain(slug) && is_plain(version),
        }
    }

    fn sums_url(&self) -> String {
        match self {
            Self::WordPress { version, language } => format!(
                "https://api.wordpress.org/core/checksums/1.0/?version={version}&locale={language}"
            ),
            Self::Plugin { slug, version } => {
                format!("https://downloads.wordpress.org/plugin-checksums/{slug}/{version}.json")
            }
        }
    }

    fn file_urls(&self, path: &str) -> Vec<String> {
        match self {
            Self::WordPress { version, .. } => {
                vec![format!(
                    "https://core.svn.wordpress.org/tags/{version}/{path}"
                )]
            }
            // The newest version of some plugins lies in `trunk` only.
            Self::Plugin { slug, version } => ["tags/".to_owned() + version, "trunk".to_owned()]
                .map(|at| format!("https://plugins.svn.wordpress.org/{slug}/{at}/{path}"))
                .to_vec(),
        }
    }

    /// The plugins and themes that come in the package of WordPress have versions of their own:
    /// an update of either leaves the other as it is.
    fn own(&self, mut sums: Sums) -> Sums {
        if matches!(self, Self::WordPress { .. }) {
            sums.retain(|path, _| !path.starts_with("wp-content/"));
        }
        sums
    }

    /// The sums of its files, or nothing when its publisher gives none for this version.
    pub(super) async fn sums(&self) -> Result<Option<Sums>> {
        if !self.is_safe() {
            return Ok(None);
        }
        let kept = PathBuf::from(DIR).join(format!("{}.json", self.name()));
        if let Some(sums) = read_json_if_exists::<Sums>(&kept)? {
            let old = std::fs::metadata(&kept)
                .and_then(|m| m.modified())
                .is_ok_and(|at| at.elapsed().is_ok_and(|age| age > ASK_AGAIN));
            if !(sums.is_empty() && old) {
                return Ok((!sums.is_empty()).then_some(sums));
            }
        }
        let answer = fetch(&self.sums_url(), SUMS_MAX).await;
        let sums = match answer {
            Ok(body) => self.own(read_sums(&body)?),
            // The directory says so for a plugin or version it does not have. Every other failure
            // is one of today, and is not kept.
            Err(e) if e.code == ErrorCode::NotFound => Sums::new(),
            Err(e) => return Err(e),
        };
        if let (true, Self::WordPress { version, language }) = (sums.is_empty(), self)
            && language != "en_US"
        {
            // A translated package differs in two files only.
            let english = Self::WordPress {
                version: version.clone(),
                language: "en_US".to_owned(),
            };
            let Some(mut sums) = Box::pin(english.sums()).await? else {
                return Ok(None);
            };
            for translated in ["wp-includes/version.php", "wp-config-sample.php"] {
                sums.insert(translated.to_owned(), Vec::new());
            }
            return Ok(Some(sums));
        }
        atomic_write_json(&kept, &sums, 0o600)?;
        Ok((!sums.is_empty()).then_some(sums))
    }

    /// The original of one file, checked against its published sum.
    pub(super) async fn file(&self, path: &str) -> Result<Vec<u8>> {
        let missing = || {
            refused(
                ErrorCode::NotFound,
                "original_missing",
                "the publisher gives no original of this file",
            )
        };
        let wanted = self.sums().await?.and_then(|mut all| all.remove(path));
        let wanted = wanted.ok_or_else(missing)?;
        let safe = path.split('/').all(is_plain);
        for url in self.file_urls(path).iter().filter(|_| safe) {
            if let Ok(body) = fetch(url, FILE_MAX).await
                && wanted.contains(&hex::encode(Md5::digest(&body)))
            {
                return Ok(body);
            }
        }
        Err(missing())
    }
}

/// Both answers name their files; WordPress gives one sum for each, the directory of plugins an
/// object with one sum or several.
fn read_sums(body: &[u8]) -> Result<Sums> {
    let answer: Value = serde_json::from_slice(body).map_err(|_| {
        refused(
            ErrorCode::ServiceUnavailable,
            "vendor_unreachable",
            "the vendor could not be reached or refused the download",
        )
    })?;
    let files = answer["checksums"]
        .as_object()
        .or_else(|| answer["files"].as_object());
    let sums_of = |value: &Value| -> Vec<String> {
        let sum = value.get("md5").unwrap_or(value);
        let all = sum.as_array().cloned().unwrap_or_else(|| vec![sum.clone()]);
        let hex = |s: &&str| s.len() == 32 && s.bytes().all(|b| b.is_ascii_hexdigit());
        let texts = all.iter().filter_map(Value::as_str).filter(hex);
        texts.map(str::to_ascii_lowercase).collect()
    };
    let sums = files
        .into_iter()
        .flatten()
        .map(|(path, value)| (path.clone(), sums_of(value)))
        .filter(|(_, sums)| !sums.is_empty());
    Ok(sums.collect())
}

/// Sums nobody read for a long time go; a website that needs them asks again.
pub(super) fn forget_old() {
    let old = |file: &std::fs::DirEntry| {
        let at = file.metadata().and_then(|m| m.modified());
        at.is_ok_and(|at| at.elapsed().is_ok_and(|age| age > HOLDS))
    };
    let files = std::fs::read_dir(DIR).into_iter().flatten().flatten();
    for file in files.filter(old) {
        if let Err(e) = std::fs::remove_file(file.path()) {
            tracing::warn!(error = %e, "old sums not removed");
        }
    }
}

/// The newest version of WordPress, or of one plugin of its directory. An answer holds for
/// [`NEWEST_HOLDS`], so that a server asks once for a plugin that many of its websites have.
pub(super) async fn newest(slug: Option<&str>) -> Option<String> {
    type Known = HashMap<String, (Instant, Option<String>)>;
    static KNOWN: LazyLock<Mutex<Known>> = LazyLock::new(Mutex::default);
    let known = || KNOWN.lock().unwrap_or_else(|e| e.into_inner());
    let name = slug.unwrap_or_default().to_owned();
    if let Some((at, version)) = known().get(&name)
        && at.elapsed() < NEWEST_HOLDS
    {
        return version.clone();
    }
    let version = asked_newest(slug).await;
    known().insert(name, (Instant::now(), version.clone()));
    version
}

async fn asked_newest(slug: Option<&str>) -> Option<String> {
    let url = match slug {
        None => "https://api.wordpress.org/core/version-check/1.7/".to_owned(),
        Some(slug) if is_plain(slug) => format!(
            "https://api.wordpress.org/plugins/info/1.2/?action=plugin_information\
             &request%5Bslug%5D={slug}&request%5Bfields%5D%5Bsections%5D=0\
             &request%5Bfields%5D%5Bversions%5D=0"
        ),
        Some(_) => return None,
    };
    let body = fetch(&url, SUMS_MAX).await.ok()?;
    let answer: Value = serde_json::from_slice(&body).ok()?;
    let version = match slug {
        None => &answer["offers"][0]["version"],
        Some(_) => &answer["version"],
    };
    let version = version.as_str().filter(|v| is_plain(v));
    version.map(str::to_owned)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_kinds_of_answers_give_the_sums_of_each_file() {
        let sum = "926dd0f95df723f9ed934eb058882cc8";
        let core = format!(r#"{{"checksums":{{"index.php":"{sum}"}}}}"#);
        let plugin = format!(
            r#"{{"files":{{"index.php":{{"md5":["{sum}","{sum}"]}},"b.php":{{"md5":"x"}}}}}}"#
        );
        assert_eq!(read_sums(core.as_bytes()).unwrap()["index.php"], [sum]);
        let plugin = read_sums(plugin.as_bytes()).unwrap();
        assert_eq!((plugin.len(), plugin["index.php"].len()), (1, 2));
        let none = read_sums(br#"{"checksums":false}"#).unwrap();
        assert!(none.is_empty());
        assert!(read_sums(b"<html>").is_err(), "a page is no answer");
    }

    #[test]
    fn what_wordpress_only_brings_along_is_not_its_own() {
        let names = [
            "index.php",
            "wp-content/plugins/a/a.php",
            "wp-content/index.php",
        ];
        let all: Sums = names.map(|n| (n.to_owned(), Vec::new())).into();
        let core = Software::WordPress {
            version: "6.8.1".to_owned(),
            language: "en_US".to_owned(),
        };
        assert!(core.own(all.clone()).keys().eq(["index.php"]));
        let plugin = Software::Plugin {
            slug: "a".to_owned(),
            version: "1".to_owned(),
        };
        assert_eq!(plugin.own(all).len(), 3);
    }

    #[test]
    fn only_a_plain_name_stands_in_an_address() {
        assert!(is_plain("contact-form-7") && is_plain("6.8.1"));
        for bad in ["", "../a", "a/b", "a?b", "a b"] {
            assert!(!is_plain(bad), "{bad}");
        }
        let plugin = Software::Plugin {
            slug: "a".to_owned(),
            version: "1".to_owned(),
        };
        let urls = plugin.file_urls("b/c.php");
        assert_eq!(
            urls[0],
            "https://plugins.svn.wordpress.org/a/tags/1/b/c.php"
        );
        assert_eq!(urls[1], "https://plugins.svn.wordpress.org/a/trunk/b/c.php");
        // Two plugins whose names and versions read the same together keep their own sums.
        let other = Software::Plugin {
            slug: "a-1".to_owned(),
            version: "2".to_owned(),
        };
        let longer = Software::Plugin {
            slug: "a".to_owned(),
            version: "1-2".to_owned(),
        };
        assert_ne!(other.name(), longer.name());
    }
}
