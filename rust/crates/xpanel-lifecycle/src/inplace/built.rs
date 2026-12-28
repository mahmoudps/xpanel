//! The data folder of a database server the old panel built itself (aaPanel): the system's MariaDB
//! takes it over by a rename, and a return renames it back. The data are never copied, and never
//! moved while a server runs on them.

use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use super::model::{BuiltDatabase, Host};
use super::system::{MYSQL_DATA, exists, programs_below, set_aside, write_private};
use crate::error::{LifecycleError, Result};
use crate::safe_path;

/// The old server's settings its data and the sites depend on: read after the distribution's own
/// (`50-server.cnf`) and before xPanel's (`90-xpanel.cnf`).
pub const SETTINGS_FILE: &str = "/etc/mysql/mariadb.conf.d/80-previous-server.cnf";
/// The server program of the system's MariaDB.
pub(super) const SERVER_PROGRAM: &str = "/usr/sbin/mariadbd";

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
        // `90-xpanel.cnf` sets this one for every server.
        "max_allowed_packet" => Some(256 * MIB),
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

pub(super) fn holds_data(host: &dyn Host, folder: &Path) -> bool {
    let system = host.path(&folder.join("mysql"));
    fs::symlink_metadata(system).is_ok_and(|m| m.is_dir())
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

/// Renames the old server's data folder into the place of the system's MariaDB and writes the
/// settings that server needs to start on it. Run again, it does what is left.
pub fn take(host: &dyn Host, built: &BuiltDatabase, quarantine: &Path) -> Result<()> {
    let moved = quarantine.join(built.base.strip_prefix("/").unwrap_or(&built.base));
    runs(host, &[built.base.clone(), moved])?;
    let to = Path::new(MYSQL_DATA);
    if holds_data(host, &built.data) {
        rename(host, &built.data, to)?;
    } else if !holds_data(host, to) {
        return Err(lost(&built.data, to));
    }
    let mut text =
        String::from("# The settings of the database server this one took over.\n[mysqld]\n");
    for (name, value) in &built.settings {
        if DEFAULTS.contains(&name.as_str()) {
            continue;
        }
        text.push_str(&format!("{name} = {value}\n"));
    }
    let file = host.path(Path::new(SETTINGS_FILE));
    let folder = file.parent().unwrap_or(&file);
    fs::create_dir_all(folder).map_err(LifecycleError::io_with(format!(
        "make {}",
        folder.display()
    )))?;
    write_private(&file, text.as_bytes())?;
    fs::set_permissions(&file, fs::Permissions::from_mode(0o644))
        .map_err(LifecycleError::io_with(format!("write {SETTINGS_FILE}")))
}

/// Renames the data folder back from `to` to `from`, once the system's MariaDB stands. Run again,
/// it does what is left.
pub fn give_back(host: &dyn Host, run: &str, from: &Path, to: &Path) -> Result<()> {
    if holds_data(host, from) {
        return Ok(());
    }
    if !holds_data(host, to) {
        return Err(lost(from, to));
    }
    runs(host, &[PathBuf::from(SERVER_PROGRAM)])?;
    // Debian's package marks the data as its own, and its purge removes what is marked.
    for entry in fs::read_dir(host.path(to)).into_iter().flatten().flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with("debian-") && name.ends_with(".flag") {
            fs::remove_file(entry.path())
                .map_err(LifecycleError::io_with(format!("remove {name}")))?;
        }
    }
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
    use super::*;
    use crate::inplace::panels::fixture::Fixture;

    const DATA: &str = "/www/server/data";

    fn built() -> BuiltDatabase {
        BuiltDatabase {
            version: "10.11.10-MariaDB".into(),
            base: "/www/server/mysql".into(),
            data: DATA.into(),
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
        // An odd size of memory still gives whole MiB.
        let (taken, ..) = settings(&rows, 2972 * MIB);
        assert_eq!(taken["tmp_table_size"], (46 * MIB).to_string());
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
        for _ in 0..2 {
            take(&fx, &built(), q).expect("take, also a second time");
        }
        assert_eq!((inode(DATA), inode(MYSQL_DATA)), (None, before));
        assert_eq!(
            fs::read_to_string(fx.path(Path::new(SETTINGS_FILE))).expect("settings"),
            "# The settings of the database server this one took over.\n[mysqld]\ninnodb_data_file_path = ibdata1:10M:autoextend\n"
        );
        fx.file("/var/lib/mysql/debian-10.11.flag", "");
        for _ in 0..2 {
            give_back(&fx, "r1", Path::new(DATA), Path::new(MYSQL_DATA)).expect("give back");
        }
        assert_eq!((inode(DATA), inode(MYSQL_DATA)), (before, None));
        assert!(!exists(
            &fx,
            Path::new("/www/server/data/debian-10.11.flag")
        ));

        fs::remove_dir_all(fx.path(Path::new(DATA))).expect("remove");
        let e = take(&fx, &built(), q).expect_err("no data anywhere");
        assert!(e.to_string().contains("neither"), "{e}");
    }

    #[test]
    fn nothing_moves_below_a_server_that_runs() {
        let fx = Fixture::new();
        fx.file("/www/server/data/mysql/db.frm", "")
            .dir("/var/lib")
            .dir("/proc/7");
        let exe = fx.path(Path::new("/proc/7/exe"));
        std::os::unix::fs::symlink("/www/server/mysql/bin/mariadbd", exe).expect("exe");
        let e = take(&fx, &built(), Path::new("/q")).expect_err("it runs");
        assert!(e.to_string().contains("process 7"), "{e}");
        assert!(exists(&fx, Path::new(DATA)));
    }
}
