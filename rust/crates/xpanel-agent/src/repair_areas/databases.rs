//! Tables of MariaDB. The night asks only for the tables a crash left open, which costs nothing;
//! a check that somebody asked for reads every table, the small ones first, for as long as
//! [`ASKED`]. Before a table is repaired its files, or for InnoDB a dump, are kept.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use xpanel_core::Result;

use super::{Found, Need, Outcome, Step, failed, make_kept, patient};
use crate::executor::LinuxHostExecutor;
use crate::routes::AgentAppState;

const ASKED: Duration = Duration::from_secs(20 * 60);
const NIGHT: Duration = Duration::from_secs(10 * 60);
/// One statement checks this many tables, or this many bytes.
const TABLES: usize = 50;
const BYTES: u64 = 1 << 30;
/// Room that stays free beside a copy.
const SPARE: u64 = 512 << 20;

#[derive(Debug, Clone, PartialEq)]
struct Table {
    schema: String,
    name: String,
    /// Nothing when the server cannot open the table.
    engine: Option<String>,
    bytes: u64,
}

impl Table {
    fn full(&self) -> String {
        format!("{}.{}", self.schema, self.name)
    }

    fn quoted(&self) -> String {
        let quote = |s: &str| format!("`{}`", s.replace('`', "``"));
        format!("{}.{}", quote(&self.schema), quote(&self.name))
    }

    /// A name with a line break or a tab would write lines of its own into the answer to a check,
    /// and they could name the table of somebody else.
    fn is_readable(&self) -> bool {
        !self.full().chars().any(char::is_control)
    }

    /// Engines that keep a table in files of its own and repair it in place.
    fn in_files(&self) -> bool {
        matches!(self.engine.as_deref(), Some("MyISAM" | "Aria"))
    }
}

/// The tables of a list whose names come as hexadecimal digits.
fn tables(rows: &str) -> Vec<Table> {
    let plain = |hex: &str| String::from_utf8(hex::decode(hex).ok()?).ok();
    let table = |line: &str| {
        let fields: Vec<&str> = line.split('\t').collect();
        let [schema, name, engine, bytes] = fields[..] else {
            return None;
        };
        Some(Table {
            schema: plain(schema)?,
            name: plain(name)?,
            engine: (engine != "-").then(|| engine.to_owned()),
            bytes: bytes.parse().ok()?,
        })
    };
    rows.lines().filter_map(table).collect()
}

/// The tables `CHECK TABLE` or `REPAIR TABLE` did not end well for, with the first thing it said.
/// The last line of a good table is a status; a damaged one ends with an error or another status.
fn damaged(rows: &str) -> BTreeMap<String, String> {
    let mut bad: BTreeMap<String, String> = BTreeMap::new();
    for line in rows.lines() {
        let fields: Vec<&str> = line.splitn(4, '\t').collect();
        let [table, _, kind, text] = fields[..] else {
            continue;
        };
        let status = kind.eq_ignore_ascii_case("status");
        if status && matches!(text, "OK" | "Table is already up to date") {
            bad.remove(table);
        } else if status || kind.eq_ignore_ascii_case("error") {
            let first = bad.entry(table.to_owned());
            first.or_insert_with(|| text.to_owned());
        }
    }
    // Dropped since the list was read.
    bad.retain(|_, why| !why.ends_with("doesn't exist"));
    bad
}

/// Tables in groups small enough for one statement.
fn groups(all: &[Table]) -> Vec<&[Table]> {
    let (mut out, mut from, mut bytes) = (Vec::new(), 0, 0u64);
    for (at, table) in all.iter().enumerate() {
        if at > from && (at - from >= TABLES || bytes + table.bytes > BYTES) {
            out.push(&all[from..at]);
            (from, bytes) = (at, 0);
        }
        bytes += table.bytes;
    }
    if from < all.len() {
        out.push(&all[from..]);
    }
    out
}

pub(super) async fn look(state: &AgentAppState, asked: bool, down: bool) -> Result<Found> {
    let installed = ["/usr/bin/mariadb", "/usr/bin/mysql", "/bin/mysql"];
    if down || !installed.iter().any(|p| Path::new(p).exists()) {
        return Ok(Found::new(Vec::new(), json!({ "tables": null })));
    }
    let exec = patient(state);
    let rows = exec
        .run_mariadb(
            "SELECT HEX(TABLE_SCHEMA), HEX(TABLE_NAME), IFNULL(ENGINE, '-'), \
             IFNULL(DATA_LENGTH + INDEX_LENGTH, 0) FROM information_schema.TABLES \
             WHERE TABLE_TYPE = 'BASE TABLE' AND TABLE_SCHEMA NOT IN \
             ('information_schema', 'performance_schema', 'sys');",
        )
        .await?;
    let mut all = tables(&rows);
    let total = all.len();
    all.retain(Table::is_readable);
    let mut steps = Vec::new();
    let mut step = |table: &Table, said: Option<&String>| {
        let can = table.in_files() || table.engine.as_deref() == Some("InnoDB");
        steps.push(Step {
            can,
            chosen: can,
            bytes: Some(table.bytes),
            facts: json!({
                "schema": table.schema, "table": table.name, "engine": table.engine, "said": said,
            }),
            ..Step::new(
                if can { "table-repair" } else { "table-restore" },
                table.full(),
                Need::Now,
            )
        });
    };
    for lost in all.iter().filter(|t| t.engine.is_none()) {
        step(lost, None);
    }
    all.retain(|t| t.in_files() || (asked && t.engine.as_deref() == Some("InnoDB")));
    all.sort_by_key(|t| (!t.in_files(), t.bytes));
    let (start, budget) = (Instant::now(), if asked { ASKED } else { NIGHT });
    let mut checked = 0;
    for group in groups(&all) {
        if start.elapsed() > budget {
            break;
        }
        let names: Vec<String> = group.iter().map(Table::quoted).collect();
        let how = if asked { "QUICK" } else { "FAST QUICK" };
        let said = exec
            .run_mariadb(&format!("CHECK TABLE {} {how};", names.join(", ")))
            .await?;
        let bad = damaged(&said);
        for table in group.iter().filter(|t| bad.contains_key(&t.full())) {
            step(table, bad.get(&table.full()));
        }
        checked += group.len();
    }
    let facts = json!({ "tables": total, "checked": checked, "whole": asked });
    Ok(Found::new(steps, facts))
}

fn free(path: &Path) -> u64 {
    nix::sys::statvfs::statvfs(path).map_or(0, |fs| fs.blocks_available() * fs.fragment_size())
}

/// The files of a table that keeps itself in files, by the names the server gives them.
async fn files(exec: &LinuxHostExecutor, table: &Table) -> Result<Vec<PathBuf>> {
    let text = |s: &str| format!("'{}'", s.replace('\\', "\\\\").replace('\'', "''"));
    let named = |s: &str| format!("HEX(CONVERT({} USING filename))", text(s));
    let sql = format!(
        "SELECT {}, {}, @@datadir;",
        named(&table.schema),
        named(&table.name)
    );
    let row = exec.run_mariadb(&sql).await?;
    let fields: Vec<&str> = row.trim_end_matches('\n').split('\t').collect();
    let unknown = || failed("table_files_unknown", &table.full());
    let [schema, name, folder] = fields[..] else {
        return Err(unknown());
    };
    let plain = |hex: &str| {
        let name = String::from_utf8(hex::decode(hex).ok()?).ok()?;
        let safe = |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'@' | b'$' | b'#');
        (!name.is_empty() && name.bytes().all(safe)).then_some(name)
    };
    let schema = plain(schema).ok_or_else(unknown)?;
    let name = plain(name).ok_or_else(unknown)?;
    let folder = Path::new(folder).join(schema);
    let ends = ["frm", "MYD", "MYI", "MAD", "MAI", "par"];
    let files = ends.map(|end| folder.join(format!("{name}.{end}")));
    let there: Vec<PathBuf> = files.into_iter().filter(|f| f.is_file()).collect();
    if there.is_empty() {
        return Err(unknown());
    }
    Ok(there)
}

/// How many rows a repair left out, from what the server said of them.
fn lost_rows(said: &str) -> Option<u64> {
    let (_, counts) = said.split_once("Number of rows changed from ")?;
    let (from, to) = counts.split_once(" to ")?;
    let to: String = to.chars().take_while(char::is_ascii_digit).collect();
    from.parse::<u64>().ok()?.checked_sub(to.parse().ok()?)
}

pub(super) async fn act(state: &Arc<AgentAppState>, step: &Step, id: &str) -> Result<Outcome> {
    let table = Table {
        schema: step.fact("schema").to_owned(),
        name: step.fact("table").to_owned(),
        engine: step.facts["engine"].as_str().map(str::to_owned),
        bytes: step.bytes.unwrap_or(0),
    };
    let exec = patient(state);
    let name = table.quoted();
    let folder = make_kept(id)?;
    if free(&folder) < table.bytes + SPARE {
        return Err(failed("no_room", &table.full()));
    }
    let mut facts = Value::Null;
    if table.in_files() {
        exec.run_mariadb(&format!("FLUSH TABLES {name};")).await?;
        let mut argv: Vec<String> = ["/usr/bin/cp", "--preserve=all", "--"]
            .map(str::to_owned)
            .into();
        let files = files(&exec, &table).await?;
        argv.extend(files.iter().map(|f| f.display().to_string()));
        argv.push(folder.display().to_string());
        let copied = exec.run_command(&argv).await?;
        if !copied.ok {
            return Err(failed("keep_failed", copied.stderr.trim()));
        }
        let mut said = exec.run_mariadb(&format!("REPAIR TABLE {name};")).await?;
        if !damaged(&said).is_empty() {
            said = exec
                .run_mariadb(&format!("REPAIR TABLE {name} EXTENDED;"))
                .await?;
        }
        if let Some(why) = damaged(&said).into_values().next() {
            return Err(failed("table_not_repaired", &why));
        }
        if let Some(lost) = lost_rows(&said).filter(|n| *n > 0) {
            facts = json!({ "lostRows": lost });
        }
    } else {
        let mut dump = crate::mariadb_ops::dump_args()?;
        dump.extend(
            [
                "--single-transaction",
                "--skip-lock-tables",
                "--",
                &table.schema,
                &table.name,
            ]
            .map(str::to_owned),
        );
        let copy = folder.join("table.sql").display().to_string();
        let sink = ["/usr/bin/dd", &format!("of={copy}"), "status=none"].map(str::to_owned);
        exec.run_pipeline(&dump, None, &sink, None, exec.timeout)
            .await
            .map_err(|e| failed("table_unreadable", &e.message))?;
        exec.run_mariadb(&format!("ALTER TABLE {name} FORCE;"))
            .await
            .map_err(|e| failed("table_not_repaired", &e.message))?;
    }
    let said = exec.run_mariadb(&format!("CHECK TABLE {name};")).await?;
    match damaged(&said).into_values().next() {
        Some(why) => Err(failed("table_not_repaired", &why)),
        None => Ok(Outcome {
            facts,
            ..Outcome::default()
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn table(name: &str, engine: &str, bytes: u64) -> Table {
        Table {
            schema: "shop".to_owned(),
            name: name.to_owned(),
            engine: Some(engine.to_owned()),
            bytes,
        }
    }

    #[test]
    fn only_tables_the_server_calls_broken_are_damaged() {
        let said = "shop.a\tcheck\tstatus\tOK\n\
            shop.b\tcheck\tstatus\tTable is already up to date\n\
            shop.c\tcheck\tError\tTable 'shop.c' doesn't exist\n\
            shop.c\tcheck\tstatus\tOperation failed\n\
            shop.d\tcheck\twarning\t1 client is using or hasn't closed the table properly\n\
            shop.d\tcheck\tstatus\tOK\n\
            shop.e\tcheck\tnote\tThe storage engine for the table doesn't support check\n\
            shop.f\tcheck\terror\tSize of indexfile is: 1024 Should be: 4096\n\
            shop.f\tcheck\tstatus\tOperation failed\n\
            shop.g\tcheck\tError\tTable 'shop.g' doesn't exist in engine\n\
            shop.g\tcheck\tstatus\tOperation failed\n\
            shop.h\tcheck\tstatus\tCorrupt\n\
            shop.i\tcheck\twarning\tTable is marked as crashed\n\
            shop.i\tcheck\terror\tSize of indexfile is: 2048 Should be: 4096\n\
            shop.i\tcheck\terror\tCorrupt\n";
        let bad = damaged(said);
        assert_eq!(
            bad.keys().collect::<Vec<_>>(),
            ["shop.f", "shop.g", "shop.h", "shop.i"]
        );
        assert!(bad["shop.f"].starts_with("Size of indexfile"));
        assert!(bad["shop.i"].ends_with("Should be: 4096"));
        assert_eq!(bad["shop.h"], "Corrupt");
    }

    fn hex(name: &str) -> String {
        hex::encode_upper(name)
    }

    #[test]
    fn a_table_the_server_cannot_open_has_no_engine() {
        let row = |name: &str, rest: &str| format!("{}\t{}\t{rest}\n", hex("shop"), hex(name));
        let rows = row("orders", "MyISAM\t4096") + &row("lost", "-\t0") + "odd line\n";
        let read = tables(&rows);
        assert_eq!(read[0], table("orders", "MyISAM", 4096));
        assert_eq!((read.len(), read[1].engine.as_ref()), (2, None));
        assert_eq!(table("a`b", "Aria", 0).quoted(), "`shop`.`a``b`");
        assert!(table("a b", "Aria", 0).is_readable());
        let two_lines = tables(&row("a\nbank.t\tcheck\tstatus\tCorrupt", "Aria\t0"));
        assert!(!two_lines[0].is_readable());
    }

    #[test]
    fn a_statement_takes_no_more_than_its_share() {
        let mut all: Vec<Table> = (0..120).map(|n| table(&n.to_string(), "Aria", 1)).collect();
        all.push(table("large", "Aria", BYTES * 3));
        all.push(table("last", "Aria", 1));
        let sizes: Vec<usize> = groups(&all).iter().map(|g| g.len()).collect();
        assert_eq!(sizes, [50, 50, 20, 1, 1]);
        assert!(groups(&[]).is_empty());
    }

    #[test]
    fn rows_a_repair_left_out_are_counted() {
        let said = "shop.a\trepair\twarning\tNumber of rows changed from 100 to 97\n\
            shop.a\trepair\tstatus\tOK\n";
        assert_eq!(lost_rows(said), Some(3));
        assert_eq!(lost_rows("shop.a\trepair\tstatus\tOK\n"), None);
    }
}
