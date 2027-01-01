//! One look into the websites of an account.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::Value;
use time::OffsetDateTime;
use xpanel_core::protocol::AccountFileRequest;
use xpanel_core::{ErrorCode, Result};

use super::originals::{Software, Sums, is_plain};
use super::programs::{self, Install};
use super::{
    FULL_AFTER, Found, Origin, Record, WRITES, database, helper, iso, joined, roots_of, rules,
    snapshot,
};
use crate::crypto_util::sha256_hex;
use crate::ports::AccountRecord;
use crate::routes::AgentAppState;

/// A file that changed while the last look was at work is read again.
const OVERLAP: i64 = 120;
/// As much as is kept of one website: what comes after it is found when these are gone.
const MOST_FOUND: usize = 2000;
const MOST_INSTALLS: usize = 50;
/// Plugins of one website whose publisher is asked.
const MOST_PLUGINS: usize = 200;
/// Names of earlier findings one request carries; with more, all files are read again.
const NAMED_BYTES: usize = 1 << 20;

fn installs_of(slice: &Value) -> Vec<Install> {
    let text = |v: &Value, key: &str| v[key].as_str().unwrap_or_default().to_owned();
    let all = slice["wordpress"].as_array().into_iter().flatten();
    all.map(|v| Install {
        path: text(v, "path"),
        software: Software::WordPress {
            version: text(v, "version"),
            language: text(v, "language"),
        },
    })
    .collect()
}

/// One finding as the helper reports it. The id names the place and the content, so that a
/// changed file is a new finding.
pub(super) fn found_of(
    root: &str,
    folder: &str,
    raw: &Value,
    reason: &str,
    now: &str,
) -> (Found, String) {
    let text = |key: &str| raw[key].as_str().unwrap_or_default().to_owned();
    let number = |key: &str| raw[key].as_i64().unwrap_or(0);
    let path = joined(folder, &text("path"));
    let sha256 = text("sha256");
    let found = Found {
        id: sha256_hex(format!("{root}/{path}\n{sha256}").as_bytes())[..16].to_owned(),
        root: root.to_owned(),
        path,
        reason: reason.to_owned(),
        certain: raw["certain"].as_bool().unwrap_or(false),
        line: raw["line"].as_u64().unwrap_or(1),
        cuts: serde_json::from_value(raw["cuts"].clone()).unwrap_or_default(),
        whole: raw["whole"].as_bool().unwrap_or(false),
        sha256,
        bytes: raw["bytes"].as_u64().unwrap_or(0),
        mode: raw["mode"].as_u64().unwrap_or(0o640) as u32,
        changed_at: number("changedAt"),
        found_at: now.to_owned(),
        origin: None,
        script: None,
        rules: Vec::new(),
        note: None,
    };
    (found, text("md5"))
}

/// The plugin a file belongs to: its folder inside the website's, its name and the file in it.
fn plugin_of(path: &str) -> Option<(String, &str, &str)> {
    let marker = "wp-content/plugins/";
    let at = path.find(marker)?;
    if at > 0 && !path[..at].ends_with('/') {
        return None;
    }
    let (slug, file) = path[at + marker.len()..].split_once('/')?;
    is_plain(slug).then(|| (format!("{}{marker}{slug}", &path[..at]), slug, file))
}

/// Asks the publishers about the files found inside their plugins: a file that is exactly as
/// published is no finding.
pub(super) struct Plugins<'a> {
    state: &'a AgentAppState,
    acc: &'a AccountRecord,
    known: BTreeMap<String, Option<(Software, Sums)>>,
}

impl<'a> Plugins<'a> {
    pub(super) fn new(state: &'a AgentAppState, acc: &'a AccountRecord) -> Self {
        Self {
            state,
            acc,
            known: BTreeMap::new(),
        }
    }

    /// The findings of one answer of the helper that stay.
    pub(super) async fn of(&mut self, root: &str, answer: &Value, now: &str) -> Vec<Found> {
        let mut out = Vec::new();
        for raw in answer["found"].as_array().into_iter().flatten() {
            let reason = raw["reason"].as_str().unwrap_or_default();
            let (mut found, md5) = found_of(root, "", raw, reason, now);
            if self.judge(&mut found, &md5).await {
                out.push(found);
            }
        }
        out
    }

    /// Whether the finding stays; it then names its plugin.
    async fn judge(&mut self, found: &mut Found, md5: &str) -> bool {
        let Some((folder, slug, file)) = plugin_of(&found.path) else {
            return true;
        };
        let place = format!("{}/{folder}", found.root);
        if !self.known.contains_key(&place) && self.known.len() < MOST_PLUGINS {
            let known = programs::plugin(self.state, self.acc, &place, slug).await;
            let software = known.map(|(_, version)| Software::Plugin {
                slug: slug.to_owned(),
                version,
            });
            let sums = match &software {
                Some(software) => software.sums().await.ok().flatten(),
                None => None,
            };
            self.known.insert(place.clone(), software.zip(sums));
        }
        let Some(Some((software, sums))) = self.known.get(&place) else {
            return true;
        };
        let published = sums.get(file);
        if published.is_some_and(|all| all.iter().any(|sum| sum == md5)) {
            return false;
        }
        found.origin = Some(Origin {
            software: software.clone(),
            path: file.to_owned(),
            known: published.is_some(),
        });
        true
    }
}

/// Compares a WordPress with its publisher's sums. What the search for hidden code found too
/// keeps its lines and stays certain; a difference alone is for a person to look at.
async fn compare(
    state: &AgentAppState,
    acc: &AccountRecord,
    root: &str,
    install: &Install,
    wanted: &Wanted,
    now: &str,
) -> Result<Vec<Found>> {
    let Some(sums) = install.software.sums().await? else {
        return Ok(Vec::new());
    };
    let folder = format!("{}/", install.path);
    let also: Vec<String> = wanted
        .also
        .iter()
        .filter_map(|path| match install.path.as_str() {
            "" => Some(path.clone()),
            _ => path.strip_prefix(&folder).map(str::to_owned),
        })
        .collect();
    let mut out = Vec::new();
    let mut after = String::new();
    loop {
        let request = AccountFileRequest::CheckOriginals {
            path: joined(root, &install.path),
            after: std::mem::take(&mut after),
            since: wanted.since,
            also: also.clone(),
            sums: sums.clone(),
            folders: vec!["wp-admin".to_owned(), "wp-includes".to_owned()],
        };
        let slice = helper(state, acc, request).await?;
        for (key, reason) in [("changed", "core-changed"), ("unknown", "core-unknown")] {
            for raw in slice[key].as_array().into_iter().flatten() {
                let (mut found, _) = found_of(root, &install.path, raw, reason, now);
                // Without marked lines, the original or the quarantine is the whole answer.
                found.whole = true;
                found.origin = Some(Origin {
                    software: install.software.clone(),
                    path: raw["path"].as_str().unwrap_or_default().to_owned(),
                    known: key == "changed",
                });
                out.push(found);
            }
        }
        match slice["next"].as_str() {
            Some(next) if out.len() < MOST_FOUND => next.clone_into(&mut after),
            _ => return Ok(out),
        }
    }
}

/// What a look reads: the files that changed since the last one, and what was found then.
struct Wanted {
    since: i64,
    also: Vec<String>,
}

impl Wanted {
    fn new(since: i64, also: Vec<String>) -> Self {
        if also.iter().map(String::len).sum::<usize>() > NAMED_BYTES {
            return Self {
                since: 0,
                also: Vec::new(),
            };
        }
        Self { since, also }
    }
}

/// Joins what the two searches say about one file.
fn merge(all: &mut BTreeMap<String, Found>, compared: Vec<Found>) {
    for mut found in compared {
        if let Some(hidden) = all.remove(&found.path) {
            found.certain = hidden.certain;
            found.line = hidden.line;
            found.cuts = hidden.cuts;
        }
        all.insert(found.path.clone(), found);
    }
}

async fn website(
    state: &AgentAppState,
    acc: &AccountRecord,
    root: &str,
    wanted: &Wanted,
    now: &str,
) -> Result<(Vec<Found>, Vec<Install>, u64)> {
    let mut plugins = Plugins::new(state, acc);
    let mut all: BTreeMap<String, Found> = BTreeMap::new();
    let (mut installs, mut files) = (Vec::new(), 0u64);
    let mut after = String::new();
    loop {
        let request = AccountFileRequest::ScanTree {
            path: root.to_owned(),
            after: std::mem::take(&mut after),
            since: wanted.since,
            also: wanted.also.clone(),
        };
        let slice = match helper(state, acc, request).await {
            // A website whose folder nobody made yet.
            Err(e) if e.code == ErrorCode::NotFound && all.is_empty() && files == 0 => break,
            slice => slice?,
        };
        files += slice["files"].as_u64().unwrap_or(0);
        installs.extend(installs_of(&slice));
        for found in plugins.of(root, &slice, now).await {
            all.insert(found.path.clone(), found);
        }
        match slice["next"].as_str() {
            Some(next) if all.len() < MOST_FOUND => next.clone_into(&mut after),
            _ => break,
        }
    }
    installs.truncate(MOST_INSTALLS);
    for install in &installs {
        // The publisher may not answer; what was found by reading stays worth showing.
        match compare(state, acc, root, install, wanted, now).await {
            Ok(compared) => merge(&mut all, compared),
            Err(e) => tracing::warn!(root, error = %e.message, "WordPress was not compared"),
        }
    }
    Ok((
        all.into_values().take(MOST_FOUND).collect(),
        installs,
        files,
    ))
}

/// What an account's record says after a look: a finding keeps the day it was first seen, what
/// the operator called harmless stays out while it is the same, and new ones are counted. Answers
/// whether something certain is new.
fn settle(record: &mut Record, mut found: Vec<Found>) -> bool {
    let honest: BTreeSet<&str> = record.honest.iter().map(|h| h.found.id.as_str()).collect();
    found.retain(|f| !honest.contains(f.id.as_str()));
    let before: BTreeMap<String, String> = record
        .found
        .iter()
        .map(|f| (f.id.clone(), f.found_at.clone()))
        .collect();
    let (mut new, mut certain) = (0, false);
    for f in &mut found {
        if let Some(at) = before.get(&f.id) {
            f.found_at.clone_from(at);
        } else {
            new += 1;
            certain |= f.certain;
        }
    }
    if certain {
        record.noticed_at = Some(crate::server_health::iso_millis(OffsetDateTime::now_utc()));
    }
    record.today().found += new;
    record.found = found;
    certain
}

/// Writes down what new files of a website hold: for those files it is all that is known now, but
/// a difference from the publisher's original stays until the next comparison. Answers whether
/// something certain is new.
pub(super) fn arrived(
    record: &mut Record,
    root: &str,
    files: &[String],
    found: Vec<Found>,
) -> bool {
    let read: BTreeSet<&str> = files.iter().map(String::as_str).collect();
    let mut all = record.found.clone();
    all.retain(|f| {
        f.root != root
            || f.script.is_some()
            || f.reason.starts_with("core-")
            || !read.contains(f.path.as_str())
    });
    let known: BTreeSet<(String, String)> = all
        .iter()
        .map(|f| (f.root.clone(), f.path.clone()))
        .collect();
    all.extend(
        found
            .into_iter()
            .filter(|f| !known.contains(&(f.root.clone(), f.path.clone()))),
    );
    all.truncate(MOST_FOUND);
    settle(record, all)
}

/// Adds what new files were found to hold since a look began: it may have passed their folder.
fn keep_arrived(found: &mut Vec<Found>, recorded: &[Found], begun: &str) {
    let arrived: Vec<Found> = recorded
        .iter()
        .filter(|f| f.found_at.as_str() >= begun)
        .filter(|f| {
            !found
                .iter()
                .any(|k| (&k.root, &k.path) == (&f.root, &f.path))
        })
        .cloned()
        .collect();
    found.extend(arrived);
}

/// Looks into every website of the account; `everything` reads all files, not only changed ones.
pub(super) async fn account(
    state: &AgentAppState,
    acc: &AccountRecord,
    everything: bool,
) -> Result<()> {
    let id = &acc.account.id;
    let begun = OffsetDateTime::now_utc();
    let now = iso(begun);
    let before = Record::read(id)?;
    let last_full = before.full_at.as_deref().and_then(|at| {
        OffsetDateTime::parse(at, &time::format_description::well_known::Rfc3339).ok()
    });
    let full = everything || last_full.is_none_or(|at| begun - at > FULL_AFTER);
    let snapshot = snapshot(state)?;
    let (mut found, mut programs, mut files) = (Vec::new(), Vec::new(), 0);
    let (mut failed, mut whole) = (None, true);
    let roots = roots_of(&snapshot, acc);
    for root in roots.iter().cloned() {
        let here = |f: &&Found| f.root == root;
        let honest = before.honest.iter().map(|h| &h.found);
        let known = before.found.iter().chain(honest).filter(here);
        let since = if full { 0 } else { before.since - OVERLAP };
        let wanted = Wanted::new(since, known.map(|f| f.path.clone()).collect());
        let earlier = before.found.iter().filter(here);
        let looked = website(state, acc, &root, &wanted, &now).await;
        let (own, installs, count) = match looked {
            Ok(looked) => looked,
            Err(e) => {
                // One website that cannot be read does not hide the others.
                tracing::warn!(account = %acc.account.username, root, error = %e.message, "website not checked");
                found.extend(earlier.cloned());
                programs.extend(before.programs.iter().filter(|p| p.root == root).cloned());
                failed = failed.or(Some(e));
                continue;
            }
        };
        whole &= own.len() < MOST_FOUND;
        found.extend(own);
        files += count;
        let scripts: Vec<Found> = earlier.filter(|f| f.script.is_some()).cloned().collect();
        if !full {
            // The database is read with everything else; until then its findings stand.
            found.extend(scripts);
            continue;
        }
        let mut read: Result<Vec<Found>> = Ok(Vec::new());
        for install in &installs {
            programs.extend(programs::of(state, acc, &root, install).await);
            let scripts = database::look(state, &snapshot, acc, &root, install, &now).await;
            read = read.and_then(|mut all| {
                all.extend(scripts?);
                Ok(all)
            });
        }
        found.extend(read.unwrap_or_else(|e| {
            tracing::warn!(account = %acc.account.username, root, error = %e.message, "database not checked");
            failed = failed.take().or(Some(e));
            scripts
        }));
    }
    let since = if full { 0 } else { before.since - OVERLAP };
    let read_with = match rules::look(state, acc, &roots, &before, since, &now).await {
        Ok((by_rule, reading)) => {
            rules::join(&mut found, by_rule);
            reading
        }
        Err(e) => {
            tracing::warn!(account = %acc.account.username, error = %e.message, "files not read with the rules");
            let earlier = before.found.iter().filter(|f| f.reason == rules::REASON);
            rules::join(&mut found, earlier.cloned().collect());
            failed = failed.or(Some(e));
            before.rules.clone()
        }
    };
    // The operator may have decided something about a file while the look was at work.
    let _one = WRITES.lock().await;
    let mut record = Record::read(id)?;
    keep_arrived(&mut found, &record.found, &now);
    settle(&mut record, found);
    record.files = files;
    record.rules = read_with;
    record.checked_at = Some(now.clone());
    record.programs = match full {
        true => programs,
        false => record.programs,
    };
    // What was left out is read again: the next look begins where the last whole one did.
    if failed.is_none() && whole {
        record.since = begun.unix_timestamp();
        if full {
            record.full_at = Some(now);
        }
    } else if !whole {
        record.full_at = None;
    }
    record.failed = failed.as_ref().map(|e| e.message.clone());
    record.write(id)?;
    failed.map_or(Ok(()), Err)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::site_cleaner::Honest;
    use serde_json::json;

    fn raw(path: &str, digest: &str) -> Value {
        json!({ "path": path, "sha256": digest, "certain": true, "line": 3, "cuts": [[5, 9]],
            "whole": false, "bytes": 10, "mode": 0o644, "changedAt": 7, "md5": "m" })
    }

    fn found(path: &str, digest: &str, at: &str) -> Found {
        found_of("www", "", &raw(path, digest), "hidden-code", at).0
    }

    #[test]
    fn many_earlier_findings_are_read_again_with_everything_else() {
        let few = Wanted::new(7, vec!["a.php".to_owned()]);
        assert_eq!((few.since, few.also.len()), (7, 1));
        let many = Wanted::new(7, vec!["a".repeat(4000); 300]);
        assert_eq!((many.since, many.also.len()), (0, 0));
    }

    #[test]
    fn a_plugin_is_named_by_the_folder_a_file_lies_in() {
        let got = plugin_of("blog/wp-content/plugins/forms/inc/a.php").unwrap();
        assert_eq!(
            got,
            (
                "blog/wp-content/plugins/forms".to_owned(),
                "forms",
                "inc/a.php"
            )
        );
        assert_eq!(plugin_of("wp-content/plugins/hello.php"), None);
        assert_eq!(plugin_of("xwp-content/plugins/a/b.php"), None);
        assert_eq!(plugin_of("wp-content/themes/a/b.php"), None);
    }

    #[test]
    fn a_changed_original_keeps_the_marked_lines_and_a_mere_difference_is_not_certain() {
        let mut all = BTreeMap::from([("a.php".to_owned(), found("a.php", "1", "x"))]);
        let compared = ["a.php", "b.php"].map(|path| {
            let raw = json!({ "path": path, "sha256": "1", "bytes": 1, "mode": 420 });
            found_of("www", "", &raw, "core-changed", "x").0
        });
        merge(&mut all, compared.to_vec());
        let (a, b) = (&all["a.php"], &all["b.php"]);
        assert_eq!(
            (a.reason.as_str(), a.certain, a.cuts.len()),
            ("core-changed", true, 1)
        );
        assert!(!b.certain);
    }

    #[test]
    fn a_file_that_arrives_during_a_look_stays_known() {
        let recorded = [
            found("old.php", "1", "2026-12-30T02:00:00Z"),
            found("new.php", "1", "2026-12-31T02:10:00Z"),
            found("both.php", "1", "2026-12-31T02:11:00Z"),
        ];
        let mut seen = vec![found("both.php", "2", "2026-12-31T02:00:00Z")];
        keep_arrived(&mut seen, &recorded, "2026-12-31T02:00:00Z");
        let paths: Vec<&str> = seen.iter().map(|f| f.path.as_str()).collect();
        assert_eq!(paths, ["both.php", "new.php"]);
    }

    #[test]
    fn a_new_file_replaces_what_was_known_of_it_and_nothing_else() {
        let mut record = Record::default();
        let mut original = found("wp-login.php", "1", "day 1");
        original.reason = "core-changed".to_owned();
        settle(
            &mut record,
            vec![
                found("a.php", "1", "day 1"),
                found("b.php", "1", "day 1"),
                original,
            ],
        );
        let files = ["a.php", "c.php", "wp-login.php"].map(str::to_owned);
        assert!(arrived(
            &mut record,
            "www",
            &files,
            vec![found("c.php", "1", "day 2")]
        ));
        let paths: Vec<&str> = record.found.iter().map(|f| f.path.as_str()).collect();
        assert_eq!(paths, ["b.php", "wp-login.php", "c.php"]);
        assert!(!arrived(
            &mut record,
            "www",
            &files[1..2],
            vec![found("c.php", "1", "day 3")]
        ));
        assert!(!arrived(
            &mut record,
            "shop",
            &["b.php".to_owned()],
            Vec::new()
        ));
        assert_eq!(
            record.found.len(),
            3,
            "a file of another website is another file"
        );
    }

    #[test]
    fn a_record_counts_what_is_new_and_remembers_what_was_decided() {
        let mut record = Record::default();
        settle(
            &mut record,
            vec![found("a.php", "1", "day 1"), found("b.php", "1", "day 1")],
        );
        assert_eq!(record.today().found, 2);
        record.honest.push(Honest {
            found: found("b.php", "1", "day 1"),
            at: String::new(),
            actor: "admin".to_owned(),
        });
        settle(
            &mut record,
            vec![found("a.php", "1", "day 2"), found("b.php", "1", "day 2")],
        );
        assert_eq!((record.found.len(), record.today().found), (1, 2));
        assert_eq!(record.found[0].found_at, "day 1");
        assert!(record.noticed_at.take().is_some());
        // The harmless file changed, so it is looked at again.
        settle(&mut record, vec![found("b.php", "2", "day 3")]);
        assert_eq!((record.found.len(), record.today().found), (1, 3));
        assert!(record.noticed_at.take().is_some());
        settle(&mut record, vec![found("b.php", "2", "day 4")]);
        assert_eq!(record.noticed_at, None, "nothing new");
    }
}
