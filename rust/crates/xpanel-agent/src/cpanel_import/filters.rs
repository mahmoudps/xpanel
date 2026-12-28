//! The mail filters another panel keeps for a mailbox: Dovecot's Sieve scripts (Plesk, CyberPanel)
//! and cPanel's `filter.yaml`. Each filter enters the plan in the form the import saves; one with
//! no counterpart here enters it with the reason, so the report names it.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Map, Value, json};
use xpanel_os::mail_sieve_read::{self, read_sieve_script};

use super::formats::{Entry, Responder, add_responder};
use super::{Kind, ReadState, yaml_kv, yaml_unquote};

pub(super) const FILE_CAP: u64 = 64 * 1024;
/// The text of all filter files of one account.
const TOTAL_CAP: usize = 4 * 1024 * 1024;
/// `filter.yaml` nests four levels.
const YAML_DEPTH: usize = 8;

/// The scripts of one mailbox by file name, and the one that runs.
#[derive(Default)]
struct Scripts {
    files: BTreeMap<String, String>,
    active: Option<String>,
}

#[derive(Default)]
pub(super) struct Files {
    sieve: BTreeMap<String, Scripts>,
    /// `filter.yaml` by mailbox; None is the account's own, which every mailbox runs.
    cpanel: BTreeMap<Option<String>, String>,
    bytes: usize,
}

/// The name of the script Dovecot runs: its own, and the one HestiaCP gives it.
const ACTIVE: [&str; 2] = [".dovecot.sieve", "dovecot.sieve"];

fn file_name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

impl Files {
    fn fits(&mut self, text: &str) -> bool {
        self.bytes += text.len();
        self.bytes <= TOTAL_CAP
    }

    pub(super) fn add_sieve(&mut self, mailbox: String, e: &Entry, text: Option<String>) {
        let name = file_name(&e.path).to_owned();
        if let Some(text) = text {
            if self.fits(&text) {
                let scripts = self.sieve.entry(mailbox).or_default();
                scripts.files.insert(name, text);
            }
        } else if ACTIVE.contains(&name.as_str())
            && let (Kind::Symlink | Kind::Hardlink, Some(target)) = (&e.kind, &e.link)
        {
            let scripts = self.sieve.entry(mailbox).or_default();
            scripts.active = Some(file_name(target).to_owned());
        }
    }

    pub(super) fn add_cpanel(&mut self, mailbox: Option<String>, text: &str) {
        if self.fits(text) {
            self.cpanel.insert(mailbox, text.to_owned());
        }
    }

    pub(super) fn has_account_filters(&self) -> bool {
        self.cpanel.contains_key(&None)
    }
}

/// The mailbox of cPanel's `etc/<domain>/<local>/filter.yaml` below the home, or `Some(None)` for
/// the account's `.cpanel/filter.yaml`.
pub(super) fn cpanel_file(rel: &str) -> Option<Option<String>> {
    if rel == ".cpanel/filter.yaml" {
        return Some(None);
    }
    let inner = rel.strip_prefix("etc/")?.strip_suffix("/filter.yaml")?;
    let (domain, local) = inner.split_once('/')?;
    (!local.is_empty() && !local.contains('/'))
        .then(|| Some(format!("{local}@{domain}").to_ascii_lowercase()))
}

/// Puts the filters and autoresponders of the files read into the plan.
pub(super) fn add(s: &mut ReadState, own: &BTreeSet<String>) {
    let files = std::mem::take(&mut s.filter_files);
    for (mailbox, mut scripts) in files.sieve {
        // Without a link the file of that name is the script itself.
        let itself = ACTIVE
            .iter()
            .find(|name| scripts.files.contains_key(**name));
        let active = scripts
            .active
            .unwrap_or_else(|| (*itself.unwrap_or(&ACTIVE[0])).to_owned());
        let running = scripts.files.remove(&active);
        let others = scripts.files.into_iter().filter(|(name, text)| {
            !ACTIVE.contains(&name.as_str()) && Some(text) != running.as_ref()
        });
        let all = running.iter().map(|t| (active.clone(), t.clone(), true));
        for (name, text, runs) in all.chain(others.map(|(n, t)| (n, t, false))) {
            sieve(s, own, &mailbox, &name, &text, runs);
        }
    }
    for (mailbox, text) in files.cpanel {
        match cpanel(&text) {
            Some(filters) => {
                for mut f in filters {
                    f.insert("mailbox".to_owned(), json!(mailbox));
                    s.mail_filters.push(Value::Object(f));
                }
            }
            None => s.mail_filters.push(json!({
                "mailbox": mailbox, "format": "cpanel", "name": "filter.yaml",
                "refused": "the filter file is not readable", "text": text,
            })),
        }
    }
}

fn sieve(
    s: &mut ReadState,
    own: &BTreeSet<String>,
    mailbox: &str,
    file: &str,
    text: &str,
    runs: bool,
) {
    let refused = |name: &str, reason: &str| json!({ "mailbox": mailbox, "format": "sieve", "name": name, "refused": reason, "text": text });
    let entries = match read_sieve_script(text, runs) {
        Ok(entries) => entries,
        Err(reason) => {
            s.mail_filters.push(refused(file, &reason));
            return;
        }
    };
    for entry in entries {
        match entry {
            mail_sieve_read::Entry::Rule(rule) => s.mail_filters.push(json!({
                "mailbox": mailbox, "format": "sieve", "name": rule["name"], "rule": rule,
            })),
            mail_sieve_read::Entry::Refused { name, reason } => {
                s.mail_filters.push(refused(&name, &reason));
            }
            mail_sieve_read::Entry::Vacation(v) => {
                let before = s.autoresponders.len();
                add_responder(
                    s,
                    own,
                    Responder {
                        address: mailbox,
                        enabled: runs,
                        subject: &v.subject,
                        body: &v.body,
                        html: v.html,
                        start: None,
                        end: None,
                        interval_hours: v.interval_hours,
                    },
                );
                if s.autoresponders.len() == before {
                    let why = "its autoresponder is not imported";
                    s.mail_filters.push(refused(file, why));
                }
            }
        }
    }
}

/// The filters of a `filter.yaml`: `name`, `enabled`, `rules` and `actions` in cPanel's words.
fn cpanel(text: &str) -> Option<Vec<Map<String, Value>>> {
    let mut lines: Vec<(usize, String)> = text
        .lines()
        .filter(|l| !l.trim().is_empty() && l.trim() != "---" && !l.trim_start().starts_with('#'))
        .map(|l| (l.len() - l.trim_start().len(), l.trim().to_owned()))
        .collect();
    let mut at = 0;
    let root = block(&mut lines, &mut at, 0)?;
    if at != lines.len() {
        return None;
    }
    let filters = match root.get("filter") {
        Some(Value::Array(list)) => list.as_slice(),
        Some(Value::String(s)) if matches!(s.as_str(), "" | "[]" | "~") => &[],
        None if root.is_object() => &[],
        _ => return None,
    };
    filters
        .iter()
        .map(|f| {
            let mut out = Map::new();
            out.insert("format".to_owned(), json!("cpanel"));
            out.insert("name".to_owned(), json!(f["filtername"].as_str()?));
            out.insert("enabled".to_owned(), json!(f["enabled"] != "0"));
            for key in ["rules", "actions"] {
                out.insert(key.to_owned(), json!(f[key].as_array()?));
            }
            Some(out)
        })
        .collect()
}

/// One block of the YAML cPanel writes: lists, mappings and scalars on one line, every scalar a
/// string. None for any other form.
fn block(lines: &mut [(usize, String)], at: &mut usize, depth: usize) -> Option<Value> {
    if depth > YAML_DEPTH {
        return None;
    }
    let indent = lines.get(*at)?.0;
    if lines[*at].1.starts_with('-') {
        let mut list = Vec::new();
        while let Some((i, line)) = lines.get(*at)
            && *i == indent
            && let Some(rest) = line.strip_prefix('-')
        {
            let item = rest.trim_start().to_owned();
            if item.is_empty() {
                *at += 1;
                if lines.get(*at)?.0 <= indent {
                    return None;
                }
                list.push(block(lines, at, depth + 1)?);
            } else if yaml_kv(&item).is_some() {
                // `- key: value` starts a mapping whose other keys stand under `key`.
                lines[*at] = (indent + line_offset(rest), item);
                list.push(block(lines, at, depth + 1)?);
            } else {
                *at += 1;
                list.push(json!(yaml_unquote(&item)));
            }
        }
        return Some(Value::Array(list));
    }
    let mut map = Map::new();
    while let Some((i, line)) = lines.get(*at)
        && *i == indent
        && !line.starts_with('-')
    {
        let (key, rest) = yaml_kv(line)?;
        let scalar = rest.trim();
        if !scalar.is_empty() {
            // A folded or literal text goes on in the next lines.
            if matches!(scalar, "|" | "|-" | "|+" | ">" | ">-" | ">+") {
                return None;
            }
            map.insert(key, json!(yaml_unquote(scalar)));
            *at += 1;
            continue;
        }
        *at += 1;
        let nested = lines
            .get(*at)
            .is_some_and(|(i, l)| *i > indent || (*i == indent && l.starts_with('-')));
        let value = if nested {
            block(lines, at, depth + 1)?
        } else {
            json!("")
        };
        map.insert(key, value);
    }
    // A deeper line that no key opened is a text over several lines.
    match lines.get(*at) {
        Some((i, _)) if *i > indent => None,
        _ => Some(Value::Object(map)),
    }
}

/// The columns from the `-` of a list item to its text.
fn line_offset(rest: &str) -> usize {
    1 + rest.len() - rest.trim_start().len()
}

#[cfg(test)]
mod tests {
    use super::*;

    const YAML: &str = "---
filter:
  -
    actions:
      -
        action: save
        dest: $home/mail/a.test/bob/.Filtered
      - action: finish
        dest: ''
    enabled: 1
    filtername: 'it''s work'
    rules:
      -
        match: contains
        opt: or
        part: '$header_subject:'
        val: '[LAB: x]'
    unescaped: 1
  -
    actions:
      -
        action: deliver
        dest: c@c.test
    enabled: 0
    filtername: off
    rules:
      -
        match: is
        opt: or
        part: '$header_from:'
        val: d@d.test
version: '2.2'
";

    #[test]
    fn a_cpanel_filter_file_is_read_into_the_plan() {
        let got = cpanel(YAML).unwrap();
        assert_eq!(got.len(), 2);
        assert_eq!(got[0]["name"], "it's work");
        assert_eq!(got[0]["enabled"], true);
        assert_eq!(got[0]["rules"][0]["val"], "[LAB: x]");
        assert_eq!(got[0]["rules"][0]["part"], "$header_subject:");
        assert_eq!(
            got[0]["actions"][1],
            json!({ "action": "finish", "dest": "" })
        );
        assert_eq!(got[1]["enabled"], false);
        assert!(
            cpanel("---\nfilter: []\nversion: '2.2'\n")
                .unwrap()
                .is_empty()
        );
        for bad in [
            "filter:\n  - a\n",
            "filter:\n  -\n    filtername: x\n    rules: |\n      text\n",
            "filter:\n  -\n    filtername: 'x\n      y'\n",
            &format!("filter:\n  {}a: b\n", "- ".repeat(5000)),
        ] {
            assert!(cpanel(bad).is_none(), "{bad:.40}");
        }
    }

    #[test]
    fn a_filter_file_belongs_to_its_mailbox_or_to_the_account() {
        assert_eq!(
            cpanel_file("etc/A.test/bob/filter.yaml"),
            Some(Some("bob@a.test".to_owned()))
        );
        assert_eq!(cpanel_file(".cpanel/filter.yaml"), Some(None));
        for other in [
            "etc/a.test/filter.yaml",
            "etc/a.test/b/c/filter.yaml",
            "filter.yaml",
        ] {
            assert_eq!(cpanel_file(other), None);
        }
    }

    #[test]
    fn the_script_that_runs_is_on_and_the_others_are_kept_off() {
        let mut s = ReadState::default();
        let own = BTreeSet::from(["a.test".to_owned()]);
        let entry = |path: &str, kind: Kind, link: Option<&str>| Entry {
            path: path.to_owned(),
            kind,
            mode: 0o600,
            mtime: 0,
            size: 0,
            link: link.map(str::to_owned),
        };
        let mut file = |name: &str, text: &str| {
            s.filter_files.add_sieve(
                "bob@a.test".to_owned(),
                &entry(&format!("bob/sieve/{name}"), Kind::File, None),
                Some(text.to_owned()),
            );
        };
        file(
            "work.sieve",
            "if size :over 1M { discard; }\nvacation :subject \"Out\" \"Away\";",
        );
        file(
            "old.sieve",
            "if size :over 2M { discard; }\nif not true { discard; }",
        );
        s.filter_files.add_sieve(
            "bob@a.test".to_owned(),
            &entry(
                "bob/.dovecot.sieve",
                Kind::Symlink,
                Some("sieve/work.sieve"),
            ),
            None,
        );
        add(&mut s, &own);
        let f = &s.mail_filters;
        assert_eq!(f.len(), 3);
        assert_eq!(
            (&f[0]["rule"]["enabled"], &f[1]["rule"]["enabled"]),
            (&json!(true), &json!(false))
        );
        assert_eq!(f[2]["refused"], "the test \"not\" has no counterpart here");
        assert_eq!(s.autoresponders[0]["address"], "bob@a.test");
        assert_eq!(s.autoresponders[0]["enabled"], true);
    }
}
