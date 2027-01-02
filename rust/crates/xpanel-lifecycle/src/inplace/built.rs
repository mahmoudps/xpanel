//! The data folder of a database server the old panel built itself (aaPanel, DirectAdmin): a
//! MariaDB package of the same series takes it over by a rename, and a return renames it back. Data
//! on another disk stay there, mounted into the place of the system's MariaDB. They are never
//! copied, and never moved while a server runs on them.

use std::collections::BTreeMap;
use std::fs;
use std::io::{ErrorKind, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::Duration;

use super::mariadb;
use super::model::{BuiltDatabase, Host, OsFacts};
use super::panels::stack::upstream_version;
use super::system::{
    MYSQL_DATA, Packager, exists, programs_below, replace_file, run_input, run_ok, set_aside,
    write_public,
};
use crate::error::{LifecycleError, Result};
use crate::safe_path;

/// Shows the data of another disk in [`MYSQL_DATA`], also after a restart. While it is there, the
/// run holds them.
const MOUNT: &str = "var-lib-mysql.mount";
const MOUNT_FILE: &str = "/etc/systemd/system/var-lib-mysql.mount";

const OFFER_TRIES: u32 = 40;
const OFFER_POLL: Duration = Duration::from_secs(if cfg!(test) { 0 } else { 30 });

/// The old server's settings its data and the sites depend on: read before xPanel's
/// (`90-xpanel-mysql.cnf`), and after or beside the package's own, which name none of them.
pub(super) fn settings_file(packager: Packager) -> &'static str {
    match packager {
        Packager::Apt => "/etc/mysql/mariadb.conf.d/80-previous-server.cnf",
        Packager::Dnf => "/etc/my.cnf.d/80-previous-server.cnf",
    }
}

/// The plan reserves this name. A retry can reuse the same contents without opening a
/// pre-existing file for writing or changing its permissions.
fn write_settings(host: &dyn Host, packager: Packager, text: &str) -> Result<()> {
    let path = Path::new(settings_file(packager));
    let real = host.path(path);
    let context = || format!("write {}", path.display());
    let parent = path.parent().expect("settings folder");
    if parent.ancestors().any(|dir| host.path(dir).is_symlink()) {
        return Err(LifecycleError::prerequisite(
            "INPLACE_DATABASE_SETTINGS",
            format!("a symbolic link leads to {}", parent.display()),
        ));
    }
    let missing = !host.path(parent).exists();
    let (dir, entry) =
        safe_path::entry(&real, true).map_err(|e| LifecycleError::io(context(), e))?;
    if missing {
        fs::set_permissions(safe_path::at(&dir), fs::Permissions::from_mode(0o755))
            .map_err(|e| LifecycleError::io(context(), e))?;
    }
    let mut file = match fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(entry)
    {
        Ok(file) => file,
        Err(e)
            if e.kind() == ErrorKind::AlreadyExists
                && safe_path::read(&real, text.len() as u64 + 1)
                    .is_ok_and(|bytes| bytes == text.as_bytes()) =>
        {
            return Ok(());
        }
        Err(e) => return Err(LifecycleError::io(context(), e)),
    };
    file.write_all(text.as_bytes())
        .and_then(|_| file.set_permissions(fs::Permissions::from_mode(0o644)))
        .and_then(|_| file.sync_all())
        .map_err(|e| LifecycleError::io(context(), e))
}

/// The server program of the packages: Debian's and MariaDB's own, and Enterprise Linux's; then
/// the names both gave it before MariaDB 10.5.
const SERVER_PROGRAMS: [&str; 4] = [
    "/usr/sbin/mariadbd",
    "/usr/libexec/mariadbd",
    "/usr/libexec/mysqld",
    "/usr/sbin/mysqld",
];

/// The one this server has.
pub(super) fn server_program(host: &dyn Host) -> &'static str {
    let mut programs = SERVER_PROGRAMS.into_iter();
    programs
        .find(|p| exists(host, Path::new(p)))
        .unwrap_or(SERVER_PROGRAMS[0])
}

/// Who offers the package that takes a panel's own server's place.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    System,
    /// MariaDB's own repository ([`mariadb`]).
    Vendor,
}

/// `10.11` of `10.11.19-MariaDB-log`.
pub fn series(version: &str) -> String {
    version.splitn(3, '.').take(2).collect::<Vec<_>>().join(".")
}

/// Where a MariaDB of the old server's series comes from: a newer one changes its tables for good,
/// and an older one does not open them. None where no source has one, and for a server that is no
/// MariaDB.
pub fn source(host: &dyn Host, os: &OsFacts, built: &BuiltDatabase) -> Result<Option<Source>> {
    if !built.version.contains("MariaDB") {
        return Ok(None);
    }
    let wanted = series(&built.version);
    let offered = Packager::of(&os.id)?.offered(host, "mariadb-server")?;
    if offered.is_some_and(|v| series(&upstream_version(&v)) == wanted) {
        return Ok(Some(Source::System));
    }
    Ok(mariadb::offers(host, os, &wanted)?.then_some(Source::Vendor))
}

/// The packages that keep a MariaDB of its own repository out: its `MariaDB-common` takes the place
/// of Enterprise Linux's `mysql-common`, and the libraries of MySQL need that one in their own version.
pub fn in_the_way(host: &dyn Host, packager: Packager) -> Result<Vec<String>> {
    match packager {
        Packager::Apt => Ok(Vec::new()),
        Packager::Dnf => packager.removal_takes(host, &["mysql-common".to_owned()]),
    }
}

/// Adds the package source of the server that takes the data, where the server has none that offers
/// its series.
pub fn offer(host: &dyn Host, os: &OsFacts, built: &BuiltDatabase) -> Result<()> {
    match source(host, os, built)? {
        Some(Source::System) => Ok(()),
        Some(Source::Vendor) => mariadb::add(host, os, &series(&built.version)),
        None => Err(LifecycleError::attention(
            "INPLACE_DATABASE_SERIES",
            format!(
                "no source offers a MariaDB of the series of {} any more",
                built.version
            ),
        )),
    }
}

/// As [`offer`] while the old panel still serves: a repository that does not answer is asked again
/// for as long as the installer asks for its packages there.
pub fn offer_ahead(host: &dyn Host, os: &OsFacts, built: &BuiltDatabase) -> Result<()> {
    let mut left = OFFER_TRIES;
    loop {
        left -= 1;
        match offer(host, os, built) {
            Err(e) if e.code() == mariadb::SILENT && left > 0 => std::thread::sleep(OFFER_POLL),
            done => return done,
        }
    }
}

/// Prepares the install of the server that takes the data, whose source [`offer`] added: on
/// Enterprise Linux the server itself, running. xPanel's installer starts one there only when it
/// finds no data; a Debian package starts its own.
pub fn prepare(host: &dyn Host, os: &OsFacts) -> Result<()> {
    if Packager::of(&os.id)? == Packager::Dnf {
        // The package manager takes `MariaDB-server` for this name where that one is offered.
        Packager::Dnf.install(host, "mariadb-server")?;
        run_ok(host, &["systemctl", "daemon-reload"])?;
        run_ok(host, &["systemctl", "enable", "--now", "mariadb.service"])?;
    }
    Ok(())
}

/// The settings the data depend on (without the first two the system's MariaDB does not start on
/// them), and those the sites' code notices.
const NEEDED: [&str; 6] = [
    "innodb_data_file_path",
    "innodb_page_size",
    "lower_case_table_names",
    "character_set_server",
    "collation_server",
    "sql_mode",
];
/// Those that xPanel keeps as a setting of its own, not the file here.
const DEFAULTS: [&str; 3] = ["character_set_server", "collation_server", "sql_mode"];
/// Those that count only where the old server's settings file gave them.
const CHOSEN: [&str; 16] = [
    "default_storage_engine",
    "event_scheduler",
    "explicit_defaults_for_timestamp",
    "ft_min_word_len",
    "group_concat_max_len",
    "innodb_flush_log_at_trx_commit",
    "innodb_ft_min_token_size",
    "innodb_lock_wait_timeout",
    "innodb_log_file_size",
    "interactive_timeout",
    "max_connections",
    "query_cache_type",
    "table_definition_cache",
    "table_open_cache",
    "thread_cache_size",
    "wait_timeout",
];
const MIB: u64 = 1024 * 1024;
/// `90-xpanel.cnf` sets this one to 256M for every server.
const PACKET: &str = "max_allowed_packet";
/// The memory all connections share, the largest part first.
const SHARED: [&str; 3] = [
    "innodb_buffer_pool_size",
    "key_buffer_size",
    "query_cache_size",
];

/// The most a memory setting outside [`SHARED`] may have where the shared ones have `room`.
fn most(name: &str, room: u64) -> Option<u64> {
    match name {
        "innodb_log_buffer_size"
        | "max_heap_table_size"
        | "myisam_sort_buffer_size"
        | "tmp_table_size" => Some(room / 16 / MIB * MIB),
        // Each connection has its own.
        "join_buffer_size" | "read_buffer_size" | "read_rnd_buffer_size" | "sort_buffer_size" => {
            Some(room / 128 / MIB * MIB)
        }
        PACKET => Some(256 * MIB),
        _ => None,
    }
}

/// Asks the old server for what [`settings`] reads: name, origin and value of each setting its
/// file gave it, and of each its data need.
pub fn settings_query() -> String {
    let needed = NEEDED.map(|n| format!("'{}'", n.to_ascii_uppercase()));
    format!(
        "SELECT VARIABLE_NAME, GLOBAL_VALUE_ORIGIN, GLOBAL_VALUE FROM information_schema.SYSTEM_VARIABLES WHERE GLOBAL_VALUE_ORIGIN = 'CONFIG' OR VARIABLE_NAME IN ({})",
        needed.join(", ")
    )
}

/// What the system's MariaDB takes over, what of it asked for too much memory (with the old
/// value), and the names of what stays behind. The shared memory gets at most a quarter of the
/// server's `memory`, as xPanel's own setting gives it: the other panel ran no mail or name server.
pub fn settings(
    rows: &[Vec<String>],
    memory: u64,
) -> (
    BTreeMap<String, String>,
    BTreeMap<String, String>,
    Vec<String>,
) {
    let room = (memory / 4).max(128 * MIB);
    let (mut taken, mut limited, mut left) = (BTreeMap::new(), BTreeMap::new(), Vec::new());
    for row in rows {
        let [name, origin, rest @ ..] = &row[..] else {
            continue;
        };
        let name = name.to_ascii_lowercase();
        // An empty mode is a mode: `sql_mode=`.
        let value = rest.first().cloned().unwrap_or_default();
        let known = |names: &[&str]| names.contains(&name.as_str());
        let number = value.parse::<u64>().ok();
        let plain = |c: char| c.is_ascii_alphanumeric() || "_-:,.".contains(c);
        let sized = known(&SHARED) || most(&name, room).is_some();
        let wanted =
            known(&NEEDED) || origin == "CONFIG" && (known(&CHOSEN) || sized && number.is_some());
        if wanted && value.chars().all(plain) {
            if let (Some(most), Some(asked)) = (most(&name, room), number)
                && asked > most
            {
                limited.insert(name.clone(), value);
                taken.insert(name, most.to_string());
            } else if name == PACKET {
                left.push(format!("{name} (256M here)"));
            } else {
                taken.insert(name, value);
            }
            continue;
        }
        // A path or an address is the old server's own.
        if origin == "CONFIG" && !value.contains('/') && name != "port" {
            left.push(name);
        }
    }
    let of = |taken: &BTreeMap<String, String>, name: &str| {
        taken.get(name).and_then(|v| v.parse::<u64>().ok())
    };
    let asked: u64 = SHARED.iter().filter_map(|n| of(&taken, n)).sum();
    for name in SHARED.iter().filter(|_| asked > room) {
        if let Some(own) = of(&taken, name).filter(|own| *own > 0) {
            let part = (u128::from(own) * u128::from(room) / u128::from(asked)) as u64;
            let part = (part / MIB * MIB).max(MIB);
            limited.extend(
                taken
                    .insert((*name).to_owned(), part.to_string())
                    .map(|old| ((*name).to_owned(), old)),
            );
        }
    }
    left.sort();
    (taken, limited, left)
}

/// The plan's sentence on the settings.
pub fn settings_kept(built: &BuiltDatabase) -> String {
    let shown = |value: &str| match value.parse::<u64>() {
        Ok(n) if n >= MIB && n % MIB == 0 => format!("{}M", n / MIB),
        _ => value.to_owned(),
    };
    let list = |items: Vec<String>| {
        if items.is_empty() {
            "none".to_owned()
        } else {
            items.join(", ")
        }
    };
    let kept = built
        .settings
        .iter()
        .filter(|(name, _)| !built.limited.contains_key(*name));
    format!(
        "the new database server keeps these settings of the old one: {}; less memory than before, to leave room for xPanel: {}; not taken over: {}",
        list(
            kept.map(|(name, value)| format!("{name} = {}", shown(value)))
                .collect()
        ),
        list(
            built
                .limited
                .iter()
                .map(|(name, old)| {
                    let now = built.settings.get(name).map_or("", String::as_str);
                    format!("{name} {} instead of {}", shown(now), shown(old))
                })
                .collect()
        ),
        list(built.left.clone()),
    )
}

fn holds_data(host: &dyn Host, folder: &Path) -> bool {
    let system = host.path(&folder.join("mysql"));
    fs::symlink_metadata(system).is_ok_and(|m| m.is_dir())
}

/// Whether the old server cannot start on its data yet: they are not in its place, or a server of
/// the packages, whose place it is too, still runs on them.
pub(super) fn waits(host: &dyn Host, from: &Path, to: &Path) -> Result<bool> {
    let system = SERVER_PROGRAMS.map(PathBuf::from);
    Ok(!holds_data(host, from)
        || exists(host, Path::new(MOUNT_FILE))
        || (from == to && !programs_below(host, &system)?.is_empty()))
}

/// Mounts the data folder `from` of another disk at `to`. MariaDB does not start without it: on an
/// empty folder it would answer with no database at all.
fn mount(host: &dyn Host, from: &Path, to: &Path) -> Result<()> {
    if !holds_data(host, from) {
        return Err(lost(from, to));
    }
    let real = host.path(to);
    fs::create_dir_all(&real).map_err(LifecycleError::io_with(format!("make {}", to.display())))?;
    let unit = format!(
        "[Unit]\nDescription=The database server's data on their own disk\n\n[Mount]\nWhat={}\nWhere={}\nType=none\nOptions=bind\n\n[Install]\nWantedBy=local-fs.target\nRequiredBy=mariadb.service\n",
        from.display().to_string().replace('%', "%%"),
        to.display()
    );
    write_public(host, MOUNT_FILE, &unit)?;
    run_ok(host, &["systemctl", "daemon-reload"])?;
    run_ok(host, &["systemctl", "enable", "--now", MOUNT])?;
    if holds_data(host, to) {
        Ok(())
    } else {
        Err(lost(from, to))
    }
}

/// Undoes [`mount`]; run again, it does what is left.
fn unmount(host: &dyn Host, to: &Path) -> Result<()> {
    run_ok(host, &["systemctl", "disable", "--now", MOUNT])?;
    // A package's purge would empty the folder with the data in it.
    if holds_data(host, to) {
        return Err(LifecycleError::attention(
            "INPLACE_DATABASE_RUNS",
            format!(
                "the data are still mounted at {}: end what uses them there and run again",
                to.display()
            ),
        ));
    }
    match fs::remove_dir(host.path(to)) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
            return Err(LifecycleError::io(format!("remove {}", to.display()), e));
        }
        _ => {}
    }
    let file = Path::new(MOUNT_FILE);
    fs::remove_file(host.path(file))
        .map_err(LifecycleError::io_with(format!("remove {MOUNT_FILE}")))?;
    run_ok(host, &["systemctl", "daemon-reload"]).map(|_| ())
}

/// Debian's package marks the data as its own, and its purge removes what is marked.
fn unmark(host: &dyn Host, data: &Path) -> Result<()> {
    for entry in fs::read_dir(host.path(data))
        .into_iter()
        .flatten()
        .flatten()
    {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with("debian-") && name.ends_with(".flag") {
            fs::remove_file(entry.path())
                .map_err(LifecycleError::io_with(format!("remove {name}")))?;
        }
    }
    Ok(())
}

fn runs(host: &dyn Host, programs: &[PathBuf]) -> Result<()> {
    match programs_below(host, programs)?.first() {
        None => Ok(()),
        Some(pid) => Err(LifecycleError::attention(
            "INPLACE_DATABASE_RUNS",
            format!(
                "a database server still runs on the data (process {pid}); stop it and run again"
            ),
        )),
    }
}

/// Renames the old server's data folder into the place of the system's MariaDB, where it may lie
/// already, or mounts it there from its own disk, and writes the settings that server needs to start on it. Run again, it does what is
/// left.
pub fn take(
    host: &dyn Host,
    packager: Packager,
    built: &BuiltDatabase,
    quarantine: &Path,
) -> Result<()> {
    let moved = quarantine.join(built.base.strip_prefix("/").unwrap_or(&built.base));
    runs(host, &[built.base.clone(), moved])?;
    let to = Path::new(MYSQL_DATA);
    if built.own_disk {
        mount(host, &built.data, to)?;
    } else if holds_data(host, &built.data) {
        rename(host, &built.data, to)?;
    } else if !holds_data(host, to) {
        return Err(lost(&built.data, to));
    }
    // DirectAdmin's unit makes this link at each start; no other server can make its socket there.
    let socket = host.path(&to.join("mysql.sock"));
    match fs::remove_file(&socket) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
            return Err(LifecycleError::io(
                format!("remove {}", socket.display()),
                e,
            ));
        }
        _ => {}
    }
    let mut text =
        String::from("# The settings of the database server this one took over.\n[mysqld]\n");
    for (name, value) in &built.settings {
        if DEFAULTS.contains(&name.as_str()) {
            continue;
        }
        text.push_str(&format!("{name} = {value}\n"));
    }
    write_settings(host, packager, &text)?;
    match packager {
        Packager::Apt => Ok(()),
        Packager::Dnf => read_settings_folder(host),
    }
}

/// Has `/etc/my.cnf` name the folder of [`settings_file`]. The package's own does; one the old panel
/// wrote may not.
fn read_settings_folder(host: &dyn Host) -> Result<()> {
    let file = Path::new("/etc/my.cnf");
    let text = match fs::read_to_string(host.path(file)) {
        Ok(text) => text,
        // The package lays its own.
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(LifecycleError::io("read /etc/my.cnf".to_owned(), e)),
    };
    let include = "!includedir /etc/my.cnf.d";
    if text.lines().any(|l| l.trim_start().starts_with(include)) {
        return Ok(());
    }
    replace_file(host, file, format!("{}\n\n{include}\n", text.trim_end()))
}

/// Tells Debian's packages to leave the data where they are when they are purged, whatever an
/// administrator once answered them. An RPM package leaves them there anyway, on a server that may
/// have debconf too.
fn keep_on_purge(host: &dyn Host, packager: Packager) -> Result<()> {
    if packager != Packager::Apt || !exists(host, Path::new("/usr/bin/debconf-set-selections")) {
        return Ok(());
    }
    let answers: String = (packager.records(host)?.into_iter())
        .map(|(name, _)| name)
        // `mariadb-server`, and `mariadb-server-10.6` where the package still names its series.
        .filter(|n| n.starts_with("mariadb-server"))
        .map(|n| format!("{n} {n}/postrm_remove_databases boolean false\n"))
        .collect();
    if answers.is_empty() {
        return Ok(());
    }
    run_input(host, &["debconf-set-selections"], answers.as_bytes()).map(|_| ())
}

/// Renames the data folder back from `to` to `from`, once the system's MariaDB stands, or ends its
/// mount at `to`. Run again, it does what is left. Data that never moved stay where they are.
pub fn give_back(
    host: &dyn Host,
    packager: Packager,
    run: &str,
    from: &Path,
    to: &Path,
) -> Result<()> {
    if from == to {
        runs(host, &SERVER_PROGRAMS.map(PathBuf::from))?;
        return keep_on_purge(host, packager);
    }
    if exists(host, Path::new(MOUNT_FILE)) {
        runs(host, &SERVER_PROGRAMS.map(PathBuf::from))?;
        unmark(host, from)?;
        return unmount(host, to);
    }
    if holds_data(host, from) {
        return Ok(());
    }
    if !holds_data(host, to) {
        return Err(lost(from, to));
    }
    runs(host, &SERVER_PROGRAMS.map(PathBuf::from))?;
    unmark(host, to)?;
    if exists(host, from) {
        set_aside(host, run, from)?;
    }
    rename(host, to, from)
}

fn rename(host: &dyn Host, from: &Path, to: &Path) -> Result<()> {
    safe_path::entry(&host.path(from), false)
        .and_then(|(_from_dir, old)| {
            let (_to_dir, new) = safe_path::entry(&host.path(to), false)?;
            fs::rename(old, new)
        })
        .map_err(LifecycleError::io_with(format!(
            "move {} to {}",
            from.display(),
            to.display()
        )))
}

fn lost(from: &Path, to: &Path) -> LifecycleError {
    LifecycleError::attention(
        "INPLACE_DATABASE_LOST",
        format!(
            "neither {} nor {} holds the database server's data",
            from.display(),
            to.display()
        ),
    )
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::rc::Rc;

    use super::*;
    use crate::inplace::model::Output;
    use crate::inplace::panels::fixture::Fixture;

    const DATA: &str = "/www/server/data";

    fn built() -> BuiltDatabase {
        BuiltDatabase {
            version: "10.11.10-MariaDB".into(),
            base: "/www/server/mysql".into(),
            data: DATA.into(),
            own_disk: false,
            socket: "/tmp/mysql.sock".into(),
            settings: [
                ("sql_mode", ""),
                ("innodb_data_file_path", "ibdata1:10M:autoextend"),
            ]
            .map(|(k, v)| (k.to_owned(), v.to_owned()))
            .into(),
            limited: BTreeMap::new(),
            left: Vec::new(),
        }
    }

    #[test]
    fn memory_settings_come_along_as_far_as_this_server_has_room() {
        let rows: Vec<Vec<String>> = [
            (
                "INNODB_DATA_FILE_PATH",
                "COMPILE-TIME",
                "ibdata1:10M:autoextend",
            ),
            // A connection that names no character set writes its letters in this one.
            ("CHARACTER_SET_SERVER", "COMPILE-TIME", "latin1"),
            ("COLLATION_SERVER", "COMPILE-TIME", "latin1_swedish_ci"),
            ("SQL_MODE", "CONFIG", ""),
            ("INNODB_BUFFER_POOL_SIZE", "CONFIG", "4294967296"),
            ("KEY_BUFFER_SIZE", "CONFIG", "1073741824"),
            ("QUERY_CACHE_SIZE", "CONFIG", "0"),
            ("TMP_TABLE_SIZE", "CONFIG", "67108864"),
            ("SORT_BUFFER_SIZE", "CONFIG", "1048576"),
            ("MAX_ALLOWED_PACKET", "CONFIG", "1073741824"),
            ("WAIT_TIMEOUT", "CONFIG", "120"),
            ("NET_BUFFER_LENGTH", "CONFIG", "4096"),
            ("DATADIR", "CONFIG", "/www/server/data"),
            ("PORT", "CONFIG", "3306"),
        ]
        .map(|(name, origin, value)| [name, origin, value].map(str::to_owned).to_vec())
        .into();
        let mut of = built();
        // 8 GiB: 2 GiB for the shared memory, which asked for 5.
        (of.settings, of.limited, of.left) = settings(&rows, 8192 * MIB);
        assert_eq!(
            settings_kept(&of),
            "the new database server keeps these settings of the old one: character_set_server = latin1, \
             collation_server = latin1_swedish_ci, innodb_data_file_path = ibdata1:10M:autoextend, \
             query_cache_size = 0, sort_buffer_size = 1M, sql_mode = , tmp_table_size = 64M, wait_timeout = 120; \
             less memory than before, to leave room for xPanel: innodb_buffer_pool_size 1638M instead of 4096M, \
             key_buffer_size 409M instead of 1024M, max_allowed_packet 256M instead of 1024M; \
             not taken over: net_buffer_length"
        );
        // 32 GiB have room for all of it.
        let (taken, limited, _) = settings(&rows, 32 * 1024 * MIB);
        assert_eq!(taken["innodb_buffer_pool_size"], "4294967296");
        assert_eq!(limited.keys().collect::<Vec<_>>(), ["max_allowed_packet"]);
        // xPanel's own value stands where the old one was smaller.
        let small = ["MAX_ALLOWED_PACKET", "CONFIG", "67108864"].map(str::to_owned);
        let (taken, _, left) = settings(&[small.to_vec()], 8192 * MIB);
        assert!(taken.is_empty());
        assert_eq!(left, ["max_allowed_packet (256M here)"]);
        // An odd size of memory still gives whole MiB.
        let (taken, ..) = settings(&rows, 2972 * MIB);
        assert_eq!(taken["tmp_table_size"], (46 * MIB).to_string());
    }

    #[test]
    fn previous_settings_never_overwrite_another_file_or_follow_a_link() {
        for packager in [Packager::Apt, Packager::Dnf] {
            let fx = Fixture::new();
            let name = settings_file(packager);
            fx.file(name, "administrator");
            let path = fx.path(Path::new(name));
            fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
            assert!(write_settings(&fx, packager, "new").is_err());
            assert_eq!(fs::read_to_string(&path).unwrap(), "administrator");
            let target = fx.path(Path::new("/other"));
            fs::rename(&path, &target).unwrap();
            std::os::unix::fs::symlink(&target, &path).unwrap();
            for text in ["new", "administrator"] {
                assert!(write_settings(&fx, packager, text).is_err());
            }
            assert_eq!(fs::read_to_string(&target).unwrap(), "administrator");
            assert_eq!(
                fs::metadata(&target).unwrap().permissions().mode() & 0o777,
                0o600
            );
            fs::remove_file(&target).unwrap();
            assert!(write_settings(&fx, packager, "new").is_err());
            assert!(!target.exists());
        }
    }

    #[test]
    fn the_data_folder_goes_there_and_back_by_name() {
        let q = Path::new("/var/lib/xpanel-inplace/quarantine/r1");
        let fx = Fixture::new();
        fx.file("/www/server/data/mysql/db.frm", "rows")
            .dir("/var/lib")
            .dir("/proc");
        let inode = |p: &str| {
            use std::os::unix::fs::MetadataExt;
            fs::metadata(fx.path(Path::new(p))).map(|m| m.ino()).ok()
        };
        let before = inode(DATA);
        let link = fx.path(Path::new("/www/server/data/mysql.sock"));
        std::os::unix::fs::symlink("/run/mysql/mysql.sock", link).expect("link");
        for _ in 0..2 {
            take(&fx, Packager::Apt, &built(), q).expect("take, also a second time");
        }
        assert!(fs::symlink_metadata(fx.path(Path::new("/var/lib/mysql/mysql.sock"))).is_err());
        assert_eq!((inode(DATA), inode(MYSQL_DATA)), (None, before));
        assert_eq!(
            fs::read_to_string(fx.path(Path::new(settings_file(Packager::Apt)))).expect("settings"),
            "# The settings of the database server this one took over.\n[mysqld]\ninnodb_data_file_path = ibdata1:10M:autoextend\n"
        );
        fx.file("/var/lib/mysql/debian-10.11.flag", "");
        for _ in 0..2 {
            give_back(
                &fx,
                Packager::Apt,
                "r1",
                Path::new(DATA),
                Path::new(MYSQL_DATA),
            )
            .expect("give back");
        }
        assert_eq!((inode(DATA), inode(MYSQL_DATA)), (before, None));
        assert!(!exists(
            &fx,
            Path::new("/www/server/data/debian-10.11.flag")
        ));

        fs::remove_dir_all(fx.path(Path::new(DATA))).expect("remove");
        let e = take(&fx, Packager::Apt, &built(), q).expect_err("no data anywhere");
        assert!(e.to_string().contains("neither"), "{e}");
    }

    #[test]
    fn data_on_another_disk_stay_there_and_are_mounted_until_the_return() {
        let mut fx = Fixture::new();
        fx.file("/www/server/data/mysql/db.frm", "rows")
            .dir("/var/lib/mysql")
            .dir("/proc");
        let place = |p: &str| fx.path(Path::new(p));
        let (data, there, held) = (place(DATA), place(MYSQL_DATA), Rc::new(Cell::new(false)));
        let busy = held.clone();
        // A link does here what the mount does there.
        fx.answer_with(&["systemctl"], move |call, _| {
            match call[1].as_str() {
                "enable" if there.is_dir() && !there.is_symlink() => {
                    fs::remove_dir(&there).expect("an empty folder");
                    std::os::unix::fs::symlink(&data, &there).expect("link");
                }
                "disable" if there.is_symlink() && !busy.get() => {
                    fs::remove_file(&there).expect("unlink");
                    fs::create_dir(&there).expect("folder");
                }
                _ => {}
            }
            Output::default()
        });
        let (from, to) = (Path::new(DATA), Path::new(MYSQL_DATA));
        let own = BuiltDatabase {
            own_disk: true,
            ..built()
        };
        for _ in 0..2 {
            take(&fx, Packager::Apt, &own, Path::new("/q")).expect("take, also a second time");
        }
        assert!(holds_data(&fx, from) && holds_data(&fx, to));
        let unit = fs::read_to_string(fx.path(Path::new(MOUNT_FILE))).expect("unit");
        assert!(unit.contains("\nWhat=/www/server/data\nWhere=/var/lib/mysql\n"));
        assert!(unit.contains("\nRequiredBy=mariadb.service\n"), "{unit}");
        assert!(waits(&fx, from, to).expect("still mounted"));

        fx.file("/www/server/data/debian-10.11.flag", "");
        held.set(true);
        let e = give_back(&fx, Packager::Apt, "r1", from, to).expect_err("in use");
        assert!(e.to_string().contains("still mounted"), "{e}");
        assert!(waits(&fx, from, to).expect("still mounted"));
        held.set(false);
        for _ in 0..2 {
            give_back(&fx, Packager::Apt, "r1", from, to).expect("give back");
        }
        assert!(!waits(&fx, from, to).expect("in its place"));
        assert!(exists(&fx, Path::new("/www/server/data/mysql/db.frm")));
        for gone in [MOUNT_FILE, MYSQL_DATA, "/www/server/data/debian-10.11.flag"] {
            assert!(!exists(&fx, Path::new(gone)), "{gone}");
        }
        fs::remove_dir_all(fx.path(from)).expect("remove");
        take(&fx, Packager::Apt, &own, Path::new("/q")).expect_err("no data on that disk");
    }

    #[test]
    fn nothing_moves_below_a_server_that_runs() {
        let fx = Fixture::new();
        fx.file("/www/server/data/mysql/db.frm", "")
            .dir("/var/lib")
            .dir("/proc/7");
        let exe = fx.path(Path::new("/proc/7/exe"));
        std::os::unix::fs::symlink("/www/server/mysql/bin/mariadbd", exe).expect("exe");
        let e = take(&fx, Packager::Apt, &built(), Path::new("/q")).expect_err("it runs");
        assert!(e.to_string().contains("process 7"), "{e}");
        assert!(exists(&fx, Path::new(DATA)));
    }

    fn system(id: &str, version: &str) -> OsFacts {
        OsFacts {
            id: id.to_owned(),
            version_id: version.to_owned(),
            supported: true,
            container: None,
        }
    }

    /// Answers the package tool with 10.5.29 and MariaDB's repository with curl's `status`.
    fn offers(status: i32) -> Fixture {
        let mut fx = Fixture::new();
        fx.answer(&["dnf", "-q"], "10.5.29\n")
            .answer(&["rpm", "-qf"], "AlmaLinux\n")
            .answer_with(&["curl"], move |_, _| Output {
                status,
                stdout: Vec::new(),
                stderr: Vec::new(),
            })
            .answer(&["dnf", "-y"], "")
            .answer(&["systemctl"], "");
        fx
    }

    fn of(version: &str) -> BuiltDatabase {
        BuiltDatabase {
            version: version.into(),
            data: MYSQL_DATA.into(),
            ..built()
        }
    }

    #[test]
    fn the_system_is_asked_first_and_then_mariadbs_own_repository() {
        let os = system("almalinux", "9.4");
        let from = |fx: &Fixture, version: &str| source(fx, &os, &of(version)).expect("an answer");
        assert_eq!(
            from(&offers(6), "10.5.29-MariaDB-log"),
            Some(Source::System),
            "the repository is not asked"
        );
        assert_eq!(from(&offers(0), "10.6.21-MariaDB"), Some(Source::Vendor));
        assert_eq!(from(&offers(22), "10.6.21-MariaDB"), None);
        assert_eq!(from(&offers(0), "8.4.3"), None, "not a MariaDB");
    }

    #[test]
    fn enterprise_linux_gets_the_server_running_before_the_installer_comes() {
        let (fx, os) = (offers(0), system("almalinux", "9.4"));
        offer(&fx, &os, &of("10.6.21-MariaDB")).expect("a source");
        assert!(exists(&fx, Path::new("/etc/yum.repos.d/mariadb.repo")));
        assert!(
            !fx.calls().iter().any(|c| c.contains(&"install".to_owned())),
            "the old server still runs"
        );
        prepare(&fx, &os).expect("prepared");
        let calls: Vec<String> = fx.calls().iter().map(|c| c.join(" ")).collect();
        let at = |text: &str| calls.iter().position(|c| c.contains(text));
        assert!(
            at("install mariadb-server").is_some()
                && at("install mariadb-server") < at("enable --now mariadb.service"),
            "{calls:?}"
        );
        assert!(offer(&offers(22), &os, &of("10.6.21-MariaDB")).is_err());
    }

    #[test]
    fn a_silent_repository_is_asked_again_before_the_stop_and_a_no_is_taken() {
        let os = system("almalinux", "9.4");
        let asked = |answer: fn(usize) -> i32| {
            let tries = Rc::new(Cell::new(0));
            let count = tries.clone();
            let mut fx = Fixture::new();
            fx.answer(&["dnf", "-q"], "10.5.29\n")
                .answer(&["rpm", "-qf"], "AlmaLinux\n")
                .answer_with(&["curl"], move |_, _| {
                    count.set(count.get() + 1);
                    Output {
                        status: answer(count.get()),
                        ..Output::default()
                    }
                });
            let done = offer_ahead(&fx, &os, &of("10.6.21-MariaDB"));
            (done.map_err(|e| e.code().to_owned()), tries.get())
        };
        assert_eq!(asked(|n| if n < 3 { 6 } else { 0 }), (Ok(()), 3));
        assert_eq!(
            asked(|_| 22),
            (Err("INPLACE_DATABASE_SERIES".to_owned()), 1)
        );
        let (silent, tries) = asked(|_| 28);
        assert_eq!((silent, tries), (Err(mariadb::SILENT.to_owned()), 40));
    }

    #[test]
    fn data_that_lie_in_the_systems_place_stay_there_both_ways() {
        let mut fx = Fixture::new();
        fx.answer(&["debconf-set-selections"], "");
        fx.answer(
            &["dpkg-query"],
            "ii \tmariadb-server\nii \tmariadb-client\n",
        );
        fx.file("/var/lib/mysql/mysql/db.frm", "rows")
            .file("/usr/bin/debconf-set-selections", "")
            .file("/etc/my.cnf", "[mysqld]\nport=3306\n")
            .dir("/proc");
        let (data, q) = (Path::new(MYSQL_DATA), Path::new("/q"));
        for _ in 0..2 {
            take(&fx, Packager::Dnf, &of("10.6.21-MariaDB"), q).expect("take");
        }
        assert!(exists(&fx, Path::new(settings_file(Packager::Dnf))));
        assert_eq!(server_program(&fx), "/usr/sbin/mariadbd");
        for program in ["/usr/libexec/mysqld", "/usr/libexec/mariadbd"] {
            fx.file(program, "");
            assert_eq!(server_program(&fx), program);
        }
        assert_eq!(
            fs::read_to_string(fx.path(Path::new("/etc/my.cnf"))).expect("settings"),
            "[mysqld]\nport=3306\n\n!includedir /etc/my.cnf.d\n"
        );
        let answered = || fx.calls().iter().any(|c| c[0] == "debconf-set-selections");
        for (packager, asked) in [(Packager::Dnf, false), (Packager::Apt, true)] {
            give_back(&fx, packager, "r1", data, data).expect("give back");
            assert!(exists(&fx, Path::new("/var/lib/mysql/mysql/db.frm")));
            assert_eq!(answered(), asked, "{:?}", fx.calls());
        }
        assert!(!waits(&fx, data, data).expect("nothing runs"));
        fx.dir("/proc/7");
        let exe = fx.path(Path::new("/proc/7/exe"));
        std::os::unix::fs::symlink("/usr/sbin/mariadbd", exe).expect("exe");
        assert!(waits(&fx, data, data).expect("it runs"));
        give_back(&fx, Packager::Dnf, "r1", data, data).expect_err("it runs");
    }
}
