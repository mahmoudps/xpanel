//! The databases of an in-place account whose name must change (docs/planning/IN-PLACE-RESTRUCTURE.md
//! O11). A database moves by `RENAME TABLE`, never by a dump, so it needs no room for a second
//! copy: its tables move in one statement into a new database of the same character set, its
//! views, routines, triggers and events are made again there from `SHOW CREATE` (run as the
//! locked `<db>.definer` user, as an import sets them), its grants follow it, its tables and rows
//! are counted again, and only then is the empty old database dropped. A failure puts everything
//! back and drops the new database.
//!
//! What a move needs is read with the account's other changes, while the old panel serves, and is
//! the undo the engine journals. At the cutover the database is read again: one that changed since
//! is not moved.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use xpanel_core::{ErrorCode, Result};
use xpanel_lifecycle::inplace::model::Undo;
use xpanel_lifecycle::inplace::rollback::DELIMITER;
use xpanel_os::db::{quote_ident, quote_string};

use super::{Action, Ctx, Notes, Ops, broken, unreadable, write_private};
use crate::error::xpanel_err;
use crate::mariadb_ops::ADMIN_CNF;

/// Tables up to this size are counted row by row; larger ones by the server's estimate.
const EXACT_COUNT_CAP: u64 = 64 * 1024 * 1024;

/// What one database move needs, read before the cutover.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Record {
    pub from: String,
    pub to: String,
    pub charset: String,
    pub collation: String,
    /// The tables, views aside.
    pub tables: Vec<String>,
    /// Routines first, then views in the order they can be made, triggers, events.
    pub definitions: Vec<Definition>,
    /// The `GRANT` statements that name `from`, as `SHOW GRANTS` gave them.
    pub grants: Vec<String>,
    /// The accounts those grants are given to.
    pub grantees: Vec<Grantee>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Kind {
    Procedure,
    Function,
    View,
    Trigger,
    Event,
}

impl Kind {
    fn sql(self) -> &'static str {
        match self {
            Kind::Procedure => "PROCEDURE",
            Kind::Function => "FUNCTION",
            Kind::View => "VIEW",
            Kind::Trigger => "TRIGGER",
            Kind::Event => "EVENT",
        }
    }

    fn rank(self) -> u8 {
        match self {
            Kind::Procedure | Kind::Function => 0,
            Kind::View => 1,
            Kind::Trigger => 2,
            Kind::Event => 3,
        }
    }
}

/// A view, routine, trigger or event as `SHOW CREATE` gave it in the old database.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Definition {
    pub kind: Kind,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sql_mode: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub time_zone: Option<String>,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub(crate) struct Grantee {
    pub user: String,
    pub host: String,
}

/// The rows of a table as the cutover counted them before the move.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Count {
    table: String,
    rows: u64,
    /// Counted row by row; otherwise the server's estimate, which is not compared.
    exact: bool,
}

/// One move per MariaDB or MySQL database whose name changes.
pub(crate) fn decide(ctx: &Ctx<'_>, notes: &mut Notes) -> Result<Vec<Action>> {
    let mut out = Vec::new();
    let mut client = None;
    for db in &ctx.adopt.databases {
        let Some(to) = db.new_name.as_deref().filter(|to| *to != db.name) else {
            continue;
        };
        if !matches!(db.engine.as_str(), "mariadb" | "mysql") {
            notes.warn(
                "database-engine-not-renamed",
                "only MariaDB and MySQL databases are renamed in place; this one keeps its name",
                Some(db.name.clone()),
            );
            continue;
        }
        validate(&db.name, to)?;
        let client = match &client {
            Some(client) => client,
            None => client.insert(Client::new(ctx.ops)?),
        };
        let (record, _) = read_facts(client, &db.name, to)?;
        for definition in &record.definitions {
            let text = moved_text(&record, definition)?;
            if names_unquoted(&text, &record.from) {
                notes.warn(
                    "database-definition-names-old",
                    "a view or routine of this database names it without quotes; check it after the move",
                    Some(format!("{}: {}", record.from, definition.name)),
                );
            }
        }
        out.push(Action::Database(record));
    }
    Ok(out)
}

fn validate(from: &str, to: &str) -> Result<()> {
    xpanel_os::validate::assert_no_control("database name", from, 64)?;
    if from.is_empty() || from.contains(['/', '\\']) || matches!(from, "." | "..") {
        return Err(xpanel_err(
            ErrorCode::Validation,
            "a database name of the plan cannot be used",
        ));
    }
    xpanel_os::validate::db_grant_pattern(to)?;
    Ok(())
}

/// The undo of a move as the engine journals it before the move starts.
pub(crate) fn undo_of(record: &Record) -> Undo {
    Undo::Database {
        from: record.from.clone(),
        to: record.to.clone(),
        tables: record.tables.clone(),
        definitions: record.definitions.iter().map(|d| d.text.clone()).collect(),
        grants: record.grants.clone(),
    }
}

/// The `mysql` client as root uses it, with the statements on its input and each row of its
/// answer split into fields.
pub(crate) struct Client<'a> {
    ops: &'a dyn Ops,
    argv: Vec<String>,
}

impl<'a> Client<'a> {
    pub fn new(ops: &'a dyn Ops) -> Result<Self> {
        let bin = ["/usr/bin/mariadb", "/usr/bin/mysql", "/bin/mysql"]
            .into_iter()
            .find(|bin| ops.path(Path::new(bin)).exists())
            .ok_or_else(|| {
                xpanel_err(
                    ErrorCode::ServiceUnavailable,
                    "no MariaDB or MySQL client is installed",
                )
            })?;
        let mut argv = vec![bin.to_owned()];
        if ops.path(Path::new(ADMIN_CNF)).exists() {
            argv.push(format!("--defaults-extra-file={ADMIN_CNF}"));
        }
        argv.extend(
            [
                "--default-character-set=utf8mb4",
                "--batch",
                "--skip-column-names",
            ]
            .map(str::to_owned),
        );
        Ok(Client { ops, argv })
    }

    pub fn query(&self, sql: &str) -> Result<Vec<Vec<String>>> {
        let argv: Vec<&str> = self.argv.iter().map(String::as_str).collect();
        let out = self.ops.run(&argv, Some(sql.as_bytes())).map_err(|e| {
            xpanel_err(
                ErrorCode::ServiceUnavailable,
                format!("the database client could not be started: {e}"),
            )
        })?;
        if !out.ok() {
            let detail = String::from_utf8_lossy(&out.stderr).trim().to_owned();
            return Err(xpanel_err(
                ErrorCode::PreconditionFailed,
                format!("the database server refused a statement: {detail}"),
            ));
        }
        Ok(rows(&out.stdout))
    }

    fn exec(&self, sql: &str) -> Result<()> {
        self.query(sql).map(drop)
    }
}

/// The rows of `--batch` output: fields split by tabs, `\n`, `\t`, `\0` and `\\` read back.
fn rows(out: &[u8]) -> Vec<Vec<String>> {
    String::from_utf8_lossy(out)
        .lines()
        .map(|line| line.split('\t').map(unescape).collect())
        .collect()
}

fn unescape(field: &str) -> String {
    let mut out = String::with_capacity(field.len());
    let mut chars = field.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('n') => out.push('\n'),
            Some('t') => out.push('\t'),
            Some('0') => out.push('\0'),
            Some(other) => out.push(other),
            None => out.push('\\'),
        }
    }
    out
}

/// `name` as a pattern of `mysql.db`, where `_` and `%` match any character.
fn pattern(name: &str) -> String {
    name.replace('\\', "\\\\")
        .replace('_', "\\_")
        .replace('%', "\\%")
}

fn word(value: &str) -> Result<&str> {
    if !value.is_empty()
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_')
    {
        Ok(value)
    } else {
        Err(xpanel_err(
            ErrorCode::Validation,
            "the database server named a character set this move cannot use",
        ))
    }
}

fn account(grantee: &Grantee) -> Result<String> {
    Ok(if grantee.host.is_empty() {
        quote_string(&grantee.user)?
    } else {
        format!(
            "{}@{}",
            quote_string(&grantee.user)?,
            quote_string(&grantee.host)?
        )
    })
}

/// A table's data size and the server's estimate of its rows.
struct Size {
    table: String,
    bytes: u64,
    estimate: u64,
}

/// What `from` holds now, with the size and estimated rows of each table.
fn read_facts(client: &Client<'_>, from: &str, to: &str) -> Result<(Record, Vec<Size>)> {
    let (o, n, op) = (
        quote_string(from)?,
        quote_string(to)?,
        quote_string(&pattern(from))?,
    );
    let sql = format!(
        "SELECT 'schema', DEFAULT_CHARACTER_SET_NAME, DEFAULT_COLLATION_NAME FROM information_schema.SCHEMATA WHERE SCHEMA_NAME = {o};\n\
         SELECT 'taken', SCHEMA_NAME FROM information_schema.SCHEMATA WHERE SCHEMA_NAME = {n};\n\
         SELECT 'table', TABLE_NAME, TABLE_TYPE, IFNULL(DATA_LENGTH, 0), IFNULL(TABLE_ROWS, 0) FROM information_schema.TABLES WHERE TABLE_SCHEMA = {o} ORDER BY TABLE_NAME;\n\
         SELECT 'routine', ROUTINE_TYPE, ROUTINE_NAME FROM information_schema.ROUTINES WHERE ROUTINE_SCHEMA = {o} ORDER BY ROUTINE_TYPE, ROUTINE_NAME;\n\
         SELECT 'trigger', TRIGGER_NAME FROM information_schema.TRIGGERS WHERE TRIGGER_SCHEMA = {o} ORDER BY EVENT_OBJECT_TABLE, ACTION_TIMING, EVENT_MANIPULATION, ACTION_ORDER;\n\
         SELECT 'event', EVENT_NAME FROM information_schema.EVENTS WHERE EVENT_SCHEMA = {o} ORDER BY EVENT_NAME;\n\
         SELECT 'grantee', User, Host FROM mysql.db WHERE Db IN ({o}, {op}) \
         UNION SELECT 'grantee', User, Host FROM mysql.tables_priv WHERE Db = {o} \
         UNION SELECT 'grantee', User, Host FROM mysql.columns_priv WHERE Db = {o} \
         UNION SELECT 'grantee', User, Host FROM mysql.procs_priv WHERE Db = {o};\n"
    );
    let mut names = None;
    let (mut tables, mut sizes, mut objects, mut grantees) =
        (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    for row in client.query(&sql)? {
        let field = |i: usize| row.get(i).cloned().unwrap_or_default();
        match row.first().map(String::as_str) {
            Some("schema") => {
                names = Some((word(&field(1))?.to_owned(), word(&field(2))?.to_owned()))
            }
            Some("taken") => {
                return Err(xpanel_err(
                    ErrorCode::Conflict,
                    format!("database {to} already exists"),
                ));
            }
            Some("table") if field(2) == "VIEW" => objects.push((Kind::View, field(1))),
            Some("table") => {
                tables.push(field(1));
                sizes.push(Size {
                    table: field(1),
                    bytes: field(3).parse().unwrap_or(u64::MAX),
                    estimate: field(4).parse().unwrap_or(0),
                });
            }
            Some("routine") => {
                let kind = match field(1).as_str() {
                    "PROCEDURE" => Kind::Procedure,
                    "FUNCTION" => Kind::Function,
                    other => {
                        return Err(xpanel_err(
                            ErrorCode::PreconditionFailed,
                            format!(
                                "a routine of type {other} cannot be moved to another database"
                            ),
                        ));
                    }
                };
                objects.push((kind, field(2)));
            }
            Some("trigger") => objects.push((Kind::Trigger, field(1))),
            Some("event") => objects.push((Kind::Event, field(1))),
            Some("grantee") => grantees.push(Grantee {
                user: field(1),
                host: field(2),
            }),
            _ => {}
        }
    }
    let Some((charset, collation)) = names else {
        return Err(xpanel_err(
            ErrorCode::NotFound,
            format!("database {from} was not found"),
        ));
    };
    let qo = quote_ident(from)?;
    let mut definitions = Vec::new();
    if !objects.is_empty() {
        let mut sql = String::from("SET SESSION sql_mode = '';\n");
        for (kind, name) in &objects {
            sql.push_str(&format!(
                "SHOW CREATE {} {qo}.{};\n",
                kind.sql(),
                quote_ident(name)?
            ));
        }
        let answers = client.query(&sql)?;
        if answers.len() != objects.len() {
            return Err(xpanel_err(
                ErrorCode::ServiceUnavailable,
                format!("the definitions of database {from} could not be read"),
            ));
        }
        for ((kind, name), row) in objects.into_iter().zip(answers) {
            let at = |i: usize| row.get(i).cloned().filter(|v| v != "NULL");
            let (sql_mode, time_zone, text) = match kind {
                Kind::View => (None, None, at(1)),
                Kind::Procedure | Kind::Function | Kind::Trigger => (at(1), None, at(2)),
                Kind::Event => (at(1), at(2), at(3)),
            };
            let Some(text) = text.filter(|t| t.starts_with("CREATE ")) else {
                return Err(xpanel_err(
                    ErrorCode::ServiceUnavailable,
                    format!("the definition of {name} in database {from} could not be read"),
                ));
            };
            if text.contains(DELIMITER) {
                return Err(xpanel_err(
                    ErrorCode::PreconditionFailed,
                    format!("the definition of {name} holds the delimiter the move uses"),
                ));
            }
            definitions.push(Definition {
                kind,
                name,
                sql_mode,
                time_zone,
                text,
            });
        }
    }
    let definitions = in_order(definitions, &qo);
    grantees.sort();
    grantees.dedup();
    let mut grants = Vec::new();
    if !grantees.is_empty() {
        let mut sql = String::new();
        for grantee in &grantees {
            sql.push_str(&format!("SHOW GRANTS FOR {};\n", account(grantee)?));
        }
        for row in client.query(&sql)? {
            let Some(line) = row.into_iter().next() else {
                continue;
            };
            if grant_target(&line, from).is_none() || grants.contains(&line) {
                continue;
            }
            let upper = line.to_ascii_uppercase();
            if upper.contains("IDENTIFIED") || upper.contains("PASSWORD") || line.contains(';') {
                return Err(xpanel_err(
                    ErrorCode::PreconditionFailed,
                    format!(
                        "a grant on database {from} names a password or a second statement; it cannot be moved"
                    ),
                ));
            }
            grants.push(line);
        }
    }
    let record = Record {
        from: from.to_owned(),
        to: to.to_owned(),
        charset,
        collation,
        tables,
        definitions,
        grants,
        grantees,
    };
    Ok((record, sizes))
}

/// Routines first, a view after the views it reads, then triggers and events.
fn in_order(mut definitions: Vec<Definition>, schema: &str) -> Vec<Definition> {
    definitions.sort_by_key(|d| d.kind.rank());
    let (views, rest): (Vec<Definition>, Vec<Definition>) =
        definitions.into_iter().partition(|d| d.kind == Kind::View);
    let reads = |a: &Definition, b: &Definition| {
        quote_ident(&b.name)
            .map(|name| a.text.contains(&format!("{schema}.{name}")))
            .unwrap_or(false)
    };
    let mut placed: Vec<Definition> = Vec::new();
    let mut left = views;
    while !left.is_empty() {
        let ready = left
            .iter()
            .position(|v| !left.iter().any(|w| w.name != v.name && reads(v, w)))
            .unwrap_or(0);
        placed.push(left.remove(ready));
    }
    let (routines, later): (Vec<Definition>, Vec<Definition>) =
        rest.into_iter().partition(|d| d.kind.rank() == 0);
    routines.into_iter().chain(placed).chain(later).collect()
}

/// The span of the database a `GRANT` line names when it is `db` (or its `mysql.db` pattern),
/// and whether the grant is on the whole database.
fn grant_target(line: &str, db: &str) -> Option<(usize, usize, bool)> {
    let on = line.find(" ON ")? + " ON ".len();
    let mut at = on;
    for keyword in [
        "PROCEDURE ",
        "FUNCTION ",
        "TABLE ",
        "PACKAGE BODY ",
        "PACKAGE ",
    ] {
        if line[at..].starts_with(keyword) {
            at += keyword.len();
            break;
        }
    }
    let len = quoted_len(&line[at..])?;
    let name = line[at + 1..at + len - 1].replace("``", "`");
    let rest = line[at + len..].strip_prefix('.')?;
    (name == db || name == pattern(db)).then_some((at, at + len, rest.starts_with('*')))
}

/// A `GRANT` line of the old database as it reads for the new one: on the whole database by the
/// new name's exact pattern, on a table or routine by its name.
fn moved_grant(line: &str, from: &str, to: &str) -> Result<String> {
    let Some((start, end, whole)) = grant_target(line, from) else {
        return Ok(line.to_owned());
    };
    let name = if whole { pattern(to) } else { to.to_owned() };
    Ok(format!(
        "{}{}{}",
        &line[..start],
        quote_ident(&name)?,
        &line[end..]
    ))
}

/// Which of the two databases exist and the tables (views aside) each holds.
struct State {
    from: Option<Vec<String>>,
    to: Option<Vec<String>>,
}

fn state(client: &Client<'_>, record: &Record) -> Result<State> {
    let (o, n) = (quote_string(&record.from)?, quote_string(&record.to)?);
    let rows = client.query(&format!(
        "SELECT 'schema', SCHEMA_NAME FROM information_schema.SCHEMATA WHERE SCHEMA_NAME IN ({o}, {n});\n\
         SELECT 'table', TABLE_SCHEMA, TABLE_NAME FROM information_schema.TABLES WHERE TABLE_SCHEMA IN ({o}, {n}) AND TABLE_TYPE <> 'VIEW' ORDER BY TABLE_NAME;\n"
    ))?;
    let mut state = State {
        from: None,
        to: None,
    };
    for row in &rows {
        let (Some(tag), Some(schema)) = (row.first(), row.get(1)) else {
            continue;
        };
        let side = if *schema == record.from {
            &mut state.from
        } else if *schema == record.to {
            &mut state.to
        } else {
            continue;
        };
        let tables = side.get_or_insert_with(Vec::new);
        if tag == "table" {
            tables.push(row.get(2).cloned().unwrap_or_default());
        }
    }
    Ok(state)
}

/// Moves the database at the cutover. Each statement checks what is already done, so a resumed
/// run goes on where the last one stopped; a failure puts the old database back.
pub(crate) fn restructure(ctx: &Ctx<'_>, record: &Record, notes: &mut Notes) -> Result<()> {
    let client = Client::new(ctx.ops)?;
    let now = state(&client, record)?;
    match (&now.from, &now.to) {
        (None, Some(_)) => return Ok(()),
        (None, None) => {
            let from = &record.from;
            return Err(xpanel_err(
                ErrorCode::NotFound,
                format!("database {from} was not found"),
            ));
        }
        _ => {}
    }
    let counts = counted(ctx, &client, record, notes)?;
    match forward(&client, record, &counts, &now) {
        Ok(()) => Ok(()),
        Err(failure) => match put_back(&client, record) {
            Ok(()) => Err(failure),
            Err(back) => {
                let (first, then) = (failure.message, back.message);
                Err(xpanel_err(
                    ErrorCode::ServiceUnavailable,
                    format!("the database move failed ({first}) and could not be put back: {then}"),
                ))
            }
        },
    }
}

/// The rows of each table before the move, counted once and kept in the snapshot. The first count
/// also checks that the database is still what the plan read.
fn counted(
    ctx: &Ctx<'_>,
    client: &Client<'_>,
    record: &Record,
    notes: &mut Notes,
) -> Result<Vec<Count>> {
    let path: PathBuf = ctx
        .job
        .snapshot
        .join("databases")
        .join(format!("{}.json", record.from));
    match std::fs::read(ctx.full(&path)) {
        Ok(bytes) => return serde_json::from_slice(&bytes).map_err(|_| broken(&path)),
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(unreadable(&path, &e)),
        Err(_) => {}
    }
    let (live, sizes) = read_facts(client, &record.from, &record.to)?;
    if live != *record {
        let from = &record.from;
        return Err(xpanel_err(
            ErrorCode::Conflict,
            format!("database {from} changed since the plan was read; nothing of it was moved"),
        ));
    }
    let qo = quote_ident(&record.from)?;
    let mut sql = String::new();
    for Size { table, bytes, .. } in &sizes {
        if *bytes < EXACT_COUNT_CAP {
            sql.push_str(&format!(
                "SELECT COUNT(*) FROM {qo}.{};\n",
                quote_ident(table)?
            ));
        }
    }
    let mut exact = if sql.is_empty() {
        Vec::new()
    } else {
        client.query(&sql)?
    }
    .into_iter();
    let mut counts = Vec::new();
    for Size {
        table,
        bytes,
        estimate,
    } in sizes
    {
        let rows = if bytes < EXACT_COUNT_CAP {
            exact
                .next()
                .and_then(|r| r.first().and_then(|c| c.parse().ok()))
        } else {
            None
        };
        counts.push(Count {
            table,
            rows: rows.unwrap_or(estimate),
            exact: rows.is_some(),
        });
    }
    if counts.iter().any(|c| !c.exact) {
        notes.warn(
            "database-rows-estimated",
            "the rows of this database's largest tables are compared by the server's estimate only",
            Some(record.from.clone()),
        );
    }
    let bytes = serde_json::to_vec_pretty(&counts).map_err(|_| broken(&path))?;
    write_private(ctx.ops, &path, &bytes)?;
    Ok(counts)
}

fn forward(client: &Client<'_>, record: &Record, counts: &[Count], now: &State) -> Result<()> {
    let (qo, qn) = (quote_ident(&record.from)?, quote_ident(&record.to)?);
    let from = &record.from;
    let held: Vec<&String> = now.from.iter().flatten().collect();
    if let Some(extra) = held.iter().find(|t| !record.tables.contains(t)) {
        return Err(xpanel_err(
            ErrorCode::Conflict,
            format!(
                "database {from} holds table {extra}, which was not there when the move was planned"
            ),
        ));
    }
    if held.len() + now.to.as_ref().map_or(0, Vec::len) != record.tables.len() {
        return Err(xpanel_err(
            ErrorCode::Conflict,
            format!("tables of database {from} are missing; nothing of it was moved"),
        ));
    }
    client.exec(&format!(
        "CREATE DATABASE IF NOT EXISTS {qn} CHARACTER SET {} COLLATE {};",
        word(&record.charset)?,
        word(&record.collation)?
    ))?;
    if !record.definitions.is_empty() {
        let target = definer(&record.to)?;
        client.exec(&format!(
            "CREATE USER IF NOT EXISTS {target} IDENTIFIED BY {} ACCOUNT LOCK;\n\
             GRANT ALL PRIVILEGES ON {}.* TO {target};",
            quote_string(&uuid::Uuid::new_v4().simple().to_string())?,
            quote_ident(&xpanel_os::validate::db_grant_pattern(&record.to)?)?
        ))?;
    }
    // A table with triggers cannot be renamed into another database: they are made again there.
    let triggers = drop_triggers(record, &qo)?;
    if !triggers.is_empty() {
        client.exec(&triggers)?;
    }
    if !held.is_empty() {
        let pairs = held
            .iter()
            .map(|t| {
                let name = quote_ident(t)?;
                Ok(format!("{qo}.{name} TO {qn}.{name}"))
            })
            .collect::<Result<Vec<_>>>()?;
        client.exec(&format!("RENAME TABLE {};", pairs.join(", ")))?;
    }
    for definition in &record.definitions {
        let text = moved_text(record, definition)?;
        client.exec(&definition_script(&record.to, definition, &text)?)?;
    }
    if !record.grants.is_empty() {
        let mut sql = String::new();
        for line in &record.grants {
            sql.push_str(&moved_grant(line, &record.from, &record.to)?);
            sql.push_str(";\n");
        }
        sql.push_str(&forget_grants(&record.from, &record.grantees)?);
        client.exec(&sql)?;
    }
    compare(client, record, counts)?;
    if state(client, record)?
        .from
        .is_some_and(|tables| !tables.is_empty())
    {
        return Err(xpanel_err(
            ErrorCode::Conflict,
            format!("database {from} still holds tables; it was not dropped"),
        ));
    }
    client.exec(&format!("DROP DATABASE IF EXISTS {qo};"))
}

/// The table count and the counted rows of the new database against what the old one held.
fn compare(client: &Client<'_>, record: &Record, counts: &[Count]) -> Result<()> {
    let qn = quote_ident(&record.to)?;
    let mut sql = format!(
        "SELECT COUNT(*) FROM information_schema.TABLES WHERE TABLE_SCHEMA = {} AND TABLE_TYPE <> 'VIEW';\n",
        quote_string(&record.to)?
    );
    let exact: Vec<&Count> = counts.iter().filter(|c| c.exact).collect();
    for count in &exact {
        sql.push_str(&format!(
            "SELECT COUNT(*) FROM {qn}.{};\n",
            quote_ident(&count.table)?
        ));
    }
    let found: Vec<Option<u64>> = client
        .query(&sql)?
        .iter()
        .map(|r| r.first().and_then(|c| c.parse().ok()))
        .collect();
    let to = &record.to;
    if found.len() != exact.len() + 1 || found[0] != Some(record.tables.len() as u64) {
        return Err(xpanel_err(
            ErrorCode::Conflict,
            format!("database {to} does not hold every table of the old one"),
        ));
    }
    for (count, rows) in exact.iter().zip(&found[1..]) {
        if *rows != Some(count.rows) {
            let table = &count.table;
            return Err(xpanel_err(
                ErrorCode::Conflict,
                format!("table {table} holds other rows in database {to} than before"),
            ));
        }
    }
    Ok(())
}

/// Puts the old database back as the record shows it, from wherever a move stopped: its tables,
/// its views, routines, triggers and events, its grants; then drops the new database once it holds
/// no table, and its definer.
fn put_back(client: &Client<'_>, record: &Record) -> Result<()> {
    let (qo, qn) = (quote_ident(&record.from)?, quote_ident(&record.to)?);
    client.exec(&format!(
        "CREATE DATABASE IF NOT EXISTS {qo} CHARACTER SET {} COLLATE {};",
        word(&record.charset)?,
        word(&record.collation)?
    ))?;
    let now = state(client, record)?;
    let moved: Vec<&String> = record
        .tables
        .iter()
        .filter(|t| now.to.iter().flatten().any(|n| n == *t))
        .collect();
    if now.to.is_some() {
        let triggers = drop_triggers(record, &qn)?;
        if !triggers.is_empty() {
            client.exec(&triggers)?;
        }
    }
    if !moved.is_empty() {
        let pairs = moved
            .iter()
            .map(|t| {
                let name = quote_ident(t)?;
                Ok(format!("{qn}.{name} TO {qo}.{name}"))
            })
            .collect::<Result<Vec<_>>>()?;
        client.exec(&format!("RENAME TABLE {};", pairs.join(", ")))?;
    }
    for definition in &record.definitions {
        client.exec(&definition_script(
            &record.from,
            definition,
            &definition.text,
        )?)?;
    }
    if !record.grants.is_empty() {
        client.exec(&format!(
            "{};\n{}",
            record.grants.join(";\n"),
            forget_grants(&record.to, &record.grantees)?
        ))?;
    }
    if state(client, record)?
        .to
        .is_some_and(|tables| !tables.is_empty())
    {
        let to = &record.to;
        return Err(xpanel_err(
            ErrorCode::Conflict,
            format!("database {to} still holds tables; it was not dropped"),
        ));
    }
    client.exec(&format!(
        "DROP DATABASE IF EXISTS {qn};\nDROP USER IF EXISTS {};",
        definer(&record.to)?
    ))
}

/// Removes what `grantees` were granted on `db` by name, then reloads the grant tables.
fn forget_grants(db: &str, grantees: &[Grantee]) -> Result<String> {
    let (name, exact) = (quote_string(db)?, quote_string(&pattern(db))?);
    let mut sql = String::new();
    for grantee in grantees {
        let who = format!(
            "User = {} AND Host = {}",
            quote_string(&grantee.user)?,
            quote_string(&grantee.host)?
        );
        sql.push_str(&format!(
            "DELETE FROM mysql.db WHERE Db IN ({name}, {exact}) AND {who};\n"
        ));
        for table in ["tables_priv", "columns_priv", "procs_priv"] {
            sql.push_str(&format!(
                "DELETE FROM mysql.{table} WHERE Db = {name} AND {who};\n"
            ));
        }
    }
    sql.push_str("FLUSH PRIVILEGES;");
    Ok(sql)
}

fn definer(db: &str) -> Result<String> {
    Ok(format!(
        "{}@'localhost'",
        quote_string(&xpanel_os::db::definer_user(db))?
    ))
}

fn drop_triggers(record: &Record, schema: &str) -> Result<String> {
    let mut out = String::new();
    for definition in record
        .definitions
        .iter()
        .filter(|d| d.kind == Kind::Trigger)
    {
        out.push_str(&format!(
            "DROP TRIGGER IF EXISTS {schema}.{};\n",
            quote_ident(&definition.name)?
        ));
    }
    Ok(out)
}

/// The definition as it is made in the new database: its definer the new database's locked
/// definer, and each name qualified by the old database qualified by the new one.
fn moved_text(record: &Record, definition: &Definition) -> Result<String> {
    let definer = format!(
        "{}@`localhost`",
        quote_ident(&xpanel_os::db::definer_user(&record.to))?
    );
    let Some(text) = with_definer(&definition.text, &definer) else {
        let name = &definition.name;
        return Err(xpanel_err(
            ErrorCode::PreconditionFailed,
            format!("the definition of {name} names no definer; it cannot be moved"),
        ));
    };
    let (qo, qn) = (quote_ident(&record.from)?, quote_ident(&record.to)?);
    Ok(text.replace(&format!("{qo}."), &format!("{qn}.")))
}

/// `text` with the account of its `DEFINER=` clause replaced by `definer`.
fn with_definer(text: &str, definer: &str) -> Option<String> {
    let head = text.find(" DEFINER=")? + " DEFINER=".len();
    let rest = &text[head..];
    let user = quoted_len(rest)?;
    let after = rest[user..].strip_prefix('@')?;
    let host = quoted_len(after).or_else(|| after.find(' '))?;
    let end = head + user + 1 + host;
    Some(format!("{}{definer}{}", &text[..head], &text[end..]))
}

/// The length of the backtick- or quote-quoted name `s` starts with, a doubled quote kept in it.
fn quoted_len(s: &str) -> Option<usize> {
    let quote = s.chars().next().filter(|c| matches!(c, '`' | '\''))?;
    let mut chars = s.char_indices().skip(1).peekable();
    while let Some((at, c)) = chars.next() {
        if c == quote {
            if chars.peek().is_some_and(|(_, next)| *next == quote) {
                chars.next();
                continue;
            }
            return Some(at + c.len_utf8());
        }
    }
    None
}

/// Whether `text` names `db` before a dot without quotes, which a move does not rewrite.
fn names_unquoted(text: &str, db: &str) -> bool {
    let needle = format!("{db}.");
    text.match_indices(&needle).any(|(at, _)| {
        !text[..at]
            .chars()
            .next_back()
            .is_some_and(|c| c.is_alphanumeric() || matches!(c, '_' | '`' | '$'))
    })
}

/// The client input that makes `definition` with `text` in `db`, under the SQL mode and time zone
/// it was made with.
fn definition_script(db: &str, definition: &Definition, text: &str) -> Result<String> {
    let mut out = String::new();
    if let Some(mode) = &definition.sql_mode {
        out.push_str(&format!(
            "SET SESSION sql_mode = {};\n",
            quote_string(mode)?
        ));
    }
    if let Some(zone) = &definition.time_zone {
        out.push_str(&format!(
            "SET SESSION time_zone = {};\n",
            quote_string(zone)?
        ));
    }
    out.push_str(&format!(
        "USE {};\nDELIMITER {DELIMITER}\n",
        quote_ident(db)?
    ));
    if definition.kind == Kind::View {
        let body = text.strip_prefix("CREATE ").unwrap_or(text);
        out.push_str(&format!("CREATE OR REPLACE {body}{DELIMITER}\n"));
    } else {
        out.push_str(&format!(
            "DROP {} IF EXISTS {}{DELIMITER}\n{text}{DELIMITER}\n",
            definition.kind.sql(),
            quote_ident(&definition.name)?
        ));
    }
    out.push_str("DELIMITER ;\n");
    Ok(out)
}
