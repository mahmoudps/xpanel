//! A SQLite database that an account can change at any moment, read by root.

use std::fs::OpenOptions;
use std::io::{Error, ErrorKind, Read, Result, copy};
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::time::{Duration, Instant};

use rusqlite::config::DbConfig;
use rusqlite::limits::Limit;
use rusqlite::{Connection, ErrorCode, OpenFlags};

use crate::safe_path::open_below;

const MAX_BYTES: u64 = 256 << 20;

/// The contacts of a cPanel mailbox's webmail file: the longest vCard that is wanted, the last number had and how many
/// follow. What is asked of such a file stands here once, so that one [`webmail_contacts`] counts can be read too.
pub const WEBMAIL_CONTACTS: &str = "SELECT contact_id, name, email, firstname, surname, \
    CASE WHEN length(vcard) > ?1 THEN '' ELSE vcard END, length(vcard) > ?1 \
    FROM contacts WHERE del = 0 AND contact_id > ?2 ORDER BY contact_id LIMIT ?3";
pub const WEBMAIL_GROUPS: &str =
    "SELECT contactgroup_id, name FROM contactgroups WHERE del = 0 ORDER BY 1 LIMIT 10000";
/// The groups of the contacts from one number to another, and how many rows of them.
pub const WEBMAIL_MEMBERS: &str = "SELECT contact_id, contactgroup_id FROM contactgroupmembers \
    WHERE contact_id BETWEEN ?1 AND ?2 LIMIT ?3";
pub const WEBMAIL_IDENTITIES: &str = "SELECT identity_id, standard, name, organization, email, \"reply-to\", bcc, \
    html_signature, signature FROM identities WHERE del = 0 ORDER BY standard DESC, identity_id LIMIT 1000";
/// More than the numbers of one webmail file: SQLite gives them out one by one.
pub const WEBMAIL_NUMBERS: u64 = 1 << 40;

/// Opens for reading the database `file` below `home`, of at most 256 MB, that `uid` owns. It runs nothing of its own,
/// and every question to it ends `most` after now.
///
/// SQLite takes a path only, and looks up again by name what `/proc/self/fd/3` leads to. So the file that was opened
/// and checked is copied into `private`, a folder where no account can change a name, and the copy has no name left
/// when this returns. A file with a journal that is not empty is refused: without the journal it lacks changes or is
/// half written, and a journal can name other files, which SQLite would remove as root.
///
/// The kind of an error says whose fault it is, here and in [`webmail_contacts`]: `NotFound` where there is no such
/// file, `InvalidData` where the account's file is the reason, and any other where this server is.
pub fn open(
    home: &Path,
    file: &Path,
    uid: u32,
    private: &Path,
    most: Duration,
) -> Result<Connection> {
    let (source, meta) = open_below(home, file, uid).map_err(whose)?;
    if meta.len() > MAX_BYTES {
        return Err(ErrorKind::InvalidData.into());
    }
    for journal in ["-wal", "-journal"] {
        let mut beside = home.join(file).into_os_string();
        beside.push(journal);
        if std::fs::symlink_metadata(beside).is_ok_and(|m| m.len() > 0) {
            return Err(ErrorKind::InvalidData.into());
        }
    }
    let at = private.join(format!(".xpanel-database-{}", uuid::Uuid::new_v4()));
    let mut to = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&at)
        .map_err(Error::other)?;
    let opened = copy(&mut source.take(MAX_BYTES), &mut to).and_then(|_| read_only(&at, most));
    std::fs::remove_file(&at).map_err(Error::other)?;
    opened
}

/// The error of [`open_below`] with the kind that [`open`] promises.
pub(crate) fn whose(e: Error) -> Error {
    match (e.kind(), e.raw_os_error()) {
        (ErrorKind::PermissionDenied, None)
        | (_, Some(libc::ELOOP | libc::ENOTDIR | libc::ENXIO | libc::EXDEV)) => {
            Error::new(ErrorKind::InvalidData, e)
        }
        _ => e,
    }
}

fn read_only(at: &Path, most: Duration) -> Result<Connection> {
    let named = at.to_str().ok_or(ErrorKind::InvalidFilename)?;
    let named = (named.replace('%', "%25").replace('?', "%3f")).replace('#', "%23");
    let open = || -> rusqlite::Result<Connection> {
        let mut db = Connection::open_with_flags(
            format!("file:{named}?immutable=1"),
            OpenFlags::SQLITE_OPEN_READ_ONLY
                | OpenFlags::SQLITE_OPEN_NO_MUTEX
                | OpenFlags::SQLITE_OPEN_URI,
        )?;
        db.set_db_config(DbConfig::SQLITE_DBCONFIG_DEFENSIVE, true)?;
        db.set_db_config(DbConfig::SQLITE_DBCONFIG_TRUSTED_SCHEMA, false)?;
        db.set_limit(Limit::SQLITE_LIMIT_LENGTH, 16 << 20)?;
        let started = Instant::now();
        db.progress_handler(10_000, Some(move || started.elapsed() > most))?;
        Ok(db)
    };
    open().map_err(fault)
}

/// The error of a question to a database of [`open`], which is a private copy here: what the disk or the memory refuses
/// is this server's fault, and the rest is the file's.
pub fn fault(e: rusqlite::Error) -> Error {
    use ErrorCode::{CannotOpen, DiskFull, OutOfMemory, PermissionDenied, SystemIoFailure};
    match e.sqlite_error_code() {
        Some(CannotOpen | DiskFull | OutOfMemory | PermissionDenied | SystemIoFailure) => {
            Error::other(e)
        }
        _ => Error::new(ErrorKind::InvalidData, e),
    }
}

/// How many contacts a cPanel mailbox's webmail file holds, once every row that its reader asks for could be read.
pub fn webmail_contacts(db: &Connection) -> Result<u64> {
    let count = || -> rusqlite::Result<Option<u64>> {
        // A view in the place of a table could give another answer each time.
        let tables = "SELECT COUNT(*) FROM sqlite_schema WHERE type = 'table' \
            AND name IN ('contacts', 'contactgroups', 'contactgroupmembers', 'identities')";
        if db.query_row(tables, (), |r| r.get::<_, i64>(0))? != 4 {
            return Ok(None);
        }
        let (mut n, mut last) = (0, 0);
        let mut asked = db.prepare(WEBMAIL_CONTACTS)?;
        let mut rows = asked.query((i64::MAX, 0, i64::MAX))?;
        while let Some(r) = rows.next()? {
            let id: i64 = r.get(0)?;
            if id <= last || id >= WEBMAIL_NUMBERS as i64 {
                return Ok(None);
            }
            (n, last) = (n + 1, id);
        }
        let mut asked = db.prepare(WEBMAIL_MEMBERS)?;
        let mut rows = asked.query((0, i64::MAX, i64::MAX))?;
        while rows.next()?.is_some() {}
        for sql in [WEBMAIL_GROUPS, WEBMAIL_IDENTITIES] {
            let mut asked = db.prepare(sql)?;
            let mut rows = asked.query(())?;
            while rows.next()?.is_some() {}
        }
        Ok(Some(n))
    };
    count()
        .map_err(fault)?
        .ok_or_else(|| ErrorKind::InvalidData.into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::MetadataExt;

    #[test]
    fn only_a_plain_database_of_the_account_is_read_and_every_question_ends() {
        let dir = crate::test_dir::TestDir::new("xpanel-account-database");
        // A name that a URI would read as another one.
        let (home, private) = (dir.join("home"), dir.join("a%40b?c#d"));
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&private).unwrap();
        let uid = std::fs::metadata(&home).unwrap().uid();
        let most = Duration::from_millis(100);
        let read = |name: &str| open(&home, Path::new(name), uid, &private, most);
        let kind = |name: &str| read(name).map(|_| ()).unwrap_err().kind();
        let made = |name: &str, sql: &str| {
            let db = Connection::open(home.join(name)).unwrap();
            db.execute_batch(sql).unwrap();
        };
        let count =
            |db: &Connection| db.query_row("SELECT COUNT(*) FROM t", (), |r| r.get::<_, i64>(0));

        made(
            "own.db",
            "CREATE TABLE t (x); INSERT INTO t VALUES (1), (2);",
        );
        let db = read("own.db").unwrap();
        // What its owner does with the file from here on changes nothing.
        std::fs::write(home.join("own.db"), "gone").unwrap();
        assert_eq!(count(&db).unwrap(), 2);
        assert!(db.execute("INSERT INTO t VALUES (3)", ()).is_err());

        made(
            "endless.db",
            "CREATE VIEW t AS WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n) SELECT i FROM n;",
        );
        assert!(count(&read("endless.db").unwrap()).is_err());

        for journal in ["-wal", "-journal"] {
            made("busy.db", "CREATE TABLE IF NOT EXISTS t (x);");
            let beside = home.join(format!("busy.db{journal}"));
            std::fs::write(&beside, "").unwrap();
            assert_eq!(count(&read("busy.db").unwrap()).unwrap(), 0);
            std::fs::write(&beside, "change").unwrap();
            assert_eq!(kind("busy.db"), ErrorKind::InvalidData);
            std::fs::remove_file(&beside).unwrap();
        }

        assert_eq!(kind("none.db"), ErrorKind::NotFound);
        let large = std::fs::File::create(home.join("large.db")).unwrap();
        large.set_len(MAX_BYTES + 1).unwrap();
        assert_eq!(kind("large.db"), ErrorKind::InvalidData);
        assert_eq!(std::fs::read_dir(&private).unwrap().count(), 0);
        // Without a place for the copy it is this server that cannot read.
        let nowhere = dir.join("nowhere");
        let own = open(&home, Path::new("busy.db"), uid, &nowhere, most).map(|_| ());
        assert_eq!(own.unwrap_err().kind(), ErrorKind::Other);
    }

    #[test]
    fn a_webmail_file_has_a_number_only_when_all_its_rows_can_be_read() {
        let dir = crate::test_dir::TestDir::new("xpanel-webmail-count");
        let uid = std::fs::metadata(&*dir).unwrap().uid();
        let file = dir.join("info.rcube.db");
        let count = || {
            let most = Duration::from_secs(5);
            open(&dir, Path::new("info.rcube.db"), uid, &dir, most)
                .and_then(|db| webmail_contacts(&db))
                .map_err(|e| e.kind())
        };
        let tables = "CREATE TABLE contactgroups (contactgroup_id, del, name);
            CREATE TABLE contactgroupmembers (contactgroup_id, contact_id);
            CREATE TABLE identities (identity_id, del, standard, name, organization, email, \"reply-to\", bcc, signature, html_signature);";
        let columns = "contact_id, del, name, email, firstname, surname, vcard";
        let made = |contacts: &str| {
            let _ = std::fs::remove_file(&file);
            let db = Connection::open(&file).unwrap();
            db.execute_batch(&format!("{tables} {contacts}")).unwrap();
        };
        made(&format!(
            "CREATE TABLE contacts ({columns}); INSERT INTO contacts VALUES \
             (1, 0, 'a', 'b', 'c', 'd', hex(zeroblob(200000))), (3, 0, '', '', '', '', ''), (4, 1, '', '', '', '', '');"
        ));
        assert_eq!(count(), Ok(2), "a deleted one does not count");
        // Damage in the middle of a long vCard, which a plain COUNT(*) does not see.
        let mut bytes = std::fs::read(&file).unwrap();
        bytes[100_000..300_000].fill(0xff);
        std::fs::write(&file, bytes).unwrap();
        assert_eq!(count(), Err(ErrorKind::InvalidData));

        let row = |id: &str| format!("({id}, 0, '', '', '', '', '')");
        let table = |rows: &str| {
            format!("CREATE TABLE contacts ({columns}); INSERT INTO contacts VALUES {rows}")
        };
        for planted in [
            format!(
                "CREATE VIEW contacts ({columns}) AS VALUES {}",
                row("random() & 7")
            ),
            table(&format!("{}, {}", row("1"), row("1"))),
            table(&row("'x'")),
            table(&row("1 << 50")),
            "CREATE TABLE contacts (contact_id, del); INSERT INTO contacts VALUES (1, 0)"
                .to_owned(),
        ] {
            made(&planted);
            assert_eq!(count(), Err(ErrorKind::InvalidData), "{planted}");
        }
    }
}
