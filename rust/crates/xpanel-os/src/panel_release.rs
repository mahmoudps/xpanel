//! The panel release this server runs. Every crate is built as 0.1.0; a release gets its number
//! only when it is packaged, so the number comes from the installed files.

use std::path::Path;

/// The release `/opt/xpanel/current` and its `VERSION` file name; `None` outside an installation.
pub fn installed() -> Option<String> {
    release_at(Path::new("/opt/xpanel/current"))
}

/// The installed release, or the version of this build outside an installation.
pub fn version() -> String {
    installed().unwrap_or_else(|| env!("CARGO_PKG_VERSION").to_owned())
}

fn release_at(current: &Path) -> Option<String> {
    let root = std::fs::canonicalize(current).ok()?;
    let version = std::fs::read_to_string(root.join("VERSION")).ok()?;
    let version = version.trim();
    (root.file_name()?.to_str()? == version).then(|| version.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_release_is_the_folder_and_version_current_names() {
        let dir = std::env::temp_dir().join(format!("xpanel-release-{}", std::process::id()));
        let (release, current) = (dir.join("0.1.9"), dir.join("current"));
        std::fs::create_dir_all(&release).unwrap();
        std::os::unix::fs::symlink(&release, &current).unwrap();
        assert_eq!(release_at(&current), None);
        std::fs::write(release.join("VERSION"), "0.1.9\n").unwrap();
        assert_eq!(release_at(&current).as_deref(), Some("0.1.9"));
        std::fs::write(release.join("VERSION"), "0.1.8\n").unwrap();
        assert_eq!(release_at(&current), None);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
