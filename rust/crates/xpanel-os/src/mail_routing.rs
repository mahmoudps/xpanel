//! Account mail routing (forwarders, domain forwarders, default addresses, filters, vacations,
//! address autoresponders, mailing lists) turned into Postfix map entries and one Sieve script per mailbox.
//! Each saved record is checked on its own: a bad record is reported and left out, so one
//! tenant's record never blocks the mail configuration of the whole server. The API runs the
//! same plan before saving, so a record that would be left out is refused up front.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Value, json};
use xpanel_core::Result;

use crate::mail_sieve::{
    MailFilter, VacationInput, autoreply_address, mail_filter_of, render_sieve_script,
};
use crate::validate::{normalize_email, normalize_hosted_email, normalize_hostname};

pub const MAX_FORWARD_TARGETS: usize = 50;
pub const MAX_LIST_MEMBERS: usize = 1000;
const MAX_LIST_MODERATORS: usize = 20;
const MAX_LIST_SENDER_PATTERNS: usize = 500;
const MAX_LIST_MESSAGE_KB: u64 = 1024 * 1024;
/// The hidden Maildir of a list gate only fills when the posting check fails.
pub const LIST_GATE_QUOTA_MB: u64 = 256;
pub const DISCARD_DOMAIN: &str = "xpanel-discard.invalid";
pub const DISCARD_ADDRESS: &str = "discard@xpanel-discard.invalid";
/// access(5) reply for an unknown address on a domain whose default address rejects.
pub const UNKNOWN_RECIPIENT_REPLY: &str = "550 5.1.1 No such user here";
/// Owner of sender entries for addresses without mailboxes, so nobody can claim them.
pub const NO_SENDER: &str = "nobody@xpanel-sender.invalid";
const SUSPENDED_REPLY: &str = "450 4.2.1 mailbox temporarily unavailable, try again later";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DefaultAddress {
    Reject,
    Forward(String),
    Discard,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DomainRouting {
    /// local part and its destinations, merged per source address
    pub forwarders: Vec<(String, Vec<String>)>,
    /// local part and the reply text
    pub rejects: Vec<(String, String)>,
    pub default_address: Option<DefaultAddress>,
    /// cPanel domain forwarder: unmatched local parts go to the same local part there
    pub domain_forward: Option<String>,
    /// local part and the hidden user whose Sieve script answers its mail
    pub autoreplies: Vec<(String, String)>,
    /// mailing list local part and its alias targets: the members, or the list's hidden gate user
    pub lists: Vec<(String, Vec<String>)>,
}

/// Mail for `address` is also delivered to `target`, the hidden user whose Sieve script answers it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AutoreplyRoute {
    pub account_id: String,
    pub domain: String,
    pub local: String,
    pub address: String,
    pub target: String,
}

/// A list whose posts a hidden gate user checks before it fans them out to the members.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListGate {
    pub account_id: String,
    pub domain: String,
    pub local: String,
    pub address: String,
    /// the hidden gate user, in the autoresponder users' domain of the account
    pub target: String,
    pub members: Vec<String>,
    /// open, members or moderated
    pub posting: String,
    /// the posting policy with every field set
    pub policy: Value,
}

impl ListGate {
    /// The rule file the `xpanel-list-gate` program reads; `store` is the account-owned queue.
    pub fn rules(&self, store: &str) -> Value {
        let mut rules = self.policy.clone();
        rules["address"] = json!(self.address);
        rules["store"] = json!(store);
        rules["members"] = json!(self.members);
        rules["posting"] = json!(self.posting);
        if let Some(o) = rules.as_object_mut() {
            o.remove("blockAutomated");
        }
        rules
    }
}

/// The active Sieve script of one mailbox or hidden autoresponder user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MailboxScript {
    pub account_id: String,
    pub address: String,
    pub script: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoutingIssue {
    pub kind: &'static str,
    /// record id, or the domain for a default address
    pub id: String,
    pub reason: String,
}

#[derive(Debug, Default)]
pub struct RoutingPlan {
    pub domains: BTreeMap<String, DomainRouting>,
    pub scripts: Vec<MailboxScript>,
    pub autoreplies: Vec<AutoreplyRoute>,
    pub list_gates: Vec<ListGate>,
    /// mailbox spam policy scripts, run before the mailbox's own filters
    pub policy_scripts: Vec<MailboxScript>,
    pub issues: Vec<RoutingIssue>,
}

impl RoutingPlan {
    /// Leaves out the lists that need a gate when the host cannot run one (no Sieve `execute`):
    /// their mail is refused as unknown rather than reaching members unchecked.
    pub fn drop_list_gates(&mut self) {
        for gate in std::mem::take(&mut self.list_gates) {
            if let Some(d) = self.domains.get_mut(&gate.domain) {
                d.lists.retain(|(l, _)| *l != gate.local);
            }
            self.issues.push(RoutingIssue {
                kind: "mailing-list",
                id: gate.address,
                reason: "posting rules need Sieve execute (dovecot-sieve extprograms) on this host"
                    .to_owned(),
            });
        }
    }
}

/// Who owns what: hosted domain name to account id, mailbox address to account id and to the
/// service-user id of the mailbox.
#[derive(Debug, Default)]
pub struct RoutingContext {
    pub domain_owner: BTreeMap<String, String>,
    pub mailbox_owner: BTreeMap<String, String>,
    pub mailbox_id: BTreeMap<String, String>,
    /// mailbox address to its plus addressing mode, `create` or `existing`
    pub plus_folders: BTreeMap<String, &'static str>,
}

/// The saved routing records, as raw JSON: every field is checked here.
#[derive(Debug, Default, Clone, Copy)]
pub struct RoutingRecords<'a> {
    pub forwarders: &'a [Value],
    pub domain_forwarders: &'a [Value],
    pub default_addresses: &'a [Value],
    pub filters: &'a [Value],
    /// mailbox autoresponders, one record per mailbox
    pub vacations: &'a [Value],
    /// autoresponders of addresses without a mailbox
    pub autoresponders: &'a [Value],
    pub mailing_lists: &'a [Value],
    pub spam_policies: &'a [Value],
}

/// The posting policy of a list with every field set; a missing field takes Mailman's default.
pub fn list_policy(policy: Option<&Value>) -> std::result::Result<Value, String> {
    let empty = json!({});
    let p = policy.unwrap_or(&empty);
    let Some(obj) = p.as_object() else {
        return Err("the list posting policy must be an object".to_owned());
    };
    const FIELDS: [&str; 13] = [
        "moderators",
        "moderatedMembers",
        "nonMemberAction",
        "memberAction",
        "acceptSenders",
        "holdSenders",
        "rejectSenders",
        "discardSenders",
        "maxMessageKb",
        "notifyModerators",
        "notifySender",
        "retentionDays",
        "blockAutomated",
    ];
    if let Some(k) = obj.keys().find(|k| !FIELDS.contains(&k.as_str())) {
        return Err(format!("the list posting policy has an unknown field {k}"));
    }
    let addresses = |k: &str, max: usize| -> std::result::Result<Value, String> {
        let mut out: Vec<String> = Vec::new();
        for v in p.get(k).and_then(Value::as_array).into_iter().flatten() {
            let a = normalize_email(v.as_str().unwrap_or(""), k).map_err(|e| e.message)?;
            if !out.contains(&a.address) {
                out.push(a.address);
            }
        }
        if out.len() > max {
            return Err(format!("{k} allows at most {max} addresses"));
        }
        Ok(json!(out))
    };
    // sender patterns may hold * wildcards: one token of printable ASCII
    let patterns = |k: &str| -> std::result::Result<Value, String> {
        let mut out: Vec<String> = Vec::new();
        for v in p.get(k).and_then(Value::as_array).into_iter().flatten() {
            let t = v.as_str().unwrap_or("").trim().to_ascii_lowercase();
            if t.is_empty() || t.len() > 254 || !t.bytes().all(|b| (0x21..=0x7e).contains(&b)) {
                return Err(format!("{k} holds an invalid sender pattern"));
            }
            if !out.contains(&t) {
                out.push(t);
            }
        }
        if out.len() > MAX_LIST_SENDER_PATTERNS {
            return Err(format!(
                "{k} allows at most {MAX_LIST_SENDER_PATTERNS} patterns"
            ));
        }
        Ok(json!(out))
    };
    let action = |k: &str| -> std::result::Result<Value, String> {
        match p.get(k).map(|v| v.as_str()) {
            None => Ok(json!("hold")),
            Some(Some(a @ ("hold" | "reject" | "discard"))) => Ok(json!(a)),
            _ => Err(format!("{k} must be hold, reject or discard")),
        }
    };
    let whole = |k: &str, default: u64, max: u64| -> std::result::Result<Value, String> {
        match p.get(k) {
            None => Ok(json!(default)),
            Some(v) => v
                .as_u64()
                .filter(|n| *n <= max)
                .map(|n| json!(n))
                .ok_or_else(|| format!("{k} must be a whole number from 0 to {max}")),
        }
    };
    let flag = |k: &str, default: bool| -> std::result::Result<Value, String> {
        match p.get(k) {
            None => Ok(json!(default)),
            Some(v) => v
                .as_bool()
                .map(|b| json!(b))
                .ok_or_else(|| format!("{k} must be true or false")),
        }
    };
    Ok(json!({
        "moderators": addresses("moderators", MAX_LIST_MODERATORS)?,
        "moderatedMembers": addresses("moderatedMembers", MAX_LIST_MEMBERS)?,
        "nonMemberAction": action("nonMemberAction")?,
        "memberAction": action("memberAction")?,
        "acceptSenders": patterns("acceptSenders")?,
        "holdSenders": patterns("holdSenders")?,
        "rejectSenders": patterns("rejectSenders")?,
        "discardSenders": patterns("discardSenders")?,
        "maxMessageKb": whole("maxMessageKb", 0, MAX_LIST_MESSAGE_KB)?,
        "notifyModerators": flag("notifyModerators", true)?,
        "notifySender": flag("notifySender", true)?,
        "retentionDays": whole("retentionDays", 14, 365)?,
        "blockAutomated": flag("blockAutomated", false)?,
    }))
}

/// An open list without posting rules stays a plain alias and costs nothing at delivery.
pub fn list_gated(posting: &str, policy: &Value) -> bool {
    let any = |k: &str| {
        policy
            .get(k)
            .and_then(Value::as_array)
            .is_some_and(|a| !a.is_empty())
    };
    posting != "open"
        || any("moderatedMembers")
        || any("holdSenders")
        || any("rejectSenders")
        || any("discardSenders")
        || policy
            .get("maxMessageKb")
            .and_then(Value::as_u64)
            .unwrap_or(0)
            > 0
        || policy.get("blockAutomated") == Some(&Value::Bool(true))
}

/// The hidden user that checks the posts of a list; the prefix keeps it apart from an
/// autoresponder of the same address.
pub fn list_gate_address(account_id: &str, address: &str) -> String {
    autoreply_address(
        account_id,
        &format!("list:{}", address.trim().to_ascii_lowercase()),
    )
}

/// Webmail vacation record (UTC instants, hour interval, optional HTML) to the renderer's form.
fn vacation_of(rec: &Value, address: &str) -> VacationInput {
    let html = s(rec, "htmlBody");
    let instant = |k: &str| Some(s(rec, k).to_owned()).filter(|v| !v.is_empty());
    VacationInput {
        subject: s(rec, "subject").to_owned(),
        body: s(rec, "body").to_owned(),
        html_body: (!html.trim().is_empty()).then(|| html.to_owned()),
        from: Some(address.to_owned()),
        addresses: vec![address.to_owned()],
        hours: rec.get("replyIntervalHours").and_then(Value::as_i64),
        start: instant("startDate"),
        end: instant("endDate"),
        ..VacationInput::default()
    }
}

fn priority(r: &Value) -> i64 {
    r.get("priority")
        .and_then(Value::as_i64)
        .unwrap_or(i64::MAX)
}

fn s<'a>(v: &'a Value, key: &str) -> &'a str {
    v.get(key).and_then(Value::as_str).unwrap_or("")
}

/// access(5) text after the status code: one line of printable ASCII.
pub fn assert_reject_text(v: &str) -> std::result::Result<String, String> {
    let t = v.trim();
    if t.is_empty() || t.len() > 200 || !t.bytes().all(|b| (0x20..=0x7e).contains(&b)) {
        return Err("reject message must be 1 to 200 printable ASCII characters".to_owned());
    }
    Ok(t.to_owned())
}

pub fn plan_mail_routing(ctx: &RoutingContext, records: &RoutingRecords<'_>) -> RoutingPlan {
    let mut plan = RoutingPlan::default();
    // the record's account must own the domain it routes: tenant isolation does not trust the record
    let owned = |account: &str, name: &str, what: &str| -> std::result::Result<String, String> {
        let domain = normalize_hostname(name, what).map_err(|e| e.message)?;
        if account.is_empty() || ctx.domain_owner.get(&domain).map(String::as_str) != Some(account)
        {
            return Err(format!("{what} {domain} is not a domain of this account"));
        }
        Ok(domain)
    };

    // domain forwarders first: they replace the default address of their source domain
    for rec in records.domain_forwarders {
        let r = (|| {
            let source = owned(s(rec, "accountId"), s(rec, "sourceDomain"), "source domain")?;
            let target = normalize_hostname(s(rec, "targetDomain"), "target domain")
                .map_err(|e| e.message)?;
            if target == source {
                return Err("the target domain is the source domain".to_owned());
            }
            let d = plan.domains.entry(source.clone()).or_default();
            if d.domain_forward.is_some() {
                return Err(format!("{source} already has a domain forwarder"));
            }
            d.domain_forward = Some(target);
            Ok(())
        })();
        if let Err(reason) = r {
            plan.issues.push(RoutingIssue {
                kind: "domain-forwarder",
                id: s(rec, "id").to_owned(),
                reason,
            });
        }
    }

    let mut sources: BTreeSet<String> = BTreeSet::new();
    for rec in records.forwarders {
        let r = (|| {
            let src = normalize_hosted_email(s(rec, "sourceAddress"), "forwarder source")
                .map_err(|e| e.message)?;
            owned(s(rec, "accountId"), &src.domain, "source domain")?;
            let d = plan.domains.entry(src.domain.clone()).or_default();
            if s(rec, "action") == "reject" {
                if ctx.mailbox_owner.contains_key(&src.address) {
                    return Err(format!(
                        "{} is a mailbox; delete the mailbox before rejecting its mail",
                        src.address
                    ));
                }
                if sources.contains(&src.address) || d.rejects.iter().any(|(l, _)| *l == src.local)
                {
                    return Err(format!("{} already has a forwarder", src.address));
                }
                d.rejects
                    .push((src.local, assert_reject_text(s(rec, "rejectMessage"))?));
                return Ok(());
            }
            if !matches!(s(rec, "action"), "" | "forward") {
                return Err("action must be forward or reject".to_owned());
            }
            let dests = rec.get("destinations").and_then(Value::as_array);
            let Some(dests) = dests.filter(|d| !d.is_empty()) else {
                return Err("a forwarder needs at least one destination".to_owned());
            };
            let mut to = Vec::new();
            for dst in dests {
                let a = normalize_email(dst.as_str().unwrap_or(""), "forwarder destination")
                    .map_err(|e| e.message)?;
                to.push(a.address);
            }
            if to.contains(&src.address) {
                return Err("a forwarder cannot target its own source address".to_owned());
            }
            if d.rejects.iter().any(|(l, _)| *l == src.local) {
                return Err(format!("{} already rejects mail", src.address));
            }
            let pos = d.forwarders.iter().position(|(l, _)| *l == src.local);
            let mut merged = pos.map(|i| d.forwarders[i].1.clone()).unwrap_or_default();
            for t in to {
                if !merged.contains(&t) {
                    merged.push(t);
                }
            }
            if merged.len() > MAX_FORWARD_TARGETS {
                return Err(format!(
                    "{} allows at most {MAX_FORWARD_TARGETS} destinations",
                    src.address
                ));
            }
            match pos {
                Some(i) => d.forwarders[i].1 = merged,
                None => d.forwarders.push((src.local, merged)),
            }
            sources.insert(src.address);
            Ok(())
        })();
        if let Err(reason) = r {
            plan.issues.push(RoutingIssue {
                kind: "forwarder",
                id: s(rec, "id").to_owned(),
                reason,
            });
        }
    }

    for rec in records.default_addresses {
        let r = (|| {
            let domain = owned(s(rec, "accountId"), s(rec, "domain"), "domain")?;
            let d = plan.domains.entry(domain.clone()).or_default();
            if d.domain_forward.is_some() {
                return Err(format!(
                    "the domain forwarder of {domain} replaces its default address"
                ));
            }
            d.default_address = Some(match s(rec, "kind") {
                "reject" => DefaultAddress::Reject,
                "discard" => DefaultAddress::Discard,
                "forward" => DefaultAddress::Forward(
                    normalize_email(s(rec, "destination"), "default address destination")
                        .map_err(|e| e.message)?
                        .address,
                ),
                _ => return Err("kind must be reject, forward or discard".to_owned()),
            });
            Ok(())
        })();
        if let Err(reason) = r {
            plan.issues.push(RoutingIssue {
                kind: "default-address",
                id: s(rec, "domain").to_owned(),
                reason,
            });
        }
    }

    for rec in records.mailing_lists {
        let r = (|| {
            let addr = normalize_hosted_email(s(rec, "address"), "mailing list address")
                .map_err(|e| e.message)?;
            let account = s(rec, "accountId");
            owned(account, &addr.domain, "mailing list domain")?;
            let posting = s(rec, "moderation");
            if !matches!(posting, "open" | "members" | "moderated") {
                return Err("moderation must be open, members or moderated".to_owned());
            }
            let policy = list_policy(rec.get("policy"))?;
            let mut members: Vec<String> = Vec::new();
            for m in rec
                .get("members")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                let a = normalize_email(m.as_str().unwrap_or(""), "mailing list member")
                    .map_err(|e| e.message)?;
                if !members.contains(&a.address) {
                    members.push(a.address);
                }
            }
            if members.len() > MAX_LIST_MEMBERS {
                return Err(format!(
                    "a mailing list allows at most {MAX_LIST_MEMBERS} members"
                ));
            }
            if members.contains(&addr.address) {
                return Err("a mailing list cannot be its own member".to_owned());
            }
            if ctx.mailbox_owner.contains_key(&addr.address) {
                return Err(format!("{} is a mailbox", addr.address));
            }
            let d = plan.domains.entry(addr.domain.clone()).or_default();
            if sources.contains(&addr.address)
                || d.rejects.iter().any(|(l, _)| *l == addr.local)
                || d.lists.iter().any(|(l, _)| *l == addr.local)
            {
                return Err(format!(
                    "{} is already a forwarder or mailing list",
                    addr.address
                ));
            }
            // a list without members has nowhere to deliver: unknown, like any unused address
            if members.is_empty() {
                return Ok(());
            }
            let targets = if list_gated(posting, &policy) {
                let target = list_gate_address(account, &addr.address);
                plan.list_gates.push(ListGate {
                    account_id: account.to_owned(),
                    domain: addr.domain.clone(),
                    local: addr.local.clone(),
                    address: addr.address.clone(),
                    target: target.clone(),
                    members,
                    posting: posting.to_owned(),
                    policy,
                });
                vec![target]
            } else {
                members
            };
            d.lists.push((addr.local, targets));
            Ok(())
        })();
        if let Err(reason) = r {
            plan.issues.push(RoutingIssue {
                kind: "mailing-list",
                id: s(rec, "id").to_owned(),
                reason,
            });
        }
    }

    // Sieve: account-wide rules run first, then the mailbox's own, each in priority order
    let mut account_rules: BTreeMap<&str, Vec<&Value>> = BTreeMap::new();
    let mut mailbox_rules: BTreeMap<String, Vec<&Value>> = BTreeMap::new();
    for rec in records.filters {
        let r = (|| {
            let account = rec
                .get("accountId")
                .and_then(Value::as_str)
                .ok_or("the filter has no account")?;
            render_sieve_script(&[mail_filter_of(rec).map_err(|e| e.message)?], None, false)
                .map_err(|e| e.message)?;
            if s(rec, "scope") == "global" {
                account_rules.entry(account).or_default().push(rec);
            } else {
                let mailbox = normalize_hosted_email(s(rec, "mailbox"), "filter mailbox")
                    .map_err(|e| e.message)?
                    .address;
                if ctx.mailbox_owner.get(&mailbox).map(String::as_str) != Some(account) {
                    return Err(format!("{mailbox} is not a mailbox of this account"));
                }
                mailbox_rules.entry(mailbox).or_default().push(rec);
            }
            Ok::<(), String>(())
        })();
        if let Err(reason) = r {
            plan.issues.push(RoutingIssue {
                kind: "filter",
                id: s(rec, "id").to_owned(),
                reason: reason.to_string(),
            });
        }
    }

    let mut vacations: BTreeMap<String, VacationInput> = BTreeMap::new();
    for rec in records.vacations {
        if rec.get("enabled") != Some(&Value::Bool(true)) {
            continue;
        }
        let r = (|| {
            let mailbox = normalize_hosted_email(s(rec, "mailbox"), "autoresponder mailbox")
                .map_err(|e| e.message)?
                .address;
            let Some(owner) = ctx.mailbox_owner.get(&mailbox) else {
                return Err(format!("{mailbox} is not a mailbox"));
            };
            // a responder saved for an earlier mailbox of the same address must not answer for the new one
            let authority = rec.get("ownerAuthority").unwrap_or(&Value::Null);
            if s(authority, "accountId") != owner
                || Some(s(authority, "serviceUserId"))
                    != ctx.mailbox_id.get(&mailbox).map(String::as_str)
            {
                return Err(format!(
                    "the autoresponder of {mailbox} needs ownership review"
                ));
            }
            let vacation = vacation_of(rec, &mailbox);
            render_sieve_script(&[], Some(&vacation), false).map_err(|e| e.message)?;
            vacations.insert(mailbox, vacation);
            Ok(())
        })();
        if let Err(reason) = r {
            plan.issues.push(RoutingIssue {
                kind: "autoresponder",
                id: s(rec, "mailbox").to_owned(),
                reason,
            });
        }
    }

    // addresses without a mailbox answer through a hidden user that replies and keeps nothing
    for rec in records.autoresponders {
        if rec.get("enabled") != Some(&Value::Bool(true)) {
            continue;
        }
        let r = (|| {
            let addr = normalize_hosted_email(s(rec, "address"), "autoresponder address")
                .map_err(|e| e.message)?;
            let account = s(rec, "accountId");
            owned(account, &addr.domain, "autoresponder domain")?;
            if ctx.mailbox_owner.contains_key(&addr.address) {
                return Err(format!(
                    "{} is a mailbox; it answers with its own autoresponder",
                    addr.address
                ));
            }
            let d = plan.domains.entry(addr.domain.clone()).or_default();
            if d.rejects.iter().any(|(l, _)| *l == addr.local) {
                return Err(format!("{} rejects mail", addr.address));
            }
            if d.lists.iter().any(|(l, _)| *l == addr.local) {
                return Err(format!("{} is a mailing list", addr.address));
            }
            if plan.autoreplies.iter().any(|x| x.address == addr.address) {
                return Err(format!("{} already has an autoresponder", addr.address));
            }
            let target = autoreply_address(account, &addr.address);
            let script = render_sieve_script(&[], Some(&vacation_of(rec, &addr.address)), true)
                .map_err(|e| e.message)?;
            d.autoreplies.push((addr.local.clone(), target.clone()));
            plan.autoreplies.push(AutoreplyRoute {
                account_id: account.to_owned(),
                domain: addr.domain,
                local: addr.local,
                address: addr.address,
                target: target.clone(),
            });
            plan.scripts.push(MailboxScript {
                account_id: account.to_owned(),
                address: target,
                script,
            });
            Ok(())
        })();
        if let Err(reason) = r {
            plan.issues.push(RoutingIssue {
                kind: "autoresponder",
                id: s(rec, "address").to_owned(),
                reason,
            });
        }
    }

    // spam policy: the account's settings, then each mailbox's own preferences
    let mut account_spam: BTreeMap<&str, Value> = BTreeMap::new();
    let mut mailbox_spam: BTreeMap<String, &Value> = BTreeMap::new();
    for rec in records.spam_policies {
        let r = (|| {
            let account = s(rec, "accountId");
            let mut fields = rec.as_object().cloned().unwrap_or_default();
            match s(rec, "scope") {
                "account" => {
                    for k in ["scope", "accountId", "updatedAt"] {
                        fields.remove(k);
                    }
                    let settings = crate::mail_spam::account_settings(
                        &crate::mail_spam::account_defaults(),
                        &fields,
                    )?;
                    account_spam.insert(account, settings);
                }
                "mailbox" => {
                    for k in ["scope", "mailbox", "ownerAuthority", "updatedAt"] {
                        fields.remove(k);
                    }
                    crate::mail_spam::mailbox_preferences(&fields)?;
                    let mailbox = s(rec, "mailbox");
                    let owner = rec.get("ownerAuthority").unwrap_or(&Value::Null);
                    // preferences saved for an earlier mailbox of the same address stay out
                    if ctx.mailbox_owner.get(mailbox).map(String::as_str)
                        != Some(s(owner, "accountId"))
                        || ctx.mailbox_id.get(mailbox).map(String::as_str)
                            != Some(s(owner, "serviceUserId"))
                    {
                        return Err(format!(
                            "the spam preferences of {mailbox} need ownership review"
                        ));
                    }
                    mailbox_spam.insert(mailbox.to_owned(), rec);
                }
                _ => return Err("scope must be account or mailbox".to_owned()),
            }
            Ok(())
        })();
        if let Err(reason) = r {
            plan.issues.push(RoutingIssue {
                kind: "spam-policy",
                id: format!("{}:{}", s(rec, "scope"), s(rec, "mailbox")),
                reason,
            });
        }
    }

    for (address, account) in &ctx.mailbox_owner {
        let (acc_spam, own_spam) = (
            account_spam.get(account.as_str()),
            mailbox_spam.get(address),
        );
        if let Some(script) = crate::mail_spam::render_policy_script(
            acc_spam,
            own_spam.copied(),
            ctx.plus_folders.get(address).copied(),
        ) {
            plan.policy_scripts.push(MailboxScript {
                account_id: account.clone(),
                address: address.clone(),
                script,
            });
        }
        let mut rules: Vec<&Value> = account_rules
            .get(account.as_str())
            .cloned()
            .unwrap_or_default();
        rules.sort_by_key(|r| priority(r));
        let mut own = mailbox_rules.get(address).cloned().unwrap_or_default();
        own.sort_by_key(|r| priority(r));
        rules.extend(own);
        let filters: Vec<MailFilter> = rules
            .iter()
            .filter_map(|r| mail_filter_of(r).ok())
            .filter(|f| f.enabled)
            .collect();
        let vacation = vacations.get(address);
        if filters.is_empty() && vacation.is_none() {
            continue;
        }
        match render_sieve_script(&filters, vacation, false) {
            Ok(script) => plan.scripts.push(MailboxScript {
                account_id: account.clone(),
                address: address.clone(),
                script,
            }),
            Err(e) => {
                // only the combination failed (each rule rendered alone): keep the autoresponder
                for r in &rules {
                    plan.issues.push(RoutingIssue {
                        kind: "filter",
                        id: s(r, "id").to_owned(),
                        reason: format!("{address}: {}", e.message),
                    });
                }
                if let Some(v) = vacation
                    && let Ok(script) = render_sieve_script(&[], Some(v), false)
                {
                    plan.scripts.push(MailboxScript {
                        account_id: account.clone(),
                        address: address.clone(),
                        script,
                    });
                }
            }
        }
    }
    plan
}

/// Postfix map entries of one hosted domain.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct DomainMaps {
    pub aliases: BTreeMap<String, String>,
    pub senders: BTreeMap<String, String>,
    pub access: BTreeMap<String, String>,
    pub discards: bool,
}

/// `mailboxes` are the domain's full mailbox addresses; `deferred` holds mail of a suspended
/// account (450) instead of accepting it.
pub fn domain_maps(
    domain: &str,
    mailboxes: &BTreeSet<String>,
    deferred: bool,
    routing: Option<&DomainRouting>,
) -> DomainMaps {
    let empty = DomainRouting::default();
    let r = routing.unwrap_or(&empty);
    let mut m = DomainMaps::default();
    let owners = if mailboxes.is_empty() {
        NO_SENDER.to_owned()
    } else {
        mailboxes.iter().cloned().collect::<Vec<_>>().join(",")
    };
    if deferred {
        m.access
            .insert(domain.to_owned(), SUSPENDED_REPLY.to_owned());
    }
    for a in mailboxes {
        m.senders.insert(a.clone(), a.clone());
    }
    // an autoresponder address also delivers to its hidden user; a rejection keeps its address to itself
    let mut forwarders = r.forwarders.clone();
    for (local, target) in &r.autoreplies {
        if r.rejects.iter().any(|(l, _)| l == local) {
            continue;
        }
        match forwarders.iter_mut().find(|(l, _)| l == local) {
            Some((_, to)) if to.len() < MAX_FORWARD_TARGETS => to.push(target.clone()),
            Some(_) => {}
            None => forwarders.push((local.clone(), vec![target.clone()])),
        }
    }
    for (local, to) in forwarders.iter().chain(&r.lists) {
        let src = format!("{local}@{domain}");
        let mut targets = to.clone();
        // forwarding an existing mailbox keeps a copy in it
        if mailboxes.contains(&src) && !targets.contains(&src) {
            targets.insert(0, src.clone());
        }
        m.aliases.insert(src.clone(), targets.join(","));
        m.senders.entry(src).or_insert_with(|| owners.clone());
    }
    for (local, message) in &r.rejects {
        if !deferred {
            m.access.insert(
                format!("{local}@{domain}"),
                format!("REJECT 5.1.1 {message}"),
            );
        }
    }
    let def = r.default_address.clone().unwrap_or(DefaultAddress::Reject);
    if r.domain_forward.is_some() || def != DefaultAddress::Reject {
        // virtual_alias_maps is consulted before mailbox lookup: without identity entries a
        // catch-all would swallow mail for real mailboxes (Postfix VIRTUAL_README)
        for a in mailboxes {
            m.aliases.entry(a.clone()).or_insert_with(|| a.clone());
        }
        let catch_all = match (&r.domain_forward, def) {
            // virtual(5): a result of the form @otherdomain keeps the user part
            (Some(target), _) => format!("@{target}"),
            (None, DefaultAddress::Forward(to)) => to,
            _ => {
                m.discards = true;
                DISCARD_ADDRESS.to_owned()
            }
        };
        m.aliases.insert(format!("@{domain}"), catch_all);
    } else if !deferred {
        // the domain key answers unknown addresses; DUNNO ends the lookup for a known one first
        for a in mailboxes.iter().chain(m.aliases.keys()) {
            m.access
                .entry(a.clone())
                .or_insert_with(|| "DUNNO".to_owned());
        }
        m.access
            .insert(domain.to_owned(), UNKNOWN_RECIPIENT_REPLY.to_owned());
    }
    m.senders.insert(format!("@{domain}"), owners);
    m
}

/// The address that closes a forwarding cycle among hosted aliases, if any. Identity entries
/// of mailboxes end the walk; virtual(5) aliases otherwise recurse.
pub fn forward_loop(
    aliases: &BTreeMap<String, String>,
    mailboxes: &BTreeSet<String>,
) -> Option<String> {
    #[derive(PartialEq)]
    enum Mark {
        Visiting,
        Done,
    }
    let mut state: BTreeMap<String, Mark> = BTreeMap::new();
    let mut probe = "xpanel-loop-probe".to_owned();
    while aliases.keys().any(|k| k.starts_with(&format!("{probe}@"))) {
        probe.push_str("-x");
    }
    for key in aliases.keys() {
        let start = if key.starts_with('@') {
            format!("{probe}{key}")
        } else {
            key.clone()
        };
        let mut stack = vec![(start, false)];
        while let Some((address, exit)) = stack.pop() {
            if exit {
                state.insert(address, Mark::Done);
                continue;
            }
            match state.get(&address) {
                Some(Mark::Done) => continue,
                Some(Mark::Visiting) => return Some(address),
                None => {}
            }
            state.insert(address.clone(), Mark::Visiting);
            stack.push((address.clone(), true));
            let at = address.rfind('@').unwrap_or(0);
            let Some(targets) = aliases
                .get(&address)
                .or_else(|| aliases.get(&address[at..]))
            else {
                continue;
            };
            for target in targets.split(',') {
                if target == address && mailboxes.contains(&address) {
                    continue;
                }
                let next = if target.starts_with('@') {
                    format!("{}{target}", &address[..at])
                } else {
                    target.to_owned()
                };
                stack.push((next, false));
            }
        }
    }
    None
}

/// Checks a change against the plan the server renders from: refused when it leaves any record
/// out that was rendered before (its own included), or when it closes a forwarding loop.
pub fn check_change(
    ctx: &RoutingContext,
    before: &RoutingRecords<'_>,
    after: &RoutingRecords<'_>,
) -> Result<()> {
    let old = plan_mail_routing(ctx, before);
    let plan = plan_mail_routing(ctx, after);
    if let Some(issue) = plan.issues.iter().find(|i| !old.issues.contains(i)) {
        return Err(xpanel_core::XpanelError::new(
            xpanel_core::ErrorCode::Validation,
            issue.reason.clone(),
        ));
    }
    let mut aliases = BTreeMap::new();
    let mut boxes = BTreeSet::new();
    for (domain, routing) in &plan.domains {
        let mine: BTreeSet<String> = ctx
            .mailbox_owner
            .keys()
            .filter(|a| a.rsplit_once('@').is_some_and(|(_, d)| d == domain))
            .cloned()
            .collect();
        aliases.extend(domain_maps(domain, &mine, false, Some(routing)).aliases);
        boxes.extend(mine);
    }
    if let Some(at) = forward_loop(&aliases, &boxes) {
        return Err(xpanel_core::XpanelError::new(
            xpanel_core::ErrorCode::Validation,
            format!("this would make a forwarding loop through {at}"),
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn ctx() -> RoutingContext {
        RoutingContext {
            domain_owner: [("a.test", "A"), ("b.test", "B")]
                .map(|(d, o)| (d.to_owned(), o.to_owned()))
                .into(),
            mailbox_owner: [("info@a.test", "A")]
                .map(|(d, o)| (d.to_owned(), o.to_owned()))
                .into(),
            mailbox_id: [("info@a.test", "U1")]
                .map(|(d, o)| (d.to_owned(), o.to_owned()))
                .into(),
            plus_folders: BTreeMap::new(),
        }
    }

    #[test]
    fn records_of_other_accounts_and_bad_values_are_left_out() {
        let forwarders = [
            json!({"id":"1","accountId":"A","sourceAddress":"sales@a.test","destinations":["x@remote.test"]}),
            json!({"id":"2","accountId":"A","sourceAddress":"x@b.test","destinations":["y@remote.test"]}),
            json!({"id":"3","accountId":"A","sourceAddress":"info@a.test","action":"reject","rejectMessage":"gone"}),
            json!({"id":"4","accountId":"A","sourceAddress":"old@a.test","action":"reject","rejectMessage":"gone away"}),
            json!({"id":"5","accountId":"A","sourceAddress":"self@a.test","destinations":["self@a.test"]}),
        ];
        let defaults = [
            json!({"accountId":"A","domain":"a.test","kind":"forward","destination":"catch@remote.test"}),
        ];
        let plan = plan_mail_routing(
            &ctx(),
            &RoutingRecords {
                forwarders: &forwarders,
                default_addresses: &defaults,
                ..RoutingRecords::default()
            },
        );
        let ids: Vec<&str> = plan.issues.iter().map(|i| i.id.as_str()).collect();
        assert_eq!(ids, ["2", "3", "5"]);
        let a = &plan.domains["a.test"];
        assert_eq!(
            a.forwarders,
            [("sales".to_owned(), vec!["x@remote.test".to_owned()])]
        );
        assert_eq!(a.rejects, [("old".to_owned(), "gone away".to_owned())]);
        assert_eq!(
            a.default_address,
            Some(DefaultAddress::Forward("catch@remote.test".into()))
        );
    }

    #[test]
    fn mailing_lists_fan_out_or_reach_their_gate_and_never_take_a_used_address() {
        let forwarders = [
            json!({"id":"f","accountId":"A","sourceAddress":"sales@a.test","destinations":["x@remote.test"]}),
        ];
        let lists = [
            json!({"id":"open","accountId":"A","address":"team@a.test","moderation":"open","members":["M1@remote.test","m1@remote.test","m2@remote.test"]}),
            json!({"id":"gated","accountId":"A","address":"board@a.test","moderation":"open","members":["m3@remote.test"],"policy":{"maxMessageKb":512}}),
            json!({"id":"empty","accountId":"A","address":"none@a.test","moderation":"members","members":[]}),
            json!({"id":"fwd","accountId":"A","address":"sales@a.test","moderation":"open","members":["m@remote.test"]}),
            json!({"id":"box","accountId":"A","address":"info@a.test","moderation":"open","members":["m@remote.test"]}),
            json!({"id":"foreign","accountId":"A","address":"x@b.test","moderation":"open","members":["m@remote.test"]}),
            json!({"id":"policy","accountId":"A","address":"p@a.test","moderation":"open","members":["m@remote.test"],"policy":{"memberAction":"bounce"}}),
        ];
        let responders = [
            json!({"id":"ar","accountId":"A","address":"team@a.test","enabled":true,"subject":"s","body":"b"}),
        ];
        let mut plan = plan_mail_routing(
            &ctx(),
            &RoutingRecords {
                forwarders: &forwarders,
                mailing_lists: &lists,
                autoresponders: &responders,
                ..RoutingRecords::default()
            },
        );
        let ids: Vec<&str> = plan.issues.iter().map(|i| i.id.as_str()).collect();
        assert_eq!(ids, ["fwd", "box", "foreign", "policy", "team@a.test"]);
        let gate = list_gate_address("A", "board@a.test");
        assert!(
            gate.ends_with(".autoreply.xpanel.invalid")
                && gate != autoreply_address("A", "board@a.test")
        );
        assert_eq!(
            plan.domains["a.test"].lists,
            [
                (
                    "team".to_owned(),
                    vec!["m1@remote.test".to_owned(), "m2@remote.test".to_owned()]
                ),
                ("board".to_owned(), vec![gate.clone()]),
            ]
        );
        let rules = plan.list_gates[0].rules("/home/a/mail/a.test/board/listgate");
        assert_eq!(rules["maxMessageKb"], 512);
        assert_eq!(rules["members"], json!(["m3@remote.test"]));
        // The gate program refuses an incomplete file, and then holds every post.
        serde_json::from_value::<xpanel_host_programs::list_gate::ListGateRules>(rules).unwrap();
        let boxes: BTreeSet<String> = ["info@a.test".to_owned()].into();
        let m = domain_maps("a.test", &boxes, false, plan.domains.get("a.test"));
        assert_eq!(m.aliases["team@a.test"], "m1@remote.test,m2@remote.test");
        assert_eq!(m.aliases["board@a.test"], gate);
        assert_eq!(m.access["board@a.test"], "DUNNO");

        plan.drop_list_gates();
        assert!(plan.list_gates.is_empty());
        assert_eq!(plan.domains["a.test"].lists.len(), 1);
        assert_eq!(plan.issues.last().unwrap().id, "board@a.test");
    }

    #[test]
    fn maps_keep_mailboxes_reachable_under_a_catch_all_and_answer_unknown_addresses() {
        let boxes: BTreeSet<String> = ["info@a.test".to_owned()].into();
        let routing = DomainRouting {
            forwarders: vec![("info".into(), vec!["x@remote.test".into()])],
            default_address: Some(DefaultAddress::Discard),
            ..DomainRouting::default()
        };
        let m = domain_maps("a.test", &boxes, false, Some(&routing));
        assert_eq!(m.aliases["info@a.test"], "info@a.test,x@remote.test");
        assert_eq!(m.aliases["@a.test"], DISCARD_ADDRESS);
        assert!(m.discards && !m.access.contains_key("a.test"));

        let plain = domain_maps("a.test", &boxes, false, None);
        assert_eq!(plain.access["a.test"], UNKNOWN_RECIPIENT_REPLY);
        assert_eq!(plain.access["info@a.test"], "DUNNO");
        let held = domain_maps("a.test", &boxes, true, None);
        assert!(held.access["a.test"].starts_with("450"));
    }

    #[test]
    fn a_change_that_overrides_a_saved_record_is_refused() {
        let def = [json!({"accountId":"A","domain":"a.test","kind":"discard"})];
        let fwd =
            [json!({"id":"d1","accountId":"A","sourceDomain":"a.test","targetDomain":"z.test"})];
        let with_default = RoutingRecords {
            default_addresses: &def,
            ..RoutingRecords::default()
        };
        let both = RoutingRecords {
            domain_forwarders: &fwd,
            ..with_default
        };
        let err = check_change(&ctx(), &with_default, &both).unwrap_err();
        assert!(
            err.message.contains("replaces its default address"),
            "{}",
            err.message
        );
        let only_forwarder = RoutingRecords {
            domain_forwarders: &fwd,
            ..RoutingRecords::default()
        };
        assert!(check_change(&ctx(), &RoutingRecords::default(), &only_forwarder).is_ok());
    }

    #[test]
    fn filters_vacations_and_address_autoresponders_become_scripts() {
        let filters = [
            json!({"id":"g","accountId":"A","scope":"global","mailbox":null,"name":"spam","priority":2,"enabled":true,"matchAll":true,
                "conditions":[{"field":"subject","comparator":"contains","value":"[SPAM]"}],"actions":[{"type":"fileinto","target":"Junk"}]}),
            json!({"id":"m","accountId":"A","scope":"mailbox","mailbox":"info@a.test","name":"boss","priority":1,"enabled":true,"matchAll":true,
                "conditions":[{"field":"from","comparator":"is","value":"boss@x.test"}],"actions":[{"type":"fileinto","target":"Boss"}]}),
            json!({"id":"x","accountId":"B","scope":"mailbox","mailbox":"info@a.test","name":"spy","priority":1,"enabled":true,"matchAll":true,
                "conditions":[],"actions":[{"type":"redirect","target":"spy@b.test"}]}),
        ];
        let vacations = [
            json!({"mailbox":"info@a.test","enabled":true,"subject":"Away","body":"Back soon","replyIntervalHours":24,
                "ownerAuthority":{"accountId":"A","serviceUserId":"U1"}}),
        ];
        let autoresponders = [
            json!({"id":"r","accountId":"A","address":"sales@a.test","enabled":true,"subject":"Thanks","body":"We got it","replyIntervalHours":24}),
            json!({"id":"r2","accountId":"A","address":"info@a.test","enabled":true,"subject":"x","body":"y","replyIntervalHours":24}),
        ];
        let plan = plan_mail_routing(
            &ctx(),
            &RoutingRecords {
                filters: &filters,
                vacations: &vacations,
                autoresponders: &autoresponders,
                ..RoutingRecords::default()
            },
        );
        let ids: Vec<&str> = plan.issues.iter().map(|i| i.id.as_str()).collect();
        assert_eq!(ids, ["x", "info@a.test"], "{:?}", plan.issues);
        let info = plan
            .scripts
            .iter()
            .find(|x| x.address == "info@a.test")
            .unwrap();
        // the account-wide rule runs before the mailbox's own, then the autoresponder
        let (g, m, v) = (
            info.script.find("Junk").unwrap(),
            info.script.find("Boss").unwrap(),
            info.script.find("\nvacation").unwrap(),
        );
        assert!(g < m && m < v, "{}", info.script);
        assert!(!info.script.contains("spy@b.test"));
        let route = &plan.autoreplies[0];
        assert_eq!(route.address, "sales@a.test");
        let hidden = plan
            .scripts
            .iter()
            .find(|x| x.address == route.target)
            .unwrap();
        assert!(
            hidden.script.trim_end().ends_with("discard;"),
            "{}",
            hidden.script
        );
        let maps = domain_maps(
            "a.test",
            &["info@a.test".to_owned()].into(),
            false,
            plan.domains.get("a.test"),
        );
        assert_eq!(maps.aliases["sales@a.test"], route.target);
    }

    #[test]
    fn a_forwarding_cycle_is_found_and_identity_entries_are_not_one() {
        let boxes: BTreeSet<String> = ["info@a.test".to_owned()].into();
        let mut aliases: BTreeMap<String, String> = [
            ("info@a.test", "info@a.test,x@a.test"),
            ("x@a.test", "y@a.test"),
        ]
        .map(|(k, v)| (k.to_owned(), v.to_owned()))
        .into();
        assert_eq!(forward_loop(&aliases, &boxes), None);
        aliases.insert("y@a.test".into(), "x@a.test".into());
        assert!(forward_loop(&aliases, &boxes).is_some());
    }
}
