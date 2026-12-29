//! What shows that the mail and the databases of an account arrived: each mailbox as Dovecot opens
//! it against the messages on the disk or in the store it came from, and each database against the
//! tables and rows of its dump. The files are compared one by one before (`tar --compare`), which
//! covers the messages on the disk too.

use std::collections::{BTreeMap, HashMap};
use std::io::BufRead;

use flate2::read::MultiGzDecoder;

use super::*;

fn check(kind: &str, subject: &str, state: &str, source: Option<u64>, here: Option<u64>) -> Value {
    json!({ "kind": kind, "subject": subject, "state": state, "source": source, "here": here })
}

/// A table by its name; PostgreSQL's comes after its schema.
type Table = (Option<String>, String);

/// The tables a dump creates with the rows it writes into each, and whether it was written to its
/// end.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Dump {
    tables: BTreeMap<Table, u64>,
    complete: bool,
}

/// The name `text` begins with, bare or in quotes, and what follows it.
fn name(text: &[u8]) -> Option<(String, &[u8])> {
    let quote = *text.first()?;
    if !matches!(quote, b'`' | b'"') {
        let end = text
            .iter()
            .position(|b| !(b.is_ascii_alphanumeric() || matches!(b, b'_' | b'$') || *b >= 0x80))
            .unwrap_or(text.len());
        let bare = String::from_utf8(text[..end].to_vec()).ok()?;
        return (end > 0).then_some((bare, &text[end..]));
    }
    let mut out = Vec::new();
    let mut at = 1;
    loop {
        let b = *text.get(at)?;
        at += 1;
        if b == quote {
            if text.get(at) != Some(&quote) {
                return Some((String::from_utf8(out).ok()?, &text[at..]));
            }
            at += 1;
        }
        out.push(b);
    }
}

/// The table `text` begins with, and what follows it.
fn table(text: &[u8]) -> Option<(Table, &[u8])> {
    let (first, rest) = name(text)?;
    match rest.strip_prefix(b".") {
        Some(rest) => name(rest).map(|(second, rest)| ((Some(first), second), rest)),
        None => Some(((None, first), rest)),
    }
}

/// The rows of one `INSERT`, which may go over many lines: the groups in parentheses after its
/// `VALUES`, outside every quoted text.
#[derive(Default)]
struct Insert {
    rows: u64,
    values: bool,
    depth: u32,
    quote: Option<u8>,
    escaped: bool,
}

impl Insert {
    /// Whether the statement ends in `text`.
    fn feed(&mut self, text: &[u8]) -> bool {
        for &b in text {
            if let Some(quote) = self.quote {
                if self.escaped {
                    self.escaped = false;
                } else if b == b'\\' && quote == b'\'' {
                    self.escaped = true;
                } else if b == quote {
                    self.quote = None;
                }
                continue;
            }
            match b {
                b'\'' | b'"' | b'`' => self.quote = Some(b),
                b'(' => {
                    self.rows += u64::from(self.values && self.depth == 0);
                    self.depth += 1;
                }
                b')' => self.depth = self.depth.saturating_sub(1),
                b'V' if self.depth == 0 => self.values = true,
                b';' if self.depth == 0 => return true,
                _ => {}
            }
        }
        false
    }
}

/// What the lines being read belong to.
enum Within {
    Nothing,
    Insert(Table, Insert),
    /// PostgreSQL's `COPY`: a row a line, to a line of `\.`.
    Copy(Table),
}

/// Reads a dump of MariaDB, MySQL or PostgreSQL by its lines: a line break inside a value is
/// written `\n`.
pub(crate) fn read_dump(mut dump: impl BufRead) -> std::io::Result<Dump> {
    let mut out = Dump::default();
    let mut within = Within::Nothing;
    let mut line = Vec::new();
    while dump.read_until(b'\n', &mut line)? > 0 {
        within = match within {
            Within::Copy(_) if line.trim_ascii_end() == b"\\." => Within::Nothing,
            Within::Copy(table) => {
                *out.tables.entry(table.clone()).or_default() += 1;
                Within::Copy(table)
            }
            Within::Insert(table, mut insert) => {
                if insert.feed(&line) {
                    *out.tables.entry(table).or_default() += insert.rows;
                    Within::Nothing
                } else {
                    Within::Insert(table, insert)
                }
            }
            Within::Nothing => {
                out.complete = match line.trim_ascii() {
                    // PostgreSQL ends with a line of its own after the words, and newer ones with
                    // the end of their restricted mode.
                    [] | b"--" => out.complete,
                    text if text.starts_with(b"\\unrestrict ") => out.complete,
                    text => {
                        text.starts_with(b"-- Dump completed")
                            || text == b"-- PostgreSQL database dump complete"
                    }
                };
                statement(&line, &mut out)
            }
        };
        line.clear();
    }
    Ok(out)
}

/// Reads the first line of a statement.
fn statement(line: &[u8], out: &mut Dump) -> Within {
    if let Some(rest) = line.strip_prefix(b"CREATE TABLE ") {
        let rest = rest.strip_prefix(b"IF NOT EXISTS ").unwrap_or(rest);
        if let Some((table, _)) = table(rest) {
            out.tables.entry(table).or_default();
        }
    } else if let Some((table, rest)) = line.strip_prefix(b"INSERT INTO ").and_then(table) {
        let mut insert = Insert::default();
        if !insert.feed(rest) {
            return Within::Insert(table, insert);
        }
        *out.tables.entry(table).or_default() += insert.rows;
    } else if let Some((table, _)) = line
        .strip_prefix(b"COPY ")
        .filter(|rest| rest.trim_ascii_end().ends_with(b" FROM stdin;"))
        .and_then(table)
    {
        return Within::Copy(table);
    }
    Within::Nothing
}

/// Judges database `subject` by its dump and what it holds here: each table with its rows. A dump
/// that does not say it is whole was loaded without an error, which alone does not prove it.
fn judge_database(subject: &str, dump: &Dump, here: Option<&BTreeMap<Table, u64>>) -> Value {
    let short = here.and_then(|here| {
        dump.tables
            .iter()
            .find(|(table, rows)| here.get(table).is_some_and(|n| n < rows))
            .map(|(table, rows)| (table, rows, here[table]))
    });
    let state = match here {
        Some(here) if dump.tables.keys().any(|t| !here.contains_key(t)) => "failed",
        Some(_) if short.is_some() => "failed",
        Some(_) if dump.complete => "passed",
        _ => "unverified",
    };
    let mut row = check(
        "database",
        subject,
        state,
        Some(dump.tables.len() as u64),
        here.map(|here| here.len() as u64),
    );
    if let Some(((_, name), rows, n)) = short {
        let name = names::shown(name);
        row["detail"] = json!(format!("{name} holds {n} rows of {rows}"));
    }
    row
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

/// Each table database `target` holds, with its rows. Names go as hexadecimal digits: one may
/// hold a tab or a line break.
async fn tables_here(
    executor: &LinuxHostExecutor,
    account: &AccountRecord,
    postgresql: bool,
    target: &str,
) -> Result<BTreeMap<Table, u64>> {
    let run = async |sql: &str| {
        if postgresql {
            let connect = format!("\\connect {}\n", crate::postgres::ident(target));
            crate::postgres::psql(executor, &format!("{connect}{sql}")).await
        } else {
            executor.run_mariadb(sql).await
        }
    };
    let listed = if postgresql {
        run("SELECT encode(convert_to(schemaname, 'UTF8'), 'hex'), encode(convert_to(tablename, 'UTF8'), 'hex') \
             FROM pg_catalog.pg_tables WHERE schemaname !~ '^pg_' AND schemaname <> 'information_schema';")
        .await?
    } else {
        run(&format!(
            "SELECT '', HEX(TABLE_NAME) FROM information_schema.TABLES \
             WHERE TABLE_TYPE NOT IN ('VIEW', 'SEQUENCE') AND TABLE_SCHEMA = {};",
            xpanel_os::db::quote_string(target)?
        ))
        .await?
    };
    let unread = || {
        xpanel_err(
            ErrorCode::ServiceUnavailable,
            "the table listing is unreadable",
        )
    };
    let text = |hex: &str| {
        hex::decode(hex)
            .ok()
            .and_then(|bytes| String::from_utf8(bytes).ok())
            .ok_or_else(unread)
    };
    let mut tables = Vec::new();
    let mut sql = String::new();
    for line in listed.lines().filter(|l| !l.is_empty()) {
        let (schema, name) = line.split_once('\t').ok_or_else(unread)?;
        let name = text(name)?;
        let (schema, at) = if postgresql {
            let schema = text(schema)?;
            let at = [&schema, &name]
                .map(|n| crate::postgres::ident(n))
                .join(".");
            (Some(schema), at)
        } else {
            let at = [target, &name].map(xpanel_os::db::quote_ident);
            let [db, name] = at;
            (None, format!("{}.{}", db?, name?))
        };
        sql.push_str(&format!("SELECT COUNT(*) FROM {at};\n"));
        tables.push((schema, name));
    }
    if tables.is_empty() {
        return Ok(BTreeMap::new());
    }
    // The account can change a table between the two reads, so the rows are read with its rights.
    // A policy that hides rows is an error here, not a smaller count.
    let counted = if postgresql {
        let sql = format!("SET row_security = off;\n{sql}");
        crate::postgres::query_as_account(executor, account, target, &sql).await?
    } else {
        run(&sql).await?
    };
    let counts: Vec<u64> = counted
        .lines()
        .filter_map(|l| l.trim().parse().ok())
        .collect();
    if counts.len() != tables.len() {
        return Err(unread());
    }
    Ok(tables.into_iter().zip(counts).collect())
}

/// Checks database `target` right after `dump` was loaded into it.
pub(crate) async fn database(
    executor: &LinuxHostExecutor,
    account: &AccountRecord,
    engine: &str,
    dump: &Dump,
    target: &str,
) -> Value {
    let here = tables_here(executor, account, engine == "postgresql", target).await;
    judge_database(target, dump, here.ok().as_ref())
}

/// Reads the dump at `path`.
pub(super) async fn read_dump_file(path: &Path) -> Result<Dump> {
    let path = path.to_owned();
    tokio::task::spawn_blocking(move || {
        read_dump(std::io::BufReader::with_capacity(
            1 << 20,
            std::fs::File::open(path)?,
        ))
    })
    .await
    .map_err(|_| xpanel_err(ErrorCode::ServiceUnavailable, "the dump reader stopped"))?
    .map_err(io_err)
}

/// Reads the dumps that `members` of the gzip tar at `archive` name, in one pass.
pub(crate) async fn read_archived_dumps(
    archive: &Path,
    members: Vec<String>,
) -> Result<HashMap<String, Dump>> {
    let archive = archive.to_owned();
    tokio::task::spawn_blocking(move || {
        let mut out = HashMap::new();
        if members.is_empty() {
            return Ok(out);
        }
        let file = std::fs::File::open(archive)?;
        let mut archive = tar::Archive::new(MultiGzDecoder::new(file));
        for entry in archive.entries()? {
            let entry = entry?;
            let path = entry.path_bytes().into_owned();
            let path = path.strip_prefix(b"./").unwrap_or(&path);
            if let Some(member) = members.iter().find(|m| m.as_bytes() == path) {
                let dump = read_dump(std::io::BufReader::with_capacity(1 << 20, entry))?;
                out.insert(member.clone(), dump);
                if out.len() == members.len() {
                    break;
                }
            }
        }
        Ok(out)
    })
    .await
    .map_err(|_| xpanel_err(ErrorCode::ServiceUnavailable, "the dump reader stopped"))?
    .map_err(io_err)
}

/// Checks the mailboxes `logins` of the account.
pub(crate) async fn mailboxes(
    executor: &LinuxHostExecutor,
    account: &AccountRecord,
    logins: &[String],
) -> Result<Vec<Value>> {
    let acc = &account.account;
    let mut out = Vec::new();
    for login in logins {
        let Some((local, domain)) = login.split_once('@') else {
            continue;
        };
        crate::job_progress::item(Some(login));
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
            match mail_store::read_into(executor, login, store).await {
                Ok(held) => wanted = Some(held.max(files.unwrap_or_default())),
                Err(e) => refusal = Some(e.message),
            }
        }
        let served = crate::mail_messages::count(executor, login).await.ok();
        let mut row = judge_mailbox(login, wanted, served);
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

    fn tables(dump: &Dump) -> Vec<(&str, u64)> {
        dump.tables
            .iter()
            .map(|((_, name), n)| (name.as_str(), *n))
            .collect()
    }

    fn here(rows: &[(&str, u64)]) -> BTreeMap<Table, u64> {
        rows.iter()
            .map(|(t, n)| ((None, (*t).to_owned()), *n))
            .collect()
    }

    #[test]
    fn a_dump_names_its_tables_with_their_rows_and_its_end() {
        let whole = b"-- MariaDB dump\nCREATE TABLE `a` (\n  `n` int\n);\nINSERT INTO `a` VALUES ('CREATE TABLE \\nCREATE TABLE `x` ('),('it\\'s; (one)'),(NULL);\nINSERT INTO `a` VALUES\n(1,'),('),\n(2,'\\\\');\n/*!50001 CREATE TABLE `v` (\n  `n` tinyint NOT NULL\n) */;\nCREATE TABLE IF NOT EXISTS `b``c` (\n  `n` int\n);\nINSERT INTO `b``c` (`n`, `VALUES`) VALUES (1,2);\n\n-- Dump completed on 2026-12-21 10:28:51\n";
        let read = read_dump(&whole[..]).unwrap();
        assert_eq!(tables(&read), [("a", 5), ("b`c", 1)]);
        assert!(read.complete);
        let judge =
            |dump: &Dump, rows: &[(&str, u64)]| judge_database("s", dump, Some(&here(rows)));
        assert_eq!(judge(&read, &[("a", 5), ("b`c", 1)])["state"], "passed");
        assert_eq!(judge(&read, &[("a", 5)])["state"], "failed");
        // Every table is there, and one lost a row.
        let short = judge(&read, &[("a", 4), ("b`c", 1)]);
        assert_eq!(short["state"], "failed");
        assert_eq!(short["detail"], "a holds 4 rows of 5");
        assert_eq!(judge_database("s", &read, None)["state"], "unverified");
        // A dump that ends early is never called whole.
        let cut = read_dump(&whole[..60]).unwrap();
        assert!(!cut.complete);
        assert_eq!(judge(&cut, &[("a", 9)])["state"], "unverified");
    }

    #[test]
    fn a_postgresql_dump_names_its_tables_with_their_rows_and_its_end() {
        let whole = b"--\n-- PostgreSQL database dump\n--\n\\restrict abc\nCREATE TABLE public.orders (\n    n integer\n);\nCREATE TABLE shop.\"Odd \"\"one\" (\n    n integer\n);\nCOPY public.orders (n) FROM stdin;\n1\nCREATE TABLE x (\n\\.\n\nCOPY shop.\"Odd \"\"one\" (n) FROM stdin;\n\\.\n\n--\n-- PostgreSQL database dump complete\n--\n\n\\unrestrict abc\n\n";
        let read = read_dump(&whole[..]).unwrap();
        let found: Vec<_> = read
            .tables
            .iter()
            .map(|((schema, name), n)| (schema.as_deref().unwrap(), name.as_str(), *n))
            .collect();
        assert_eq!(found, [("public", "orders", 2), ("shop", "Odd \"one", 0)]);
        assert!(read.complete);
        assert!(!read_dump(&whole[..whole.len() - 60]).unwrap().complete);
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
