//! Whose files a site serves.

use std::os::unix::fs::MetadataExt;
use std::path::Path;

/// The owner of the account's home in `document_root`: the first name on the way that is not
/// root's. Only root can change the names above it, so no account decides whose home it is.
pub fn owner(document_root: &Path) -> Option<u32> {
    let mut names: Vec<&Path> = document_root.ancestors().collect();
    names.reverse();
    names
        .into_iter()
        .map_while(|name| std::fs::symlink_metadata(name).ok())
        .map(|found| found.uid())
        .find(|uid| *uid != 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_site_belongs_to_the_first_owner_below_root() {
        let me = std::fs::metadata("/proc/self").unwrap().uid();
        let home = std::env::temp_dir().join(format!("xpanel-site-{}", std::process::id()));
        std::fs::create_dir_all(&home).unwrap();
        // A link of the account to a folder of root changes nothing.
        std::os::unix::fs::symlink("/usr", home.join("public_html")).unwrap();
        let found = [
            owner(&home.join("public_html")),
            owner(&home.join("missing/public_html")),
            owner(Path::new("/usr/share")),
            owner(Path::new("/none/share")),
        ];
        std::fs::remove_dir_all(&home).unwrap();
        assert_eq!(found, [Some(me), Some(me), None, None]);
    }
}
