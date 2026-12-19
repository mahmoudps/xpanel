//! A test's own scratch folder under the system temp dir. The guard removes the folder and all it
//! holds when it drops, so a failed assertion or an early return leaves nothing behind.

use std::path::{Path, PathBuf};

pub(crate) struct TestDir(PathBuf);

impl TestDir {
    /// Creates `<temp>/<prefix>-<uuid>`.
    pub(crate) fn new(prefix: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("{prefix}-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).expect("create the test folder");
        Self(dir)
    }
}

impl std::ops::Deref for TestDir {
    type Target = Path;

    fn deref(&self) -> &Path {
        &self.0
    }
}

impl AsRef<Path> for TestDir {
    fn as_ref(&self) -> &Path {
        &self.0
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

mod tests {
    use super::TestDir;

    #[test]
    fn the_folder_is_removed_even_when_the_test_panics() {
        let kept = std::panic::catch_unwind(|| {
            let dir = TestDir::new("xpanel-test-dir");
            std::fs::write(dir.join("file"), b"x").unwrap();
            let path = dir.to_path_buf();
            assert!(path.is_dir());
            std::panic::resume_unwind(Box::new(path));
        })
        .unwrap_err();
        let path = kept.downcast::<std::path::PathBuf>().unwrap();
        assert!(!path.exists());
    }
}
