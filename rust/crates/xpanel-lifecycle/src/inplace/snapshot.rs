//! The run's snapshot in `/var/backups/xpanel-inplace/<run>/` (0700, files 0600): the settings
//! archive, the units' states, the packages the server holds, the package files of every package
//! the cutover removes, the owners
//! of every adopted tree and of every other file a source account owns on a local filesystem.
//! Never a home, a mail folder or a database's data (18.4).

use std::collections::{HashMap, HashSet};
use std::ffi::OsStr;
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};

use super::journal::SnapshotFile;
use super::model::Host;
use super::system::{
    IDENTITY_FILES, Packager, RECORDED_MODES, UnitState, exists, local_mounts, move_path,
    outermost, private_dir, quarantine_target, run_ok, sha256_file, unique, unit_id, unit_state,
    walk, walk_pruned, write_private,
};
use crate::error::{LifecycleError, Result};

pub const ARCHIVE: &str = "config.tar.zst";
pub const UNITS: &str = "units.json";
pub const PACKAGES: &str = "packages";
pub const INSTALLED: &str = "installed.tsv";
pub const MODES: &str = "modes.tsv";
pub const OWNERS: &str = "owners.tsv";
pub const MANIFEST: &str = "manifest.sha256";

fn io(context: impl Into<String>) -> impl FnOnce(std::io::Error) -> LifecycleError {
    LifecycleError::io_with(context)
}

/// Refuses when the filesystem of the snapshot has less room than the plan needs.
pub fn check_space(host: &dyn Host, dir: &Path, needed: u64) -> Result<()> {
    let mut at = host.path(dir);
    while !at.exists() {
        match at.parent() {
            Some(up) => at = up.to_path_buf(),
            None => break,
        }
    }
    let fs = nix::sys::statvfs::statvfs(&at)
        .map_err(|e| LifecycleError::io("measure free space", std::io::Error::from(e)))?;
    let free = (fs.blocks_available() as u64).saturating_mul(fs.fragment_size() as u64);
    if free < needed {
        return Err(LifecycleError::prerequisite(
            "INPLACE_NO_SPACE",
            format!(
                "the snapshot needs {needed} bytes and {free} are free; free some space or move \
                 the server's sites to another server"
            ),
        ));
    }
    Ok(())
}

fn archived_name(top: &Path, rel: &Path) -> PathBuf {
    let top = top.strip_prefix("/").unwrap_or(top);
    if rel.as_os_str().is_empty() {
        top.to_path_buf()
    } else {
        top.join(rel)
    }
}

fn real_of(real: &Path, rel: &Path) -> PathBuf {
    if rel.as_os_str().is_empty() {
        real.to_path_buf()
    } else {
        real.join(rel)
    }
}

/// Writes `config.tar.zst` with every present path of `paths` (files, folders, links; their modes,
/// owners and times) and returns the paths it holds.
pub fn archive(host: &dyn Host, dir: &Path, paths: &[PathBuf]) -> Result<Vec<PathBuf>> {
    let out = host.path(&dir.join(ARCHIVE));
    let file = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&out)
        .map_err(io(format!("write {ARCHIVE}")))?;
    let encoder = zstd::stream::write::Encoder::new(file, 3).map_err(io("compress the archive"))?;
    let mut tar = tar::Builder::new(encoder);
    tar.follow_symlinks(false);
    tar.mode(tar::HeaderMode::Complete);
    let mut held = Vec::new();
    for top in paths {
        let real = host.path(top);
        if fs::symlink_metadata(&real).is_err() {
            continue;
        }
        walk(&real, |rel, meta| {
            let kind = meta.file_type();
            if !(kind.is_file() || kind.is_dir() || kind.is_symlink()) {
                return Ok(());
            }
            tar.append_path_with_name(real_of(&real, rel), archived_name(top, rel))
                .map_err(io(format!("archive {}", top.display())))
        })?;
        held.push(top.clone());
    }
    let file = tar
        .into_inner()
        .and_then(|e| e.finish())
        .map_err(io("finish the archive"))?;
    file.sync_all().map_err(io("finish the archive"))?;
    Ok(held)
}

/// Puts each of `paths` back as the archive holds it, and sets aside one the archive lacks (the
/// server had none). What is there now is moved aside into the run's `<run>.replaced`
/// quarantine, never deleted.
pub fn restore(host: &dyn Host, dir: &Path, run: &str, paths: &[PathBuf]) -> Result<()> {
    let stage = |top: &Path| -> Result<PathBuf> {
        let name = top
            .file_name()
            .ok_or_else(|| LifecycleError::usage("INPLACE_INVALID_PATH", "a path has no name"))?;
        let mut staged = OsStr::new(".xpanel-inplace-restore.").to_owned();
        staged.push(name);
        Ok(top.parent().unwrap_or(Path::new("/")).join(staged))
    };
    let mut tops = Vec::new();
    for top in paths {
        let staged = stage(top)?;
        let real = host.path(&staged);
        match fs::symlink_metadata(&real) {
            Ok(m) if m.is_dir() => {
                fs::remove_dir_all(&real).map_err(io("clear a staged restore"))?
            }
            Ok(_) => fs::remove_file(&real).map_err(io("clear a staged restore"))?,
            Err(_) => {}
        }
        tops.push((top.clone(), staged, false));
    }
    let file =
        fs::File::open(host.path(&dir.join(ARCHIVE))).map_err(io(format!("read {ARCHIVE}")))?;
    let decoder = zstd::stream::read::Decoder::new(file).map_err(io("read the archive"))?;
    let mut archive = tar::Archive::new(decoder);
    archive.set_preserve_permissions(true);
    archive.set_preserve_ownerships(true);
    archive.set_preserve_mtime(true);
    archive.set_unpack_xattrs(false);
    for entry in archive.entries().map_err(io("read the archive"))? {
        let mut entry = entry.map_err(io("read the archive"))?;
        let rel = entry.path().map_err(io("read the archive"))?.into_owned();
        if !rel.components().all(|c| matches!(c, Component::Normal(_))) {
            return Err(LifecycleError::attention(
                "INPLACE_SNAPSHOT_DAMAGED",
                format!("the archive holds an unsafe name {}", rel.display()),
            ));
        }
        let server = Path::new("/").join(&rel);
        let Some((top, staged, found)) = tops.iter_mut().find(|(t, _, _)| server.starts_with(t))
        else {
            continue;
        };
        let inside = server.strip_prefix(&*top).unwrap_or(Path::new(""));
        let target = host.path(&real_of(staged, inside));
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent).map_err(io("restore a folder"))?;
        }
        entry
            .unpack(&target)
            .map_err(io(format!("restore {}", server.display())))?;
        *found = true;
    }
    for (top, staged, found) in &tops {
        if exists(host, top) {
            let aside = unique(
                host,
                &quarantine_target(host, &format!("{run}.replaced"), top)?,
            );
            move_path(host, top, &aside)?;
        }
        if *found {
            fs::rename(host.path(staged), host.path(top))
                .map_err(io(format!("restore {}", top.display())))?;
        }
    }
    let real: Vec<String> = paths
        .iter()
        .filter(|p| exists(host, p))
        .map(|p| host.path(p).to_string_lossy().into_owned())
        .collect();
    if host.path(Path::new("/sys/fs/selinux/enforce")).exists() && !real.is_empty() {
        let mut argv = vec!["restorecon", "-R"];
        argv.extend(real.iter().map(String::as_str));
        run_ok(host, &argv)?;
    }
    Ok(())
}

/// Records each unit's state. An alias of another unit of the list is left out: it follows its
/// unit, and systemd enables no alias by its own name once its unit file is gone.
pub fn record_units(host: &dyn Host, dir: &Path, units: &[String]) -> Result<Vec<UnitState>> {
    let mut states = Vec::new();
    for u in units {
        let id = unit_id(host, u)?;
        if id == *u || !units.contains(&id) {
            states.push(unit_state(host, u)?);
        }
    }
    let text = serde_json::to_vec_pretty(&states).map_err(LifecycleError::json_with(UNITS))?;
    write_private(&host.path(&dir.join(UNITS)), &text)?;
    Ok(states)
}

pub fn units(host: &dyn Host, dir: &Path) -> Result<Vec<UnitState>> {
    let bytes = fs::read(host.path(&dir.join(UNITS))).map_err(io(format!("read {UNITS}")))?;
    serde_json::from_slice(&bytes).map_err(LifecycleError::json_with(UNITS))
}

/// Records every package the server holds (`installed.tsv`: its name, then `installed` or
/// `settings` for one of which only its settings files are left), so the rollback can take away
/// what the run installed.
pub fn record_packages(host: &dyn Host, dir: &Path, packager: Packager) -> Result<usize> {
    let records = packager.records(host)?;
    let text: String = records
        .iter()
        .map(|(n, i)| format!("{n}\t{}\n", if *i { "installed" } else { "settings" }))
        .collect();
    write_private(&host.path(&dir.join(INSTALLED)), text.as_bytes())?;
    Ok(records.len())
}

/// The packages `installed.tsv` records, as [`Packager::records`] gives them.
pub fn recorded_packages(host: &dyn Host, dir: &Path) -> Result<Vec<(String, bool)>> {
    let text = fs::read_to_string(host.path(&dir.join(INSTALLED)))
        .map_err(io(format!("read {INSTALLED}")))?;
    let records: Vec<(String, bool)> = text
        .lines()
        .filter_map(|l| l.split_once('\t'))
        .map(|(n, state)| (n.to_owned(), state == "installed"))
        .collect();
    if !records.iter().any(|(_, installed)| *installed) {
        return Err(LifecycleError::attention(
            "INPLACE_PACKAGES_UNREAD",
            format!("{INSTALLED} of the snapshot lists no installed package"),
        ));
    }
    Ok(records)
}

/// Fetches each package at its installed version into `packages/`.
pub fn fetch_packages(
    host: &dyn Host,
    dir: &Path,
    packager: Packager,
    packages: &[(String, String)],
) -> Result<()> {
    let folder = dir.join(PACKAGES);
    private_dir(host, &folder)?;
    packager.download(host, &folder, packages)?;
    let files = package_files(host, dir)?;
    for f in &files {
        fs::set_permissions(host.path(f), fs::Permissions::from_mode(0o600))
            .map_err(io("protect a package file"))?;
    }
    if files.len() < packages.len() {
        return Err(LifecycleError::prerequisite(
            "INPLACE_PACKAGES_MISSING",
            format!(
                "{} packages are installed and {} of their files were fetched",
                packages.len(),
                files.len()
            ),
        ));
    }
    Ok(())
}

/// The package files of the snapshot, as server paths in name order.
pub fn package_files(host: &dyn Host, dir: &Path) -> Result<Vec<PathBuf>> {
    let folder = dir.join(PACKAGES);
    let mut files = Vec::new();
    match fs::read_dir(host.path(&folder)) {
        Ok(entries) => {
            for e in entries {
                let e = e.map_err(io("read the package cache"))?;
                if e.file_type()
                    .map_err(io("read the package cache"))?
                    .is_file()
                {
                    files.push(folder.join(e.file_name()));
                }
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(LifecycleError::io("read the package cache", e)),
    }
    files.sort();
    Ok(files)
}

/// A name in `owners.tsv`: printable ASCII as it is, `\\`, tab and newline escaped, every other
/// byte as `\xHH`, so any file name round-trips.
fn escape(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len());
    for &b in bytes {
        match b {
            b'\\' => out.push_str("\\\\"),
            b'\t' => out.push_str("\\t"),
            b'\n' => out.push_str("\\n"),
            0x20..=0x7e => out.push(b as char),
            _ => out.push_str(&format!("\\x{b:02x}")),
        }
    }
    out
}

fn unescape(text: &str) -> Result<Vec<u8>> {
    let bad = || {
        LifecycleError::attention(
            "INPLACE_SNAPSHOT_DAMAGED",
            format!("{OWNERS} holds a damaged name"),
        )
    };
    let mut out = Vec::with_capacity(text.len());
    let mut bytes = text.bytes();
    while let Some(b) = bytes.next() {
        if b != b'\\' {
            out.push(b);
            continue;
        }
        match bytes.next() {
            Some(b'\\') => out.push(b'\\'),
            Some(b't') => out.push(b'\t'),
            Some(b'n') => out.push(b'\n'),
            Some(b'x') => {
                let hi = bytes.next().ok_or_else(bad)?;
                let lo = bytes.next().ok_or_else(bad)?;
                let hex = [hi, lo];
                let s = std::str::from_utf8(&hex).map_err(|_| bad())?;
                out.push(u8::from_str_radix(s, 16).map_err(|_| bad())?);
            }
            _ => return Err(bad()),
        }
    }
    Ok(out)
}

/// The uids of the accounts' users, from `/etc/passwd`; root is never one.
pub fn account_uids(host: &dyn Host, users: &[&str]) -> Result<Vec<u32>> {
    let passwd = Path::new(IDENTITY_FILES[0]);
    let text =
        fs::read_to_string(host.path(passwd)).map_err(io(format!("read {}", passwd.display())))?;
    let mut uids: Vec<u32> = text
        .lines()
        .filter_map(|l| {
            let mut cols = l.split(':');
            let name = cols.next()?;
            let uid = cols.nth(1)?.parse().ok()?;
            (users.contains(&name) && uid != 0).then_some(uid)
        })
        .collect();
    uids.sort_unstable();
    uids.dedup();
    Ok(uids)
}

/// `owners.tsv`: for each adopted tree a `T uid gid path` line with the owner of its top, then a
/// `P uid gid path` line (path below the top) for each entry whose owner differs from it; then a
/// `U uid gid path` line for every other entry one of `uids` owns on a local filesystem, as
/// `find <mount> -xdev -uid` lists them, outside the trees and `skip` (G14). Returns the number of
/// `U` lines.
pub fn record_owners(
    host: &dyn Host,
    dir: &Path,
    trees: &[PathBuf],
    uids: &[u32],
    skip: &[PathBuf],
) -> Result<usize> {
    let mut out = String::new();
    for tree in trees {
        let real = host.path(tree);
        if fs::symlink_metadata(&real).is_err() {
            continue;
        }
        let mut top: Option<(u32, u32)> = None;
        walk(&real, |rel, meta| {
            let ids = (meta.uid(), meta.gid());
            match top {
                None => {
                    top = Some(ids);
                    out.push_str(&format!(
                        "T\t{}\t{}\t{}\n",
                        ids.0,
                        ids.1,
                        escape(tree.as_os_str().as_bytes())
                    ));
                }
                Some(t) if t != ids => out.push_str(&format!(
                    "P\t{}\t{}\t{}\n",
                    ids.0,
                    ids.1,
                    escape(rel.as_os_str().as_bytes())
                )),
                Some(_) => {}
            }
            Ok(())
        })?;
    }
    let mut seen: HashSet<(u64, u64)> = HashSet::new();
    let mut files = 0;
    if !uids.is_empty() {
        let left_out = |server: &Path| trees.iter().chain(skip).any(|t| server.starts_with(t));
        for mount in local_mounts(host)? {
            let real = host.path(&mount);
            if fs::symlink_metadata(&real).is_err() || left_out(&mount) {
                continue;
            }
            walk_pruned(
                &real,
                |rel| left_out(&mount.join(rel)),
                |rel, meta| {
                    // A bind mount shows the same file twice.
                    if uids.contains(&meta.uid()) && seen.insert((meta.dev(), meta.ino())) {
                        out.push_str(&format!(
                            "U\t{}\t{}\t{}\n",
                            meta.uid(),
                            meta.gid(),
                            escape(real_of(&mount, rel).as_os_str().as_bytes())
                        ));
                        files += 1;
                    }
                    Ok(())
                },
            )?;
        }
    }
    write_private(&host.path(&dir.join(OWNERS)), out.as_bytes())?;
    Ok(files)
}

/// The outermost paths `owners.tsv` holds as `U` lines of `uid`: what of the account lies outside
/// the adopted trees (its cron spool, its `/var/mail` file, what it left in `/tmp`).
pub fn owned_by(host: &dyn Host, dir: &Path, uid: u32) -> Result<Vec<PathBuf>> {
    Ok(outermost(
        read_owners(host, dir)?
            .files
            .into_iter()
            .filter(|(_, (u, _))| *u == uid)
            .map(|(p, _)| p)
            .collect(),
    ))
}

struct Owners {
    top: (u32, u32),
    differs: HashMap<PathBuf, (u32, u32)>,
}

/// The owner list: each tree's owners, and each file of a source uid outside the trees.
struct OwnerList {
    trees: HashMap<PathBuf, Owners>,
    files: Vec<(PathBuf, (u32, u32))>,
}

fn read_owners(host: &dyn Host, dir: &Path) -> Result<OwnerList> {
    let text =
        fs::read_to_string(host.path(&dir.join(OWNERS))).map_err(io(format!("read {OWNERS}")))?;
    let bad = || {
        LifecycleError::attention(
            "INPLACE_SNAPSHOT_DAMAGED",
            format!("{OWNERS} holds a damaged line"),
        )
    };
    let mut list = OwnerList {
        trees: HashMap::new(),
        files: Vec::new(),
    };
    let mut current: Option<PathBuf> = None;
    for line in text.lines() {
        let cols: Vec<&str> = line.splitn(4, '\t').collect();
        let [kind, uid, gid, name] = cols[..] else {
            return Err(bad());
        };
        let ids = (
            uid.parse().map_err(|_| bad())?,
            gid.parse().map_err(|_| bad())?,
        );
        let path = PathBuf::from(OsStr::from_bytes(&unescape(name)?));
        match kind {
            "T" => {
                list.trees.insert(
                    path.clone(),
                    Owners {
                        top: ids,
                        differs: HashMap::new(),
                    },
                );
                current = Some(path);
            }
            "P" => {
                let tree = current
                    .as_ref()
                    .and_then(|c| list.trees.get_mut(c))
                    .ok_or_else(bad)?;
                tree.differs.insert(path, ids);
            }
            "U" => list.files.push((path, ids)),
            _ => return Err(bad()),
        }
    }
    Ok(list)
}

/// Gives back the owners `owners.tsv` recorded for `recorded` (a tree, or a path at or above files
/// of the source's uids) to what lies at `at` now: `recorded` itself, or where a rename of the run
/// moved it. Every entry of a tree gets the top's owner unless listed; each listed file its own.
pub fn restore_owners(host: &dyn Host, dir: &Path, recorded: &Path, at: &Path) -> Result<()> {
    let list = read_owners(host, dir)?;
    let tree = list.trees.get(recorded);
    let files: Vec<&(PathBuf, (u32, u32))> = list
        .files
        .iter()
        .filter(|(p, _)| p.starts_with(recorded))
        .collect();
    if tree.is_none() && files.is_empty() {
        return Err(LifecycleError::attention(
            "INPLACE_NO_OWNER_RECORD",
            format!("the snapshot holds no owners of {}", recorded.display()),
        ));
    }
    let give = |real: &Path, meta: &fs::Metadata, want: (u32, u32)| -> Result<()> {
        if (meta.uid(), meta.gid()) != want {
            std::os::unix::fs::lchown(real, Some(want.0), Some(want.1))
                .map_err(io(format!("give {} back to its owner", at.display())))?;
            // The kernel clears a file's set-user-ID and set-group-ID bits when its owner
            // changes: the mode the rollback put back before keeps them.
            let mode = meta.mode() & 0o7777;
            if !meta.file_type().is_symlink() && mode & 0o6000 != 0 {
                fs::set_permissions(real, fs::Permissions::from_mode(mode))
                    .map_err(io(format!("give {} its mode back", at.display())))?;
            }
        }
        Ok(())
    };
    let real = host.path(at);
    if let Some(owners) = tree {
        walk(&real, |rel, meta| {
            let want = owners.differs.get(rel).copied().unwrap_or(owners.top);
            give(&real_of(&real, rel), meta, want)
        })?;
    }
    for (path, want) in files {
        let below = path.strip_prefix(recorded).unwrap_or(Path::new(""));
        let file = real_of(&real, below);
        // A file gone since the snapshot (a session, a mail read and deleted) has no owner left.
        if let Ok(meta) = fs::symlink_metadata(&file) {
            give(&file, &meta, *want)?;
        }
    }
    Ok(())
}

/// Records the mode of each of [`RECORDED_MODES`] the server holds: `<octal mode>\t<path>` lines.
pub fn record_modes(host: &dyn Host, dir: &Path) -> Result<()> {
    let mut out = String::new();
    for path in RECORDED_MODES {
        if let Ok(meta) = fs::symlink_metadata(host.path(Path::new(path)))
            && meta.is_dir()
        {
            out.push_str(&format!("{:o}\t{path}\n", meta.mode() & 0o7777));
        }
    }
    write_private(&host.path(&dir.join(MODES)), out.as_bytes())
}

/// Sets each folder [`record_modes`] recorded back to its mode.
pub fn restore_modes(host: &dyn Host, dir: &Path) -> Result<()> {
    let text =
        fs::read_to_string(host.path(&dir.join(MODES))).map_err(io(format!("read {MODES}")))?;
    for line in text.lines() {
        let recorded = line
            .split_once('\t')
            .filter(|(_, p)| RECORDED_MODES.contains(p))
            .and_then(|(m, p)| Some((u32::from_str_radix(m, 8).ok()?, p)));
        let Some((mode, path)) = recorded.filter(|(m, _)| *m <= 0o7777) else {
            return Err(LifecycleError::attention(
                "INPLACE_SNAPSHOT_DAMAGED",
                format!("{MODES} holds a damaged line"),
            ));
        };
        fs::set_permissions(host.path(Path::new(path)), fs::Permissions::from_mode(mode))
            .map_err(io(format!("set {path} back to its mode")))?;
    }
    Ok(())
}

/// Writes `manifest.sha256` for every file of the snapshot, then reads each file back against it.
pub fn seal(host: &dyn Host, dir: &Path) -> Result<Vec<SnapshotFile>> {
    let real = host.path(dir);
    let mut files = Vec::new();
    walk(&real, |rel, meta| {
        if meta.is_file() && rel != Path::new(MANIFEST) {
            files.push(SnapshotFile {
                path: rel.to_string_lossy().into_owned(),
                sha256: sha256_file(&real.join(rel))?,
                mode: meta.mode() & 0o7777,
                size: meta.len(),
            });
        }
        Ok(())
    })?;
    let manifest: String = files
        .iter()
        .map(|f| format!("{}  {}\n", f.sha256, f.path))
        .collect();
    write_private(&real.join(MANIFEST), manifest.as_bytes())?;
    let written =
        fs::read_to_string(real.join(MANIFEST)).map_err(io(format!("read {MANIFEST}")))?;
    let listed: Vec<SnapshotFile> = written
        .lines()
        .filter_map(|l| l.split_once("  "))
        .map(|(sha, path)| SnapshotFile {
            path: path.to_owned(),
            sha256: sha.to_owned(),
            mode: 0,
            size: 0,
        })
        .collect();
    if listed.len() != files.len() {
        return Err(LifecycleError::attention(
            "INPLACE_SNAPSHOT_DAMAGED",
            format!("{MANIFEST} does not list every file of the snapshot"),
        ));
    }
    verify(host, dir, &listed)?;
    Ok(files)
}

/// Reads every file of the snapshot back against its checksum.
pub fn verify(host: &dyn Host, dir: &Path, files: &[SnapshotFile]) -> Result<()> {
    for f in files {
        let real = host.path(&dir.join(&f.path));
        if !real.is_file() || sha256_file(&real)? != f.sha256 {
            return Err(LifecycleError::attention(
                "INPLACE_SNAPSHOT_DAMAGED",
                format!("the snapshot file {} does not match its checksum", f.path),
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn any_file_name_round_trips_through_the_owner_list() {
        for name in [
            b"plain/name.txt".as_slice(),
            b"tab\there",
            b"new\nline",
            b"back\\slash",
            "\u{645}\u{644}\u{641}".as_bytes(),
            &[0xff, 0x00, 0x7f, b'a'],
        ] {
            let escaped = escape(name);
            assert!(!escaped.contains(['\t', '\n']), "{escaped}");
            assert_eq!(unescape(&escaped).unwrap(), name);
        }
        assert!(unescape("bad\\q").is_err());
        assert!(unescape("bad\\x4").is_err());
    }
}
