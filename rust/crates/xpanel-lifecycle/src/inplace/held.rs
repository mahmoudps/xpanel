//! The old panel's packages, held as they are installed. No package source may give a panel's own
//! again (cPanel and Plesk lay theirs from their update servers), and their scripts need the panel
//! they belong to: so the cutover removes them without their scripts, and what comes back is their
//! files and their entries of the package database, not an installation.

use std::ffi::OsStr;
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::Instant;

use nix::errno::Errno;
use nix::fcntl::{FcntlArg, fcntl};

use super::model::Host;
use super::snapshot;
use super::system::{
    PACKAGE_POLL, PACKAGE_WAIT, Packager, exists, private_dir, replace_file, run_input, run_ok,
    write_private,
};
use crate::error::{LifecycleError, Result};

/// The packages' files, without those the quarantine moves aside and back by itself.
const FILES: &str = "files.tar.zst";
/// The packages' entries of the package database: as `rpmdb --exportdb` writes them, or the
/// paragraphs of dpkg's `status` file.
const ENTRIES: &str = "entries";
/// The files of other packages these ones divert (Plesk's `sendmail` over Postfix's): dpkg's own
/// three lines each, and a copy of each file under its number.
const DIVERSIONS: &str = "diversions";
const DPKG_STATUS: &str = "/var/lib/dpkg/status";
const DPKG_INFO: &str = "/var/lib/dpkg/info";
const DPKG_LOCK: &str = "/var/lib/dpkg/lock";
const DPKG_DIVERSIONS: &str = "/var/lib/dpkg/diversions";

/// Holds `packages` in `folder`; `moved` is what the quarantine moves and returns itself.
pub fn hold(
    host: &dyn Host,
    folder: &Path,
    packager: Packager,
    packages: &[(String, String)],
    moved: &[PathBuf],
) -> Result<()> {
    if packages.is_empty() {
        return Ok(());
    }
    let names: Vec<&str> = packages.iter().map(|(n, _)| n.as_str()).collect();
    let mut files = match packager {
        Packager::Apt => dpkg_files(host, &names)?,
        Packager::Dnf => paths(&query(host, "[%{FILENAMES}\n]", &names)?),
    };
    if packager == Packager::Apt {
        files.extend(hold_diversions(host, folder, &names)?);
    }
    files.retain(|f| !moved.iter().any(|m| f.starts_with(m)));
    files.sort();
    files.dedup();
    snapshot::archive_each(host, &folder.join(FILES), &files)?;
    let all = match packager {
        Packager::Apt => read(host, Path::new(DPKG_STATUS))?,
        Packager::Dnf => run_ok(host, &["rpmdb", "--exportdb"])?.stdout,
    };
    let entries = entries(packager, &all)?;
    let held: Vec<&Entry<'_>> = (entries.iter())
        .filter(|e| names.contains(&e.name.as_str()))
        .collect();
    if held.len() < packages.len() {
        return Err(missing(packages.len(), held.len()));
    }
    write_private(&host.path(&folder.join(ENTRIES)), &join(held))
}

/// The refusal of a snapshot that lacks what brings some of the packages back.
pub fn missing(packages: usize, held: usize) -> LifecycleError {
    LifecycleError::prerequisite(
        "INPLACE_PACKAGES_MISSING",
        format!("{packages} packages are installed and {held} of their files were fetched"),
    )
}

/// Takes the packages `names` away at the cutover, those `folder` holds without their scripts, and
/// gives each file one of them diverted its own place again.
pub fn retire(host: &dyn Host, folder: &Path, packager: Packager, names: &[String]) -> Result<()> {
    if packager == Packager::Dnf {
        return packager.erase(host, names);
    }
    let held = names_held(host, folder, packager)?;
    if !held.is_empty() {
        drop_scripts(host, &held)?;
    }
    packager.remove(host, names)?;
    for (copy, d) in held_diversions(host, folder)? {
        if !exists(host, &d.from) && exists(host, &copy) {
            let (copy, place) = (host.path(&copy), host.path(&d.from));
            let context = || format!("restore {}", d.from.display());
            place_copy(&copy, &place).map_err(|e| LifecycleError::io(context(), e))?;
        }
        d.run(host, "--remove")?;
    }
    Ok(())
}

/// The packages `folder` holds as they were installed.
pub fn names_held(host: &dyn Host, folder: &Path, packager: Packager) -> Result<Vec<String>> {
    let list = folder.join(ENTRIES);
    if !exists(host, &list) {
        return Ok(Vec::new());
    }
    let list = read(host, &list)?;
    Ok(entries(packager, &list)?
        .into_iter()
        .map(|e| e.name)
        .collect())
}

/// Takes away the scripts dpkg would run when it removes the packages `names`.
pub fn drop_scripts(host: &dyn Host, names: &[String]) -> Result<()> {
    let names: Vec<&str> = names.iter().map(String::as_str).collect();
    for file in dpkg_info(host, &names)? {
        let script = file.extension().and_then(OsStr::to_str);
        if matches!(script, Some("preinst" | "postinst" | "prerm" | "postrm")) {
            fs::remove_file(host.path(&file))
                .map_err(|e| LifecycleError::io(format!("remove {}", file.display()), e))?;
        }
    }
    Ok(())
}

/// Brings back what [`hold`] keeps in `folder`. Run again, it does only what is left.
pub fn give_back(host: &dyn Host, folder: &Path, run: &str, packager: Packager) -> Result<()> {
    let list = folder.join(ENTRIES);
    if !exists(host, &list) {
        return Ok(());
    }
    let bytes = read(host, &list)?;
    let held = entries(packager, &bytes)?;
    if packager == Packager::Apt {
        // Another source's package of the same name lies in its place: dpkg holds no two of them, and
        // the files only that one has would stay beside the old ones.
        let names: Vec<String> = held.iter().map(|e| e.name.clone()).collect();
        let mut other = packager.installed(host, &names)?;
        other.retain(|(n, v)| !held.iter().any(|h| (&h.name, &h.version) == (n, v)));
        let other: Vec<String> = other.into_iter().map(|(name, _)| name).collect();
        packager.take_back(host, &other, "--remove")?;
    }
    let diversions = held_diversions(host, folder)?;
    for (copy, d) in &diversions {
        let (copy, place) = (host.path(copy), host.path(&d.from));
        if fs::read(&copy).is_ok_and(|c| fs::read(&place).is_ok_and(|p| p == c)) {
            fs::remove_file(&place)
                .map_err(|e| LifecycleError::io(format!("remove {}", d.from.display()), e))?;
        }
    }
    snapshot::unpack(host, &folder.join(FILES), run, |_| true)?;
    match packager {
        Packager::Apt => {
            dpkg_locked(host, || {
                let now = read(host, Path::new(DPKG_STATUS))?;
                let kept = entries(packager, &now)?;
                let kept = (kept.iter()).filter(|e| !held.iter().any(|h| h.name == e.name));
                replace_file(host, Path::new(DPKG_STATUS), join(kept.chain(&held)))
            })?;
            for (_, d) in &diversions {
                d.run(host, "--add")?;
            }
        }
        Packager::Dnf => {
            let names: Vec<String> = held.iter().map(|e| e.name.clone()).collect();
            let there = packager.installed(host, &names)?;
            let left = (held.iter()).filter(|e| !there.iter().any(|(n, _)| *n == e.name));
            let left = join(left);
            if !left.is_empty() {
                run_input(host, &["rpmdb", "--importdb"], &left)?;
            }
            // The archive keeps no file capabilities; the entries name them.
            let names: Vec<&str> = names.iter().map(String::as_str).collect();
            let capable = query(host, "[%{FILECAPS}\t%{FILENAMES}\n]", &names)?;
            for line in String::from_utf8_lossy(&capable).lines() {
                if let Some((capability, file)) = line.split_once('\t')
                    && !["", "(none)"].contains(&capability)
                    && exists(host, Path::new(file))
                {
                    let real = host.path(Path::new(file));
                    run_ok(host, &["setcap", capability, &real.to_string_lossy()])?;
                }
            }
        }
    }
    run_ok(host, &["ldconfig"]).map(|_| ())
}

fn query(host: &dyn Host, format: &str, names: &[&str]) -> Result<Vec<u8>> {
    let mut argv = vec!["rpm", "-q", "--qf", format];
    argv.extend(names);
    run_ok(host, &argv).map(|out| out.stdout)
}

fn read(host: &dyn Host, path: &Path) -> Result<Vec<u8>> {
    fs::read(host.path(path)).map_err(|e| LifecycleError::io(format!("read {}", path.display()), e))
}

fn unread() -> LifecycleError {
    LifecycleError::attention(
        "INPLACE_PACKAGES_UNREAD",
        "the package database is not in the form its tool writes",
    )
}

/// The absolute paths of a list, one a line.
fn paths(list: &[u8]) -> Vec<PathBuf> {
    list.split(|b| *b == b'\n')
        .filter(|f| f.starts_with(b"/") && *f != b"/.")
        .map(|f| PathBuf::from(OsStr::from_bytes(f)))
        .collect()
}

// --- dpkg -----------------------------------------------------------------------------------------

/// What dpkg keeps of the packages `names` beside its status: `<package>[:<arch>].<kind>`.
fn dpkg_info(host: &dyn Host, names: &[&str]) -> Result<Vec<PathBuf>> {
    let folder = Path::new(DPKG_INFO);
    let context = || format!("read {DPKG_INFO}");
    let mut out = Vec::new();
    for e in fs::read_dir(host.path(folder)).map_err(|e| LifecycleError::io(context(), e))? {
        let file = e.map_err(|e| LifecycleError::io(context(), e))?.file_name();
        let file = file.to_string_lossy();
        let package = file.rsplit_once('.').map_or("", |(p, _)| p);
        let package = package.split_once(':').map_or(package, |(p, _)| p);
        if names.contains(&package) {
            out.push(folder.join(&*file));
        }
    }
    Ok(out)
}

/// The packages' files and what dpkg keeps of them.
fn dpkg_files(host: &dyn Host, names: &[&str]) -> Result<Vec<PathBuf>> {
    let info = dpkg_info(host, names)?;
    let mut files = Vec::new();
    for list in info
        .iter()
        .filter(|f| f.extension() == Some(OsStr::new("list")))
    {
        files.extend(paths(&read(host, list)?));
    }
    files.extend(info);
    Ok(files)
}

/// Runs `f` while no other program changes packages: under dpkg's own lock, waited for as
/// [`super::system`] waits for it.
fn dpkg_locked<T>(host: &dyn Host, f: impl FnOnce() -> Result<T>) -> Result<T> {
    let failed = |e| LifecycleError::io(format!("lock {DPKG_LOCK}"), e);
    let file = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .open(host.path(Path::new(DPKG_LOCK)))
        .map_err(failed)?;
    let whole = libc::flock {
        l_type: libc::F_WRLCK as libc::c_short,
        l_whence: libc::SEEK_SET as libc::c_short,
        l_start: 0,
        l_len: 0,
        l_pid: 0,
    };
    let started = Instant::now();
    while let Err(e) = fcntl(&file, FcntlArg::F_SETLK(&whole)) {
        let held = matches!(e, Errno::EAGAIN | Errno::EACCES);
        if !held || started.elapsed() >= PACKAGE_WAIT {
            return Err(failed(e.into()));
        }
        std::thread::sleep(PACKAGE_POLL);
    }
    f()
}

/// A file of another package that dpkg keeps at `to` while `package` holds its place.
struct Diversion {
    from: PathBuf,
    to: PathBuf,
    package: String,
}

impl Diversion {
    fn run(&self, host: &dyn Host, verb: &str) -> Result<()> {
        let (from, to) = (self.from.to_string_lossy(), self.to.to_string_lossy());
        let argv = [
            "dpkg-divert",
            "--quiet",
            "--package",
            &self.package,
            "--divert",
            &to,
            "--no-rename",
            verb,
            &from,
        ];
        run_ok(host, &argv).map(|_| ())
    }
}

fn diversions(list: &[u8]) -> Vec<Diversion> {
    let text = String::from_utf8_lossy(list);
    let lines: Vec<&str> = text.lines().collect();
    let (each, _) = lines.as_chunks::<3>();
    each.iter()
        .map(|[from, to, package]| Diversion {
            from: from.into(),
            to: to.into(),
            package: (*package).to_owned(),
        })
        .collect()
}

/// Keeps the diversions of `names` with a copy of each file they hide, and returns where dpkg
/// keeps those files.
fn hold_diversions(host: &dyn Host, folder: &Path, names: &[&str]) -> Result<Vec<PathBuf>> {
    let list = Path::new(DPKG_DIVERSIONS);
    if !exists(host, list) {
        return Ok(Vec::new());
    }
    let mut held = diversions(&read(host, list)?);
    held.retain(|d| names.contains(&d.package.as_str()));
    let at = folder.join(DIVERSIONS);
    private_dir(host, &at)?;
    let mut text = String::new();
    for (i, d) in held.iter().enumerate() {
        let (from, to) = (d.from.display(), d.to.display());
        text.push_str(&format!("{from}\n{to}\n{}\n", d.package));
        if exists(host, &d.to) {
            place_copy(&host.path(&d.to), &host.path(&at.join(i.to_string())))
                .map_err(|e| LifecycleError::io(format!("copy {to}"), e))?;
        }
    }
    write_private(&host.path(&at.join("list")), text.as_bytes())?;
    Ok(held.into_iter().map(|d| d.to).collect())
}

/// The held diversions, each with the copy of the file it hid.
fn held_diversions(host: &dyn Host, folder: &Path) -> Result<Vec<(PathBuf, Diversion)>> {
    let at = folder.join(DIVERSIONS);
    let list = at.join("list");
    if !exists(host, &list) {
        return Ok(Vec::new());
    }
    let held = diversions(&read(host, &list)?).into_iter().enumerate();
    Ok(held.map(|(i, d)| (at.join(i.to_string()), d)).collect())
}

/// A copy of a file with its owner and mode, in its place in one step.
fn place_copy(from: &Path, to: &Path) -> std::io::Result<()> {
    let mut staged = to.as_os_str().to_owned();
    staged.push(".xpanel-inplace");
    let meta = fs::metadata(from)?;
    fs::copy(from, &staged)?;
    std::os::unix::fs::lchown(&staged, Some(meta.uid()), Some(meta.gid()))?;
    fs::set_permissions(&staged, fs::Permissions::from_mode(meta.mode() & 0o7777))?;
    fs::rename(&staged, to)
}

// --- The entries of the package database -----------------------------------------------------------

struct Entry<'a> {
    name: String,
    /// Of a Debian package; RPM's entries are matched by name alone.
    version: String,
    bytes: &'a [u8],
}

fn join<'a, 'b: 'a>(entries: impl IntoIterator<Item = &'a Entry<'b>>) -> Vec<u8> {
    entries.into_iter().flat_map(|e| e.bytes).copied().collect()
}

fn entries(packager: Packager, list: &[u8]) -> Result<Vec<Entry<'_>>> {
    let next = match packager {
        Packager::Apt => paragraph,
        Packager::Dnf => header,
    };
    let mut out = Vec::new();
    let mut rest = list;
    while !rest.is_empty() {
        let (entry, after) = next(rest).ok_or_else(unread)?;
        out.push(entry);
        rest = after;
    }
    Ok(out)
}

/// The first paragraph of dpkg's status file with the empty line that ends it.
fn paragraph(list: &[u8]) -> Option<(Entry<'_>, &[u8])> {
    let end = list.windows(2).position(|w| w == b"\n\n")? + 2;
    let (bytes, after) = list.split_at(end);
    let text = String::from_utf8_lossy(bytes);
    let field = |key: &str| {
        let line = text.lines().find_map(|l| l.strip_prefix(key));
        line.map(|v| v.trim().to_owned())
    };
    let entry = Entry {
        name: field("Package:")?,
        version: field("Version:").unwrap_or_default(),
        bytes,
    };
    Some((entry, after))
}

/// The first RPM header of an exported package database: a fixed start, the count of its index
/// entries (16 bytes each), the size of the data after them, the index and the data.
fn header(list: &[u8]) -> Option<(Entry<'_>, &[u8])> {
    const START: &[u8] = &[0x8e, 0xad, 0xe8, 0x01];
    const NAME: usize = 1000;
    let number = |at: usize| -> Option<usize> {
        let four: [u8; 4] = list.get(at..at + 4)?.try_into().ok()?;
        usize::try_from(u32::from_be_bytes(four)).ok()
    };
    if !list.starts_with(START) {
        return None;
    }
    let (count, size) = (number(8)?, number(12)?);
    let data = 16 + count * 16;
    let bytes = list.get(..data + size)?;
    let index = (0..count)
        .map(|i| 16 + i * 16)
        .find(|at| number(*at) == Some(NAME))?;
    let name = bytes.get(data + number(index + 8)?..)?;
    let name = &name[..name.iter().position(|b| *b == 0)?];
    let entry = Entry {
        name: String::from_utf8(name.to_vec()).ok()?,
        version: String::new(),
        bytes,
    };
    Some((entry, &list[data + size..]))
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::rc::Rc;

    use super::super::model::Output;
    use super::super::panels::fixture::Fixture;
    use super::*;

    const FOLDER: &str = "/var/backups/run/packages";

    fn packages(list: &[(&str, &str)]) -> Vec<(String, String)> {
        let own = |(n, v): &(&str, &str)| ((*n).to_owned(), (*v).to_owned());
        list.iter().map(own).collect()
    }

    fn text(fx: &Fixture, path: &str) -> Option<String> {
        fs::read_to_string(fx.path(Path::new(path))).ok()
    }

    /// A header as RPM exports it, with a tag before the name's.
    fn exported(name: &str) -> Vec<u8> {
        let data = [b"C\0", name.as_bytes(), b"\0"].concat();
        let mut out = vec![0x8e, 0xad, 0xe8, 0x01, 0, 0, 0, 0];
        let mut put = |n: u32| out.extend(n.to_be_bytes());
        put(2);
        put(u32::try_from(data.len()).unwrap());
        for (tag, at) in [(100, 0), (1000, 2)] {
            for n in [tag, 6, at, 1] {
                put(n);
            }
        }
        out.extend(data);
        out
    }

    fn ok(stdout: Vec<u8>) -> Output {
        Output {
            stdout,
            ..Output::default()
        }
    }

    #[test]
    fn an_rpm_package_no_repository_has_comes_back_with_its_files_and_its_entry() {
        let mut fx = Fixture::new();
        fx.file("/usr/sbin/exim", "the server")
            .file("/usr/sbin/suexec", "wrapper")
            .file("/usr/local/cpanel/cpsrvd", "the panel")
            .dir(FOLDER);
        let imported = Rc::new(RefCell::new(Vec::new()));
        let list = ["bash", "cpanel-exim", "ea-apache24"]
            .map(exported)
            .concat();
        let (db, seen) = (imported.clone(), imported.clone());
        fx.answer(
            &["rpm", "-q", "--qf", "[%{FILENAMES}\n]"],
            "/usr/sbin\n/usr/sbin/exim\n/usr/sbin/suexec\n/usr/local/cpanel/cpsrvd\n/gone\n",
        )
        .answer(
            &["rpm", "-q", "--qf", "[%{FILECAPS}\t%{FILENAMES}\n]"],
            "(none)\t/usr/sbin/exim\ncap_setuid=ep\t/usr/sbin/suexec\n",
        )
        .answer_with(&["rpm", "-q"], move |_, _| {
            let gone = db.borrow().is_empty();
            ok(if gone {
                b"package cpanel-exim is not installed\n".to_vec()
            } else {
                b"cpanel-exim\t0:4-1.x86_64\tinstalled\nea-apache24\t0:2-1.x86_64\tinstalled\n"
                    .to_vec()
            })
        })
        .answer_with(&["rpmdb", "--exportdb"], move |_, _| ok(list.clone()))
        .answer_with(&["rpmdb", "--importdb"], move |_, input| {
            seen.borrow_mut().push(input.unwrap().to_vec());
            ok(Vec::new())
        })
        .answer(&["setcap"], "")
        .answer(&["ldconfig"], "");
        let folder = Path::new(FOLDER);
        let held = packages(&[("cpanel-exim", "4"), ("ea-apache24", "2")]);
        let moved = ["/usr/local/cpanel".into()];
        hold(&fx, folder, Packager::Dnf, &held, &moved).unwrap();
        for f in [
            "/usr/sbin/exim",
            "/usr/sbin/suexec",
            "/usr/local/cpanel/cpsrvd",
        ] {
            fs::remove_file(fx.path(Path::new(f))).unwrap();
        }

        give_back(&fx, folder, "run", Packager::Dnf).unwrap();
        assert_eq!(text(&fx, "/usr/sbin/exim").as_deref(), Some("the server"));
        // The quarantine returns the panel's own folder, and `bash` never left.
        assert_eq!(text(&fx, "/usr/local/cpanel/cpsrvd"), None);
        let entries = ["cpanel-exim", "ea-apache24"].map(exported).concat();
        assert_eq!(*imported.borrow(), [entries]);
        let capable = |c: &&Vec<String>| c[0] == "setcap" && c[2].ends_with("/usr/sbin/suexec");
        assert_eq!(fx.calls().iter().filter(capable).count(), 1);

        // Run again, no entry is added twice.
        give_back(&fx, folder, "run", Packager::Dnf).unwrap();
        assert_eq!(imported.borrow().len(), 1);
    }

    #[test]
    fn a_debian_package_leaves_without_its_scripts_and_comes_back_as_it_was() {
        const INFO: &str = "/var/lib/dpkg/info/plesk-mail";
        let paragraph = |name: &str, state: &str| {
            format!("Package: {name}\nStatus: {state}\nArchitecture: amd64\nVersion: 1\n\n")
        };
        let (postfix, plesk) = (
            paragraph("postfix", "install ok installed"),
            paragraph("plesk-mail", "install ok installed"),
        );
        let mut fx = Fixture::new();
        fx.file(DPKG_STATUS, &format!("{plesk}{postfix}"))
            .file(
                DPKG_DIVERSIONS,
                "/a\n/b\n:\n/usr/sbin/sendmail\n/usr/lib/plesk/sendmail\nplesk-mail\n",
            )
            .file(
                &format!("{INFO}:amd64.list"),
                "/.\n/usr\n/usr/sbin/sendmail\n",
            )
            .file(&format!("{INFO}:amd64.prerm"), "needs the panel")
            .file("/var/lib/dpkg/info/postfix.prerm", "stays")
            .file("/usr/sbin/sendmail", "the panel's")
            .file("/usr/lib/plesk/sendmail", "Postfix's")
            .dir(FOLDER);
        let (root, status) = (fx.root_path(), fx.root_path());
        fx.answer_with(&["env"], move |args, _| {
            if args.contains(&"--configure".to_owned()) {
                return ok(Vec::new());
            }
            // The script is gone before the removal, which takes the package's file.
            let info = root.join(format!("{}:amd64.prerm", &INFO[1..]));
            assert!(args.contains(&"plesk-mail".to_owned()) && !info.exists());
            fs::remove_file(root.join("usr/sbin/sendmail")).unwrap();
            ok(Vec::new())
        })
        .answer_with(&["dpkg-query"], move |_, _| {
            let status = fs::read_to_string(status.join(&DPKG_STATUS[1..])).unwrap();
            let newer = status.contains("Version: 2");
            let version = if newer { "2" } else { "1" };
            ok(format!("plesk-mail\t{version}\tinstalled\n").into_bytes())
        })
        .answer(&["dpkg-divert"], "")
        .answer(&["ldconfig"], "");
        let folder = Path::new(FOLDER);
        let moved = ["/usr/lib/plesk".into()];
        let held = packages(&[("plesk-mail", "1")]);
        hold(&fx, folder, Packager::Apt, &held, &moved).unwrap();
        // The quarantine moves the panel's folder, and with it Postfix's own file.
        fs::remove_dir_all(fx.path(Path::new("/usr/lib/plesk"))).unwrap();
        retire(&fx, folder, Packager::Apt, &["plesk-mail".to_owned()]).unwrap();
        assert_eq!(
            text(&fx, "/usr/sbin/sendmail").as_deref(),
            Some("Postfix's")
        );
        assert!(text(&fx, "/var/lib/dpkg/info/postfix.prerm").is_some());

        // Another source's package of the same name came meanwhile, for every architecture: it goes.
        let other = paragraph("plesk-mail", "install ok installed")
            .replace("amd64", "all")
            .replace("Version: 1", "Version: 2");
        fx.file(DPKG_STATUS, &format!("{other}{postfix}"));
        for _ in 0..2 {
            give_back(&fx, folder, "run", Packager::Apt).unwrap();
            assert_eq!(
                text(&fx, "/usr/sbin/sendmail").as_deref(),
                Some("the panel's")
            );
            let script = text(&fx, &format!("{INFO}:amd64.prerm"));
            assert_eq!(script.as_deref(), Some("needs the panel"));
            assert_eq!(text(&fx, DPKG_STATUS).unwrap(), format!("{postfix}{plesk}"));
        }
        let calls = fx.calls();
        let gone = calls.iter().filter(|c| c.contains(&"--remove".to_owned()));
        let gone = gone.filter(|c| c[0] == "env").count();
        assert_eq!(gone, 1, "the other one, and not what came back");
        let verbs: Vec<String> = (calls.iter())
            .filter(|c| c[0] == "dpkg-divert")
            .map(|c| c[7..].join(" "))
            .collect();
        let (off, on) = ("--remove /usr/sbin/sendmail", "--add /usr/sbin/sendmail");
        assert_eq!(verbs, [off, on, on]);
    }

    #[test]
    fn a_damaged_package_list_is_refused() {
        let whole = exported("bash");
        assert_eq!(entries(Packager::Dnf, &whole).unwrap()[0].name, "bash");
        for bad in [&whole[..whole.len() - 1], &whole[1..], b"text".as_slice()] {
            assert!(entries(Packager::Dnf, bad).is_err());
        }
        assert!(entries(Packager::Apt, b"Package: bash\n").is_err());
        assert!(entries(Packager::Apt, b"Version: 1\n\n").is_err());
    }
}
