//! What shows that the mail and the databases of an account arrived: each mailbox as Dovecot opens
//! it against the messages on the disk or in the store it came from, and each database against the
//! tables of its dump. The files are compared one by one before (`tar --compare`), which covers the
//! messages on the disk too.

use std::io::BufRead;

use super::*;

fn check(kind: &str, subject: &str, state: &str, source: Option<u64>, here: Option<u64>) -> Value {
    json!({ "kind": kind, "subject": subject, "state": state, "source": source, "here": here })
}

/// The tables a dump creates, and whether it was written to its end.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct Dump {
    pub(super) tables: u64,
    pub(super) complete: bool,
}

/// Reads the dump by its lines: a line break inside a value is written `\n`.
pub(super) fn read_dump(mut dump: impl BufRead) -> std::io::Result<Dump> {
    const TABLE: &[u8] = b"CREATE TABLE ";
    const END: &[u8] = b"-- Dump completed";
    let mut out = Dump::default();
    let mut names = BTreeSet::new();
    let mut line = Vec::new();
    while dump.read_until(b'\n', &mut line)? > 0 {
        if let Some(rest) = line.strip_prefix(TABLE) {
            let rest = rest.strip_prefix(b"IF NOT EXISTS ").unwrap_or(rest);
            let name = rest.split(|b| *b == b'(').next().unwrap_or(rest);
            names.insert(name.trim_ascii().to_vec());
        }
        if !line.trim_ascii().is_empty() {
            out.complete = line.starts_with(END);
        }
        line.clear();
    }
    out.tables = names.len() as u64;
    Ok(out)
}

/// `here` is the number of tables the database holds. A dump that does not say it is whole was
/// loaded without an error, which alone does not prove it.
fn judge_database(name: &str, dump: &Dump, here: Option<u64>) -> Value {
    let state = match here {
        Some(n) if n < dump.tables => "failed",
        Some(_) if dump.complete => "passed",
        _ => "unverified",
    };
    check("database", name, state, Some(dump.tables), here)
}

/// Mail may arrive between the two counts, so more messages than files is no loss.
fn judge_mailbox(address: &str, files: Option<u64>, served: Option<u64>) -> Value {
    let state = match (files, served) {
        (Some(f), Some(s)) if s >= f => "passed",
        (Some(_), Some(_)) => "failed",
        _ => "unverified",
    };
    check("mailbox", address, state, files, served)
}

/// Checks one database after its dump was loaded.
pub(super) async fn database(
    executor: &LinuxHostExecutor,
    dump: &Path,
    target: &str,
) -> Result<Value> {
    let path = dump.to_owned();
    let read = tokio::task::spawn_blocking(move || {
        read_dump(std::io::BufReader::with_capacity(
            1 << 20,
            std::fs::File::open(path)?,
        ))
    })
    .await
    .map_err(|_| xpanel_err(ErrorCode::ServiceUnavailable, "the dump reader stopped"))?
    .map_err(io_err)?;
    let sql = format!(
        "SELECT COUNT(*) FROM information_schema.TABLES WHERE TABLE_TYPE = 'BASE TABLE' AND TABLE_SCHEMA = {};",
        xpanel_os::db::quote_string(target)?
    );
    let here = executor
        .run_mariadb(&sql)
        .await
        .ok()
        .and_then(|out| out.trim().parse().ok());
    Ok(judge_database(target, &read, here))
}

/// Checks each mailbox of the account.
pub(super) async fn mailboxes(
    executor: &LinuxHostExecutor,
    store: &crate::state_store::FileDesiredStateStore,
    account: &AccountRecord,
) -> Result<Vec<Value>> {
    let acc = &account.account;
    let mut out = Vec::new();
    for user in store.list_service_users(&acc.id)? {
        let Some((local, domain)) = user.login.split_once('@').filter(|_| user.services.email)
        else {
            continue;
        };
        crate::job_progress::item(Some(&user.login));
        let folder = format!("{}/mail/{domain}/{local}", acc.home);
        let mut files = 0;
        let found = executor
            .run_command_lines_as(
                &owned(&[
                    "/usr/bin/find",
                    &folder,
                    "-type",
                    "f",
                    "!",
                    "-name",
                    ".*",
                    "(",
                    "-path",
                    "*/cur/*",
                    "-o",
                    "-path",
                    "*/new/*",
                    ")",
                    "-printf",
                    ".\\n",
                ]),
                Some(&acc.username),
                &mut |_| files += 1,
            )
            .await;
        // A mailbox that never had mail has no folder yet.
        let files = match found {
            Ok(out) if out.ok => Some(files),
            _ if !Path::new(&folder).exists() => Some(0),
            _ => None,
        };
        let store = format!("{}/{}", acc.home, mail_store::folder(domain, local));
        let store = Path::new(&store).is_dir().then_some(store);
        let mut wanted = files;
        let mut refusal = None;
        if let Some(store) = &store {
            match mail_store::read_into(executor, &user.login, store).await {
                Ok(held) => wanted = Some(held.max(files.unwrap_or_default())),
                Err(e) => refusal = Some(e.message),
            }
        }
        let served = crate::mail_messages::count(executor, &user.login)
            .await
            .ok();
        let mut row = judge_mailbox(&user.login, wanted, served);
        if let Some(refusal) = refusal {
            row["state"] = json!("failed");
            row["source"] = Value::Null;
            row["detail"] = json!(refusal);
        }
        if let Some(store) = store {
            row["store"] = json!(store);
        }
        out.push(row);
    }
    crate::job_progress::item(None);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_dump_names_its_tables_and_its_end() {
        let whole = b"-- MariaDB dump\nCREATE TABLE `a` (\n  `n` int\n);\nINSERT INTO `a` VALUES ('CREATE TABLE \\nCREATE TABLE `x` (');\n/*!50001 CREATE TABLE `v` (\n  `n` tinyint NOT NULL\n) */;\nCREATE TABLE IF NOT EXISTS `b` (\n  `n` int\n);\n\n-- Dump completed on 2026-12-21 10:28:51\n";
        let read = read_dump(&whole[..]).unwrap();
        assert_eq!(
            read,
            Dump {
                tables: 2,
                complete: true
            }
        );
        assert_eq!(judge_database("s", &read, Some(2))["state"], "passed");
        assert_eq!(judge_database("s", &read, Some(1))["state"], "failed");
        assert_eq!(judge_database("s", &read, None)["state"], "unverified");
        // A dump that ends early is never called whole.
        let cut = read_dump(&whole[..60]).unwrap();
        assert!(!cut.complete);
        assert_eq!(judge_database("s", &cut, Some(9))["state"], "unverified");
    }

    #[test]
    fn a_mailbox_passes_only_with_every_message() {
        assert_eq!(
            judge_mailbox("a@a.test", Some(3), Some(3))["state"],
            "passed"
        );
        assert_eq!(
            judge_mailbox("a@a.test", Some(3), Some(4))["state"],
            "passed"
        );
        assert_eq!(
            judge_mailbox("a@a.test", Some(3), Some(0))["state"],
            "failed"
        );
        assert_eq!(
            judge_mailbox("a@a.test", Some(3), None)["state"],
            "unverified"
        );
    }
}
