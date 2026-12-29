//! `import server`: moves accounts and server settings of a source server here. The panel moves the
//! accounts one after the other by itself; this command chooses them, starts them and shows how they
//! go. Run again, it follows a move that still runs and starts what is left.

use crate::follow::{Followed, duration, plain, to_end};
use crate::host_key::{FETCH, is_from};
use crate::{
    CliApiMethod, CliCall, CliIo, CliResponse, CliTransportError, CliUsageError, EXIT_FAILED,
    EXIT_INTERRUPTED, EXIT_OK, Lookup, OrderedParams, Stopped, encode_uri_component, look_up, send,
};
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;
use std::future::Future;
use std::pin::Pin;
use std::time::Duration;

/// The options that stand alone, and those that take a value.
const SWITCHES: [&str; 3] = ["all", "webserver", "settings"];
const VALUED: [&str; 3] = ["account", "port", "plan"];
const PARAMETERS: [&str; 10] = [
    "host",
    "port",
    "hostKeyFingerprint",
    "plan",
    "account",
    "all",
    "webserver",
    "settings",
    "cleanup",
    "importMailRouting",
];
const POLL_INTERVAL: Duration = Duration::from_secs(2);
/// How many reads in a row may fail while the panel restarts under the move.
const READS_AWAY: usize = 60;

const MOVED: &str = "moved";
const HERE: &str = "already here";
const SKIPPED: &str = "skipped";
const FAILED: &str = "failed";
const STOPPED: &str = "stopped";
const STARTED: &str = "started";
const GOES_ON: &str = "goes on";

/// The options as they are typed, for Tab.
pub(crate) fn options() -> impl Iterator<Item = String> {
    let switches = SWITCHES.iter().map(|name| format!("--{name} "));
    switches.chain(VALUED.iter().map(|name| format!("--{name}=")))
}

/// Takes the option `arg`, with its value from the `words` after it when it stands alone, into
/// `given`; `false` for an option this command does not have.
pub(crate) fn take_option<'a>(
    arg: &str,
    words: &mut impl Iterator<Item = &'a String>,
    given: &mut OrderedParams,
) -> Result<bool, CliUsageError> {
    let option = arg.trim_start_matches("--");
    if SWITCHES.contains(&option) {
        given.insert(option.to_owned(), json!(true));
        return Ok(true);
    }
    let (name, value) = match option.split_once('=') {
        Some((name, value)) => (name, Some(value.to_owned())),
        None => (option, None),
    };
    if !VALUED.contains(&name) {
        return Ok(false);
    }
    let value = value
        .or_else(|| {
            let is_value = |word: &&String| !word.starts_with("--") && !word.contains('=');
            words.next().filter(is_value).cloned()
        })
        .filter(|value| !value.is_empty())
        .ok_or_else(|| CliUsageError::new(format!("--{name} needs a value")))?;
    if name == "account" {
        let mut accounts = given.take(name).unwrap_or_else(|| json!([]));
        if let Some(accounts) = accounts.as_array_mut() {
            accounts.push(json!(value));
        }
        given.insert(name.to_owned(), accounts);
    } else if given.has(name) {
        return Err(CliUsageError::new(format!("--{name} may be given once")));
    } else {
        given.insert(name.to_owned(), json!(value));
    }
    Ok(true)
}

/// What the command was asked to move.
struct Choice {
    all: bool,
    accounts: Vec<String>,
    web_server: bool,
    settings: bool,
}

impl Choice {
    fn read(given: &OrderedParams) -> Result<Self, CliUsageError> {
        if let Some((other, _)) = given
            .entries
            .iter()
            .find(|(key, _)| !PARAMETERS.contains(&key.as_str()))
        {
            return Err(CliUsageError::new(format!(
                "import server has no parameter {other}"
            )));
        }
        let on = |name: &str| given.get(name) == Some(&json!(true));
        let accounts = given.get("account").and_then(Value::as_array);
        let choice = Self {
            all: on("all"),
            accounts: accounts
                .into_iter()
                .flatten()
                .filter_map(|name| name.as_str().map(str::to_owned))
                .collect(),
            web_server: on("webserver"),
            settings: on("settings"),
        };
        if choice.all && !choice.accounts.is_empty() {
            return Err(CliUsageError::new("give --all or --account, not both"));
        }
        if !choice.takes_accounts() && !choice.takes_settings() {
            return Err(CliUsageError::new(
                "say what to move:\n  \
                 --all             every account\n  \
                 --account <name>  one account, by its name or one of its domains; may be repeated\n  \
                 --webserver       the PHP settings of the server (cPanel)\n  \
                 --settings        every server setting this server can take (cPanel)",
            ));
        }
        if given.has("plan") && !choice.takes_accounts() {
            return Err(CliUsageError::new(
                "--plan goes with --all or --account; the settings of a server have no plan",
            ));
        }
        Ok(choice)
    }

    fn takes_accounts(&self) -> bool {
        self.all || !self.accounts.is_empty()
    }

    fn takes_settings(&self) -> bool {
        self.web_server || self.settings
    }

    /// The user names of the chosen accounts in the list `listed`.
    fn users(&self, listed: &[Value]) -> Result<Vec<String>, CliUsageError> {
        let user = |row: &Value| row["user"].as_str().unwrap_or_default().to_owned();
        if self.all {
            // One deleted here after its import comes back only when it is named.
            let wanted = listed
                .iter()
                .filter(|row| row["standing"]["state"] != "removed");
            return Ok(wanted.map(user).collect());
        }
        let mut users = Vec::new();
        for name in &self.accounts {
            let wanted = name.trim_end_matches('.').to_lowercase();
            // The list names a site once, without its www name.
            let wanted = wanted.strip_prefix("www.").unwrap_or(&wanted);
            let is_it = |value: &Value| {
                value
                    .as_str()
                    .is_some_and(|name| name.to_lowercase() == wanted)
            };
            let row = listed.iter().find(|row| is_it(&row["user"])).or_else(|| {
                listed.iter().find(|row| {
                    is_it(&row["sourceAccount"])
                        || is_it(&row["domain"])
                        || row["domains"]
                            .as_array()
                            .is_some_and(|d| d.iter().any(is_it))
                })
            });
            let Some(row) = row else {
                return Err(CliUsageError::new(format!(
                    "the source has no account and no domain {name}; nothing was moved"
                )));
            };
            if !users.contains(&user(row)) {
                users.push(user(row));
            }
        }
        Ok(users)
    }
}

/// How one account ended, for the table and the JSON document.
struct Row {
    account: String,
    result: &'static str,
    seconds: Option<u64>,
    reason: Option<String>,
}

impl Row {
    fn new(account: &str, result: &'static str, reason: Option<&str>) -> Self {
        Self {
            account: account.to_owned(),
            result,
            seconds: None,
            reason: reason.map(str::to_owned),
        }
    }
}

/// A record of the move that this command follows.
struct Followee {
    id: String,
    user: String,
    /// How many of its jobs belong to an earlier try or were over before this command.
    seen: usize,
}

fn jobs(record: &Value) -> &[Value] {
    record["jobIds"].as_array().map_or(&[], Vec::as_slice)
}

/// The settings as the table shows them: more than ten left for one reason share one row, and
/// `--json` names each.
fn by_reason(settings: Vec<[String; 4]>) -> Vec<[String; 4]> {
    let mut left = BTreeMap::<String, usize>::new();
    for [.., reason] in settings.iter().filter(|s| !s[3].is_empty()) {
        *left.entry(reason.clone()).or_default() += 1;
    }
    left.retain(|_, count| *count > 10);
    let shared = left.iter().map(|(reason, count)| {
        let why = format!("{reason}; --json names them");
        [format!("({count} more)"), "-".into(), "-".into(), why]
    });
    // A long value would push the reason out of the terminal.
    let short = |value: &str| match value.char_indices().nth(40) {
        Some((end, _)) => format!("{}...", &value[..end]),
        None => value.to_owned(),
    };
    let alone = settings.iter().filter(|s| !left.contains_key(&s[3]));
    alone
        .map(|[id, before, now, reason]| [id.clone(), short(before), short(now), reason.clone()])
        .chain(shared)
        .collect()
}

/// The line above the accounts: how many were chosen, and why fewer are counted below it.
fn plan(chosen: usize, left: &[Row], queued: usize) -> String {
    let count = |result: &str| left.iter().filter(|row| row.result == result).count();
    let parts = [
        (count(HERE), "already here"),
        (
            count(SKIPPED),
            "cannot come (the table at the end says why)",
        ),
        (queued, "to move"),
    ];
    let told = parts.iter().filter(|(n, _)| *n > 0);
    let told: Vec<_> = told.map(|(n, what)| format!("{n} {what}")).collect();
    let accounts = if chosen == 1 { "account" } else { "accounts" };
    format!("{chosen} {accounts}: {}\n", told.join(", "))
}

/// Moves what was chosen and answers the exit status; an error is one that stopped it before the
/// accounts started. `interrupt` is Ctrl-C.
pub(crate) async fn run<I, T, Fut, S>(
    lookup: Lookup,
    io: &mut I,
    transport: &mut T,
    interrupt: Pin<&mut S>,
) -> Result<i32, Stopped>
where
    I: CliIo + ?Sized,
    T: FnMut(CliCall) -> Fut,
    Fut: Future<Output = Result<CliResponse, CliTransportError>>,
    S: Future,
{
    let choice = Choice::read(&lookup.params)?;
    let (call, mut params) = look_up(lookup, io, transport).await?;
    let mut with = match params.take("planId") {
        Some(plan) => json!({ "planId": plan }),
        None => json!({ "planFromSource": true }),
    };
    for choice in ["cleanup", "importMailRouting"] {
        if let Some(value) = params.take(choice) {
            with[choice] = value;
        }
    }
    let is_place = |key: &str| ["host", "port", "hostKeyFingerprint"].contains(&key);
    let mut server = Server {
        call,
        source: params
            .entries
            .into_iter()
            .filter(|(key, _)| is_place(key))
            .collect(),
        io,
        transport,
        interrupt,
    };

    let accounts = format!("{FETCH}/accounts");
    let listed = server.ask(&accounts, json!({})).await?;
    let panel = listed["source"]["panel"].as_str().unwrap_or_default();
    if choice.takes_settings() && panel != "cpanel" {
        return Err(CliUsageError::new(
            "the settings of a server are read from cPanel only, and this source has another panel \
             or none; nothing was moved. Each account brings its own settings",
        )
        .into());
    }
    let rows = listed["accounts"].as_array().cloned().unwrap_or_default();
    let users = choice.users(&rows)?;
    let mut request = json!({ "cpanelUsers": users, "importWith": with });
    if !users.is_empty() {
        let review = server.ask(FETCH, request.clone()).await?;
        request["reviewDigest"] = review["digest"].clone();
        if review["blocking"].as_array().is_some_and(|b| !b.is_empty()) {
            // The API says what blocks when it refuses the start, and changes nothing.
            server.ask(FETCH, request.clone()).await?;
        }
    }
    // Before the accounts, whose sites run on the PHP version and settings of the server.
    let settings = if choice.takes_settings() {
        server.take_settings(choice.settings).await?
    } else {
        Vec::new()
    };
    let mut ended = Vec::new();
    let mut interrupted = false;
    if !users.is_empty() {
        let started = server.ask(FETCH, request).await?;
        for left in started["skipped"].as_array().into_iter().flatten() {
            let result = match left["state"].as_str() {
                Some("moved") => HERE,
                Some("moving") => continue,
                _ => SKIPPED,
            };
            let user = left["user"].as_str().unwrap_or_default();
            ended.push(Row::new(user, result, left["reason"].as_str()));
        }
        let created = started["cpanelImports"].as_array().cloned();
        let queue = server.queue(&users, &created.unwrap_or_default()).await?;
        server
            .io
            .write_stderr(&plan(users.len(), &ended, queue.len()));
        if server.call.wait {
            interrupted = server.follow(queue, &mut ended).await?;
        } else {
            ended.extend(queue.iter().map(|f| Row::new(&f.user, STARTED, None)));
        }
    }

    let place = |row: &Row| users.iter().position(|user| *user == row.account);
    ended.sort_by_key(place);
    if choice.all {
        let gone = "it was imported from this source before, and its account here is gone; --account brings it again";
        let removed = rows
            .iter()
            .filter(|row| row["standing"]["state"] == "removed")
            .filter_map(|row| row["user"].as_str());
        ended.extend(removed.map(|user| Row::new(user, SKIPPED, Some(gone))));
        let unnamed = "its name on the source cannot be used here; move it with a backup file";
        let unlisted = listed["source"]["unlisted"].as_array();
        let unlisted = unlisted.into_iter().flatten().filter_map(Value::as_str);
        ended.extend(unlisted.map(|name| Row::new(name, SKIPPED, Some(unnamed))));
        if let Some(more @ 1..) = listed["source"]["unlistedMore"].as_u64() {
            ended.push(Row::new(&format!("({more} more)"), SKIPPED, Some(unnamed)));
        }
    }

    let text = if server.call.json {
        let accounts: Vec<Value> = ended
            .iter()
            .map(|r| {
                json!({ "account": r.account, "result": r.result, "seconds": r.seconds, "reason": r.reason })
            })
            .collect();
        let settings: Vec<Value> = settings
            .iter()
            .map(|[id, before, now, reason]| {
                json!({ "setting": id, "before": before, "now": now, "reason": reason })
            })
            .collect();
        let host = &server.source["host"];
        let data = json!({ "host": host, "settings": settings, "accounts": accounts });
        format!("{}\n", json!({ "data": data }))
    } else {
        server.io.write_stderr("\n");
        let mut text = String::new();
        if choice.takes_settings() {
            let head = ["setting", "before", "now", "reason"];
            text.push_str(&table(head, &by_reason(settings)));
        }
        if choice.takes_accounts() {
            if !text.is_empty() {
                text.push('\n');
            }
            let cells: Vec<_> = ended
                .iter()
                .map(|r| {
                    let time = r.seconds.map(duration).unwrap_or_default();
                    let reason = r.reason.clone().unwrap_or_default();
                    [r.account.clone(), r.result.to_owned(), time, reason]
                })
                .collect();
            text.push_str(&table(["account", "result", "time", "reason"], &cells));
        }
        text
    };
    server.io.write_stdout(text.as_bytes());
    let good = |r: &Row| matches!(r.result, MOVED | HERE | STARTED);
    Ok(if interrupted {
        EXIT_INTERRUPTED
    } else if ended.iter().all(good) {
        EXIT_OK
    } else {
        EXIT_FAILED
    })
}

fn table(head: [&str; 4], rows: &[[String; 4]]) -> String {
    let lines: Vec<[String; 4]> = std::iter::once(head.map(str::to_owned))
        .chain(
            rows.iter()
                .map(|row| row.each_ref().map(|cell| plain(cell))),
        )
        .collect();
    let width = |column: usize| {
        let cells = lines.iter().map(|line| line[column].chars().count());
        cells.max().unwrap_or(0)
    };
    let (first, second, third) = (width(0), width(1), width(2));
    lines
        .iter()
        .map(|[a, b, c, d]| {
            let line = format!("{a:first$}  {b:second$}  {c:third$}  {d}");
            format!("{}\n", line.trim_end())
        })
        .collect()
}

/// A setting's value as one cell: the settings of a PHP version are many, so they are counted.
fn cell(value: &Value) -> String {
    match value {
        Value::Null => "-".to_owned(),
        Value::String(text) => text.clone(),
        Value::Array(items) => items.iter().map(cell).collect::<Vec<_>>().join(", "),
        Value::Object(values) => format!("{} values", values.len()),
        other => other.to_string(),
    }
}

/// The move of one server: where it comes from, and the reader who started it.
struct Server<'a, I: ?Sized, T, S> {
    /// The command's own call, which reads the imports here.
    call: CliCall,
    /// The host, the port and the confirmed host key.
    source: Map<String, Value>,
    io: &'a mut I,
    transport: &'a mut T,
    interrupt: Pin<&'a mut S>,
}

impl<I, T, Fut, S> Server<'_, I, T, S>
where
    I: CliIo + ?Sized,
    T: FnMut(CliCall) -> Fut,
    Fut: Future<Output = Result<CliResponse, CliTransportError>>,
    S: Future,
{
    /// Posts `more` with the source to `path`.
    async fn ask(&mut self, path: &str, more: Value) -> Result<Value, Stopped> {
        let mut body = self.source.clone();
        body.extend(more.as_object().cloned().unwrap_or_default());
        let call = CliCall {
            method: CliApiMethod::Post,
            path: path.to_owned(),
            body: Some(body),
            ..self.call.clone()
        };
        send(self.transport, call).await
    }

    /// Takes the settings that differ, all of them or those of PHP: what each was, what it is now
    /// and why one was left.
    async fn take_settings(&mut self, all: bool) -> Result<Vec<[String; 4]>, Stopped> {
        let path = format!("{FETCH}/settings");
        let review = self.ask(&path, json!({})).await?;
        let items = review["items"].as_array().cloned().unwrap_or_default();
        let items: Vec<&Value> = items
            .iter()
            .filter(|item| (all || item["group"] == "php") && item["state"] != "same")
            .collect();
        let is_change = |item: &&&Value| item["state"] == "change";
        let changes: Vec<&Value> = items.iter().filter(is_change).map(|i| &i["id"]).collect();
        if !changes.is_empty() {
            let apply = json!({ "digest": review["digest"], "items": changes });
            self.ask(&format!("{path}/apply"), apply).await?;
        }
        self.io.write_stderr(&format!(
            "{} of the server's settings changed\n",
            changes.len()
        ));
        Ok(items
            .iter()
            .map(|item| {
                let here = cell(&item["here"]);
                let now = if is_change(&item) {
                    cell(&item["value"])
                } else {
                    here.clone()
                };
                let reason = item["reason"].as_str().unwrap_or_default().to_owned();
                [cell(&item["id"]), here, now, reason]
            })
            .collect())
    }

    /// The accounts of `users` that are on their way: those just `created`, and those of an earlier
    /// move that still runs.
    async fn queue(
        &mut self,
        users: &[String],
        created: &[Value],
    ) -> Result<Vec<Followee>, Stopped> {
        let followee = |record: &Value, seen: usize| Followee {
            id: record["id"].as_str().unwrap_or_default().to_owned(),
            user: record["ssh"]["cpanelUser"]
                .as_str()
                .unwrap_or_default()
                .to_owned(),
            seen,
        };
        let (new, earlier): (Vec<&Value>, Vec<&Value>);
        let saved = send(self.transport, self.call.clone()).await?;
        let is_new = |record: &Value| created.iter().any(|new| new["id"] == record["id"]);
        let runs = |record: &&Value| {
            is_from(record, &self.source["host"], &self.source["port"])
                && record["running"] == true
                && !is_new(record)
                && users
                    .iter()
                    .any(|user| record["ssh"]["cpanelUser"] == user.as_str())
        };
        let imports = saved["cpanelImports"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        // The list is newest first, and the queue goes from its first to its last.
        earlier = imports.iter().rev().filter(runs).collect();
        new = created.iter().collect();
        let at_work = |r: &&Value| followee(r, jobs(r).len().saturating_sub(1));
        let mut queue: Vec<Followee> = earlier.iter().map(at_work).collect();
        queue.extend(new.iter().map(|r| followee(r, jobs(r).len())));
        Ok(queue)
    }

    /// The record `id` as it is now; `Null` when it was taken out.
    async fn record(&mut self, id: &str) -> Result<Value, Stopped> {
        let mut away = 0;
        loop {
            match send(self.transport, self.call.clone()).await {
                Ok(mut saved) => {
                    let mut records = saved["cpanelImports"].as_array_mut().into_iter().flatten();
                    let found = records.find(|record| record["id"] == id);
                    return Ok(found.map(Value::take).unwrap_or_default());
                }
                Err(Stopped::Usage(why)) => return Err(why.into()),
                Err(why) if away == READS_AWAY => return Err(why),
                Err(_) => away += 1,
            }
            tokio::time::sleep(POLL_INTERVAL).await;
        }
    }

    /// Shows the accounts of `queue` until the last one ended, and adds how each did to `rows`.
    /// Answers whether Ctrl-C came first.
    async fn follow(&mut self, queue: Vec<Followee>, rows: &mut Vec<Row>) -> Result<bool, Stopped> {
        let count = queue.len();
        let mut queue = queue.into_iter().enumerate();
        while let Some((at, account)) = queue.next() {
            let line = format!("[{}/{count}] {}\n", at + 1, plain(&account.user));
            self.io.write_stderr(&line);
            let Some(row) = self.one(&account).await? else {
                let port = match &self.source["port"] {
                    port if *port == 22 => String::new(),
                    port => format!(" port:={port}"),
                };
                self.io.write_stderr(&format!(
                    "The move goes on in the panel. Run the same command to follow it again, or\n  \
                     {} import stop {}{port}\nto end it after the account it works on.\n",
                    self.call.command.as_str(),
                    self.source["host"].as_str().unwrap_or_default()
                ));
                rows.push(Row::new(&account.user, GOES_ON, None));
                rows.extend(queue.map(|(_, left)| Row::new(&left.user, GOES_ON, None)));
                return Ok(true);
            };
            let how = match (&row.reason, row.seconds) {
                (Some(reason), _) => format!(": {}", plain(reason)),
                (None, Some(seconds)) => format!(" in {}", duration(seconds)),
                (None, None) => String::new(),
            };
            self.io.write_stderr(&format!("  {}{how}\n", row.result));
            rows.push(row);
        }
        Ok(false)
    }

    /// Follows the jobs of one account until its record settles; `None` when Ctrl-C came first.
    async fn one(&mut self, account: &Followee) -> Result<Option<Row>, Stopped> {
        let mut seen = account.seen;
        loop {
            let record = self.record(&account.id).await?;
            // One that is over already is shown as it ended: a short one runs between two reads.
            if record["state"] != "queued"
                && let Some(id) = jobs(&record).get(seen).and_then(Value::as_str)
            {
                seen += 1;
                let read = CliCall {
                    path: format!("/api/jobs/{}", encode_uri_component(id)),
                    ..self.call.clone()
                };
                // A job that cannot be read is no fault of the move: its record tells how it ends.
                if let Ok(started) = send(self.transport, read).await {
                    let interrupt = self.interrupt.as_mut();
                    let call = self.call.clone();
                    if let Followed::Interrupted =
                        to_end(&call, started, self.io, self.transport, interrupt).await
                    {
                        return Ok(None);
                    }
                }
                continue;
            }
            if record["running"] != true {
                let (result, reason) = match record["state"].as_str() {
                    Some("imported" | "syncing") => (MOVED, None),
                    Some("failed") => (FAILED, record["error"].as_str()),
                    _ => (STOPPED, Some("taken out of the queue before its turn")),
                };
                let mut row = Row::new(&account.user, result, reason);
                row.seconds = record["seconds"].as_u64();
                return Ok(Some(row));
            }
            tokio::select! {
                biased;
                _ = &mut self.interrupt => return Ok(None),
                () = tokio::time::sleep(POLL_INTERVAL) => {}
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::{MockIo, s};
    use crate::{CliApiCommand, CliInvocation, EXIT_USAGE, parse_cli_args, run_cli_api};

    /// A server that takes the accounts of the source `old.example`, answering as the API does: one
    /// read of the records moves the first account of its queue one state on.
    #[derive(Default)]
    struct Panel {
        panel: &'static str,
        /// What the source lists beside its accounts.
        more: Value,
        accounts: Vec<Value>,
        /// The saved records, newest first.
        records: Vec<Value>,
        /// What the import of an account fails with, and what the review is refused with.
        failing: Vec<(&'static str, &'static str)>,
        blocking: Option<&'static str>,
        /// Ends the wait of the next job as Ctrl-C does.
        interrupt: Option<tokio::sync::oneshot::Sender<()>>,
        /// The job at work goes on after that.
        held: bool,
        /// The import of an account is over before the records are read again.
        quick: bool,
        /// Whether the job at work was read to its end.
        followed: bool,
        /// The requests that changed something, as their last path part and body.
        changes: Vec<(String, Value)>,
    }

    fn panel(users: &[&str]) -> Panel {
        let row = |u: &&str| json!({ "user": u, "domain": format!("{u}.example"), "domains": [format!("shop.{u}.example")], "standing": null });
        Panel {
            panel: "cpanel",
            more: json!({}),
            accounts: users.iter().map(row).collect(),
            ..Panel::default()
        }
    }

    fn record(user: &str, state: &str, running: bool) -> Value {
        json!({
            "id": format!("i-{user}"), "state": state, "running": running, "error": null, "jobIds": [],
            "ssh": { "host": "old.example", "port": 22, "hostKeyFingerprint": "SHA256:k", "cpanelUser": user },
        })
    }

    impl Panel {
        /// What the queue did since the last read.
        fn go_on(&mut self) {
            let Some(rec) = self.records.iter_mut().rev().find(|r| r["running"] == true) else {
                return;
            };
            let user = rec["ssh"]["cpanelUser"].as_str().unwrap().to_owned();
            if rec["state"] != "queued" && !std::mem::take(&mut self.followed) {
                return;
            }
            let next = match rec["state"].as_str().unwrap() {
                "queued" => "fetching",
                "fetching" => "importing",
                _ => "imported",
            };
            if next != "imported" {
                let job = json!(format!("{next}-{user}"));
                rec["jobIds"].as_array_mut().unwrap().push(job);
            }
            let ends = next == "imported" || (self.quick && next == "importing");
            rec["state"] = json!(if ends { "imported" } else { next });
            if ends {
                rec["running"] = json!(false);
                rec["seconds"] = json!(75);
                if let Some((_, why)) = self.failing.iter().find(|(name, _)| *name == user) {
                    rec["state"] = json!("failed");
                    rec["error"] = json!(why);
                }
            }
        }

        fn answer(&mut self, call: &CliCall) -> (u16, Value) {
            let body = call.body.clone().map_or(Value::Null, Value::Object);
            if call.method == CliApiMethod::Get {
                if let Some(id) = call.path.strip_prefix("/api/jobs/") {
                    if let Some(interrupt) = self.interrupt.take() {
                        interrupt.send(()).unwrap();
                        self.held = true;
                    }
                    let ended = if self.held {
                        "running"
                    } else {
                        self.followed = true;
                        "succeeded"
                    };
                    let job = json!({ "id": id, "status": ended, "summary": format!("Job {id}") });
                    return (200, json!({ "job": job }));
                }
                assert_eq!(call.path, "/api/transfers/sessions");
                self.go_on();
                return (200, json!({ "cpanelImports": self.records }));
            }
            assert_eq!(body["host"], "old.example");
            assert_eq!(body["hostKeyFingerprint"], "SHA256:k");
            let what = call.path.strip_prefix(FETCH).unwrap().to_owned();
            match what.as_str() {
                "/accounts" => {
                    let mut source = self.more.clone();
                    source["panel"] = json!(self.panel);
                    (200, json!({ "source": source, "accounts": self.accounts }))
                }
                "/settings" => {
                    let item = |id: &str, group: &str, state: &str, reason: Value| json!({ "id": id, "group": group, "state": state, "here": null, "value": "8.3", "reason": reason });
                    let items = json!([
                        item("defaultPhpVersion", "php", "change", Value::Null),
                        item("phpIni:8.3", "php", "same", Value::Null),
                        item(
                            "phpIni:7.4",
                            "php",
                            "blocked",
                            json!("PHP 7.4 is not installed here")
                        ),
                        item("nameservers", "server", "change", Value::Null),
                    ]);
                    (200, json!({ "digest": "s1", "items": items }))
                }
                "/settings/apply" => {
                    self.changes.push((what, body.clone()));
                    (200, json!({ "applied": body["items"] }))
                }
                "" => self.start(body),
                other => panic!("unexpected call {other}"),
            }
        }

        fn start(&mut self, body: Value) -> (u16, Value) {
            let state = |user: &Value| {
                let row = self.accounts.iter().find(|a| a["user"] == *user).unwrap();
                row["standing"]["state"]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned()
            };
            let users = body["cpanelUsers"].as_array().unwrap().clone();
            let (left, taken): (Vec<Value>, Vec<Value>) = users
                .into_iter()
                .partition(|u| ["moved", "moving", "taken"].contains(&state(u).as_str()));
            let skipped: Vec<Value> = left
                .iter()
                .map(|u| {
                    let state = state(u);
                    let reason = (state == "taken").then_some("the name is in use here");
                    json!({ "user": u, "state": state, "reason": reason })
                })
                .collect();
            if body["reviewDigest"].is_null() {
                let blocking: Vec<&str> = self.blocking.iter().map(|_| "stagingSpace").collect();
                return (
                    200,
                    json!({ "digest": "d1", "blocking": blocking, "skipped": skipped }),
                );
            }
            assert_eq!(body["reviewDigest"], "d1");
            if let Some(why) = self.blocking {
                return (412, json!({ "message": why }));
            }
            self.changes.push((String::new(), body));
            let mut created = Vec::new();
            for user in taken {
                let made = record(user.as_str().unwrap(), "queued", true);
                self.records.insert(0, made.clone());
                created.push(made);
            }
            (201, json!({ "cpanelImports": created, "skipped": skipped }))
        }

        fn reply(&mut self, call: &CliCall) -> CliResponse {
            let (status, body) = if call.path == "/api/plans" {
                (200, json!({ "plans": [{ "id": "p1", "name": "Small" }] }))
            } else {
                self.answer(call)
            };
            CliResponse {
                status,
                content_type: "application/json".to_owned(),
                body: body.to_string().into_bytes(),
            }
        }

        async fn run(&mut self, more: &[&str]) -> (i32, MockIo) {
            let mut io = MockIo::new(None, None);
            let argv = [&["import", "server", "old.example"][..], more].concat();
            let argv = [&argv[..], &["hostKeyFingerprint=SHA256:k"]].concat();
            let transport = |call: CliCall| std::future::ready(Ok(self.reply(&call)));
            let exit = run_cli_api(CliApiCommand::Xwhmapi, &s(&argv), &mut io, transport).await;
            (exit, io)
        }

        /// The accounts and the choices of the only move that was started.
        fn started(&self) -> (Value, Value) {
            let moves: Vec<_> = self
                .changes
                .iter()
                .filter(|(what, _)| what.is_empty())
                .collect();
            assert_eq!(moves.len(), 1);
            (
                moves[0].1["cpanelUsers"].clone(),
                moves[0].1["importWith"].clone(),
            )
        }
    }

    #[tokio::test(start_paused = true)]
    async fn all_accounts_start_with_one_request_and_are_followed_one_after_the_other() {
        let mut panel = panel(&["alice", "bob"]);
        panel.failing = vec![("bob", "disk full")];
        let (exit, io) = panel.run(&["--all"]).await;
        assert_eq!(exit, EXIT_FAILED, "{}", io.stderr);
        let with = json!({ "planFromSource": true });
        assert_eq!(panel.started(), (json!(["alice", "bob"]), with));
        let said = [
            "2 accounts: 2 to move\n",
            "[1/2] alice\n",
            "Job fetching-alice: done\n",
            "Job importing-alice: done\n",
            "  moved in 1m 15s\n",
            "[2/2] bob\n",
            "Job fetching-bob: done\n",
            "Job importing-bob: done\n",
            "  failed: disk full\n",
        ];
        let mut from = 0;
        for line in said {
            let at = io.stderr[from..].find(line);
            from += at.unwrap_or_else(|| panic!("{line} after {from} in {}", io.stderr));
        }
        assert_eq!(
            io.stdout_str(),
            "account  result  time    reason\nalice    moved   1m 15s\nbob      failed  1m 15s  disk full\n"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn an_import_that_ends_between_two_reads_is_shown_too() {
        let mut panel = panel(&["alice"]);
        panel.quick = true;
        let (exit, io) = panel.run(&["--all"]).await;
        assert_eq!(exit, EXIT_OK, "{}", io.stderr);
        let end = "Job importing-alice: done\n  moved in 1m 15s\n";
        assert!(io.stderr.contains(end), "{}", io.stderr);
    }

    #[tokio::test(start_paused = true)]
    async fn what_is_here_is_told_and_one_deleted_since_comes_back_only_by_name() {
        let mut server = panel(&["done", "other", "gone", "new"]);
        for (at, state) in [(0, "moved"), (1, "taken"), (2, "removed")] {
            server.accounts[at]["standing"] = json!({ "state": state });
        }
        server.more = json!({ "unlisted": ["Bad Name"], "unlistedMore": 2 });
        let (exit, io) = server.run(&["--all", "--json"]).await;
        assert_eq!(exit, EXIT_FAILED);
        assert_eq!(server.started().0, json!(["done", "other", "new"]));
        let told = "3 accounts: 1 already here, 1 cannot come (the table at the end says why), 1 to move\n[1/1] new\n";
        assert!(io.stderr.contains(told), "{}", io.stderr);
        let out = io.stdout_str();
        let last: Value = serde_json::from_str(out.lines().last().unwrap()).unwrap();
        assert_eq!(last["data"]["host"], "old.example");
        let rows: Vec<_> = last["data"]["accounts"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| {
                (
                    r["account"].as_str().unwrap(),
                    r["result"].as_str().unwrap(),
                )
            })
            .collect();
        assert_eq!(
            rows,
            [
                ("done", HERE),
                ("other", SKIPPED),
                ("new", MOVED),
                ("gone", SKIPPED),
                ("Bad Name", SKIPPED),
                ("(2 more)", SKIPPED),
            ]
        );
        assert_eq!(
            last["data"]["accounts"][1]["reason"],
            "the name is in use here"
        );
        server.changes.clear();
        let (exit, _) = server.run(&["--account", "gone"]).await;
        assert_eq!((exit, server.started().0), (EXIT_OK, json!(["gone"])));
    }

    #[tokio::test(start_paused = true)]
    async fn accounts_are_named_by_user_or_by_any_of_their_domains() {
        let mut server = panel(&["alice", "bob", "carol"]);
        let argv = [
            "--account",
            "www.Shop.Bob.example",
            "--account=alice",
            "--account=bob",
            "--plan",
            "Small",
            "cleanup=none",
        ];
        let (exit, io) = server.run(&argv).await;
        assert_eq!(exit, EXIT_OK, "{}", io.stderr);
        let with = json!({ "planId": "p1", "cleanup": "none" });
        assert_eq!(server.started(), (json!(["bob", "alice"]), with));

        for (wrong, why) in [
            (
                &["--account", "dave.example"][..],
                "no account and no domain dave.example",
            ),
            (
                &["--account=alice", "--account=dave"],
                "no domain dave; nothing was moved",
            ),
            (&["--account"], "--account needs a value"),
            (&["--account", "--all"], "--account needs a value"),
            (&["--all", "--account=alice"], "not both"),
            (&[], "say what to move"),
            (&["--every"], "unknown option --every"),
            (&["--all", "acount=bob"], "no parameter acount"),
            (&["--webserver", "--plan=Small"], "--plan goes with"),
        ] {
            let mut server = panel(&["alice"]);
            let (exit, io) = server.run(wrong).await;
            assert_eq!((exit, server.changes.len()), (EXIT_USAGE, 0), "{wrong:?}");
            assert!(io.stderr.contains(why), "{}", io.stderr);
        }
    }

    #[test]
    fn many_settings_left_for_one_reason_share_a_row() {
        let row = |id: String, why: &str| [id, "-".into(), "-".into(), why.into()];
        let mut settings = vec![row("changed".into(), ""), row("own".into(), "kept")];
        settings.extend((0..10).map(|n| row(format!("a{n}"), "ten")));
        assert_eq!(by_reason(settings.clone()), settings);
        settings.push(row("a10".into(), "ten"));
        let shared = row("(11 more)".into(), "ten; --json names them");
        let shown = [settings[0].clone(), settings[1].clone(), shared];
        assert_eq!(by_reason(settings), shown);
        let mut long = row("features".into(), "kept");
        long[2] = "x".repeat(41);
        let told = by_reason(vec![long]);
        assert_eq!(told[0][2], format!("{}...", "x".repeat(40)));
    }

    #[tokio::test(start_paused = true)]
    async fn the_settings_of_the_server_change_only_when_asked_and_before_the_accounts() {
        let mut server = panel(&["alice"]);
        let (exit, io) = server.run(&["--webserver"]).await;
        assert_eq!(exit, EXIT_OK, "{}", io.stderr);
        let (what, apply) = &server.changes[0];
        assert_eq!(
            (what.as_str(), server.changes.len()),
            ("/settings/apply", 1)
        );
        assert_eq!(
            (&apply["items"], &apply["digest"]),
            (&json!(["defaultPhpVersion"]), &json!("s1"))
        );
        assert_eq!(
            io.stdout_str(),
            "setting            before  now  reason\n\
             defaultPhpVersion  -       8.3\n\
             phpIni:7.4         -       -    PHP 7.4 is not installed here\n"
        );
        server.changes.clear();
        let (exit, _) = server.run(&["--all", "--settings"]).await;
        assert_eq!(exit, EXIT_OK);
        assert_eq!(
            server.changes[0].1["items"],
            json!(["defaultPhpVersion", "nameservers"])
        );
        assert_eq!(server.started().0, json!(["alice"]));

        // Another panel's settings are not read, and accounts that cannot start leave them alone.
        let mut plesk = panel(&["alice"]);
        plesk.panel = "plesk";
        let (exit, io) = plesk.run(&["--all", "--webserver"]).await;
        assert_eq!((exit, plesk.changes.len()), (EXIT_USAGE, 0));
        assert!(io.stderr.contains("read from cPanel only"), "{}", io.stderr);
        let mut full = panel(&["alice"]);
        full.blocking = Some("this server needs 9 GB of free space");
        let (exit, io) = full.run(&["--all", "--webserver"]).await;
        assert_eq!((exit, full.changes.len()), (crate::EXIT_REFUSED, 0));
        assert!(io.stdout_str().contains("needs 9 GB"));
    }

    #[tokio::test(start_paused = true)]
    async fn ctrl_c_only_stops_showing_and_the_same_command_shows_the_move_again() {
        let mut panel = panel(&["alice", "bob"]);
        let (interrupt, pressed) = tokio::sync::oneshot::channel();
        panel.interrupt = Some(interrupt);
        let mut io = MockIo::new(None, None);
        let argv = s(&[
            "import",
            "server",
            "old.example",
            "--all",
            "hostKeyFingerprint=SHA256:k",
        ]);
        let Ok(CliInvocation::Lookup(lookup)) =
            parse_cli_args(CliApiCommand::Xwhmapi, &argv, &mut io)
        else {
            panic!("import server looks up its host key");
        };
        let mut transport = |call: CliCall| std::future::ready(Ok(panel.reply(&call)));
        let pressed = std::pin::pin!(pressed);
        let exit = run(lookup, &mut io, &mut transport, pressed).await;
        assert!(matches!(exit, Ok(EXIT_INTERRUPTED)));
        assert!(
            io.stderr.contains("xwhmapi import stop old.example"),
            "{}",
            io.stderr
        );
        let out = io.stdout_str();
        assert!(
            out.contains("alice    goes on\nbob      goes on\n"),
            "{out}"
        );

        panel.changes.clear();
        panel.held = false;
        for account in &mut panel.accounts {
            account["standing"] = json!({ "state": "moving" });
        }
        let (exit, io) = panel.run(&["--all"]).await;
        assert_eq!(exit, EXIT_OK, "{}", io.stderr);
        assert_eq!(panel.records.len(), 2, "no account starts twice");
        assert!(
            io.stdout_str()
                .contains("alice    moved   1m 15s\nbob      moved   1m 15s")
        );

        // Without waiting, the command ends as soon as the move runs.
        panel.accounts[0]["standing"] = json!({ "state": "failed" });
        let (exit, io) = panel.run(&["--account=alice", "--no-wait"]).await;
        assert_eq!(
            (exit, io.stdout_str().contains("alice    started")),
            (EXIT_OK, true)
        );
    }
}
