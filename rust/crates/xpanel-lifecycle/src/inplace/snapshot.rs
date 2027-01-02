//! The run's snapshot in `/var/backups/xpanel-inplace/<run>/` (0700, files 0600): the settings
//! archive, the units' states, the packages the server holds, what brings back every package the
//! cutover removes, the owners of every adopted tree and of every other file a source account
//! owns on a local filesystem, the modes of the accounts' folders, the kernel's settings, and the
//! accounts' users of the database server.
//! Never a home, a mail folder or a database's data (18.4).

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::ffi::OsStr;
use std::fs;
use std::io::{Read, Write};
use std::ops::Bound;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use xpanel_os::db::quote_string;

use super::held;
use super::journal::SnapshotFile;
use super::model::{Account, Host, Panel, Plan};
use super::panels::{self, cyberpanel, stack};
use super::system::{
    GENERATED_SETTINGS, HOME_FOLDERS, HOMES, IDENTITY_FILES, INSTALL_LEAVES, PROBE_FOLDER,
    Packager, RPM_KEY, SYSCTL_FOLDER, SYSTEM_MADE, UnitState, exists, local_mounts, outermost,
    private_dir, quota_file, run, run_ok, server_path, set_aside, sha256_file, sql, unit_id,
    unit_state, walk, walk_pruned, write_private,
};
use crate::error::{LifecycleError, Result};
use crate::safe_path;

pub const ARCHIVE: &str = "config.tar.zst";
pub const UNITS: &str = "units.json";
pub const WATCHDOGS: &str = "watchdogs.txt";
pub const PROGRAMS: &str = "programs.json";
pub const PACKAGES: &str = "packages";
pub const INSTALLED: &str = "installed.tsv";
const NEEDS: &str = "needs.tsv";
const HOLDS: &str = "holds.txt";
pub const FOLDERS: &str = "folders.tsv";
const KERNEL: &str = "sysctl.txt";
pub const OWNERS: &str = "owners.tsv";
pub const DATABASE_USERS: &str = "database-users.json";
pub const MANIFEST: &str = "manifest.sha256";

fn io(context: impl Into<String>) -> impl FnOnce(std::io::Error) -> LifecycleError {
    LifecycleError::io_with(context)
}

/// Holds room for the return while a run changes the server: a disk that a site or a log fills
/// meanwhile would leave the return without its journal and without the old packages.
pub const RESERVE: &str = "/var/lib/xpanel-inplace/reserve";
pub const RESERVE_BYTES: u64 = if cfg!(test) { 4096 } else { 512 << 20 };

pub fn keep_reserve(host: &dyn Host) -> Result<()> {
    let file = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .mode(0o600)
        .open(host.path(Path::new(RESERVE)))
        .map_err(io("keep room for the return"))?;
    nix::fcntl::posix_fallocate(&file, 0, RESERVE_BYTES as _)
        .map_err(|e| LifecycleError::io("keep room for the return", std::io::Error::from(e)))
}

pub fn give_reserve(host: &dyn Host) {
    // Without one there is nothing to give.
    let _ = fs::remove_file(host.path(Path::new(RESERVE)));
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
                "the run needs {needed} bytes and {free} are free; free some space or move \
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
    pack(host, &dir.join(ARCHIVE), |tar| {
        let mut held = Vec::new();
        for top in paths {
            let real = host.path(top);
            if fs::symlink_metadata(&real).is_err() {
                continue;
            }
            walk(&real, |rel, meta| {
                if !kept(meta) || generated(&real_of(top, rel)) {
                    return Ok(());
                }
                tar.append_path_with_name(real_of(&real, rel), archived_name(top, rel))
                    .map_err(io(format!("archive {}", top.display())))
            })?;
            held.push(top.clone());
        }
        Ok(held)
    })
}

/// Writes the archive `at` with each present path of `paths` alone: a folder without what it
/// holds.
pub fn archive_each(host: &dyn Host, at: &Path, paths: &[PathBuf]) -> Result<()> {
    pack(host, at, |tar| {
        for path in paths {
            let real = host.path(path);
            if fs::symlink_metadata(&real).is_ok_and(|m| kept(&m)) {
                tar.append_path_with_name(&real, archived_name(path, Path::new("")))
                    .map_err(io(format!("archive {}", path.display())))?;
            }
        }
        Ok(())
    })
}

type Tar = tar::Builder<zstd::stream::write::Encoder<'static, fs::File>>;

/// Writes the compressed archive `at`, which only root reads, with what `fill` puts in.
fn pack<T>(host: &dyn Host, at: &Path, fill: impl FnOnce(&mut Tar) -> Result<T>) -> Result<T> {
    let file = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(host.path(at))
        .map_err(io(format!("write {}", at.display())))?;
    let encoder = zstd::stream::write::Encoder::new(file, 3).map_err(io("compress the archive"))?;
    let mut tar = tar::Builder::new(encoder);
    tar.follow_symlinks(false);
    tar.mode(tar::HeaderMode::Complete);
    let value = fill(&mut tar)?;
    let file = tar
        .into_inner()
        .and_then(|e| e.finish())
        .map_err(io("finish the archive"))?;
    file.sync_all().map_err(io("finish the archive"))?;
    Ok(value)
}

/// What the archive keeps: files, folders and links; never a socket or a device.
fn kept(meta: &fs::Metadata) -> bool {
    let kind = meta.file_type();
    kind.is_file() || kind.is_dir() || kind.is_symlink()
}

fn generated(path: &Path) -> bool {
    GENERATED_SETTINGS.iter().any(|g| path == Path::new(g))
}

/// Sets each of `paths` back to what the archive holds, entry by entry. One that is the same stays
/// untouched, and one whose owner or mode alone changed gets them back. One that changed is set
/// aside (moved to the run's `<run>.replaced` quarantine and named) before the archive's takes its
/// place, and so is one the archive lacks: the server had none.
pub fn restore(host: &dyn Host, dir: &Path, run: &str, paths: &[PathBuf]) -> Result<()> {
    let held = unpack(host, &dir.join(ARCHIVE), run, |path| {
        paths.iter().any(|top| path.starts_with(top))
    })?;
    paths
        .iter()
        .try_for_each(|top| set_added_aside(host, run, top, &held))
}

/// Sets back each entry of the archive that is gone.
pub fn restore_gone(host: &dyn Host, dir: &Path, run: &str) -> Result<()> {
    unpack(host, &dir.join(ARCHIVE), run, |path| !exists(host, path)).map(|_| ())
}

/// Sets aside what lies below `top` and is not among `held`, the paths of the archive.
fn set_added_aside(host: &dyn Host, run: &str, top: &Path, held: &HashSet<PathBuf>) -> Result<()> {
    let real = host.path(top);
    if fs::symlink_metadata(&real).is_err() {
        return Ok(());
    }
    let mut added = Vec::new();
    walk(&real, |rel, meta| {
        let path = real_of(top, rel);
        if kept(meta) && !held.contains(&path) && !generated(&path) {
            added.push(path);
        }
        Ok(())
    })?;
    for path in outermost(added) {
        set_aside(host, run, &path)?;
    }
    Ok(())
}

/// Sets aside each package source the install added, so that apt offers what it offered before.
/// The settings themselves go back at a later step of the rollback.
pub fn set_sources_aside(host: &dyn Host, dir: &Path, run: &str) -> Result<()> {
    let folder = Path::new("/etc/apt/sources.list.d");
    let held = RefCell::new(HashSet::new());
    unpack(host, &dir.join(ARCHIVE), run, |path| {
        if path.starts_with(folder) {
            held.borrow_mut().insert(path.to_path_buf());
        }
        false
    })?;
    set_added_aside(host, run, folder, &held.into_inner())
}

/// Sets each entry of the archive `at` that is `wanted` back, as [`restore`] says, and returns
/// their paths.
pub fn unpack(
    host: &dyn Host,
    at: &Path,
    run: &str,
    wanted: impl Fn(&Path) -> bool,
) -> Result<HashSet<PathBuf>> {
    let file = fs::File::open(host.path(at)).map_err(io(format!("read {}", at.display())))?;
    let decoder = zstd::stream::read::Decoder::new(file).map_err(io("read the archive"))?;
    let mut archive = tar::Archive::new(decoder);
    let mut held: HashSet<PathBuf> = HashSet::new();
    let mut changed: Vec<PathBuf> = Vec::new();
    for entry in archive.entries().map_err(io("read the archive"))? {
        let mut entry = entry.map_err(io("read the archive"))?;
        let rel = entry.path().map_err(io("read the archive"))?.into_owned();
        if !rel.components().all(|c| matches!(c, Component::Normal(_))) {
            return Err(LifecycleError::attention(
                "INPLACE_SNAPSHOT_DAMAGED",
                format!("the archive holds an unsafe name {}", rel.display()),
            ));
        }
        let path = Path::new("/").join(&rel);
        if wanted(&path) {
            if restore_entry(host, run, &path, &mut entry)? {
                changed.push(path.clone());
            }
            held.insert(path);
        }
    }
    if host.path(Path::new("/sys/fs/selinux/enforce")).exists() {
        for some in changed.chunks(1000) {
            let real: Vec<String> = some
                .iter()
                .map(|p| host.path(p).to_string_lossy().into_owned())
                .collect();
            let mut argv = vec!["restorecon"];
            argv.extend(real.iter().map(String::as_str));
            run_ok(host, &argv)?;
        }
    }
    Ok(held)
}

/// Sets `path` back to the archive's `entry`; returns whether the entry took its place.
fn restore_entry(
    host: &dyn Host,
    run: &str,
    path: &Path,
    entry: &mut tar::Entry<'_, impl Read>,
) -> Result<bool> {
    let failed = || format!("restore {}", path.display());
    let real = host.path(path);
    let header = entry.header();
    let number = |n: std::io::Result<u64>| {
        n.and_then(|n| u32::try_from(n).map_err(std::io::Error::other))
            .map_err(io(failed()))
    };
    let owner = (number(header.uid())?, number(header.gid())?);
    let mode = header.mode().map_err(io(failed()))? & 0o7777;
    let mtime = header.mtime().map_err(io(failed()))?;
    let is_dir = header.entry_type().is_dir();
    let link = header
        .entry_type()
        .is_symlink()
        .then(|| entry.link_name())
        .transpose()
        .map_err(io(failed()))?
        .flatten()
        .map(std::borrow::Cow::into_owned);
    let mut body = Vec::new();
    entry.read_to_end(&mut body).map_err(io(failed()))?;

    let now = fs::symlink_metadata(&real).ok();
    let same = match (&now, &link) {
        (None, _) => false,
        (Some(m), Some(to)) => m.is_symlink() && fs::read_link(&real).map_err(io(failed()))? == *to,
        (Some(m), None) if is_dir => m.is_dir(),
        (Some(m), None) => {
            m.is_file()
                && m.len() == body.len() as u64
                && fs::read(&real).map_err(io(failed()))? == body
        }
    };
    if same {
        give(&real, link.is_none().then_some(mode), owner).map_err(io(failed()))?;
        return Ok(false);
    }
    if let Some(parent) = real.parent() {
        fs::create_dir_all(parent).map_err(io("restore a folder"))?;
    }
    if is_dir {
        if now.is_some() {
            set_aside(host, run, path)?;
        }
        fs::create_dir(&real).map_err(io(failed()))?;
        give(&real, Some(mode), owner).map_err(io(failed()))?;
        return Ok(true);
    }
    // Made beside its place under a name of its own, so the place is never half written.
    let mut name = OsStr::new(".xpanel-inplace-restore.").to_owned();
    name.push(real.file_name().unwrap_or_default());
    let staged = real.with_file_name(name);
    if fs::symlink_metadata(&staged).is_ok() {
        fs::remove_file(&staged).map_err(io("clear a staged restore"))?;
    }
    if let Some(to) = &link {
        std::os::unix::fs::symlink(to, &staged).map_err(io(failed()))?;
    } else {
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&staged)
            .map_err(io(failed()))?;
        file.write_all(&body)
            .and_then(|()| file.set_modified(UNIX_EPOCH + Duration::from_secs(mtime)))
            .map_err(io(failed()))?;
    }
    give(&staged, link.is_none().then_some(mode), owner).map_err(io(failed()))?;
    if now.is_some() {
        set_aside(host, run, path)?;
    }
    fs::rename(&staged, &real).map_err(io(failed()))?;
    Ok(true)
}

/// Gives what lies at `real` its owner and, unless it is a link, its mode, where they differ. The
/// owner goes first: the kernel clears the set-user-ID and set-group-ID bits when it changes.
fn give(real: &Path, mode: Option<u32>, owner: (u32, u32)) -> std::io::Result<()> {
    let meta = fs::symlink_metadata(real)?;
    let moved = (meta.uid(), meta.gid()) != owner;
    if moved {
        std::os::unix::fs::lchown(real, Some(owner.0), Some(owner.1))?;
    }
    if let Some(mode) = mode
        && (moved || meta.mode() & 0o7777 != mode)
    {
        safe_path::set_mode(real, mode)?;
    }
    Ok(())
}

/// `watchdogs.txt`: CyberPanel's watchdogs that run, one a line.
pub fn record_watchdogs(host: &dyn Host, dir: &Path) -> Result<()> {
    let text: String = cyberpanel::watchdogs(host)?
        .iter()
        .map(|w| format!("{w}\n"))
        .collect();
    write_private(&host.path(&dir.join(WATCHDOGS)), text.as_bytes())
}

/// [`PROGRAMS`]: the programs that answer visitors before anything stops, for the reader that runs
/// again when they are gone. It holds their environments.
pub fn record_programs(host: &dyn Host, dir: &Path) -> Result<()> {
    write_private(
        &host.path(&dir.join(PROGRAMS)),
        &panels::waiting_programs(host)?,
    )
}

/// Records each unit's state. An alias of another unit of the list is left out: it follows its
/// unit, and systemd enables no alias by its own name once its unit file is gone. Those of `run`
/// have a program that runs, whatever systemd says of them.
pub fn record_units(
    host: &dyn Host,
    dir: &Path,
    units: &[String],
    run: &[String],
) -> Result<Vec<UnitState>> {
    let mut states = Vec::new();
    for u in units {
        let id = unit_id(host, u)?;
        if id == *u || !units.contains(&id) {
            let mut state = unit_state(host, u)?;
            if state.loaded() && run.contains(u) {
                "active".clone_into(&mut state.active);
            }
            states.push(state);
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
/// what the run installed, what each needs (`needs.tsv`) and those held at their version
/// (`holds.txt`).
pub fn record_packages(host: &dyn Host, dir: &Path, packager: Packager) -> Result<usize> {
    let records = packager.records(host)?;
    let text: String = records
        .iter()
        .map(|(n, i)| format!("{n}\t{}\n", if *i { "installed" } else { "settings" }))
        .collect();
    write_private(&host.path(&dir.join(INSTALLED)), text.as_bytes())?;
    write_private(
        &host.path(&dir.join(NEEDS)),
        packager.needs(host)?.as_bytes(),
    )?;
    write_private(
        &host.path(&dir.join(HOLDS)),
        packager.holds(host)?.as_bytes(),
    )?;
    Ok(records.len())
}

/// What each package needed before the run, as [`Packager::needs`] gives it.
pub fn recorded_needs(host: &dyn Host, dir: &Path) -> Result<String> {
    fs::read_to_string(host.path(&dir.join(NEEDS))).map_err(io(format!("read {NEEDS}")))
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

/// Holds in `packages/` what brings each package back: what [`held::hold`] keeps of the panel's own
/// and of every RPM package, and Debian's package files of the others at their installed versions.
/// One whose file does not come is held like the panel's own: no source offers its version any more
/// on a server without the latest updates, or none answers. `moved` is what the quarantine moves
/// and returns itself.
pub fn hold_packages(
    host: &dyn Host,
    dir: &Path,
    packager: Packager,
    packages: &[(String, String)],
    own: impl Fn(&str, &str) -> bool,
    moved: &[PathBuf],
) -> Result<()> {
    let folder = dir.join(PACKAGES);
    private_dir(host, &folder)?;
    let (mut held, mut packages): (Vec<_>, Vec<_>) = (packages.iter().cloned())
        .partition(|(name, version)| packager == Packager::Dnf || own(name, version));
    if Packager::download(host, &folder, &packages).is_err() {
        // apt fetches none of a list with one it cannot find.
        packages.retain(|p| {
            let came = Packager::download(host, &folder, std::slice::from_ref(p)).is_ok();
            if !came {
                held.push(p.clone());
            }
            came
        });
    }
    held::hold(host, &folder, packager, &held, moved)?;
    let files = package_files(host, dir)?;
    for f in &files {
        fs::set_permissions(host.path(f), fs::Permissions::from_mode(0o600))
            .map_err(io("protect a package file"))?;
    }
    if files.len() < packages.len() {
        return Err(held::missing(packages.len(), files.len()));
    }
    Ok(())
}

/// Brings back the packages [`hold_packages`] held, and holds again at their version those the
/// server held: dpkg forgets that when a package goes.
pub fn return_packages(host: &dyn Host, dir: &Path, run: &str, packager: Packager) -> Result<()> {
    held::give_back(host, &dir.join(PACKAGES), run, packager)?;
    Packager::install_files(host, &package_files(host, dir)?)?;
    let holds =
        fs::read_to_string(host.path(&dir.join(HOLDS))).map_err(io(format!("read {HOLDS}")))?;
    if !holds.trim().is_empty() {
        let mut argv = vec!["apt-mark", "hold"];
        argv.extend(holds.split_whitespace());
        run_ok(host, &argv)?;
    }
    Ok(())
}

/// Takes away the packages of a database server that are not those of before the run, where the
/// server it had was the panel's own: MariaDB's `mariadb-client` keeps Ubuntu's
/// `mariadb-client-10.6` out, and dpkg installs none of [`hold_packages`]' beside it.
pub fn drop_newer_database(host: &dyn Host, dir: &Path) -> Result<()> {
    let (before, now) = (recorded_needs(host, dir)?, Packager::Apt.needs(host)?);
    let (before, now): (BTreeSet<_>, BTreeSet<_>) = (versions(&before), versions(&now));
    let newer: Vec<String> = now
        .difference(&before)
        .filter(|(name, _)| stack::kept(name))
        .map(|(name, _)| (*name).to_owned())
        .collect();
    Packager::Apt.take_back(host, &newer, "--remove")
}

/// Each installed package of a list [`Packager::needs`] gave, with its version. RPM may hold one
/// name more than once: for two architectures, or a kernel.
fn versions<'a, T: FromIterator<(&'a str, &'a str)>>(needs: &'a str) -> T {
    needs
        .lines()
        .filter_map(|line| {
            let mut fields = line.split('\t');
            let (status, name) = (fields.next()?, fields.next()?);
            (status.chars().nth(1) == Some('i')).then_some((name, fields.nth(1)?))
        })
        .collect()
}

/// Fetches a Debian package into `folder` at the version it had or, once no source offers that
/// one, at the one apt would install now. Nothing is fetched without the network, where no source
/// offers the package, or where the server has that version already.
fn fetch(host: &dyn Host, folder: &Path, name: &str, had: &str, now: Option<&str>) {
    let get = |version: &str| {
        Packager::download(host, folder, &[(name.to_owned(), version.to_owned())]).is_ok()
    };
    if !get(had)
        && let Ok(Some(offered)) = Packager::Apt.offered(host, name)
        && now != Some(offered.as_str())
    {
        get(&offered);
    }
}

/// Brings each package the install took to a newer version back to the one it had. A Debian one
/// whose version is gone gets the one its own sources offer now: the source the newer one came from
/// leaves with the install ([`set_sources_aside`]), and the package would get no update again. On
/// Enterprise Linux the added sources replace no package of the system. One no source offers stays
/// as it is, and so does a kernel, which the server may run on; those [`hold_packages`] holds come
/// back with [`return_packages`].
pub fn return_versions(host: &dyn Host, dir: &Path, packager: Packager) -> Result<()> {
    let (before, now) = (recorded_needs(host, dir)?, packager.needs(host)?);
    if packager == Packager::Dnf {
        let (before, now): (BTreeSet<_>, BTreeSet<_>) = (versions(&before), versions(&now));
        let there = |name: &str| now.iter().any(|(n, _)| *n == name);
        let back: Vec<String> = before
            .difference(&now)
            .filter(|(name, _)| there(name) && !stack::kept(name))
            .filter(|(name, _)| !name.starts_with("kernel") && *name != RPM_KEY)
            .map(|(name, version)| format!("{name}-{version}"))
            .collect();
        return Packager::downgrade(host, &back);
    }
    let (before, now): (BTreeMap<_, _>, BTreeMap<_, _>) = (versions(&before), versions(&now));
    let files = package_files(host, dir)?;
    let held = held::names_held(host, &dir.join(PACKAGES), packager)?;
    let returns = |name: &str| {
        let start = format!("{name}_");
        held.iter().any(|n| n == name)
            || (files.iter())
                .filter_map(|f| f.file_name()?.to_str())
                .any(|f| f.starts_with(&start))
    };
    let older = dir.join("older");
    let folder = older.join(PACKAGES);
    private_dir(host, &folder)?;
    for (name, version) in before {
        let has = now.get(name).copied();
        let newer = has.is_some_and(|v| v != version);
        if newer && !stack::kept(name) && !name.starts_with("linux-") && !returns(name) {
            fetch(host, &folder, name, version, has);
        }
    }
    // A return comes here twice, and the folder keeps what the first time installed. One a cut left
    // half-way is not in `now`, and goes in again.
    let mut files = package_files(host, &older)?;
    files.retain(|f| {
        let file = f.file_name().and_then(OsStr::to_str).unwrap_or_default();
        // apt writes a version's colon so in a file name.
        let own = |(name, has): (&&str, &&str)| format!("{name}_{}_", has.replace(':', "%3a"));
        !now.iter().any(|p| file.starts_with(&own(p)))
    });
    Packager::install_files(host, &files)
}

/// Each package at another version than before the run, as `name (old -> new)`. One that is gone is
/// not among them.
pub fn other_versions(host: &dyn Host, dir: &Path, packager: Packager) -> Result<Vec<String>> {
    let (before, now) = (recorded_needs(host, dir)?, packager.needs(host)?);
    let (before, now): (BTreeSet<_>, BTreeSet<_>) = (versions(&before), versions(&now));
    let of = |list: &BTreeSet<(&str, &str)>, name: &str| {
        let own = list.iter().filter(|(n, _)| *n == name).map(|(_, v)| *v);
        own.collect::<Vec<_>>().join(", ")
    };
    let names: BTreeSet<&str> = before.difference(&now).map(|(name, _)| *name).collect();
    Ok(names
        .into_iter()
        .filter(|name| *name != RPM_KEY && now.iter().any(|(n, _)| n == name))
        .map(|name| format!("{name} ({} -> {})", of(&before, name), of(&now, name)))
        .collect())
}

/// Installs again those of `gone` a source still offers: packages of before the run that left since
/// without being among those [`hold_packages`] holds, as an old kernel the system's own update
/// removed or what a package of MariaDB's own repository took the place of.
pub fn return_lost(host: &dyn Host, dir: &Path, packager: Packager, gone: &[String]) -> Result<()> {
    if gone.is_empty() {
        return Ok(());
    }
    let needs = recorded_needs(host, dir)?;
    let before: BTreeMap<_, _> = versions(&needs);
    if packager == Packager::Dnf {
        for name in gone {
            if let Some(version) = before.get(name.as_str()) {
                Packager::install_again(host, name, version)?;
            }
        }
        return Ok(());
    }
    let lost = dir.join("lost");
    let folder = lost.join(PACKAGES);
    private_dir(host, &folder)?;
    for name in gone {
        if let Some(version) = before.get(name.as_str()) {
            fetch(host, &folder, name, version, None);
        }
    }
    Packager::install_files(host, &package_files(host, &lost)?)
}

/// The Debian package files of the snapshot, as server paths in name order.
fn package_files(host: &dyn Host, dir: &Path) -> Result<Vec<PathBuf>> {
    let folder = dir.join(PACKAGES);
    let mut files = Vec::new();
    match fs::read_dir(host.path(&folder)) {
        Ok(entries) => {
            for e in entries {
                let e = e.map_err(io("read the package cache"))?;
                let file = folder.join(e.file_name());
                if file.extension() == Some(OsStr::new("deb")) {
                    files.push(file);
                }
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(LifecycleError::io("read the package cache", e)),
    }
    files.sort();
    Ok(files)
}

/// A name in `owners.tsv` or `folders.tsv`: printable ASCII as it is, `\\`, tab and newline
/// escaped, every other byte as `\xHH`, so any file name round-trips.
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
            "a list of the snapshot holds a damaged name",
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

/// An account's user as `/etc/passwd` has it.
pub struct AccountUser {
    pub ids: (u32, u32),
    pub home: PathBuf,
}

/// The accounts' users, one of each uid; root is never one.
pub fn account_users(host: &dyn Host, users: &[&str]) -> Result<Vec<AccountUser>> {
    let passwd = Path::new(IDENTITY_FILES[0]);
    let text =
        fs::read_to_string(host.path(passwd)).map_err(io(format!("read {}", passwd.display())))?;
    let mut found: Vec<AccountUser> = text
        .lines()
        .filter_map(|l| {
            let cols: Vec<&str> = l.split(':').collect();
            let ids = (cols.get(2)?.parse().ok()?, cols.get(3)?.parse().ok()?);
            (users.contains(&cols[0]) && ids.0 != 0).then(|| AccountUser {
                ids,
                home: PathBuf::from(cols.get(5).copied().unwrap_or_default()),
            })
        })
        .collect();
    found.sort_by_key(|u| u.ids.0);
    found.dedup_by_key(|u| u.ids.0);
    Ok(found)
}

/// `owners.tsv`: for each adopted tree a `T uid gid path` line with the owner of its top, an
/// `A uid gid` line with the account whose home it is, then a
/// `P uid gid path` line (path below the top) for each entry whose owner is not its folder's, so
/// an entry made after the snapshot reads as its folder's owner's; then a
/// `U uid gid path` line for every other entry one of `accounts` owns on a local filesystem, as
/// `find <mount> -xdev -uid` lists them, outside the trees and `skip` (G14). Returns the number of
/// `U` lines.
pub fn record_owners(
    host: &dyn Host,
    dir: &Path,
    trees: &[PathBuf],
    accounts: &[AccountUser],
    skip: &[PathBuf],
) -> Result<usize> {
    let mut out = String::new();
    for tree in trees {
        let real = host.path(tree);
        if fs::symlink_metadata(&real).is_err() {
            continue;
        }
        let mut folders: HashMap<PathBuf, (u32, u32)> = HashMap::new();
        walk(&real, |rel, meta| {
            let ids = (meta.uid(), meta.gid());
            let (kind, name) = match rel.parent().map(|folder| folders[folder]) {
                None => ("T", tree.as_path()),
                Some(folder) if folder != ids => ("P", rel),
                Some(_) => ("", rel),
            };
            if !kind.is_empty() {
                out.push_str(&format!(
                    "{kind}\t{}\t{}\t{}\n",
                    ids.0,
                    ids.1,
                    escape(name.as_os_str().as_bytes())
                ));
            }
            if kind == "T"
                && let Some(a) = accounts.iter().find(|a| a.home == *tree)
            {
                out.push_str(&format!("A\t{}\t{}\t\n", a.ids.0, a.ids.1));
            }
            if meta.is_dir() {
                folders.insert(rel.to_path_buf(), ids);
            }
            Ok(())
        })?;
    }
    let mut seen: HashSet<(u64, u64)> = HashSet::new();
    let mut files = 0;
    if !accounts.is_empty() {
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
                    let an_account = accounts.iter().any(|a| a.ids.0 == meta.uid());
                    if an_account && seen.insert((meta.dev(), meta.ino())) {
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
    /// The account whose home the tree is.
    account: Option<(u32, u32)>,
    differs: HashMap<PathBuf, (u32, u32)>,
}

/// The owner list: each tree's owners, and each file of a source uid outside the trees.
struct OwnerList {
    trees: BTreeMap<PathBuf, Owners>,
    files: BTreeMap<PathBuf, (u32, u32)>,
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
        trees: BTreeMap::new(),
        files: BTreeMap::new(),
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
                        account: None,
                        differs: HashMap::new(),
                    },
                );
                current = Some(path);
            }
            "A" | "P" => {
                let tree = current
                    .as_ref()
                    .and_then(|c| list.trees.get_mut(c))
                    .ok_or_else(bad)?;
                if kind == "A" {
                    tree.account = Some(ids);
                } else {
                    tree.differs.insert(path, ids);
                }
            }
            "U" => {
                list.files.insert(path, ids);
            }
            _ => return Err(bad()),
        }
    }
    Ok(list)
}

/// Gives back the owners `owners.tsv` recorded for each `(recorded, at)`: `recorded` is a tree, or
/// a path at or above trees and files of the source's uids, and `at` is where it lies now, itself
/// or where a rename of the run moved it. Each listed entry of a tree gets its own owner, any other
/// its folder's. An account can have tens of thousands of files outside its home, so the list is
/// read once for all of them.
pub fn restore_owners(host: &dyn Host, dir: &Path, paths: &[(PathBuf, PathBuf)]) -> Result<()> {
    let list = read_owners(host, dir)?;
    (paths.iter()).try_for_each(|(recorded, at)| restore_path(host, &list, recorded, at))
}

/// What `map` holds of `top` and below it: paths sort part by part, so these follow each other.
fn at_or_below<'m, V>(
    map: &'m BTreeMap<PathBuf, V>,
    top: &Path,
) -> impl Iterator<Item = (&'m PathBuf, &'m V)> {
    map.range::<Path, _>((Bound::Included(top), Bound::Unbounded))
        .take_while(move |(p, _)| p.starts_with(top))
}

fn restore_path(host: &dyn Host, list: &OwnerList, recorded: &Path, at: &Path) -> Result<()> {
    let trees: Vec<(&PathBuf, &Owners)> = at_or_below(&list.trees, recorded).collect();
    let files: Vec<(&PathBuf, &(u32, u32))> = at_or_below(&list.files, recorded).collect();
    if trees.is_empty() && files.is_empty() {
        return Err(LifecycleError::attention(
            "INPLACE_NO_OWNER_RECORD",
            format!("the snapshot holds no owners of {}", recorded.display()),
        ));
    }
    let give_back =
        |real: &Path, meta: &fs::Metadata, want: (u32, u32), own: Option<(u32, u32)>| {
            // A change of owner clears the set-user-ID and set-group-ID bits. They stay as they are
            // for the account itself; a file it may have put here gets them for nobody else.
            let mode = meta.mode() & 0o7777;
            let its_own =
                own.is_some_and(|own| want.0 == own.0 && (want.1 == own.1 || want.1 == meta.gid()));
            let mode = (!meta.is_symlink() && mode & 0o6000 != 0 && its_own).then_some(mode);
            if (meta.uid(), meta.gid()) == want {
                return Ok(());
            }
            let given = match safe_path::entry(real, false) {
                // The account changed its folder since it was listed.
                Err(_) if safe_path::in_account_folder(real) => return Ok(()),
                opened => opened.and_then(|(_dir, entry)| give(&entry, mode, want)),
            };
            given.map_err(io(format!("give {} back to its owner", at.display())))
        };
    let real = host.path(at);
    for (path, owners) in trees {
        let below = path.strip_prefix(recorded).unwrap_or(Path::new(""));
        let top = real_of(&real, below);
        // A tree the run moved away from below this path has its own undo.
        if path != recorded && fs::symlink_metadata(&top).is_err() {
            continue;
        }
        // A home may be root's own folder (HestiaCP's), and root is nobody's account.
        let own = owners.account.or((owners.top.0 != 0).then_some(owners.top));
        let mut folders: HashMap<PathBuf, (u32, u32)> = HashMap::new();
        walk(&top, |rel, meta| {
            let folder = rel.parent().map_or(owners.top, |folder| folders[folder]);
            let want = owners.differs.get(rel).copied().unwrap_or(folder);
            if meta.is_dir() {
                folders.insert(rel.to_path_buf(), want);
            }
            give_back(&real_of(&top, rel), meta, want, own)
        })?;
    }
    for (path, want) in files {
        let below = path.strip_prefix(recorded).unwrap_or(Path::new(""));
        let file = real_of(&real, below);
        // A file gone since the snapshot (a session, a mail read and deleted) has no owner left.
        if let Ok(meta) = fs::symlink_metadata(&file) {
            give_back(&file, &meta, *want, Some(*want))?;
        }
    }
    Ok(())
}

/// What the applications of `account` get here at their first start and the package step before
/// it: below the folder of each and in the home. A rollback sets aside each one the server lacked.
pub fn application_leaves(account: &Account) -> impl Iterator<Item = PathBuf> {
    const OWN: &[&str] = &[
        ".venv",
        "__pycache__",
        "node_modules",
        "package-lock.json",
        "vendor/bundle",
    ];
    const HOME: &[&str] = &[
        ".bundle",
        ".cache/pip",
        ".npm/_cacache",
        ".npm/_logs",
        "python-envs",
    ];
    let some = !account.applications.is_empty();
    let own =
        (account.applications.iter()).flat_map(|app| OWN.iter().map(|leaf| app.folder.join(leaf)));
    own.chain((HOME.iter().filter(move |_| some)).map(|leaf| account.home.join(leaf)))
}

/// `folders.tsv`: an `<octal mode>\t<path>` line for each folder whose mode the install sets
/// ([`HOMES`], each account's home and its [`HOME_FOLDERS`]), and a `-\t<path>` line for each the
/// server lacks of those the agent makes in a home: these, [`PROBE_FOLDER`], and the folders of
/// its sites and FTP users, with each folder they lie in, and [`application_leaves`]. [`SYSTEM_MADE`], [`INSTALL_LEAVES`] and
/// the user quota file ([`quota_file`]) have such a line too where the server lacks them.
pub fn record_folders(host: &dyn Host, dir: &Path, accounts: &[Account]) -> Result<()> {
    let mut out = String::new();
    let mut line = |mode: &str, path: &Path| {
        out.push_str(&format!(
            "{mode}\t{}\n",
            escape(path.as_os_str().as_bytes())
        ));
    };
    let mode_of = |path: &Path| {
        fs::symlink_metadata(host.path(path))
            .ok()
            .filter(|m| m.is_dir())
            .map(|m| format!("{:o}", m.mode() & 0o7777))
    };
    let made = SYSTEM_MADE.iter().chain(INSTALL_LEAVES).map(PathBuf::from);
    for path in made.chain([quota_file(host)?]) {
        if !exists(host, &path) {
            line("-", &path);
        }
    }
    let homes = accounts.iter().map(|a| a.home.as_path());
    for path in std::iter::once(Path::new(HOMES)).chain(homes) {
        if let Some(mode) = mode_of(path) {
            line(&mode, path);
        }
    }
    for a in accounts {
        for name in HOME_FOLDERS {
            // The agent goes through a link of the account (DirectAdmin's `public_html`).
            let Some(path) = folder_of(host, &a.home.join(name)) else {
                continue;
            };
            if let Some(mode) = mode_of(&path) {
                line(&mode, &path);
            }
        }
        let made: BTreeSet<PathBuf> = (HOME_FOLDERS.iter().chain([&PROBE_FOLDER]))
            .map(|name| a.home.join(name))
            .chain(
                (a.domains.iter())
                    .flat_map(|d| d.doc_root.iter().chain(&d.wildcard_doc_root))
                    .cloned(),
            )
            .chain(a.ftp_users.iter().map(|f| f.home.clone()))
            .chain(application_leaves(a))
            .filter(|p| p.starts_with(&a.home) && server_path(p).is_ok())
            .flat_map(|p| {
                p.ancestors()
                    .take_while(|f| *f != a.home)
                    .map(Path::to_path_buf)
                    .collect::<Vec<_>>()
            })
            .filter(|p| fs::symlink_metadata(host.path(p)).is_err())
            .collect();
        for path in made {
            line("-", &path);
        }
    }
    write_private(&host.path(&dir.join(FOLDERS)), out.as_bytes())
}

/// The folder `path` leads to, as the agent finds it when it sets the folder up.
fn folder_of(host: &dyn Host, path: &Path) -> Option<PathBuf> {
    let open = safe_path::folder(&host.path(path), false).ok()?;
    let real = fs::read_link(safe_path::at(&open)).ok()?;
    let root = fs::canonicalize(host.path(Path::new("/"))).ok()?;
    Some(Path::new("/").join(real.strip_prefix(root).ok()?))
}

/// `sysctl.txt`: every kernel setting as the kernel holds it, `<name> = <value>`.
pub fn record_kernel(host: &dyn Host, dir: &Path) -> Result<()> {
    // It ends with an error where one of them cannot be read; the others are printed.
    let out = run(host, &["sysctl", "-a"])?;
    write_private(&host.path(&dir.join(KERNEL)), &out.stdout)
}

/// Each kernel setting xPanel's files in [`SYSCTL_FOLDER`] set, as `<name>=<value>` with the value
/// [`record_kernel`] found.
pub fn kernel_before(host: &dyn Host, dir: &Path) -> Result<BTreeSet<String>> {
    let text =
        fs::read_to_string(host.path(&dir.join(KERNEL))).map_err(io(format!("read {KERNEL}")))?;
    let pair = |line: &str| {
        let (name, value) = line.split_once('=')?;
        Some((name.trim().to_owned(), value.trim().to_owned()))
    };
    let before: HashMap<String, String> = text.lines().filter_map(pair).collect();
    let mut out = BTreeSet::new();
    for file in fs::read_dir(host.path(Path::new(SYSCTL_FOLDER)))
        .into_iter()
        .flatten()
        .flatten()
        .filter(|f| f.file_name().to_string_lossy().contains("xpanel"))
    {
        let set = fs::read_to_string(file.path())
            .map_err(io(format!("read {}", file.path().display())))?;
        for (name, _) in set.lines().filter_map(pair) {
            if let Some(value) = before.get(&name) {
                out.insert(format!("{name}={value}"));
            }
        }
    }
    Ok(out)
}

/// Whether [`record_folders`] found that the server lacked `path`.
pub fn lacked(host: &dyn Host, dir: &Path, path: &Path) -> Result<bool> {
    let text =
        fs::read_to_string(host.path(&dir.join(FOLDERS))).map_err(io(format!("read {FOLDERS}")))?;
    let line = format!("-\t{}", escape(path.as_os_str().as_bytes()));
    Ok(text.lines().any(|l| l == line))
}

/// Sets each folder [`record_folders`] recorded back to its mode, and removes each it found
/// missing that is there and empty. One that holds something stays.
pub fn restore_folders(host: &dyn Host, dir: &Path) -> Result<()> {
    let text =
        fs::read_to_string(host.path(&dir.join(FOLDERS))).map_err(io(format!("read {FOLDERS}")))?;
    let damaged = || {
        LifecycleError::attention(
            "INPLACE_SNAPSHOT_DAMAGED",
            format!("{FOLDERS} holds a damaged line"),
        )
    };
    let (mut recorded, mut missing) = (HashSet::new(), Vec::new());
    for line in text.lines() {
        let (mode, name) = line.split_once('\t').ok_or_else(damaged)?;
        let path = PathBuf::from(OsStr::from_bytes(&unescape(name)?));
        server_path(&path)?;
        if mode == "-" {
            missing.push(path);
            continue;
        }
        let mode = u32::from_str_radix(mode, 8)
            .ok()
            .filter(|m| *m <= 0o7777)
            .ok_or_else(damaged)?;
        // Opened as a folder, never through a link: an account owns what its home holds.
        let opened = safe_path::entry(&host.path(&path), false).and_then(|(_dir, entry)| {
            fs::OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
                .open(entry)
        });
        if let Ok(folder) = opened {
            folder
                .set_permissions(fs::Permissions::from_mode(mode))
                .map_err(io(format!("set {} back to its mode", path.display())))?;
        }
        recorded.insert(path);
    }
    // The innermost first; `remove_dir` takes an empty folder only.
    for path in missing.iter().rev() {
        let linked = path
            .ancestors()
            .skip(1)
            .take_while(|p| !recorded.contains(*p))
            .any(|p| host.path(p).is_symlink());
        if !linked {
            let _ = fs::remove_dir(host.path(path));
        }
    }
    Ok(())
}

/// A user of the database server at one host, in the server's own statements: they hold its
/// password as a hash, so the file is root's alone and nothing of it is shown.
#[derive(PartialEq, Eq, Serialize, Deserialize)]
struct DatabaseUserRecord {
    name: String,
    host: String,
    create: String,
    grants: Vec<String>,
}

/// The accounts' database users: every name they have at the source or here, and the users the
/// server had of these names, at each host.
#[derive(Serialize, Deserialize)]
struct DatabaseUsers {
    names: Vec<String>,
    users: Vec<DatabaseUserRecord>,
}

fn damaged_name(e: xpanel_core::XpanelError) -> LifecycleError {
    LifecycleError::attention("INPLACE_INVALID_DATABASE", e.message)
}

fn user_at(name: &str, host: &str) -> Result<String> {
    let quote = |v: &str| quote_string(v).map_err(damaged_name);
    Ok(format!("{}@{}", quote(name)?, quote(host)?))
}

/// The users of `names` on the database server now.
fn database_users(host: &dyn Host, names: &[String]) -> Result<Vec<DatabaseUserRecord>> {
    let unread = || {
        LifecycleError::attention(
            "INPLACE_DATABASE_USERS_UNREAD",
            "the database server did not show the accounts' users as expected",
        )
    };
    if names.is_empty() {
        return Ok(Vec::new());
    }
    let list = names
        .iter()
        .map(|n| quote_string(n).map_err(damaged_name))
        .collect::<Result<Vec<_>>>()?
        .join(", ");
    let found = sql(
        host,
        &format!("SELECT User, Host FROM mysql.user WHERE User IN ({list}) ORDER BY User, Host;\n"),
    )?;
    // MySQL 8 shows a hash of its own with bytes no text holds; MariaDB reads the line as empty.
    let mut show = "/*!80017 SET SESSION print_identified_with_as_hex = 1 */;\n".to_owned();
    for row in &found {
        let [name, from] = row.as_slice() else {
            return Err(unread());
        };
        let user = user_at(name, from)?;
        show.push_str(&format!(
            "SHOW CREATE USER {user};\nSHOW GRANTS FOR {user};\n"
        ));
    }
    if found.is_empty() {
        return Ok(Vec::new());
    }
    let mut users: Vec<DatabaseUserRecord> = Vec::new();
    for mut row in sql(host, &show)? {
        let statement = row.pop().unwrap_or_default();
        if statement.starts_with("CREATE USER ") {
            let at = found.get(users.len()).ok_or_else(unread)?;
            users.push(DatabaseUserRecord {
                name: at[0].clone(),
                host: at[1].clone(),
                create: statement,
                grants: Vec::new(),
            });
        } else if let Some(user) = users.last_mut().filter(|_| statement.starts_with("GRANT ")) {
            user.grants.push(statement);
        } else {
            return Err(unread());
        }
    }
    if users.len() != found.len() {
        return Err(unread());
    }
    Ok(users)
}

/// Records the accounts' users of the database server with their hosts, hashes and grants, and its
/// root where the run gives it a place more ([`super::panels::cloudpanel::open_socket`]). Returns
/// how many the server has.
pub fn record_database_users(host: &dyn Host, dir: &Path, plan: &Plan) -> Result<usize> {
    let root = plan.detection.panel == Panel::Cloudpanel && plan.detection.database.is_some();
    let names: BTreeSet<String> = (plan.inventory.accounts.iter())
        .flat_map(|a| &a.database_users)
        .flat_map(|u| std::iter::once(u.name.clone()).chain(u.xpanel_name.clone()))
        .chain(root.then(|| "root".to_owned()))
        .collect();
    let names: Vec<String> = names.into_iter().collect();
    let users = database_users(host, &names)?;
    let count = users.len();
    let text = serde_json::to_vec(&DatabaseUsers { names, users })
        .map_err(LifecycleError::json_with(DATABASE_USERS))?;
    write_private(&host.path(&dir.join(DATABASE_USERS)), &text)?;
    Ok(count)
}

/// Sets the users [`record_database_users`] recorded back: one that is gone is made again, one
/// that changed gets its password and grants back, and one of these names the server lacked goes.
/// Each runs alone, so one that fails keeps no other back.
pub fn restore_database_users(host: &dyn Host, dir: &Path) -> Result<()> {
    let bytes = fs::read(host.path(&dir.join(DATABASE_USERS)))
        .map_err(io(format!("read {DATABASE_USERS}")))?;
    let recorded: DatabaseUsers =
        serde_json::from_slice(&bytes).map_err(LifecycleError::json_with(DATABASE_USERS))?;
    let now = database_users(host, &recorded.names)?;
    let same =
        |a: &DatabaseUserRecord, b: &DatabaseUserRecord| a.name == b.name && a.host == b.host;
    let mut inputs = Vec::new();
    for user in now
        .iter()
        .filter(|n| !recorded.users.iter().any(|r| same(r, n)))
    {
        let at = user_at(&user.name, &user.host)?;
        inputs.push((user, format!("DROP USER {at};\n")));
    }
    for user in recorded.users.iter().filter(|r| !now.contains(r)) {
        let mut input = String::new();
        if now.iter().any(|n| same(n, user)) {
            input.push_str(&format!(
                "{};\nREVOKE ALL PRIVILEGES, GRANT OPTION FROM {};\n",
                user.create.replacen("CREATE", "ALTER", 1),
                user_at(&user.name, &user.host)?
            ));
        } else {
            input.push_str(&format!("{};\n", user.create));
        }
        for grant in &user.grants {
            input.push_str(&format!("{grant};\n"));
        }
        inputs.push((user, input));
    }
    let mut failed = None;
    for (user, input) in inputs {
        if let Err(e) = sql(host, &input) {
            // What the server says after "near" repeats the statement, with its hash.
            let said = e.to_string();
            let said = said.split(" near ").next().unwrap_or_default();
            failed.get_or_insert(LifecycleError::attention(
                "INPLACE_DATABASE_USERS_NOT_PUT_BACK",
                format!(
                    "the database user {}@{} was not set back: {said}",
                    user.name, user.host
                ),
            ));
        }
    }
    failed.map_or(Ok(()), Err)
}

/// `text` before and after the first `word` that stands outside a quoted name.
fn split_plain<'a>(text: &'a str, word: &str) -> Option<(&'a str, &'a str)> {
    let mut quoted = false;
    let at = text.char_indices().find(|(at, c)| {
        quoted ^= *c == '`';
        !quoted && text[*at..].starts_with(word)
    });
    at.map(|(at, _)| (&text[..at], &text[at + word.len()..]))
}

/// What a `SHOW GRANTS` line gives on one table, view or routine: the rights, the kind of routine
/// with a space behind it, the database and the name. None for a line on more than that.
fn single_right(line: &str) -> Option<(&str, &str, String, String)> {
    let (rights, rest) = split_plain(line.strip_prefix("GRANT ")?, " ON ")?;
    let (target, _) = split_plain(rest, " TO ")?;
    let (kind, names) = target.split_at(target.find('`')?);
    let (database, on) = split_plain(names, ".")?;
    let plain = |name: &str| {
        let name = name.strip_prefix('`')?.strip_suffix('`')?;
        Some(name.replace("``", "`"))
    };
    Some((rights, kind, plain(database)?, plain(on)?))
}

/// Gives the users of `accounts` the rights on single tables and routines again that
/// [`record_database_users`] recorded: xPanel makes its users with rights on whole databases, at the
/// hosts it allows, and leaves these rights alone. One on a table that is gone has no use.
pub fn keep_table_rights(host: &dyn Host, dir: &Path, accounts: &[&Account]) -> Result<()> {
    let bytes = fs::read(host.path(&dir.join(DATABASE_USERS)))
        .map_err(io(format!("read {DATABASE_USERS}")))?;
    let recorded: DatabaseUsers =
        serde_json::from_slice(&bytes).map_err(LifecycleError::json_with(DATABASE_USERS))?;
    let mut wanted = Vec::new();
    for a in accounts {
        let names: BTreeMap<&str, &str> = (a.database_users.iter())
            .map(|u| (u.name.as_str(), u.xpanel_name.as_deref().unwrap_or(&u.name)))
            .collect();
        for user in &recorded.users {
            let Some(name) = names.get(user.name.as_str()) else {
                continue;
            };
            for (rights, kind, database, on) in user.grants.iter().filter_map(|g| single_right(g)) {
                let Some(d) = a.databases.iter().find(|d| d.name == database) else {
                    continue;
                };
                let database = d.xpanel_name.as_deref().unwrap_or(&d.name);
                wanted.push((*name, rights, kind, database, on));
            }
        }
    }
    if wanted.is_empty() {
        return Ok(());
    }
    let quoted = |names: BTreeSet<&str>| -> Result<String> {
        let all: Result<Vec<String>> = names
            .into_iter()
            .map(|n| quote_string(n).map_err(damaged_name))
            .collect();
        Ok(all?.join(", "))
    };
    let databases = quoted(wanted.iter().map(|w| w.3).collect())?;
    let there: BTreeSet<(String, String)> = sql(
        host,
        &format!(
            "SELECT TABLE_SCHEMA, TABLE_NAME FROM information_schema.TABLES WHERE TABLE_SCHEMA IN ({databases})\n\
             UNION SELECT ROUTINE_SCHEMA, ROUTINE_NAME FROM information_schema.ROUTINES WHERE ROUTINE_SCHEMA IN ({databases});\n"
        ),
    )?
    .into_iter()
    .filter_map(|row| <[String; 2]>::try_from(row).ok().map(|[d, t]| (d, t)))
    .collect();
    let users = quoted(wanted.iter().map(|w| w.0).collect())?;
    let now = sql(
        host,
        &format!(
            "SELECT User, Host FROM mysql.user WHERE User IN ({users}) ORDER BY User, Host;\n"
        ),
    )?;
    let mut input = String::new();
    for (name, rights, kind, database, on) in wanted {
        if !there.contains(&(database.to_owned(), on.clone())) {
            continue;
        }
        for row in now.iter().filter(|row| row[0] == name) {
            input.push_str(&format!(
                "GRANT {rights} ON {kind}`{}`.`{}` TO {};\n",
                database.replace('`', "``"),
                on.replace('`', "``"),
                user_at(name, &row[1])?
            ));
        }
    }
    if input.is_empty() {
        return Ok(());
    }
    sql(host, &input).map(|_| ())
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
    use super::super::model::Output;
    use super::super::panels::fixture::Fixture;
    use super::*;

    #[test]
    fn a_path_has_what_lies_below_it_and_no_name_that_only_begins_like_it() {
        let names = ["/b", "/a/c/d", "/a-b", "/a", "/a/b", "/a b"];
        let map: BTreeMap<PathBuf, ()> = names.map(|n| (n.into(), ())).into();
        let found: Vec<&Path> = at_or_below(&map, Path::new("/a"))
            .map(|(p, _)| p.as_path())
            .collect();
        assert_eq!(found, ["/a", "/a/b", "/a/c/d"].map(Path::new));
        assert_eq!(at_or_below(&map, Path::new("/a/c")).count(), 1);
        assert_eq!(at_or_below(&map, Path::new("/c")).count(), 0);
    }

    #[test]
    fn an_rpm_package_another_took_the_place_of_comes_back_at_its_version_or_the_offered_one() {
        let mut host = Fixture::new();
        host.file(
            "/snapshot/needs.tsv",
            "ii \tshared-config\t\t0:3.2.6-2.el9.noarch\nii \told-tool\t\t0:1.0-1.el9.noarch\n",
        );
        host.answer_with(&["dnf"], |args, _| Output {
            status: i32::from(args.iter().any(|a| a == "old-tool-0:1.0-1.el9.noarch")),
            ..Output::default()
        });
        let gone = ["shared-config", "old-tool"].map(str::to_owned);
        return_lost(&host, Path::new("/snapshot"), Packager::Dnf, &gone).unwrap();
        let installed: Vec<String> = (host.calls().iter())
            .filter(|c| c[0] == "dnf" && !c.contains(&"--downloadonly".to_owned()))
            .map(|c| c.last().unwrap().clone())
            .collect();
        assert_eq!(
            installed,
            ["shared-config-0:3.2.6-2.el9.noarch", "old-tool"]
        );
    }

    #[test]
    fn a_leaving_package_whose_file_does_not_come_is_held_as_it_is_installed() {
        let mut host = Fixture::new();
        let entry =
            |name: &str| format!("Package: {name}\nStatus: install ok installed\nVersion: 1\n\n");
        host.file(
            "/var/lib/dpkg/status",
            &["exim4-base", "vsftpd"].map(entry).concat(),
        )
        .file(
            "/var/lib/dpkg/info/exim4-base.list",
            "/.\n/usr\n/usr/sbin/exim4\n",
        )
        .file("/usr/sbin/exim4", "the server's")
        .dir("/snapshot");
        // No source offers this version of Exim any more, and apt fetches none of such a list.
        host.answer_with(&["env", "-C"], |args, _| {
            if args.iter().any(|a| a == "exim4-base=1") {
                return Output {
                    status: 100,
                    ..Output::default()
                };
            }
            fs::write(Path::new(&args[2]).join("vsftpd_1_amd64.deb"), "").unwrap();
            Output::default()
        });
        let packages = ["exim4-base", "vsftpd"].map(|n| (n.to_owned(), "1".to_owned()));
        let dir = Path::new("/snapshot");
        hold_packages(&host, dir, Packager::Apt, &packages, |_, _| false, &[]).unwrap();
        let folder = host.path(&dir.join(PACKAGES));
        assert_eq!(
            fs::read_to_string(folder.join("entries")).unwrap(),
            entry("exim4-base")
        );
        assert!(
            folder.join("files.tar.zst").exists() && folder.join("vsftpd_1_amd64.deb").exists()
        );
    }

    #[test]
    fn a_package_the_install_took_to_a_newer_version_gets_its_own_back() {
        let mut host = Fixture::new();
        let dir = Path::new("/snapshot");
        host.file(
            "/snapshot/needs.tsv",
            "ii \tphp8.1-cli\tphp8.1-common\t8.1.2-1\n\
             ii \tphp-common\t, \t2:92\n\
             ii \tlibgone\t, \t1.0\n\
             ii \tlibold\t, \t1.0\n\
             ii \tlibupdated\t, \t1.0\n\
             ii \tlinux-image-virtual\t, \t6.8.0-155\n\
             ii \tmariadb-server\t, \t11.4\n\
             ii \tnginx\t, \t1.18\n\
             ii \tproftpd\t, \t1.3+own\n\
             ii \tcurl\t, \t7.81\n\
             rc \texim4\t, \t4.95\n",
        )
        .file("/snapshot/packages/nginx_1.18_amd64.deb", "")
        .file(
            "/snapshot/packages/entries",
            "Package: proftpd\nVersion: 1.3+own\n\n",
        );
        host.answer(
            &["dpkg-query"],
            "ii \tphp8.1-cli\tphp8.1-common\t8.1.34+other\n\
             ii \tphp-common\t, \t2:101+other\n\
             ii \tlibgone\t, \t1.1+other\n\
             ii \tlibold\t, \t1.1+other\n\
             ii \tlibupdated\t, \t1.0.1\n\
             ii \tlinux-image-virtual\t, \t6.8.0-163\n\
             ii \tmariadb-server\t, \t11.8\n\
             ii \tnginx\t, \t1.28\n\
             ii \tproftpd\t, \t1.4\n\
             ii \tcurl\t, \t7.81\n\
             ii \texim4\t, \t4.97\n",
        );
        host.answer_with(&["env", "-C"], |args, _| {
            let (name, version) = args.last().unwrap().split_once('=').unwrap();
            // No source offers the version these three had.
            if name.starts_with("lib") && version == "1.0" {
                return Output {
                    status: 100,
                    ..Output::default()
                };
            }
            fs::write(Path::new(&args[2]).join(format!("{name}_1_amd64.deb")), "").unwrap();
            Output::default()
        });
        host.answer(&["env", "DEBIAN_FRONTEND=noninteractive"], "");
        host.answer_with(&["env", "LC_ALL=C", "apt-cache"], |args, _| {
            let offered = match args.last().unwrap().as_str() {
                "libgone" => "(none)",
                _ => "1.0.1",
            };
            Output {
                stdout: format!("x:\n  Installed: (none)\n  Candidate: {offered}\n").into_bytes(),
                ..Output::default()
            }
        });
        host.dir("/usr/sbin");
        return_versions(&host, dir, Packager::Apt).unwrap();
        let calls = host.calls();
        let asked: Vec<&str> = calls
            .iter()
            .filter(|c| c[1] == "-C")
            .map(|c| c.last().unwrap().as_str())
            .collect();
        assert_eq!(
            asked,
            [
                "libgone=1.0",
                "libold=1.0",
                "libold=1.0.1",
                "libupdated=1.0",
                "php-common=2:92",
                "php8.1-cli=8.1.2-1"
            ]
        );
        let installed: Vec<&str> = calls
            .last()
            .unwrap()
            .iter()
            .filter(|a| a.ends_with(".deb"))
            .map(|a| a.rsplit('/').next().unwrap())
            .collect();
        assert_eq!(
            installed,
            [
                "libold_1_amd64.deb",
                "php-common_1_amd64.deb",
                "php8.1-cli_1_amd64.deb"
            ]
        );
    }

    /// A return brings the versions back twice, once for each install it undoes.
    #[test]
    fn an_old_version_is_installed_once_and_what_stays_newer_is_named() {
        let nftables = "nftables (1.0.9-1ubuntu0.1 -> 1.0.9-1ubuntu0.2)";
        // What dpkg has, the file the return fetched, whether that one goes in, and what is named.
        for (state, common, file, goes_in, named) in [
            ("ii", "2:101", "2%3a92", true, "php-common (2:92 -> 2:101)"),
            ("ii", "2:92", "2%3a92", false, ""),
            ("ii", "2:93", "2%3a93", false, "php-common (2:92 -> 2:93)"),
            // A cut between unpacking and setting up.
            ("iU", "2:92", "2%3a92", true, ""),
        ] {
            let mut host = Fixture::new();
            let dir = Path::new("/snapshot");
            let fetched = format!("/snapshot/older/packages/php-common_{file}_all.deb");
            host.file(
                "/snapshot/needs.tsv",
                "ii \tnftables\t, \t1.0.9-1ubuntu0.1\nii \tphp-common\t, \t2:92\nii \tgone\t, \t1\n",
            )
            .file(&fetched, "");
            host.dir("/usr/sbin");
            host.answer(
                &["dpkg-query"],
                &format!(
                    "ii \tnftables\t, \t1.0.9-1ubuntu0.2\n{state} \tphp-common\t, \t{common}\n"
                ),
            );
            // No source offers an old version now.
            host.answer_with(&["env", "-C"], |_, _| Output {
                status: 100,
                ..Output::default()
            });
            host.answer(&["env", "DEBIAN_FRONTEND=noninteractive"], "");
            return_versions(&host, dir, Packager::Apt).unwrap();
            let calls = host.calls();
            let files: Vec<&String> = (calls.iter().flatten())
                .filter(|a| a.ends_with(".deb"))
                .collect();
            assert_eq!(
                files.len(),
                usize::from(goes_in),
                "{state} {common}: {files:?}"
            );
            assert!(files.iter().all(|f| f.ends_with(&fetched)));
            let mut other = vec![nftables];
            other.extend(Some(named).filter(|n| !n.is_empty()));
            assert_eq!(other_versions(&host, dir, Packager::Apt).unwrap(), other);
        }
    }

    #[test]
    fn an_rpm_package_the_install_took_to_a_newer_version_gets_its_own_back() {
        const BEFORE: &str = "ii \tcurl\t\t0:7.76.1-43.el9.x86_64\n\
             ii \tglibc\t\t0:2.34-1.el9.i686\nii \tglibc\t\t0:2.34-1.el9.x86_64\n\
             ii \tkernel-core\t\t0:5.14.0-1.el9.x86_64\n\
             ii \tMariaDB-server\t\t0:10.11.9-1.el9.x86_64\n\
             ii \tepel-release\t\t0:9-7.el9.noarch\nii \ttar\t\t2:1.34-6.el9.x86_64\n";
        for reachable in [true, false] {
            let mut host = Fixture::new();
            host.file("/snapshot/needs.tsv", BEFORE);
            host.answer(
                &["rpm", "-qa"],
                "ii \tcurl\t\t0:7.76.1-44.el9.x86_64\n\
                 ii \tglibc\t\t0:2.34-2.el9.x86_64\nii \tglibc\t\t0:2.34-2.el9.i686\n\
                 ii \tkernel-core\t\t0:5.14.0-2.el9.x86_64\n\
                 ii \tMariaDB-server\t\t0:11.8.2-1.el9.x86_64\n\
                 ii \ttar\t\t2:1.34-6.el9.x86_64\n",
            );
            host.answer_with(&["dnf"], move |_, _| Output {
                status: i32::from(!reachable),
                ..Output::default()
            });
            // Without the network the packages stay as they are, as on Debian.
            return_versions(&host, Path::new("/snapshot"), Packager::Dnf).unwrap();
            let calls = host.calls();
            let dnf: Vec<_> = calls.iter().filter(|c| c[0] == "dnf").collect();
            assert_eq!(dnf.len(), if reachable { 2 } else { 1 });
            assert!(dnf[0].iter().any(|a| a == "--downloadonly"));
            for call in dnf {
                let at = call.iter().position(|a| a == "downgrade").unwrap();
                assert_eq!(
                    call[at + 1..],
                    [
                        "curl-0:7.76.1-43.el9.x86_64",
                        "glibc-0:2.34-1.el9.i686",
                        "glibc-0:2.34-1.el9.x86_64"
                    ]
                );
            }
        }
        // dnf without a name would change every package.
        let mut host = Fixture::new();
        host.file("/snapshot/needs.tsv", BEFORE);
        host.answer(&["rpm", "-qa"], BEFORE);
        return_versions(&host, Path::new("/snapshot"), Packager::Dnf).unwrap();
        assert!(host.calls().iter().all(|c| c[0] != "dnf"));
    }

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
