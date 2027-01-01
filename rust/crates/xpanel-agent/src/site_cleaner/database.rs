//! Scripts of other hosts in the pages a WordPress keeps in its database. Many are honest, a map
//! or a payment form, so each host is one thing for a person to look at.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use xpanel_core::protocol::AccountFileRequest;
use xpanel_core::{ErrorCode, Result};

use super::programs::Install;
use super::{Found, helper, joined};
use crate::crypto_util::sha256_hex;
use crate::host_call::refused;
use crate::mariadb_ops::OwnLogin;
use crate::ports::{AccountRecord, StateSnapshot};
use crate::routes::AgentAppState;

/// Rows one look notes; when these are clean, the next look comes to the others.
const ROWS: usize = 2000;
/// The size of a value a look still reads.
const VALUE_MAX: usize = 1 << 20;
/// A row as it is printed: its key and the value as hexadecimal digits.
const ROW_MAX: usize = 2 * VALUE_MAX + 64;

/// Hosts whose scripts stand in many honest pages.
const USUAL: [&str; 30] = [
    "google.com",
    "googleapis.com",
    "googletagmanager.com",
    "google-analytics.com",
    "googlesyndication.com",
    "gstatic.com",
    "youtube.com",
    "facebook.net",
    "facebook.com",
    "instagram.com",
    "twitter.com",
    "x.com",
    "tiktok.com",
    "pinterest.com",
    "linkedin.com",
    "licdn.com",
    "vimeo.com",
    "cloudflare.com",
    "cloudflareinsights.com",
    "jsdelivr.net",
    "unpkg.com",
    "jquery.com",
    "stripe.com",
    "paypal.com",
    "wp.com",
    "wordpress.com",
    "hotjar.com",
    "clarity.ms",
    "addtoany.com",
    "recaptcha.net",
];

/// The rows that hold scripts of one host.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Script {
    pub host: String,
    pub database: String,
    pub rows: Vec<Row>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Row {
    pub table: String,
    pub key: u64,
    pub sha256: String,
    pub tags: Vec<String>,
}

/// The columns of a table that hold what a page shows.
fn columns(table: &str) -> (&'static str, &'static str) {
    if table.ends_with("options") {
        ("option_id", "option_value")
    } else {
        ("ID", "post_content")
    }
}

/// `define( 'DB_NAME', 'x' );` and `$table_prefix = 'wp_';` of a `wp-config.php`.
fn settings(source: &str) -> Option<(String, String)> {
    let quoted = |text: &str| {
        let quote = text.chars().find(|c| matches!(c, '\'' | '"'))?;
        let rest = text.split_once(quote)?.1;
        Some(rest.split_once(quote)?.0.to_owned())
    };
    let line = |has: &dyn Fn(&str) -> bool| source.lines().map(str::trim).find(|l| has(l));
    let name = line(&|l| l.starts_with("define") && l.contains("DB_NAME"))?;
    let name = quoted(name.split_once(',')?.1)?;
    let prefix = quoted(line(&|l| l.starts_with("$table_prefix"))?)?;
    let plain = |s: &str| s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_');
    (plain(&prefix) && prefix.len() <= 40).then_some((name, prefix))
}

/// The script tags with an address in a text, each with its host.
fn scripts(text: &str) -> Vec<(String, String)> {
    static TAG: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(
            r#"(?is)<script\b[^>]*?\bsrc\s*=\s*\\?["']?\s*(?:https?:)?//([a-z0-9.-]+)[^>]*>(?:\s*</script>)?"#,
        )
        .expect("the expression is valid")
    });
    let found = TAG.captures_iter(text);
    found
        .map(|c| (c[1].to_ascii_lowercase(), c[0].to_owned()))
        .collect()
}

fn belongs(host: &str, to: &str) -> bool {
    host == to || host.strip_suffix(to).is_some_and(|h| h.ends_with('.'))
}

fn name(identifier: &str) -> String {
    format!("`{}`", identifier.replace('`', "``"))
}

fn text(hex_text: &str) -> Option<String> {
    String::from_utf8(hex::decode(hex_text).ok()?).ok()
}

/// Notes the scripts of other hosts than `known` in one row.
fn note(hosts: &mut BTreeMap<String, Vec<Row>>, table: &str, known: &[&str], row: &str) {
    let Some((key, value)) = row.split_once('\t') else {
        return;
    };
    let (Ok(key), Some(value)) = (key.parse(), text(value)) else {
        return;
    };
    let mut tags: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for (host, tag) in scripts(&value) {
        if !known.iter().any(|n| belongs(&host, n)) {
            tags.entry(host).or_default().insert(tag);
        }
    }
    let noted: usize = hosts.values().map(Vec::len).sum();
    for (host, tags) in tags.into_iter().take(ROWS.saturating_sub(noted)) {
        hosts.entry(host).or_default().push(Row {
            table: table.to_owned(),
            key,
            sha256: sha256_hex(value.as_bytes()),
            tags: tags.into_iter().collect(),
        });
    }
}

/// What stands in the database of one WordPress, when that is one of the account's own. It is
/// read as a user of this database only: a table may be code the account wrote.
pub(super) async fn look(
    state: &AgentAppState,
    snapshot: &StateSnapshot,
    acc: &AccountRecord,
    root: &str,
    install: &Install,
    now: &str,
) -> Result<Vec<Found>> {
    let path = format!("{}/wp-config.php", joined(root, &install.path));
    let config = helper(state, acc, AccountFileRequest::Read { path }).await;
    let config = config.unwrap_or(Value::Null);
    let Some((database, prefix)) = config["content"].as_str().and_then(settings) else {
        return Ok(Vec::new());
    };
    let own = snapshot
        .databases
        .iter()
        .any(|d| d.account_id == acc.account.id && d.name == database && d.engine == "mariadb");
    if !own {
        return Ok(Vec::new());
    }
    let domains = snapshot.domains.iter();
    let names = domains.filter(|d| d.account_id == acc.account.id);
    let known: Vec<&str> = names.map(|d| d.name.as_str()).chain(USUAL).collect();
    let mut hosts: BTreeMap<String, Vec<Row>> = BTreeMap::new();
    let login = OwnLogin::open(&state.executor, &database).await?;
    let mut read = Ok(());
    for table in ["options", "posts"].map(|t| format!("{prefix}{t}")) {
        let (key, value) = columns(&table);
        let sql = format!(
            "SET STATEMENT max_statement_time=120 FOR SELECT {key}, HEX({value}) FROM {} \
             WHERE {value} LIKE '%<script%' AND LENGTH({value}) < {VALUE_MAX}",
            name(&table)
        );
        let mut each = |row: &str| note(&mut hosts, &table, &known, row);
        match login.rows(&sql, ROW_MAX, &mut each).await {
            // A WordPress nobody has set up yet has no tables.
            Err(e) if e.code != ErrorCode::NotFound => read = Err(e),
            _ => {}
        }
    }
    login.close().await?;
    read?;
    let found = hosts
        .into_iter()
        .map(|(host, rows)| Found {
            // The host is what a person decides about, not one page that has it.
            id: sha256_hex(format!("{root}/{database}\n{host}").as_bytes())[..16].to_owned(),
            root: root.to_owned(),
            path: rows[0].table.clone(),
            reason: "database-script".to_owned(),
            certain: false,
            line: 1,
            cuts: Vec::new(),
            whole: false,
            sha256: String::new(),
            bytes: 0,
            mode: 0,
            changed_at: 0,
            found_at: now.to_owned(),
            origin: None,
            script: Some(Script {
                host,
                database: database.clone(),
                rows,
            }),
            rules: Vec::new(),
            note: None,
        })
        .collect();
    Ok(found)
}

/// A value PHP packed with the length of each text: taking a part out would break it.
fn is_packed(value: &str) -> bool {
    let start = value.trim_start().as_bytes();
    matches!(start.first(), Some(b'a' | b'O' | b's')) && start.get(1) == Some(&b':')
}

async fn value_of(login: &OwnLogin<'_>, row: &Row) -> Result<Option<String>> {
    let (key, value) = columns(&row.table);
    let mut found = None;
    let sql = format!(
        "SELECT HEX({value}) FROM {} WHERE {key} = {}",
        name(&row.table),
        row.key
    );
    let mut each = |line: &str| found = text(line);
    login.rows(&sql, ROW_MAX, &mut each).await?;
    Ok(found)
}

/// Writes `next` where the row still holds the content of `digest`. The bytes go in as they are:
/// some websites keep UTF-8 in columns that are declared as something else.
async fn write(login: &OwnLogin<'_>, row: &Row, next: &str, digest: &str) -> Result<bool> {
    let (key, value) = columns(&row.table);
    let sql = format!(
        "UPDATE {} SET {value} = UNHEX('{}') \
         WHERE {key} = {} AND SHA2({value}, 256) = '{digest}'; SELECT ROW_COUNT();",
        name(&row.table),
        hex::encode(next),
        row.key
    );
    let answer = login.run(&sql).await?;
    Ok(answer.lines().next().is_some_and(|n| n.trim() == "1"))
}

/// What a row held before and after, so that it can come back.
#[derive(Debug, Serialize, Deserialize)]
pub(super) struct Before {
    row: Row,
    value: String,
    after: String,
}

/// What taking the tags of one host out would change. Rows that changed since the look are left,
/// and a packed value is refused.
pub(super) async fn plan(state: &AgentAppState, script: &Script) -> Result<Vec<Before>> {
    let login = OwnLogin::open(&state.executor, &script.database).await?;
    let planned = async {
        let mut plan = Vec::new();
        for row in &script.rows {
            let value = value_of(&login, row).await?;
            let Some(value) = value.filter(|v| sha256_hex(v.as_bytes()) == row.sha256) else {
                continue;
            };
            if is_packed(&value) {
                return Err(refused(
                    ErrorCode::PreconditionFailed,
                    "packed_value",
                    "a setting of WordPress holds this script; remove it in the settings of WordPress",
                ));
            }
            let without = |v: String, tag: &String| v.replace(tag, "");
            let after = row.tags.iter().fold(value.clone(), without);
            plan.push(Before {
                row: row.clone(),
                value,
                after,
            });
        }
        Ok(plan)
    }
    .await;
    login.close().await?;
    planned
}

/// Writes one side of what was planned: the rows without the tags, or as they were, in each row
/// that still holds the other side. The answer is how many were written.
pub(super) async fn exchange(
    state: &AgentAppState,
    database: &str,
    plan: &[Before],
    back: bool,
) -> Result<usize> {
    let login = OwnLogin::open(&state.executor, database).await?;
    let written = async {
        let mut count = 0;
        for change in plan {
            let (now, next) = match back {
                true => (&change.after, &change.value),
                false => (&change.value, &change.after),
            };
            let digest = sha256_hex(now.as_bytes());
            count += usize::from(write(&login, &change.row, next, &digest).await?);
        }
        Ok(count)
    }
    .await;
    login.close().await?;
    written
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_configuration_names_its_database_and_prefix() {
        let config = "<?php\ndefine( 'DB_NAME', 'alice_wp' );\ndefine('DB_USER', 'u');\n$table_prefix = \"wp_\";\n";
        assert_eq!(settings(config), Some(("alice_wp".into(), "wp_".into())));
        let bad = config.replace("wp_\"", "wp`x\"");
        assert_eq!(settings(&bad), None);
    }

    #[test]
    fn a_script_is_named_by_its_host_and_taken_out_with_its_end() {
        let text = "a<script src='https://cdn.other.example/x.js'></script>b<script>own()</script><SCRIPT async src=//maps.google.com/a></SCRIPT>";
        let got = scripts(text);
        assert_eq!(got.len(), 2);
        assert_eq!(got[0].0, "cdn.other.example");
        assert!(text.replace(&got[0].1, "").starts_with("ab<script>own"));
        assert!(belongs(&got[1].0, "google.com") && !belongs("notgoogle.com", "google.com"));
        assert!(is_packed("a:1:{s:1:\"x\";}") && !is_packed("<p>a:</p>"));
    }

    #[test]
    fn rows_are_noted_by_the_hosts_they_name() {
        let row = |key: u32, text: &str| format!("{key}\t{}", hex::encode_upper(text));
        let script = |host: &str| format!("<script src=\"https://{host}/x.js\"></script>");
        let mut hosts = BTreeMap::new();
        let known = ["cedar.example"];
        let mut add = |line: String| note(&mut hosts, "wp_posts", &known, &line);
        add(row(
            1,
            &(script("one.example") + &script("cdn.cedar.example")),
        ));
        add(row(2, &script("one.example")));
        add("no row".to_owned());
        assert_eq!(hosts.keys().collect::<Vec<_>>(), ["one.example"]);
        let keys: Vec<u64> = hosts["one.example"].iter().map(|r| r.key).collect();
        assert_eq!(keys, [1, 2]);
        for key in 3..ROWS as u32 + 9 {
            note(
                &mut hosts,
                "wp_posts",
                &known,
                &row(key, &script("two.example")),
            );
        }
        assert_eq!(hosts.values().map(Vec::len).sum::<usize>(), ROWS);
    }
}
