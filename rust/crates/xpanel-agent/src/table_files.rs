//! Which tables of a database were written since a time. MariaDB forgets the `UPDATE_TIME` of an
//! InnoDB table when it starts again and when it needs the room for other tables, so the time of
//! the table's own file answers, once all that was written is in it.

use std::os::unix::fs::MetadataExt;
use std::path::Path;

use xpanel_core::{ErrorCode, Result};
use xpanel_os::db::quote_string;

use crate::error::xpanel_err;
use crate::executor::LinuxHostExecutor;

/// The files that hold rows, one kind for each engine that keeps them in a file.
const ROWS: [&str; 5] = ["ibd", "MYD", "MAD", "CSV", "ARZ"];
/// How many tables one statement holds still while their rows go to the disk.
const AT_ONCE: usize = 200;

fn unread(what: &str) -> xpanel_core::XpanelError {
    xpanel_err(
        ErrorCode::ServiceUnavailable,
        format!("the tables of the databases could not be read: {what}"),
    )
}

/// Writes every row of `databases` to its file, so that a file tells of all writes until now.
pub(crate) async fn flush(executor: &LinuxHostExecutor, databases: &[String]) -> Result<()> {
    let names = databases
        .iter()
        .map(|name| quote_string(name))
        .collect::<Result<Vec<_>>>()?;
    if names.is_empty() {
        return Ok(());
    }
    let listed = executor
        .run_mariadb(&format!(
            "SELECT CONCAT('`', REPLACE(TABLE_SCHEMA, '`', '``'), '`.`', REPLACE(TABLE_NAME, '`', '``'), '`') \
             FROM information_schema.TABLES WHERE TABLE_SCHEMA IN ({}) \
             AND ENGINE IN ('InnoDB', 'MyISAM', 'Aria', 'CSV', 'ARCHIVE');",
            names.join(", ")
        ))
        .await?;
    let tables: Vec<&str> = listed.lines().filter(|line| !line.is_empty()).collect();
    for some in tables.chunks(AT_ONCE) {
        executor
            .run_mariadb(&format!(
                "SET SESSION lock_wait_timeout = 30;\nFLUSH TABLES {} FOR EXPORT;\nUNLOCK TABLES;",
                some.join(", ")
            ))
            .await?;
    }
    Ok(())
}

/// The tables of `databases` written after `since`, by this server's clock, as `<database>.<table>`.
pub(crate) async fn written_since(
    executor: &LinuxHostExecutor,
    databases: &[String],
    since: u64,
) -> Result<Vec<String>> {
    if databases.is_empty() {
        return Ok(Vec::new());
    }
    flush(executor, databases).await?;
    let root = executor.run_mariadb("SELECT @@datadir;").await?;
    let root = Path::new(root.trim());
    if !root.is_absolute() {
        return Err(unread("MariaDB names no folder"));
    }
    let mut written = Vec::new();
    for database in databases {
        written.extend(changed(root, database, since)?);
    }
    Ok(written)
}

fn changed(root: &Path, database: &str, since: u64) -> Result<Vec<String>> {
    let folder = folder_name(database).ok_or_else(|| unread("a name is not in plain letters"))?;
    let entries = match std::fs::read_dir(root.join(folder)) {
        Ok(entries) => entries,
        // A database that is gone holds nothing to lose.
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(unread(&e.to_string())),
    };
    let mut written = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|e| unread(&e.to_string()))?;
        let name = entry.file_name().to_string_lossy().into_owned();
        // InnoDB works on the words of a full-text index later; the table's own file has the write.
        let Some((table, kind)) = name
            .rsplit_once('.')
            .filter(|(table, _)| !table.starts_with("FTS_"))
        else {
            continue;
        };
        if !ROWS.contains(&kind) {
            continue;
        }
        let time = match entry.metadata() {
            Ok(file) => file.mtime(),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(unread(&e.to_string())),
        };
        if u64::try_from(time).is_ok_and(|time| time > since) {
            written.push(format!("{database}.{table}"));
        }
    }
    written.sort_unstable();
    Ok(written)
}

/// The folder MariaDB keeps `database` in; `None` for a name with other than ASCII characters,
/// which it writes by tables of its own.
fn folder_name(database: &str) -> Option<String> {
    database.is_ascii().then(|| {
        database
            .chars()
            .map(|c| match c {
                'a'..='z' | 'A'..='Z' | '0'..='9' | '_' => c.to_string(),
                other => format!("@{:04x}", u32::from(other)),
            })
            .collect()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_file_of_a_table_tells_whether_it_was_written() {
        let root = std::env::temp_dir().join(format!("xpanel-tables-{}", uuid::Uuid::new_v4()));
        let folder = root.join("lab@002dt_x");
        std::fs::create_dir_all(&folder).unwrap();
        for (name, time) in [
            ("posts.ibd", 300),
            ("options.ibd", 200),
            ("old.MYD", 100),
            ("log.MYD", 201),
            ("posts.frm", 300),
            ("posts.cfg", 300),
            ("FTS_0000000000000a_CONFIG.ibd", 300),
            ("db.opt", 300),
        ] {
            let file = std::fs::File::create(folder.join(name)).unwrap();
            let at = std::time::UNIX_EPOCH + std::time::Duration::from_secs(time);
            file.set_modified(at).unwrap();
        }
        let written = changed(&root, "lab-t_x", 200).unwrap();
        assert_eq!(written, ["lab-t_x.log", "lab-t_x.posts"]);
        assert!(changed(&root, "gone", 200).unwrap().is_empty());
        assert!(changed(&root, "é", 200).is_err());
        std::fs::remove_dir_all(&root).unwrap();
    }
}
