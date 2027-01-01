//! Taking something out of a website, and putting it back.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use time::{Duration, OffsetDateTime};
use xpanel_core::protocol::{AccountFileRequest, TrashItem, without};
use xpanel_core::{ErrorCode, Result, XpanelError};

use super::{
    DIR, Found, KEEP_DAYS, Original, Record, Turn, WRITES, allowed, database, helper, iso, site_of,
    update,
};
use crate::account_software::{AccountRun, account_command};
use crate::antivirus::{QUARANTINE_DIR, quarantine_folder};
use crate::crypto_util::{base64_decode, base64_encode, sha256_hex};
use crate::host_call::refused;
use crate::ports::{AccountRecord, DomainRecord, StateSnapshot};
use crate::routes::AgentAppState;
use crate::site_health::answer;
use crate::state_store::{atomic_write_json, read_json_if_exists};

/// PHP looks for a changed file every two seconds; a site is asked after that.
const SETTLE: std::time::Duration = std::time::Duration::from_secs(3);
/// What a page shows of a file: lines before the first marked one, lines in all, letters of one.
const LINES_BEFORE: usize = 6;
const LINES: usize = 60;
const LETTERS: usize = 400;

/// What the last cleaning or update in the account did.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Outcome {
    pub domain: String,
    pub at: String,
    pub cleaned: usize,
    pub left: Vec<Left>,
    /// The program an update was for.
    pub program: Option<String>,
}

/// Something that stays as it was, and why.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Left {
    pub path: String,
    pub reason: String,
}

/// How a finding is taken out: its publisher's `original` comes back, the marked lines are
/// `cut`, the file is `taken` out of the website, or a `script` goes out of the database.
pub(super) fn way(found: &Found) -> &'static str {
    match (&found.script, &found.origin) {
        (Some(_), _) => "script",
        (_, Some(origin)) if origin.known => "original",
        _ if !found.whole && !found.cuts.is_empty() => "cut",
        _ => "taken",
    }
}

fn place(found: &Found) -> String {
    format!("{}/{}", found.root, found.path)
}

pub(super) fn held(id: &str) -> String {
    format!("{QUARANTINE_DIR}/{id}")
}

/// Rows of a database as they were, outside the home: they are not the account's files.
fn rows_file(id: &str) -> PathBuf {
    Path::new(DIR).join("rows").join(format!("{id}.json"))
}

async fn read(state: &AgentAppState, acc: &AccountRecord, path: String) -> Result<Vec<u8>> {
    let got = helper(state, acc, AccountFileRequest::GetBytes { path }).await?;
    let text = got["contentBase64"].as_str().unwrap_or_default();
    base64_decode(text).ok_or_else(|| {
        crate::error::xpanel_err(ErrorCode::ServiceUnavailable, "the file could not be read")
    })
}

async fn write(
    state: &AgentAppState,
    acc: &AccountRecord,
    path: String,
    content: &[u8],
    mode: u32,
) -> Result<()> {
    let request = AccountFileRequest::PutBytes {
        path,
        content_base64: base64_encode(content),
        overwrite: true,
        mode: allowed(mode),
    };
    helper(state, acc, request).await.map(drop)
}

fn changed() -> XpanelError {
    refused(
        ErrorCode::Conflict,
        "changed",
        "this file changed since it was checked; check the website again",
    )
}

async fn digest(state: &AgentAppState, acc: &AccountRecord, path: String) -> Result<String> {
    let got = helper(state, acc, AccountFileRequest::Digest { path }).await?;
    Ok(got["sha256"].as_str().unwrap_or_default().to_owned())
}

/// Refuses a file that is not as it was judged.
async fn same(state: &AgentAppState, acc: &AccountRecord, found: &Found) -> Result<()> {
    if found.sha256.is_empty() {
        return Err(refused(
            ErrorCode::LimitExceeded,
            "too_large",
            "this file is too large to be compared; look at it and remove it by hand",
        ));
    }
    match digest(state, acc, place(found)).await? == found.sha256 {
        true => Ok(()),
        false => Err(changed()),
    }
}

/// The file as it was judged; anything else is refused.
async fn judged(state: &AgentAppState, acc: &AccountRecord, found: &Found) -> Result<Vec<u8>> {
    let content = read(state, acc, place(found)).await?;
    if sha256_hex(&content) == found.sha256 {
        Ok(content)
    } else {
        Err(changed())
    }
}

/// Whether PHP of the site's version still reads the program; it is not run.
async fn is_readable(
    state: &AgentAppState,
    acc: &AccountRecord,
    domain: &DomainRecord,
    program: &[u8],
) -> Result<bool> {
    let missing = || {
        refused(
            ErrorCode::PreconditionFailed,
            "php_missing",
            "this website has no PHP that could check the cleaned file",
        )
    };
    let version = &domain.php.as_ref().ok_or_else(missing)?.version;
    let profile = xpanel_os::profiles::profile_for_supported_os(&state.os)?;
    let programs = [profile.php_binary(version)?, profile.lsphp_cli(version)?];
    let php = programs.into_iter().find(|p| Path::new(p).exists());
    let command = [php.ok_or_else(missing)?, "-n".to_owned(), "-l".to_owned()];
    let run = AccountRun {
        unit: None,
        cwd: None,
        env: Vec::new(),
        max_secs: 20,
        properties: &["MemoryMax=256M", "TasksMax=16"],
        writable_home: false,
    };
    let argv = account_command(acc, &run, &command)?;
    let done = state
        .executor
        .run_command_input(&argv, None, Some(program))
        .await?;
    Ok(done.ok)
}

/// What stands in the file afterwards; nothing for a way that writes no file.
async fn replacement(
    state: &AgentAppState,
    acc: &AccountRecord,
    domain: &DomainRecord,
    found: &Found,
    now: &[u8],
) -> Result<Option<Vec<u8>>> {
    match (way(found), &found.origin) {
        ("original", Some(origin)) => origin.software.file(&origin.path).await.map(Some),
        ("cut", _) => {
            let kept = without(now, &found.cuts);
            let program = !found.path.ends_with(".htaccess") && !found.path.ends_with(".user.ini");
            if program && !is_readable(state, acc, domain, &kept).await? {
                return Err(refused(
                    ErrorCode::PreconditionFailed,
                    "not_readable",
                    "PHP cannot read this file without the marked lines; a person has to repair it",
                ));
            }
            Ok(Some(kept))
        }
        _ => Ok(None),
    }
}

/// What taking a finding out does, worked out before anything changes.
enum Change {
    Rows(Vec<database::Before>),
    Take,
    Write(Vec<u8>),
}

async fn planned(
    state: &AgentAppState,
    acc: &AccountRecord,
    domain: &DomainRecord,
    found: &Found,
) -> Result<Change> {
    if let Some(script) = &found.script {
        let rows = database::plan(state, script).await?;
        return match rows.is_empty() {
            true => Err(changed()),
            false => Ok(Change::Rows(rows)),
        };
    }
    same(state, acc, found).await?;
    let now = match way(found) {
        "cut" => judged(state, acc, found).await?,
        _ => Vec::new(),
    };
    let next = replacement(state, acc, domain, found, &now).await?;
    Ok(next.map_or(Change::Take, Change::Write))
}

/// Does it, with what was there before in the account's quarantine folder, or for rows beside
/// the records of this module.
async fn carry_out(
    state: &AgentAppState,
    acc: &AccountRecord,
    found: &Found,
    id: &str,
    change: &Change,
) -> Result<()> {
    let (path, destination) = (place(found), held(id));
    match (change, &found.script) {
        (Change::Rows(rows), Some(script)) => {
            atomic_write_json(&rows_file(id), rows, 0o600)?;
            match database::exchange(state, &script.database, rows, false).await? {
                0 => Err(changed()),
                _ => Ok(()),
            }
        }
        (Change::Write(next), _) => {
            quarantine_folder(state, acc).await?;
            let from = path.clone();
            let copy = AccountFileRequest::Copy {
                path: from,
                destination,
            };
            helper(state, acc, copy).await?;
            write(state, acc, path, next, found.mode).await
        }
        _ => {
            quarantine_folder(state, acc).await?;
            let take = AccountFileRequest::Move { path, destination };
            helper(state, acc, take).await.map(drop)
        }
    }
}

/// After a change that failed: whether everything is as it was. Rows that were written go back.
async fn is_as_before(
    state: &AgentAppState,
    acc: &AccountRecord,
    found: &Found,
    change: &Change,
) -> bool {
    match (change, &found.script) {
        (Change::Rows(rows), Some(script)) => {
            let back = database::exchange(state, &script.database, rows, true).await;
            back.is_ok()
        }
        _ => same(state, acc, found).await.is_ok(),
    }
}

/// Deletes what is kept of one change; `false` when it is still there.
async fn drop_kept(state: &AgentAppState, acc: &AccountRecord, original: &Original) -> bool {
    if original.found.script.is_some() {
        std::fs::remove_file(rows_file(&original.id)).ok();
        return true;
    }
    trash_for_good(state, acc, held(&original.id)).await
}

/// Takes one finding out and returns the name of what is kept of it. The way back is written
/// down before the change, so that work which ends halfway leaves nothing behind that no page
/// shows.
async fn one(
    state: &AgentAppState,
    acc: &AccountRecord,
    domain: &DomainRecord,
    found: &Found,
    actor: &str,
) -> Result<String> {
    let account = &acc.account.id;
    let change = planned(state, acc, domain, found).await?;
    let now = OffsetDateTime::now_utc();
    let original = Original {
        id: uuid::Uuid::new_v4().to_string(),
        found: found.clone(),
        way: way(found).to_owned(),
        after: match &change {
            Change::Write(next) => Some(sha256_hex(next)),
            _ => None,
        },
        at: iso(now),
        keep_until: iso(now + Duration::days(KEEP_DAYS)),
        actor: actor.to_owned(),
        program: None,
    };
    {
        let _one = WRITES.lock().await;
        let mut record = Record::read(account)?;
        record.originals.push(original.clone());
        record.write(account)?;
    }
    let done = carry_out(state, acc, found, &original.id, &change).await;
    let _one = WRITES.lock().await;
    let mut record = Record::read(account)?;
    if let Err(e) = done {
        if is_as_before(state, acc, found, &change).await {
            drop_kept(state, acc, &original).await;
            record.originals.retain(|o| o.id != original.id);
            record.write(account)?;
        }
        return Err(e);
    }
    record.found.retain(|f| f.id != found.id);
    record.today().cleaned += 1;
    record.write(account)?;
    Ok(original.id)
}

pub(super) fn reason_of(e: &XpanelError) -> String {
    let given = e.detail.get("reason").and_then(Value::as_str);
    let reason = match (given, e.code) {
        (Some(reason), _) => reason,
        (_, ErrorCode::NotFound) => "gone",
        _ => "failed",
    };
    reason.to_owned()
}

/// Whether a site that answered `before` still does.
fn still_answers(before: u16, now: Option<u16>) -> bool {
    now.is_some_and(|now| now < 500 && (before >= 400 || now < 400))
}

/// Cleans one website. When it stops answering, the last changes go back one after another until
/// it answers again, so that one wrong step does not undo the others.
pub(super) async fn website(
    state: &AgentAppState,
    turn: &Turn,
    snapshot: &StateSnapshot,
    acc: &AccountRecord,
    domain: &DomainRecord,
    wanted: Vec<Found>,
    actor: &str,
) -> Result<()> {
    let id = &acc.account.id;
    let before = answer(snapshot, acc, domain).await.filter(|s| *s < 500);
    let (mut done, mut left) = (Vec::new(), Vec::new());
    for (n, found) in wanted.iter().enumerate() {
        turn.at(&acc.account.username, n);
        match one(state, acc, domain, found, actor).await {
            Ok(kept) => done.push((kept, found.path.clone())),
            Err(e) => {
                tracing::warn!(path = %found.path, error = %e.message, "not cleaned");
                left.push(Left {
                    path: found.path.clone(),
                    reason: reason_of(&e),
                });
            }
        }
    }
    let mut stuck = 0;
    if let Some(before) = before {
        while let Some((kept, path)) = done.last().cloned() {
            tokio::time::sleep(SETTLE).await;
            if still_answers(before, answer(snapshot, acc, domain).await) {
                break;
            }
            done.pop();
            // One that cannot go back does not keep the ones before it from going back.
            let reason = match restore(state, acc, &kept).await {
                Ok(_) => "site_stopped".to_owned(),
                Err(e) => {
                    tracing::warn!(path, error = %e.message, "not put back");
                    stuck += 1;
                    reason_of(&e)
                }
            };
            left.push(Left { path, reason });
        }
    }
    let _one = WRITES.lock().await;
    let mut record = Record::read(id)?;
    record.last = Some(Outcome {
        domain: domain.name.clone(),
        at: iso(OffsetDateTime::now_utc()),
        cleaned: done.len() + stuck,
        left,
        program: None,
    });
    record.write(id)
}

/// Puts back what a cleaning changed; it is on the list of findings again.
pub(super) async fn restore(state: &AgentAppState, acc: &AccountRecord, id: &str) -> Result<Found> {
    let _one = WRITES.lock().await;
    let mut record = Record::read(&acc.account.id)?;
    let at = record.originals.iter().position(|o| o.id == id);
    let at = at.ok_or_else(|| {
        refused(
            ErrorCode::NotFound,
            "unknown_file",
            "this is no longer on the list; load it again",
        )
    })?;
    let original = record.originals.remove(at);
    if original.program.is_some() {
        update::undo(state, acc, &mut record, &original).await?;
        record.write(&acc.account.id)?;
        return Ok(original.found);
    }
    let found = original.found;
    if let Some(script) = &found.script {
        let before: Option<Vec<database::Before>> = read_json_if_exists(&rows_file(id))?;
        let before = before.unwrap_or_default();
        if database::exchange(state, &script.database, &before, true).await? == 0 {
            return Err(changed());
        }
        std::fs::remove_file(rows_file(id)).ok();
    } else if same(state, acc, &found).await.is_ok() {
        // The work ended before the change: the file is as it was.
        trash_for_good(state, acc, held(id)).await;
    } else {
        put_back(state, acc, &found, id, original.after.as_deref()).await?;
    }
    if original.at.get(..10) == Some(&iso(OffsetDateTime::now_utc())[..10]) {
        let today = record.today();
        today.cleaned = today.cleaned.saturating_sub(1);
    }
    record.found.retain(|f| f.id != found.id);
    record.found.push(found.clone());
    record.write(&acc.account.id)?;
    Ok(found)
}

/// Brings a kept file back to its place. What the cleaning wrote there goes, as long as it is
/// still what the cleaning wrote; a file somebody put there in the meantime is never replaced.
async fn put_back(
    state: &AgentAppState,
    acc: &AccountRecord,
    found: &Found,
    id: &str,
    after: Option<&str>,
) -> Result<()> {
    let (path, aside) = (place(found), held(&format!("{id}-now")));
    let moved = async |from: &str, to: &str| {
        let request = AccountFileRequest::Move {
            path: from.to_owned(),
            destination: to.to_owned(),
        };
        helper(state, acc, request).await.map(drop)
    };
    if let Some(after) = after {
        if digest(state, acc, path.clone()).await? != after {
            return Err(changed());
        }
        moved(&path, &aside).await?;
    }
    if let Err(e) = moved(&held(id), &path).await {
        if after.is_some() {
            moved(&aside, &path).await?;
        }
        return Err(e);
    }
    if after.is_some() {
        trash_for_good(state, acc, aside).await;
    }
    Ok(())
}

/// Deletes one of this module's own files or folders for good; `false` when it is still there.
pub(super) async fn trash_for_good(
    state: &AgentAppState,
    acc: &AccountRecord,
    path: String,
) -> bool {
    let trashed = helper(state, acc, AccountFileRequest::Trash { path }).await;
    let item = match trashed {
        Ok(item) => serde_json::from_value::<TrashItem>(item).ok(),
        Err(e) => return e.code == ErrorCode::NotFound,
    };
    if let Some(item) = item {
        let purge = AccountFileRequest::PurgeTrash {
            trash_id: item.id,
            original_path: item.original_path,
            deleted_at: item.deleted_at,
        };
        if let Err(e) = helper(state, acc, purge).await {
            tracing::warn!(error = %e.message, "a file stays in the account's trash");
        }
    }
    true
}

/// Deletes the originals that were kept long enough.
pub(super) async fn forget_old(state: &AgentAppState, acc: &AccountRecord) {
    let now = iso(OffsetDateTime::now_utc());
    let _one = WRITES.lock().await;
    let Ok(mut record) = Record::read(&acc.account.id) else {
        return;
    };
    let old = |o: &Original| o.keep_until <= now;
    let mut gone = BTreeSet::new();
    for original in record.originals.iter().filter(|o| old(o)) {
        if drop_kept(state, acc, original).await {
            gone.insert(original.id.clone());
        }
    }
    if !gone.is_empty() {
        record.originals.retain(|o| !gone.contains(&o.id));
        if let Err(e) = record.write(&acc.account.id) {
            tracing::warn!(error = %e.message, "the list of kept originals was not written");
        }
    }
}

/// The nightly cleaning: what is certain, website by website.
pub(super) async fn certain(state: &AgentAppState, turn: &Turn, acc: &AccountRecord) {
    let (Ok(snapshot), Ok(record)) = (super::snapshot(state), Record::read(&acc.account.id)) else {
        return;
    };
    for domain in &snapshot.domains {
        let here = |f: &&Found| {
            f.certain
                && site_of(&snapshot, acc, &f.root, &f.path).is_some_and(|d| d.id == domain.id)
        };
        let wanted: Vec<Found> = record.found.iter().filter(here).cloned().collect();
        if wanted.is_empty() {
            continue;
        }
        let done = website(state, turn, &snapshot, acc, domain, wanted, "system").await;
        if let Err(e) = done {
            tracing::warn!(domain = %domain.name, error = %e.message, "website not cleaned");
        }
    }
}

// ---- The page's view of one file --------------------------------------------------------------

/// The lines a page shows, from a little before the first marked one.
fn window(text: &str, marked: &BTreeSet<usize>, at: usize) -> Value {
    let first = marked.first().copied().unwrap_or(at).max(1);
    let first = first.saturating_sub(LINES_BEFORE).max(1);
    let shown = text.lines().enumerate().skip(first - 1).take(LINES);
    let lines: Vec<Value> = shown
        .map(|(n, line)| {
            let mut text: String = line.chars().take(LETTERS).collect();
            if text.len() < line.len() {
                text.push('…');
            }
            json!({ "text": text, "marked": marked.contains(&(n + 1)) })
        })
        .collect();
    json!({ "first": first, "lines": lines, "of": text.lines().count() })
}

/// The lines the cuts reach into.
fn lines_of(source: &[u8], cuts: &[(usize, usize)]) -> BTreeSet<usize> {
    let line = |at: usize| {
        1 + source[..at.min(source.len())]
            .iter()
            .filter(|b| **b == b'\n')
            .count()
    };
    cuts.iter()
        .flat_map(|(start, end)| line(*start)..=line(end.saturating_sub(1)))
        .collect()
}

/// The lines of `text` that `other` has nowhere.
fn lines_only_in(text: &str, other: &str) -> BTreeSet<usize> {
    let known: BTreeSet<&str> = other.lines().map(str::trim_end).collect();
    let lines = text.lines().enumerate();
    lines
        .filter(|(_, line)| !known.contains(line.trim_end()))
        .map(|(n, _)| n + 1)
        .collect()
}

/// The file now and after the cleaning.
pub(super) async fn preview(
    state: &AgentAppState,
    acc: &AccountRecord,
    domain: &DomainRecord,
    found: &Found,
) -> Result<Value> {
    let way = way(found);
    let base = json!({ "id": found.id, "path": found.path, "reason": found.reason,
        "certain": found.certain, "way": way });
    let answer = |more: Value| {
        let mut all = base.clone();
        if let (Some(all), Value::Object(more)) = (all.as_object_mut(), more) {
            all.extend(more);
        }
        Ok(all)
    };
    if let Some(script) = &found.script {
        let tags: BTreeSet<&str> = script
            .rows
            .iter()
            .flat_map(|row| row.tags.iter().map(String::as_str))
            .collect();
        let text = tags.into_iter().collect::<Vec<_>>().join("\n");
        let marked = (1..=text.lines().count()).collect();
        return answer(
            json!({ "now": window(&text, &marked, 1), "host": script.host,
            "rows": script.rows.len() }),
        );
    }
    let now = match judged(state, acc, found).await {
        Ok(now) => now,
        // Too large to be shown; it can be taken out all the same.
        Err(e) if e.code == ErrorCode::LimitExceeded => return answer(json!({})),
        Err(e) => return Err(e),
    };
    let text = String::from_utf8_lossy(&now);
    let line = usize::try_from(found.line).unwrap_or(1);
    match replacement(state, acc, domain, found, &now).await {
        Ok(Some(next)) => {
            let next = String::from_utf8_lossy(&next);
            let marked = if way == "cut" {
                lines_of(&now, &found.cuts)
            } else {
                lines_only_in(&text, &next)
            };
            let back = lines_only_in(&next, &text);
            let at = marked.first().copied().unwrap_or(line);
            answer(json!({ "now": window(&text, &marked, line),
                "after": window(&next, &back, at) }))
        }
        Ok(None) => {
            let marked = if found.cuts.is_empty() {
                BTreeSet::from([line])
            } else {
                lines_of(&now, &found.cuts)
            };
            answer(json!({ "now": window(&text, &marked, line) }))
        }
        Err(e) => answer(
            json!({ "now": window(&text, &lines_of(&now, &found.cuts), line),
            "problem": reason_of(&e) }),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_site_that_stops_answering_is_noticed() {
        assert!(still_answers(200, Some(200)) && still_answers(200, Some(301)));
        assert!(
            still_answers(403, Some(404)),
            "it never answered with a page"
        );
        for now in [None, Some(500), Some(502), Some(404)] {
            assert!(!still_answers(200, now), "{now:?}");
        }
    }

    #[test]
    fn a_page_shows_the_marked_lines_with_a_little_around_them() {
        let text: String = (1..=200).map(|n| format!("line {n}\n")).collect();
        let at = text.find("line 90").unwrap();
        let marked = lines_of(text.as_bytes(), &[(at, at + 16)]);
        assert_eq!(marked, BTreeSet::from([90, 91]));
        let shown = window(&text, &marked, 1);
        assert_eq!(
            (shown["first"].as_u64(), shown["of"].as_u64()),
            (Some(84), Some(200))
        );
        assert_eq!(shown["lines"].as_array().unwrap().len(), LINES);
        assert_eq!(
            shown["lines"][6],
            json!({ "text": "line 90", "marked": true })
        );
        assert_eq!(shown["lines"][8]["marked"], json!(false));
    }

    #[test]
    fn a_changed_original_marks_what_was_added_and_what_comes_back() {
        let (now, original) = ("a\nadded\nc\n", "a\nb\nc\n");
        assert_eq!(lines_only_in(now, original), BTreeSet::from([2]));
        assert_eq!(lines_only_in(original, now), BTreeSet::from([2]));
        assert!(lines_only_in("a\r\n", "a\n").is_empty());
    }
}
