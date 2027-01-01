//! `wordpress-find`, the request on its input: the WordPress sites in the folders of an account's sites.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// A site, or a folder of it such as `blog` or `shops/spare-parts`.
const DEPTH: usize = 2;
const MAX_FOLDERS: usize = 2000;
const MAX_FOUND: usize = 100;
const MAX_VERSION_BYTES: u64 = 64 * 1024;
/// Folders that hold much and never a WordPress of their own.
const SKIPPED: [&str; 7] = [
    "wp-content",
    "wp-includes",
    "wp-admin",
    "node_modules",
    "vendor",
    "cgi-bin",
    ".well-known",
];

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Site {
    pub id: String,
    pub folder: PathBuf,
    /// Folders of other sites inside this one.
    pub spared: Vec<PathBuf>,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Found {
    pub id: String,
    /// The folder of WordPress below the site's; empty when it is the site's own.
    pub path: String,
    pub version: String,
    /// Whether it has its settings file, so that it was set up.
    pub configured: bool,
}

/// The version `wp-includes/version.php` states.
fn version(folder: &Path) -> Option<String> {
    let file = folder.join("wp-includes/version.php");
    if !folder.join("wp-load.php").is_file() || fs::metadata(&file).ok()?.len() > MAX_VERSION_BYTES
    {
        return None;
    }
    let text = fs::read_to_string(file).ok()?;
    let (_, after) = text.split_once("$wp_version = '")?;
    let version = after.split('\'').next()?;
    let plain = |b: u8| b.is_ascii_alphanumeric() || b".-+".contains(&b);
    ((1..=40).contains(&version.len()) && version.bytes().all(plain)).then(|| version.to_owned())
}

fn configured(folder: &Path) -> bool {
    folder.join("wp-config.php").is_file()
        || folder.parent().is_some_and(|above| {
            above.join("wp-config.php").is_file() && !above.join("wp-settings.php").exists()
        })
}

pub fn find(sites: &[Site]) -> io::Result<Vec<Found>> {
    let mut found = Vec::new();
    for site in sites {
        let mut left = MAX_FOLDERS;
        let mut open = vec![(site.folder.clone(), 0)];
        while let Some((folder, depth)) = open.pop() {
            if let Some(version) = version(&folder) {
                let path = folder.strip_prefix(&site.folder).unwrap_or(&folder);
                found.push(Found {
                    id: site.id.clone(),
                    path: path.to_string_lossy().into_owned(),
                    version,
                    configured: configured(&folder),
                });
                if found.len() == MAX_FOUND {
                    return Ok(found);
                }
            }
            if depth == DEPTH {
                continue;
            }
            // A folder the account closed or removed holds no site to manage.
            for entry in fs::read_dir(&folder).into_iter().flatten().flatten() {
                let name = entry.file_name();
                let plain = name
                    .to_str()
                    .is_some_and(|n| !n.starts_with('.') && !SKIPPED.contains(&n));
                if plain
                    && left > 0
                    && entry.file_type().is_ok_and(|kind| kind.is_dir())
                    && !site.spared.contains(&entry.path())
                {
                    left -= 1;
                    open.push((entry.path(), depth + 1));
                }
            }
        }
    }
    found.sort_by(|a, b| (&a.id, &a.path).cmp(&(&b.id, &b.path)));
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wordpress(folder: &Path, version: &str) {
        fs::create_dir_all(folder.join("wp-includes")).unwrap();
        fs::write(folder.join("wp-load.php"), "<?php").unwrap();
        fs::write(
            folder.join("wp-includes/version.php"),
            format!("<?php\n$wp_version = '{version}';\n$wp_db_version = 1;\n"),
        )
        .unwrap();
    }

    #[test]
    fn finds_each_wordpress_of_a_site_and_none_of_another_site() {
        let home = std::env::temp_dir().join(format!("wordpress-find-{}", uuid::Uuid::new_v4()));
        let root = home.join("public_html");
        wordpress(&root, "7.2");
        fs::write(root.join("wp-config.php"), "<?php").unwrap();
        wordpress(&root.join("shops/parts"), "7.1.3");
        wordpress(&root.join("other.example"), "6.9");
        wordpress(&root.join("wp-content/copy"), "5.0");
        wordpress(&root.join("bad"), "7.2'; echo 1");
        fs::write(
            root.join("bad/wp-includes/version.php"),
            "<?php $wp_version = '7 2';",
        )
        .unwrap();
        let sites = [Site {
            id: "d1".into(),
            folder: root.clone(),
            spared: vec![root.join("other.example")],
        }];
        let found = find(&sites).unwrap();
        let seen: Vec<_> = found
            .iter()
            .map(|f| (f.path.as_str(), f.version.as_str(), f.configured))
            .collect();
        assert_eq!(seen, [("", "7.2", true), ("shops/parts", "7.1.3", false)]);
        fs::remove_dir_all(home).unwrap();
    }
}
