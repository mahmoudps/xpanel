//! A saved copy of the state holds whole changes only and comes back whole or not at all.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use xpanel_state::{
    StateFile, StateStore, UidAllocation, UidAllocatorState, WriterLease, read_copy,
};

static TEST_SEQ: AtomicUsize = AtomicUsize::new(1);

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let path =
            std::env::temp_dir().join(format!("xpanel-state-copy-{}-{seq}", std::process::id()));
        fs::create_dir_all(path.join("state")).unwrap();
        Self(path)
    }

    fn state(&self) -> PathBuf {
        self.0.join("state")
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn write(root: &Path, rel: &str, text: &str, mode: u32) {
    let path = root.join(rel);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, text).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(mode)).unwrap();
}

fn mode_of(path: &Path) -> u32 {
    fs::metadata(path).unwrap().permissions().mode() & 0o777
}

fn file(rel: &str, text: &str, mode: u32) -> StateFile {
    StateFile {
        rel: rel.to_owned(),
        bytes: text.as_bytes().to_vec(),
        mode,
    }
}

#[test]
fn a_copy_never_holds_half_of_a_change() {
    let dir = TempDir::new();
    let store = StateStore::from_root(dir.state());
    write(&dir.state(), "server/a.json", "old", 0o640);
    write(&dir.state(), "server/b.json", "old", 0o640);
    let change = store.acquire_writer_lease().unwrap();
    write(&dir.state(), "server/a.json", "new", 0o640);
    let to = dir.0.join("copy");
    std::thread::scope(|scope| {
        let copying = scope.spawn(|| store.copy_files(&to));
        std::thread::sleep(std::time::Duration::from_millis(100));
        write(&dir.state(), "server/b.json", "new", 0o640);
        change.release().unwrap();
        copying.join().unwrap().unwrap();
    });
    for name in ["a.json", "b.json"] {
        let held = fs::read_to_string(to.join("server").join(name)).unwrap();
        assert_eq!(held, "new", "{name}");
    }
}

#[test]
fn a_copy_leaves_this_servers_own_records_out_and_names_what_it_cannot_read() {
    let dir = TempDir::new();
    let store = StateStore::from_root(dir.state());
    write(&dir.state(), "server/secret.json", "{}", 0o600);
    write(&dir.state(), "generations/1.json", "{}", 0o640);
    write(&dir.state(), "removed-accounts.json", "[]", 0o640);
    let to = dir.0.join("copy");
    store.copy_files(&to).unwrap();
    assert!(!to.join("generations").exists());
    assert_eq!(
        read_copy(&to).unwrap(),
        vec![file("server/secret.json", "{}", 0o600)]
    );

    // A copy that holds the archive of an import gives back the records only.
    write(&to, "server/transfers/cpanel-imports.json", "{}", 0o640);
    write(&to, "server/transfers/cpanel/1.tar.gz", "archive", 0o640);
    let held = read_copy(&to).unwrap();
    assert_eq!(held.len(), 2, "{held:?}");
    fs::remove_dir_all(to.join("server/transfers")).unwrap();

    std::os::unix::fs::symlink("/etc/hostname", to.join("server/link.json")).unwrap();
    let err = read_copy(&to).unwrap_err().message;
    assert!(err.contains("server/link.json"), "{err}");
    fs::remove_file(to.join("server/link.json")).unwrap();

    write(&to, "extended/web/extras/a1.json", "{}", 0o640);
    let err = read_copy(&to).unwrap_err().message;
    assert!(err.contains("extended/web/extras/a1.json"), "{err}");
}

#[test]
fn a_restore_that_fails_on_the_way_puts_every_file_back() {
    let dir = TempDir::new();
    let store = StateStore::from_root(dir.state());
    write(&dir.state(), "server/a.json", "\"old\"", 0o600);
    let revision = store.authority().unwrap().revision;
    // The folder of the third file does not take a new file.
    write(&dir.state(), "server/locked/kept.json", "{}", 0o640);
    let locked = dir.state().join("server/locked");
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o500)).unwrap();
    store
        .restore_files(vec![
            file("server/a.json", "\"new\"", 0o640),
            file("server/b.json", "\"new\"", 0o640),
            file("server/locked/c.json", "\"new\"", 0o640),
        ])
        .unwrap_err();
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o700)).unwrap();
    let held = |rel: &str| fs::read_to_string(dir.state().join(rel)).ok();
    assert_eq!(held("server/a.json").as_deref(), Some("\"old\""));
    assert_eq!(mode_of(&dir.state().join("server/a.json")), 0o600);
    assert_eq!(held("server/b.json"), None);
    assert_eq!(store.authority().unwrap().revision, revision);

    store
        .restore_files(vec![file("server/a.json", "\"new\"", 0o600)])
        .unwrap();
    assert_eq!(held("server/a.json").as_deref(), Some("\"new\""));
    assert_eq!(mode_of(&dir.state().join("server/a.json")), 0o600);
    assert_eq!(store.authority().unwrap().revision, revision + 1);
}

#[test]
fn a_restored_uid_list_keeps_every_uid_given_since() {
    let dir = TempDir::new();
    let store = StateStore::from_root(dir.state());
    let list = |next_uid: u32| {
        serde_json::to_string(&UidAllocatorState {
            next_uid,
            allocated: (20_000..next_uid)
                .map(|uid| UidAllocation {
                    uid,
                    username: format!("user{uid}"),
                    allocated_at: "2026-12-25T00:00:00.000Z".to_owned(),
                })
                .collect(),
        })
        .unwrap()
    };
    write(&dir.state(), "uid-allocator.json", &list(20_003), 0o640);
    store
        .restore_files(vec![file("uid-allocator.json", &list(20_001), 0o640)])
        .unwrap();
    let held = store.get_uid_allocator().unwrap();
    assert_eq!((held.next_uid, held.allocated.len()), (20_003, 3));
}
