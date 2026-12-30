//! The statements that take longest, from MariaDB's slow log: one line for all runs of the same
//! statement with other values, how long it took, how many rows it read for those it returned, and
//! whether an index is missing.

use std::collections::{BTreeMap, HashMap};
use std::sync::LazyLock;

use regex::Regex;
use serde_json::{Value, json};
use xpanel_core::Result;

use crate::database_logs::{SlowLog, mariadb_slow_log};
use crate::ports::now_iso_millis_utc;
use crate::routes::AgentAppState;

const MOST: usize = 50;
const LONGEST: usize = 2_000;
/// A statement that reads this many rows, and a hundred for each it returns, looks through a table.
const SCAN_ROWS: f64 = 10_000.0;

/// The statement without its values: one form for `id = 7` and `id = 8`.
fn form(sql: &str) -> String {
    static VALUES: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"'(?:[^'\\]|\\.|'')*'|"(?:[^"\\]|\\.)*"|\b0x[0-9A-Fa-f]+\b|\b\d+(?:\.\d+)?\b"#)
            .expect("reviewed pattern")
    });
    static LISTS: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\?(?:\s*,\s*\?)+").expect("reviewed pattern"));
    static ROWS: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\(\?\)(?:\s*,\s*\(\?\))+").expect("reviewed pattern"));
    let one_line = sql.split_whitespace().collect::<Vec<_>>().join(" ");
    let plain = VALUES.replace_all(&one_line, "?");
    let short = LISTS.replace_all(&plain, "?");
    let text = ROWS.replace_all(&short, "(?)");
    let text = text.trim_end_matches(';').trim();
    match text.char_indices().nth(LONGEST) {
        Some((at, _)) => format!("{}…", &text[..at]),
        None => text.to_owned(),
    }
}

struct Seen {
    times: u64,
    total: f64,
    worst: f64,
    read: f64,
    sent: f64,
    last: Option<String>,
}

/// The statements of `users` (name to account), the most expensive together first.
fn ranked(entries: &[Value], users: &BTreeMap<&str, &str>) -> Vec<Value> {
    let mut all: HashMap<(&str, &str, String), Seen> = HashMap::new();
    for entry in entries {
        // `name[name] @ localhost []`
        let user = entry["user"].as_str().unwrap_or_default();
        let user = user.split('[').next().unwrap_or_default().trim();
        let Some(account) = users.get(user) else {
            continue;
        };
        let number = |key: &str| entry[key].as_f64().unwrap_or(0.0);
        let key = (
            *account,
            entry["schema"].as_str().unwrap_or_default(),
            form(entry["sql"].as_str().unwrap_or_default()),
        );
        let seen = all.entry(key).or_insert(Seen {
            times: 0,
            total: 0.0,
            worst: 0.0,
            read: 0.0,
            sent: 0.0,
            last: None,
        });
        seen.times += 1;
        seen.total += number("queryTime");
        seen.worst = seen.worst.max(number("queryTime"));
        seen.read += number("rowsExamined");
        seen.sent += number("rowsSent");
        // Oldest first in the log.
        if let Some(at) = entry["at"].as_str() {
            seen.last = Some(at.to_owned());
        }
    }
    let mut all: Vec<_> = all.into_iter().collect();
    all.sort_by(|(ka, a), (kb, b)| b.total.total_cmp(&a.total).then_with(|| ka.cmp(kb)));
    let tenth = |n: f64| (n * 10.0).round() / 10.0;
    all.into_iter()
        .take(MOST)
        .map(|((account, database, query), seen)| {
            let times = seen.times as f64;
            let (read, sent) = (seen.read / times, seen.sent / times);
            let scans = read >= SCAN_ROWS && read > sent.max(1.0) * 100.0;
            json!({
                "account": account, "database": database, "query": query,
                "times": seen.times, "totalSeconds": tenth(seen.total),
                "typicalSeconds": tenth(seen.total / times), "worstSeconds": tenth(seen.worst),
                "rowsRead": read.round() as u64, "rowsReturned": sent.round() as u64,
                "indexMissing": scans && query_reads(&query), "lastAt": seen.last,
            })
        })
        .collect()
}

/// An index helps what looks for rows, not what writes new ones or changes a table.
fn query_reads(query: &str) -> bool {
    let first = query.split(' ').next().unwrap_or_default();
    ["SELECT", "UPDATE", "DELETE", "WITH", "(SELECT"]
        .iter()
        .any(|verb| first.eq_ignore_ascii_case(verb))
}

pub(crate) async fn view(state: &AgentAppState, users: &BTreeMap<&str, &str>) -> Result<Value> {
    let mut view = json!({
        "state": "read", "observedAt": now_iso_millis_utc(), "seconds": null, "since": null, "rows": [],
    });
    match mariadb_slow_log(state).await? {
        SlowLog::Off => view["state"] = json!("off"),
        SlowLog::Unavailable => view["state"] = json!("unavailable"),
        SlowLog::Read { seconds, entries } => {
            view["seconds"] = json!(seconds);
            view["since"] = json!(entries.iter().find_map(|e| e["at"].as_str()));
            view["rows"] = json!(ranked(&entries, users));
        }
    }
    Ok(view)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_statement_has_one_form_whatever_its_values() {
        assert_eq!(
            form("SELECT  *\nFROM wp_2_posts WHERE id = 7 AND name='it''s \\'x\\'' LIMIT 0,10;"),
            "SELECT * FROM wp_2_posts WHERE id = ? AND name=? LIMIT ?"
        );
        assert_eq!(
            form("INSERT INTO a (b, c) VALUES (1, 'x'), (2, 'y')"),
            "INSERT INTO a (b, c) VALUES (?)"
        );
        assert_eq!(
            form("SELECT 1 FROM a WHERE b IN (1,2, 3)"),
            form("SELECT 2 FROM a WHERE b IN (9)")
        );
        assert!(form(&"é".repeat(3_000)).chars().count() == LONGEST + 1);
    }

    #[test]
    fn the_most_expensive_comes_first_and_other_accounts_stay_out() {
        let entry = |user: &str, sql: &str, secs: f64, read: u64, sent: u64, at: &str| {
            json!({ "at": at, "user": format!("{user}[{user}] @ localhost []"), "schema": "cedar_shop",
                    "queryTime": secs, "rowsSent": sent, "rowsExamined": read, "sql": sql })
        };
        let entries = [
            entry(
                "cedar_wp",
                "SELECT * FROM o WHERE email = 'a'",
                3.0,
                90_000,
                1,
                "t1",
            ),
            entry(
                "cedar_wp",
                "SELECT * FROM o WHERE email = 'b'",
                5.0,
                90_000,
                1,
                "t2",
            ),
            entry(
                "cedar_wp",
                "SELECT * FROM all_rows",
                4.0,
                50_000,
                50_000,
                "t3",
            ),
            entry("harbor_wp", "SELECT SLEEP(90)", 90.0, 0, 1, "t4"),
        ];
        let rows = ranked(&entries, &BTreeMap::from([("cedar_wp", "cedar")]));
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0]["query"], "SELECT * FROM o WHERE email = ?");
        assert_eq!(
            (
                &rows[0]["times"],
                &rows[0]["totalSeconds"],
                &rows[0]["typicalSeconds"]
            ),
            (&json!(2), &json!(8.0), &json!(4.0))
        );
        assert_eq!(
            (
                &rows[0]["worstSeconds"],
                &rows[0]["lastAt"],
                &rows[0]["indexMissing"]
            ),
            (&json!(5.0), &json!("t2"), &json!(true))
        );
        // Every row it read was wanted: no index makes that faster.
        assert_eq!(rows[1]["indexMissing"], false);
    }
}
