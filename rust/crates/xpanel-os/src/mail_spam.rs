//! Spam policy records and the mailbox policy script Dovecot runs before a mailbox's own filters
//! (`sieve_before`). An account record holds the Spam Filters settings of a hosting account; a
//! mailbox record holds one mailbox's own preferences and may inherit the account's. The Sieve
//! script acts on the headers the spam milter adds; the score thresholds that decide when the
//! milter adds them (rewrite, greylist, reject) are the milter's own (`mail_policy::render`).

use serde_json::{Map, Value, json};

use crate::mail_sieve::sieve_quote;
use crate::validate::normalize_email;

pub const MAX_ACCOUNT_LIST_ENTRIES: usize = 500;
pub const MAX_MAILBOX_LIST_ENTRIES: usize = 100;
// rspamd's milter proxy adds `X-Spam: Yes`; spamass-milter adds `X-Spam-Flag: YES`.
const SPAM_HEADERS: [&str; 2] = ["X-Spam", "X-Spam-Flag"];
/// The highest score a setting takes. As a threshold it means never: mail does not reach it.
pub const NEVER_SCORE: f64 = 100.0;

pub const ACCOUNT_FIELDS: [&str; 10] = [
    "enabled",
    "rewriteSubjectScore",
    "addHeaderScore",
    "greylistScore",
    "rejectScore",
    "spamBoxEnabled",
    "autoDeleteSpam",
    "autoDeleteScore",
    "allowlist",
    "blocklist",
];
pub const MAILBOX_FIELDS: [&str; 7] = [
    "inherit",
    "enabled",
    "addHeaderScore",
    "spamBoxEnabled",
    "autoDeleteScore",
    "allowlist",
    "blocklist",
];

type Checked<T> = std::result::Result<T, String>;

fn flag(m: &Map<String, Value>, cur: &Value, k: &str) -> Checked<Value> {
    match m.get(k).or_else(|| cur.get(k)) {
        Some(Value::Bool(b)) => Ok(json!(b)),
        _ => Err(format!("{k} must be a boolean")),
    }
}

fn score(m: &Map<String, Value>, cur: &Value, k: &str) -> Checked<Value> {
    m.get(k)
        .or_else(|| cur.get(k))
        .and_then(Value::as_f64)
        .filter(|n| (0.0..=100.0).contains(n))
        .map(|n| json!(n))
        .ok_or_else(|| format!("{k} must be a number from 0 through 100"))
}

/// Account entries are addresses, domains or networks; the Sieve script matches the first two.
fn account_list(m: &Map<String, Value>, cur: &Value, k: &str) -> Checked<Value> {
    let raw = m
        .get(k)
        .or_else(|| cur.get(k))
        .cloned()
        .unwrap_or(json!([]));
    let items = raw
        .as_array()
        .filter(|a| a.len() <= MAX_ACCOUNT_LIST_ENTRIES)
        .ok_or_else(|| format!("{k} must be an array of at most 500 entries"))?;
    let mut out: Vec<String> = Vec::new();
    for item in items {
        let e = item.as_str().unwrap_or("").trim().to_ascii_lowercase();
        let shape = e
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._:@[]/-".contains(&b));
        if e.is_empty() || e.len() > 254 || !shape || e.contains("..") {
            return Err(format!(
                "{k} entries must be bounded addresses, CIDRs or hostnames"
            ));
        }
        if out.contains(&e) {
            return Err(format!("{k} entries may not repeat"));
        }
        out.push(e);
    }
    Ok(json!(out))
}

fn mailbox_list(m: &Map<String, Value>, k: &str) -> Checked<Vec<String>> {
    let items = m
        .get(k)
        .and_then(Value::as_array)
        .filter(|a| a.len() <= MAX_MAILBOX_LIST_ENTRIES)
        .ok_or_else(|| "sender lists permit at most 100 exact addresses".to_owned())?;
    let mut out: Vec<String> = Vec::new();
    for item in items {
        let a = normalize_email(item.as_str().unwrap_or(""), k).map_err(|e| e.message)?;
        if out.contains(&a.address) || a.address.contains(['*', '?']) {
            return Err("sender lists require unique exact email addresses".to_owned());
        }
        out.push(a.address);
    }
    Ok(out)
}

/// What an account has until it saves its own settings: the scores of the server's `spam` policy
/// (its defaults without one), and spam filed in Junk under its own subject.
pub fn account_defaults(server: Option<&Value>) -> Value {
    let builtin = crate::mail_policy::defaults("spam");
    let server = server.unwrap_or(&builtin);
    let score = |k: &str| server[k].as_f64().unwrap_or(NEVER_SCORE);
    json!({
        "enabled": server["enabled"] == true, "rewriteSubjectScore": NEVER_SCORE,
        "addHeaderScore": score("headerScore"), "greylistScore": score("greylistScore"),
        "rejectScore": score("rejectScore"), "spamBoxEnabled": true, "autoDeleteSpam": false,
        "autoDeleteScore": 12.0, "allowlist": [], "blocklist": [],
    })
}

/// The account settings `change` makes from `current`: every field set and checked.
pub fn account_settings(current: &Value, change: &Map<String, Value>) -> Checked<Value> {
    if let Some(k) = change
        .keys()
        .find(|k| !ACCOUNT_FIELDS.contains(&k.as_str()))
    {
        return Err(format!("unsupported spam settings field {k}"));
    }
    Ok(json!({
        "enabled": flag(change, current, "enabled")?,
        "rewriteSubjectScore": score(change, current, "rewriteSubjectScore")?,
        "addHeaderScore": score(change, current, "addHeaderScore")?,
        "greylistScore": score(change, current, "greylistScore")?,
        "rejectScore": score(change, current, "rejectScore")?,
        "spamBoxEnabled": flag(change, current, "spamBoxEnabled")?,
        "autoDeleteSpam": flag(change, current, "autoDeleteSpam")?,
        "autoDeleteScore": score(change, current, "autoDeleteScore")?,
        "allowlist": account_list(change, current, "allowlist")?,
        "blocklist": account_list(change, current, "blocklist")?,
    }))
}

/// The settings of a saved account record (`scope` `account`).
pub fn account_record(rec: &Value) -> Checked<Value> {
    let mut fields = rec.as_object().cloned().unwrap_or_default();
    for k in ["scope", "accountId", "updatedAt"] {
        fields.remove(k);
    }
    account_settings(&account_defaults(None), &fields)
}

/// A mailbox's own preferences: exactly the mailbox fields, checked.
pub fn mailbox_preferences(m: &Map<String, Value>) -> Checked<Value> {
    if m.len() != MAILBOX_FIELDS.len() || MAILBOX_FIELDS.iter().any(|k| !m.contains_key(*k)) {
        return Err("exactly the spam preference fields are required".to_owned());
    }
    let none = Value::Null;
    let auto_delete =
        match m.get("autoDeleteScore") {
            Some(Value::Null) | None => Value::Null,
            Some(v) => json!(v.as_u64().filter(|n| (1..=50).contains(n)).ok_or(
                "the spam auto-delete threshold must be a whole number from 1 through 50"
            )?),
        };
    let allowlist = mailbox_list(m, "allowlist")?;
    let blocklist = mailbox_list(m, "blocklist")?;
    if allowlist.iter().any(|a| blocklist.contains(a)) {
        return Err("an address cannot appear in both sender lists".to_owned());
    }
    Ok(json!({
        "inherit": flag(m, &none, "inherit")?,
        "enabled": flag(m, &none, "enabled")?,
        "addHeaderScore": score(m, &none, "addHeaderScore")?,
        "spamBoxEnabled": flag(m, &none, "spamBoxEnabled")?,
        "autoDeleteScore": auto_delete,
        "allowlist": allowlist,
        "blocklist": blocklist,
    }))
}

/// What a mailbox takes from its account: the account record, or `defaults` without one.
pub fn inherited(account: Option<&Value>, defaults: &Value) -> Value {
    let a = account.unwrap_or(defaults);
    json!({
        "source": if account.is_some() { "account" } else { "default" },
        "enabled": a["enabled"],
        "addHeaderScore": a["addHeaderScore"],
        "spamBoxEnabled": a["spamBoxEnabled"],
        "autoDeleteFloor": if a["autoDeleteSpam"] == true {
            json!(a["autoDeleteScore"].as_f64().unwrap_or(0.0).ceil().max(1.0) as u64)
        } else {
            Value::Null
        },
    })
}

fn strings(v: &Value) -> Vec<String> {
    v.as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect()
}

/// How mail to `user+tag@domain` is filed: into folder `tag`, made when missing or only when it
/// exists. Anything else leaves tagged mail in the inbox.
pub fn plus_folders_mode(v: &Value) -> Option<&'static str> {
    match v.as_str() {
        Some("create") => Some("create"),
        Some("existing") => Some("existing"),
        _ => None,
    }
}

/// The policy script of one mailbox: the spam rules from its account record and its own
/// preferences (none when it has neither), then plus addressing; `None` when it has no Sieve
/// effect.
pub fn render_policy_script(
    account: Option<&Value>,
    mailbox: Option<&Value>,
    plus_folders: Option<&str>,
) -> Option<String> {
    let has_spam = account.is_some() || mailbox.is_some();
    let acc = account.cloned().unwrap_or_else(|| account_defaults(None));
    let own = mailbox.filter(|m| m["inherit"] == false);
    let enabled = has_spam && acc["enabled"] == true && own.is_none_or(|m| m["enabled"] == true);
    let spam_box = enabled && own.unwrap_or(&acc)["spamBoxEnabled"] == true;
    let auto_delete = own
        .and_then(|m| m["autoDeleteScore"].as_u64())
        .or_else(|| {
            (acc["autoDeleteSpam"] == true).then(|| {
                acc["autoDeleteScore"]
                    .as_f64()
                    .unwrap_or(0.0)
                    .ceil()
                    .max(1.0) as u64
            })
        })
        .filter(|_| enabled);
    let mut blocked = strings(&acc["blocklist"]);
    let mut allowed = strings(&acc["allowlist"]);
    if let Some(m) = own {
        blocked.extend(strings(&m["blocklist"]));
        allowed.extend(strings(&m["allowlist"]));
    }
    // a network entry is the milter's: Sieve sees addresses and domains only
    let split = |list: &[String]| -> (Vec<String>, Vec<String>) {
        let usable = list.iter().filter(|e| !e.contains('/') && !e.contains(':'));
        let (addresses, domains): (Vec<&String>, Vec<&String>) =
            usable.partition(|e| e.contains('@'));
        let quote = |v: Vec<&String>| v.into_iter().map(|e| sieve_quote(e)).collect();
        (quote(addresses), quote(domains))
    };
    let sender_test = |(addresses, domains): (Vec<String>, Vec<String>)| -> Option<String> {
        let mut tests = Vec::new();
        if !addresses.is_empty() {
            tests.push(format!(
                "address :all :is \"from\" [{}]",
                addresses.join(", ")
            ));
        }
        if !domains.is_empty() {
            tests.push(format!(
                "address :domain :is \"from\" [{}]",
                domains.join(", ")
            ));
        }
        match tests.len() {
            0 => None,
            1 => tests.pop(),
            _ => Some(format!("anyof({})", tests.join(", "))),
        }
    };
    let (block, allow) = if has_spam {
        (sender_test(split(&blocked)), sender_test(split(&allowed)))
    } else {
        (None, None)
    };
    let mut spam = Vec::new();
    if let Some(n) = auto_delete {
        // X-Spam-Level holds one star per whole score point
        spam.push(format!(
            "if header :contains \"X-Spam-Level\" {} {{\n  discard;\n  stop;\n}}",
            sieve_quote(&"*".repeat(n as usize))
        ));
    }
    if spam_box {
        let headers: Vec<String> = SPAM_HEADERS.iter().map(|h| sieve_quote(h)).collect();
        // A message with a rewritten subject carries only the status header.
        spam.push(format!(
            "if anyof(header :is [{}] \"yes\", header :matches \"X-Spam-Status\" \"Yes,*\") {{\n  fileinto :create \"Junk\";\n  stop;\n}}",
            headers.join(", ")
        ));
    }
    if block.is_none() && spam.is_empty() && plus_folders.is_none() {
        return None;
    }
    let mut lines = vec![
        "# managed by xPanel: mailbox spam policy; the mailbox's own filters run after it"
            .to_owned(),
        if plus_folders.is_some() {
            "require [\"envelope\", \"fileinto\", \"mailbox\", \"regex\", \"subaddress\", \"variables\"];"
        } else {
            "require [\"fileinto\", \"mailbox\"];"
        }
        .to_owned(),
    ];
    if let Some(test) = block {
        lines.push(format!(
            "if {test} {{\n  fileinto :create \"Junk\";\n  stop;\n}}"
        ));
    }
    match (allow, spam.is_empty()) {
        (_, true) => {}
        (None, false) => lines.extend(spam),
        (Some(test), false) => {
            let inner: Vec<String> = spam
                .iter()
                .flat_map(|rule| rule.lines().map(|l| format!("  {l}")).collect::<Vec<_>>())
                .collect();
            lines.push(format!("if not {test} {{\n{}\n}}", inner.join("\n")));
        }
    }
    // after the spam rules, so a tag is never a way past them; a tag cannot name a nested folder
    if let Some(mode) = plus_folders {
        let file = if mode == "existing" {
            "  if mailboxexists \"${tag}\" {\n    fileinto \"${tag}\";\n    stop;\n  }"
        } else {
            "  fileinto :create \"${tag}\";\n  stop;"
        };
        lines.push(format!(
            "if envelope :detail :regex \"to\" \"^[A-Za-z0-9_-]{{1,64}}$\" {{\n  set :lower \"tag\" \"${{0}}\";\n{file}\n}}"
        ));
    }
    lines.push(String::new());
    Some(lines.join("\n"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_policy_script_follows_the_account_and_the_mailbox_preferences() {
        assert_eq!(
            render_policy_script(Some(&account_defaults(None)), None, None)
                .unwrap()
                .matches("Junk")
                .count(),
            1
        );
        assert_eq!(render_policy_script(None, None, None), None);
        let off = json!({"inherit": false, "enabled": false, "spamBoxEnabled": true,
            "addHeaderScore": 5.0, "autoDeleteScore": null, "allowlist": [], "blocklist": []});
        assert_eq!(render_policy_script(None, Some(&off), None), None);

        let mut account = account_defaults(None);
        account["autoDeleteSpam"] = json!(true);
        account["autoDeleteScore"] = json!(7.5);
        account["blocklist"] = json!(["bad@x.test", "spam.test", "192.0.2.0/24"]);
        account["allowlist"] = json!(["friend@y.test"]);
        let script = render_policy_script(Some(&account), None, None).unwrap();
        assert_eq!(
            script,
            "# managed by xPanel: mailbox spam policy; the mailbox's own filters run after it
require [\"fileinto\", \"mailbox\"];
if anyof(address :all :is \"from\" [\"bad@x.test\"], address :domain :is \"from\" [\"spam.test\"]) {
  fileinto :create \"Junk\";
  stop;
}
if not address :all :is \"from\" [\"friend@y.test\"] {
  if header :contains \"X-Spam-Level\" \"********\" {
    discard;
    stop;
  }
  if anyof(header :is [\"X-Spam\", \"X-Spam-Flag\"] \"yes\", header :matches \"X-Spam-Status\" \"Yes,*\") {
    fileinto :create \"Junk\";
    stop;
  }
}
"
        );
        let own = json!({"inherit": false, "enabled": true, "spamBoxEnabled": false,
            "addHeaderScore": 5.0, "autoDeleteScore": 20, "allowlist": [], "blocklist": ["me@z.test"]});
        let script = render_policy_script(Some(&account), Some(&own), None).unwrap();
        assert!(script.contains("\"********************\"") && !script.contains("X-Spam-Flag"));
        assert!(script.contains("[\"bad@x.test\", \"me@z.test\"]"));
    }

    #[test]
    fn an_account_without_settings_has_the_scores_of_the_server() {
        let plain = account_defaults(None);
        assert_eq!(
            (
                &plain["enabled"],
                &plain["addHeaderScore"],
                &plain["rejectScore"]
            ),
            (&json!(true), &json!(6.0), &json!(15.0))
        );
        assert_eq!(plain["rewriteSubjectScore"], NEVER_SCORE);
        let server = json!({ "enabled": false, "rejectScore": null, "headerScore": 8.5, "greylistScore": 3 });
        let under = account_defaults(Some(&server));
        assert_eq!(
            (
                &under["enabled"],
                &under["addHeaderScore"],
                &under["greylistScore"]
            ),
            (&json!(false), &json!(8.5), &json!(3.0))
        );
        assert_eq!(under["rejectScore"], NEVER_SCORE);
        assert!(account_settings(&under, &Map::new()).is_ok());
        assert_eq!(inherited(None, &under)["source"], "default");
        assert_eq!(inherited(None, &under)["addHeaderScore"], 8.5);
    }

    #[test]
    fn plus_addressing_files_tagged_mail_after_the_spam_rules() {
        let create = render_policy_script(None, None, Some("create")).unwrap();
        assert!(
            create.contains("\"subaddress\"") && create.contains("fileinto :create \"${tag}\";")
        );
        assert!(!create.contains("mailboxexists") && !create.contains("Junk"));
        let existing = render_policy_script(None, None, Some("existing")).unwrap();
        assert!(
            existing.contains("if mailboxexists \"${tag}\" {") && !existing.contains(":create")
        );
        let mut account = account_defaults(None);
        account["blocklist"] = json!(["bad@x.test"]);
        let both = render_policy_script(Some(&account), None, Some("create")).unwrap();
        let tag = both.find("envelope :detail").unwrap();
        assert!(both.find("X-Spam").unwrap() < tag && both.find("bad@x.test").unwrap() < tag);
        assert_eq!(plus_folders_mode(&json!("always")), None);
        assert_eq!(plus_folders_mode(&json!("off")), None);
    }

    #[test]
    fn preferences_are_checked() {
        let base = json!({"inherit": false, "enabled": true, "spamBoxEnabled": true,
            "addHeaderScore": 5, "autoDeleteScore": null, "allowlist": ["A@x.test"], "blocklist": []});
        let ok = mailbox_preferences(base.as_object().unwrap()).unwrap();
        assert_eq!(ok["allowlist"], json!(["a@x.test"]));
        let mut both = base.clone();
        both["blocklist"] = json!(["a@x.test"]);
        assert!(mailbox_preferences(both.as_object().unwrap()).is_err());
        let mut far = base.clone();
        far["autoDeleteScore"] = json!(51);
        assert!(mailbox_preferences(far.as_object().unwrap()).is_err());
        let change = json!({"rejectScore": 101});
        assert!(account_settings(&account_defaults(None), change.as_object().unwrap()).is_err());
    }
}
