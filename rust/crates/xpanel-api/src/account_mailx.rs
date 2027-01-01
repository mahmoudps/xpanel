//! Mail tools of a hosting account owner (`/api/account/mailx/*`): the archive of the account's
//! own domains, its rows of the server greylisting and routing sections, deliverability checks
//! and the saved mail policy the spam filter training and mailing lists run under. A save writes
//! the saved files under their revision; the generation then applies them to the host.

use std::collections::BTreeMap;

use serde_json::{Value, json};
use xpanel_core::{ErrorCode, Result, XpanelError};
use xpanel_os::mail_policy as policy;
use xpanel_state::paths::AccountSetting;
use xpanel_state::{DnsRecordType, DnsZoneState, MutationOptions, StateStore, now_iso_utc};

use crate::mail_policy::{
    check_revision, composite_revision, field_err, invalid, revision, saved_policy, stored,
};
use crate::routes::CallerContext;

/// The request body holds exactly `keys`.
fn exact(body: &Value, keys: &[&str], what: &str) -> Result<()> {
    let ok = body
        .as_object()
        .is_some_and(|o| o.len() == keys.len() && keys.iter().all(|k| o.contains_key(*k)));
    if ok {
        Ok(())
    } else {
        Err(XpanelError::new(
            ErrorCode::Validation,
            format!("{what} requires exactly {}", keys.join(", ")),
        ))
    }
}

pub(crate) fn username(store: &StateStore, aid: &str) -> Result<String> {
    store
        .get_account_by_id(aid)?
        .map(|a| a.username)
        .ok_or_else(|| XpanelError::new(ErrorCode::NotFound, "account not found"))
}

/// The account's own domains, lowercase and sorted.
pub(crate) fn own_domains(store: &StateStore, aid: &str) -> Result<Vec<String>> {
    let mut out: Vec<String> = store
        .list_domains(Some(aid))?
        .into_iter()
        .filter(|d| d.account_id == aid)
        .map(|d| d.name.to_ascii_lowercase())
        .collect();
    out.sort();
    Ok(out)
}

/// The account's mailboxes, lowercase and sorted.
pub(crate) fn own_mailboxes(store: &StateStore, aid: &str) -> Result<Vec<String>> {
    let mut out: Vec<String> = store
        .list_service_users(Some(aid))?
        .into_iter()
        .filter(|u| u.account_id == aid && u.services.email)
        .map(|u| u.login.to_ascii_lowercase())
        .collect();
    out.sort();
    Ok(out)
}

/// Saves a server section the owner changed only within its own domains.
fn save_section(
    store: &StateStore,
    by: &str,
    section: &str,
    next: Value,
    opts: &MutationOptions,
) -> Result<bool> {
    let before = stored(store, section)?;
    let before_policy = before
        .as_ref()
        .map_or_else(|| policy::defaults(section), |b| b["policy"].clone());
    if before_policy == next {
        return Ok(false);
    }
    store.write_json(
        &format!("server/{}", policy::section_path(section)),
        &json!({ "section": section, "policy": next, "updatedAt": now_iso_utc(), "updatedBy": by }),
        0o640,
        opts,
    )?;
    Ok(true)
}

/// The agent's observation of one account (`/host/mailx/accounts/{username}/state`) added to
/// a view; an unreadable observation leaves the host unverified instead of guessing a state.
pub fn with_host(
    mut view: Value,
    section: &str,
    observed: std::result::Result<Value, ()>,
) -> Value {
    let known = |o: &Value| {
        o["sections"][section]
            .as_str()
            .is_some_and(|s| ["not-saved", "applied", "pending", "unavailable"].contains(&s))
    };
    let Some(o) = observed.ok().filter(known) else {
        view["host"] = json!("unverified");
        return view;
    };
    view["host"] = json!("connected");
    view["observedAt"] = o["observedAt"].clone();
    if view["state"] != "not-saved" {
        view["state"] = o["sections"][section].clone();
    }
    match section {
        "archive" => view["capabilities"]["retentionJobs"] = json!(o["retention"] == true),
        "greylist" => view["engine"] = o["engine"]["engine"].clone(),
        _ => {}
    }
    view
}

/// The observation the mail tools page shows: the spam filter and whether training can run.
pub fn tools_with_host(mut view: Value, observed: std::result::Result<Value, ()>) -> Value {
    match observed {
        Ok(o) if o["observedAt"].is_string() => {
            view["host"] = json!("connected");
            view["observedAt"] = o["observedAt"].clone();
            view["engine"] = o["engine"].clone();
            view["capabilities"]["learning"] =
                json!(o["learning"] == true && o["engine"]["engine"].is_string());
        }
        _ => view["host"] = json!("unverified"),
    }
    view
}

// ---------------------------------------------------------------------------------------------
// Archive

fn archive_stored(store: &StateStore, aid: &str) -> Result<Option<Value>> {
    let saved = store.read_account_setting::<Value>(aid, AccountSetting::MailArchive)?;
    if let Some(s) = &saved
        && (s["accountId"] != aid || policy::parse_archive(&s["policy"]).is_err())
    {
        return Err(XpanelError::with_detail(
            ErrorCode::PreconditionFailed,
            "the saved archive policy requires review",
            [("reason".to_string(), json!("saved_policy_review"))].into(),
        ));
    }
    Ok(saved)
}

/// Archive targets: the account's own domains and their mailboxes.
fn archive_choices(store: &StateStore, aid: &str) -> Result<Vec<(String, Vec<String>)>> {
    let boxes = own_mailboxes(store, aid)?;
    Ok(own_domains(store, aid)?
        .into_iter()
        .take(policy::LIMIT_ARCHIVE_DOMAINS)
        .map(|d| {
            let suffix = format!("@{d}");
            let mine = boxes
                .iter()
                .filter(|b| b.ends_with(&suffix))
                .take(1000)
                .cloned()
                .collect();
            (d, mine)
        })
        .collect())
}

/// `ArchiveWorkspaceResponse` without the host observation.
pub fn archive_view(store: &StateStore, aid: &str) -> Result<Value> {
    let saved = archive_stored(store, aid)?;
    let choices = archive_choices(store, aid)?;
    let archive = saved
        .as_ref()
        .map_or_else(|| json!({ "domains": [] }), |s| s["policy"].clone());
    // the administrator's BCC rules win over an archive row of the same domain
    let mut render_policy = saved_policy(store)?;
    render_policy.archives = BTreeMap::from([(aid.to_string(), archive.clone())]);
    let conflicts =
        policy::render(&render_policy, "/m", None, None, &BTreeMap::new()).archive_conflicts;
    let rows: Vec<Value> = archive["domains"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|r| {
            let domain = r["domain"].as_str().unwrap_or("");
            let mailbox = r["mailbox"].as_str().unwrap_or("");
            let owned = choices.iter().find(|(d, _)| d == domain);
            let admission = policy::archive_admission(
                true,
                owned.is_some(),
                owned.is_some_and(|(_, m)| m.iter().any(|b| b == mailbox)),
            );
            let directions: Vec<&str> = conflicts
                .iter()
                .filter(|(_, d, _)| d == domain)
                .map(|(_, _, dir)| *dir)
                .collect();
            json!({ "domain": domain, "admission": admission, "conflicts": directions })
        })
        .collect();
    Ok(json!({
        "context": { "account": username(store, aid)? },
        "saved": saved.is_some(),
        "revision": revision("archive", saved.as_ref()),
        "compositeRevision": composite_revision(store)?,
        "choices": choices.iter().map(|(d, m)| json!({ "domain": d, "mailboxes": m })).collect::<Vec<_>>(),
        "policy": archive,
        "updatedAt": saved.as_ref().map_or(Value::Null, |s| s["updatedAt"].clone()),
        "host": "not-connected",
        "observedAt": null,
        "state": if saved.is_some() { "unavailable" } else { "not-saved" },
        "rows": rows,
        "capabilities": { "retentionJobs": false },
        "application": null,
    }))
}

/// `PUT /api/account/mailx/archive`: the whole archive policy of the account, under its
/// revision; every row names one of the account's domains and an existing mailbox on it.
pub fn archive_put(
    store: &StateStore,
    caller: &CallerContext,
    aid: &str,
    body: &Value,
    opts: &MutationOptions,
) -> Result<Value> {
    exact(body, &["policy", "expectedRevision"], "an archive change")?;
    let parsed = policy::parse_archive(&body["policy"]).map_err(|f| invalid(&f))?;
    let choices = archive_choices(store, aid)?;
    for row in parsed["domains"].as_array().into_iter().flatten() {
        let ok = choices.iter().any(|(d, m)| {
            row["domain"] == d.as_str() && m.iter().any(|b| row["mailbox"] == b.as_str())
        });
        if !ok {
            return Err(field_err(
                "domains",
                "archive targets must be your own domains and an existing mailbox on that domain",
            ));
        }
    }
    let before = archive_stored(store, aid)?;
    check_revision(body, &revision("archive", before.as_ref()))?;
    let same = before.as_ref().is_some_and(|b| b["policy"] == parsed);
    if !same {
        let rel = store
            .account_setting_path(aid, AccountSetting::MailArchive)?
            .ok_or_else(|| XpanelError::new(ErrorCode::NotFound, "account not found"))?;
        store.write_json(
            &rel,
            &json!({ "accountId": aid, "policy": parsed, "updatedAt": now_iso_utc(), "updatedBy": caller.username() }),
            0o640,
            opts,
        )?;
    }
    let mut out = archive_view(store, aid)?;
    out["stateChanged"] = json!(!same);
    Ok(out)
}

/// `POST /api/account/mailx/archive/retention`: the saved archive must still be the one the
/// page read, and the domain one of its rows; the agent runs the cleanup.
pub fn retention_check(store: &StateStore, aid: &str, body: &Value) -> Result<String> {
    exact(
        body,
        &["domain", "expectedRevision"],
        "an archive retention run",
    )?;
    let saved = archive_stored(store, aid)?;
    check_revision(body, &revision("archive", saved.as_ref()))?;
    let domain = body["domain"].as_str().unwrap_or("").to_ascii_lowercase();
    let found = saved
        .as_ref()
        .and_then(|s| s["policy"]["domains"].as_array().cloned())
        .unwrap_or_default()
        .iter()
        .any(|r| r["domain"] == domain.as_str());
    if !found {
        return Err(XpanelError::new(
            ErrorCode::NotFound,
            "archive domain not found",
        ));
    }
    Ok(domain)
}

// ---------------------------------------------------------------------------------------------
// Greylisting

/// `GreylistingView` without the host observation.
pub fn greylist_view(store: &StateStore, aid: &str) -> Result<Value> {
    let saved = stored(store, "greylist")?;
    let on: Vec<String> = saved
        .as_ref()
        .and_then(|s| s["policy"]["domains"].as_array().cloned())
        .unwrap_or_default()
        .iter()
        .filter_map(|d| d.as_str().map(str::to_owned))
        .collect();
    let own = own_domains(store, aid)?;
    let any = own.iter().any(|d| on.contains(d));
    Ok(json!({
        "context": { "account": username(store, aid)? },
        "revision": revision("greylist", saved.as_ref()),
        "host": "not-connected",
        "observedAt": null,
        "engine": null,
        "state": if any { "unavailable" } else { "not-saved" },
        "domains": own.iter().map(|d| json!({ "domain": d, "enabled": on.contains(d) })).collect::<Vec<_>>(),
        "application": null,
    }))
}

/// `PUT /api/account/mailx/greylisting`: the account's greylisted domains; other accounts'
/// domains in the server section stay as they are.
pub fn greylist_put(
    store: &StateStore,
    caller: &CallerContext,
    aid: &str,
    body: &Value,
    opts: &MutationOptions,
) -> Result<Value> {
    exact(
        body,
        &["domains", "expectedRevision"],
        "a greylisting change",
    )?;
    let own = own_domains(store, aid)?;
    let wanted: Vec<String> = body["domains"]
        .as_array()
        .and_then(|a| {
            a.iter()
                .map(|d| d.as_str().map(str::to_ascii_lowercase))
                .collect()
        })
        .ok_or_else(|| field_err("domains", "domains must list the domains to greylist"))?;
    if wanted.iter().any(|d| !own.contains(d)) {
        return Err(field_err(
            "domains",
            "greylisting can only be set for your own domains",
        ));
    }
    let before = stored(store, "greylist")?;
    check_revision(body, &revision("greylist", before.as_ref()))?;
    let mut domains: Vec<Value> = before
        .as_ref()
        .and_then(|b| b["policy"]["domains"].as_array().cloned())
        .unwrap_or_default()
        .into_iter()
        .filter(|d| !d.as_str().is_some_and(|d| own.iter().any(|o| o == d)))
        .collect();
    domains.extend(wanted.into_iter().map(Value::from));
    let next =
        policy::parse("greylist", &json!({ "domains": domains })).map_err(|f| invalid(&f))?;
    let changed = save_section(store, caller.username(), "greylist", next, opts)?;
    let mut out = greylist_view(store, aid)?;
    out["stateChanged"] = json!(changed);
    Ok(out)
}

// ---------------------------------------------------------------------------------------------
// Routing

pub(crate) fn bare(name: &str) -> String {
    name.trim_end_matches('.').to_ascii_lowercase()
}

/// The owner label of `domain` inside `zone`: `@` at the apex.
pub(crate) fn relative_to(domain: &str, zone: &str) -> Option<String> {
    let (name, apex) = (bare(domain), bare(zone));
    if name == apex {
        return Some("@".into());
    }
    name.strip_suffix(&format!(".{apex}")).map(str::to_owned)
}

/// cPanel "Automatically Detect Configuration", from the saved zone only and never from live
/// DNS: the lowest MX on this server is local, a lower-ranked MX on it is backup, no MX here is
/// remote. Without an MX record there is nothing to detect.
fn detect_routing(
    domain: &str,
    zone: Option<&DnsZoneState>,
    hostname: Option<&str>,
    addresses: &[String],
) -> (Option<&'static str>, Vec<Value>) {
    let Some((zone, owner)) = zone.and_then(|z| relative_to(domain, &z.name).map(|o| (z, o)))
    else {
        return (None, Vec::new());
    };
    let mut mx: Vec<(Option<u16>, String)> = zone
        .records
        .iter()
        .filter(|r| r.r#type == DnsRecordType::Mx && bare(&r.name) == owner)
        .take(20)
        .map(|r| (r.priority, bare(&r.content).chars().take(255).collect()))
        .collect();
    let shown = mx
        .iter()
        .map(|(p, h)| json!({ "priority": p, "host": h }))
        .collect();
    if mx.is_empty() {
        return (None, shown);
    }
    let here = |host: &str| {
        hostname.is_some_and(|h| bare(h) == host)
            || relative_to(host, &zone.name).is_some_and(|label| {
                zone.records.iter().any(|r| {
                    matches!(r.r#type, DnsRecordType::A | DnsRecordType::Aaaa)
                        && bare(&r.name) == label
                        && addresses.contains(&r.content.to_ascii_lowercase())
                })
            })
    };
    mx.sort_by_key(|(p, _)| p.unwrap_or(0));
    let mode = if here(&mx[0].1) {
        "local"
    } else if mx.iter().any(|(_, h)| here(h)) {
        "backup"
    } else {
        "remote"
    };
    (Some(mode), shown)
}

fn routing_rows(store: &StateStore, aid: &str) -> Result<Vec<Value>> {
    let snapshot = store.read_snapshot()?;
    let saved = stored(store, "routing")?;
    let rows = saved
        .as_ref()
        .and_then(|s| s["policy"]["domains"].as_array().cloned())
        .unwrap_or_default();
    let addresses: Vec<String> = snapshot
        .ip_pool
        .iter()
        .flatten()
        .flat_map(|ip| [Some(&ip.address), ip.public_address.as_ref()])
        .flatten()
        .map(|a| a.to_ascii_lowercase())
        .collect();
    let hostname = snapshot
        .server
        .as_ref()
        .map(|s| s.settings.hostname.as_str());
    let mut zones: Vec<&DnsZoneState> = snapshot.zones.iter().collect();
    zones.sort_by_key(|z| std::cmp::Reverse(z.name.len()));
    Ok(own_domains(store, aid)?
        .into_iter()
        .map(|domain| {
            let zone = zones
                .iter()
                .copied()
                .find(|z| relative_to(&domain, &z.name).is_some());
            let (detected, mx) = detect_routing(&domain, zone, hostname, &addresses);
            let row = rows.iter().find(|r| r["domain"] == domain.as_str());
            json!({
                "domain": domain,
                "mode": row.map_or(json!("local"), |r| r["mode"].clone()),
                "auto": row.is_some_and(|r| r["auto"] == true),
                "detected": detected,
                "mx": mx,
            })
        })
        .collect())
}

/// `GET /api/account/mailx/routing`: how mail for each of the account's domains is routed.
pub fn routing_view(store: &StateStore, aid: &str) -> Result<Value> {
    Ok(json!({
        "context": { "account": username(store, aid)? },
        "revision": revision("routing", stored(store, "routing")?.as_ref()),
        "domains": routing_rows(store, aid)?,
        "application": null,
    }))
}

/// Saves the mode of the domains whose mail an import found on another server: rows of `domain`
/// and `mode`, `remote` or `backup`.
pub(crate) fn route_elsewhere(
    store: &StateStore,
    actor: &str,
    rows: &[Value],
    opts: &MutationOptions,
) -> Result<()> {
    if rows.is_empty() {
        return Ok(());
    }
    let mut domains = stored(store, "routing")?
        .and_then(|s| s["policy"]["domains"].as_array().cloned())
        .unwrap_or_default();
    domains.retain(|d| !rows.iter().any(|r| r["domain"] == d["domain"]));
    domains.extend(
        rows.iter()
            .map(|r| json!({ "domain": r["domain"], "mode": r["mode"], "auto": false })),
    );
    let next = policy::parse("routing", &json!({ "domains": domains })).map_err(|f| invalid(&f))?;
    save_section(store, actor, "routing", next, opts).map(drop)
}

/// `PUT /api/account/mailx/routing`: local, backup or remote MX for one own domain, or `auto`,
/// detected once here from the saved zone so a later MX change does not move the domain.
pub fn routing_put(
    store: &StateStore,
    caller: &CallerContext,
    aid: &str,
    body: &Value,
    opts: &MutationOptions,
) -> Result<Value> {
    exact(
        body,
        &["domain", "mode", "expectedRevision"],
        "a routing change",
    )?;
    let rows = routing_rows(store, aid)?;
    let row = rows
        .iter()
        .find(|r| r["domain"] == body["domain"])
        .ok_or_else(|| XpanelError::new(ErrorCode::NotFound, "domain not found"))?;
    let mode = body["mode"]
        .as_str()
        .filter(|m| ["auto", "local", "backup", "remote"].contains(m))
        .ok_or_else(|| field_err("mode", "mode must be auto, local, backup or remote"))?;
    let auto = mode == "auto";
    let mode = if auto {
        row["detected"].as_str().ok_or_else(|| {
            XpanelError::with_detail(
                ErrorCode::PreconditionFailed,
                "this domain has no MX record in a zone on this server, so its routing cannot be detected",
                [("reason".to_string(), json!("no_saved_mx"))].into(),
            )
        })?
    } else {
        mode
    };
    let before = stored(store, "routing")?;
    check_revision(body, &revision("routing", before.as_ref()))?;
    let domain = &row["domain"];
    let mut domains: Vec<Value> = before
        .as_ref()
        .and_then(|b| b["policy"]["domains"].as_array().cloned())
        .unwrap_or_default()
        .into_iter()
        .filter(|r| r["domain"] != *domain)
        .collect();
    // a local row without auto is the default, so it is never stored
    if mode != "local" || auto {
        domains.push(json!({ "domain": domain, "mode": mode, "auto": auto }));
    }
    let next = policy::parse("routing", &json!({ "domains": domains })).map_err(|f| invalid(&f))?;
    let changed = save_section(store, caller.username(), "routing", next, opts)?;
    let mut out = routing_view(store, aid)?;
    out["stateChanged"] = json!(changed);
    Ok(out)
}

// ---------------------------------------------------------------------------------------------
// Deliverability

/// `GET /api/account/mailx/deliverability`: the account's domains with their mailbox count and
/// the zone they are published in.
pub fn deliverability_view(store: &StateStore, aid: &str) -> Result<Value> {
    let snapshot = store.read_snapshot()?;
    let boxes = own_mailboxes(store, aid)?;
    let domains: Vec<Value> = own_domains(store, aid)?
        .into_iter()
        .map(|d| {
            let zone = snapshot
                .zones
                .iter()
                .filter(|z| relative_to(&d, &z.name).is_some())
                .max_by_key(|z| z.name.len())
                .map(|z| bare(&z.name));
            let suffix = format!("@{d}");
            json!({ "domain": d, "mailboxes": boxes.iter().filter(|b| b.ends_with(&suffix)).count(), "zone": zone })
        })
        .collect();
    Ok(json!({
        "context": { "account": username(store, aid)? },
        "domains": domains,
        "maxCheck": crate::mail_quality::MAX_CHECK,
    }))
}

/// `POST /api/account/mailx/deliverability`: the check targets of the account's own domains.
pub fn deliverability_targets(store: &StateStore, aid: &str, body: &Value) -> Result<Value> {
    exact(body, &["domains"], "a deliverability check")?;
    let own = own_domains(store, aid)?;
    let all_own = body["domains"].as_array().is_some_and(|a| {
        a.iter().all(|d| {
            d.as_str()
                .is_some_and(|d| own.contains(&d.to_ascii_lowercase()))
        })
    });
    if !all_own {
        return Err(field_err("domains", "only your own domains can be checked"));
    }
    crate::mail_quality::targets(store, body)
}

// ---------------------------------------------------------------------------------------------
// Mail tools and mailing lists

/// `MailToolsView` without the host observation: each mailbox's saved spam preferences.
pub fn tools_view(store: &StateStore, aid: &str) -> Result<Value> {
    let routing = store.get_mail_routing()?.unwrap_or_default();
    let records = routing.spam_policies.unwrap_or_default();
    let users: Vec<_> = store
        .list_service_users(Some(aid))?
        .into_iter()
        .filter(|u| u.account_id == aid && u.services.email)
        .collect();
    let mailboxes: Vec<Value> = users
        .iter()
        .map(|u| {
            let mailbox = u.login.to_ascii_lowercase();
            let of_address: Vec<&Value> = records
                .iter()
                .filter(|r| r["scope"] == "mailbox" && r["mailbox"] == mailbox.as_str())
                .collect();
            let owner = json!({ "accountId": aid, "serviceUserId": u.id });
            let mine = of_address
                .iter()
                .find(|r| r.get("ownerAuthority") == Some(&owner));
            let (preference, effects) = match mine {
                Some(r) => (
                    "saved",
                    json!({
                        "allowlist": r["allowlist"].as_array().is_some_and(|a| !a.is_empty()),
                        "filtering": r["enabled"] == true,
                        "score": !r["addHeaderScore"].is_null(),
                        "blocklist": r["blocklist"].as_array().is_some_and(|a| !a.is_empty()),
                        "spamBox": r["spamBoxEnabled"] == true,
                        "autoDelete": !r["autoDeleteScore"].is_null(),
                    }),
                ),
                // a record of an earlier mailbox of this address is never applied to this one
                None if !of_address.is_empty() => ("review", Value::Null),
                None => ("none", Value::Null),
            };
            // the generation renders saved preferences into the mailbox's policy script; the
            // page cannot read that script back, so it is not reported as applied
            let native = if preference == "saved" {
                "unverified"
            } else {
                "not-saved"
            };
            json!({ "mailbox": mailbox, "preference": preference, "native": native, "effects": effects })
        })
        .collect();
    Ok(json!({
        "context": { "account": username(store, aid)? },
        "host": "not-connected",
        "observedAt": null,
        "engine": null,
        "mailboxes": mailboxes,
        "compositeRevision": composite_revision(store)?,
        "capabilities": { "learning": false },
    }))
}

/// `GET /api/account/mailx/mail-tools/lists`: the account's mailing lists and their members.
pub fn lists_view(store: &StateStore, aid: &str) -> Result<Value> {
    let routing = store.get_mail_routing()?.unwrap_or_default();
    let lists: Vec<Value> = routing
        .mailing_lists
        .unwrap_or_default()
        .iter()
        .filter(|l| l["accountId"] == aid)
        .map(|l| {
            let members = l["members"].as_array().map_or(0, Vec::len);
            // delivery is applied by the generation; without members a list delivers nothing
            let state = if members == 0 { "empty" } else { "unverified" };
            json!({ "address": l["address"], "members": members, "state": state })
        })
        .collect();
    Ok(json!({
        "context": { "account": username(store, aid)? },
        "host": "not-connected",
        "observedAt": null,
        "aliases": null,
        "lists": lists,
        "compositeRevision": composite_revision(store)?,
        "capabilities": { "moderation": true, "archive": false },
    }))
}

/// `POST .../mail-tools/apply` and `.../mail-tools/lists`: the saved mail policy must still be
/// the one the page read; the generation then applies it.
pub fn apply_check(store: &StateStore, body: &Value) -> Result<Value> {
    exact(body, &["expectedRevision"], "an apply")?;
    check_revision(body, &composite_revision(store)?)?;
    Ok(json!({}))
}

/// `POST .../mail-tools/learn`: one of the account's mailboxes, spam or ham, under the
/// composite revision the page read.
pub fn learn_check(store: &StateStore, aid: &str, body: &Value) -> Result<Value> {
    exact(
        body,
        &["mailbox", "direction", "expectedRevision"],
        "a training run",
    )?;
    let direction = body["direction"]
        .as_str()
        .filter(|d| ["spam", "ham"].contains(d))
        .ok_or_else(|| {
            field_err(
                "direction",
                "a mailbox and the spam or ham direction are required",
            )
        })?;
    let mailbox = body["mailbox"].as_str().unwrap_or("").to_ascii_lowercase();
    if !own_mailboxes(store, aid)?.contains(&mailbox) {
        return Err(XpanelError::new(ErrorCode::NotFound, "mailbox not found"));
    }
    check_revision(body, &composite_revision(store)?)?;
    Ok(json!({ "mailbox": mailbox, "direction": direction }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use xpanel_state::DnsRecord;

    fn zone(records: &[(&str, DnsRecordType, &str, Option<u16>)]) -> DnsZoneState {
        DnsZoneState {
            id: "z".into(),
            account_id: None,
            name: "a.example".into(),
            serial: 1,
            records: records
                .iter()
                .map(|(n, t, c, p)| DnsRecord {
                    id: "r".into(),
                    zone: "a.example".into(),
                    name: n.to_string(),
                    r#type: *t,
                    ttl: 300,
                    content: c.to_string(),
                    priority: *p,
                })
                .collect(),
            replica: None,
        }
    }

    #[test]
    fn routing_is_detected_from_the_saved_zone() {
        let addrs = ["192.0.2.1".to_string()];
        let here = ("mail", DnsRecordType::A, "192.0.2.1", None::<u16>);
        let z = zone(&[("@", DnsRecordType::Mx, "mail.a.example.", Some(10)), here]);
        assert_eq!(
            detect_routing("a.example", Some(&z), None, &addrs).0,
            Some("local")
        );
        let z = zone(&[
            ("@", DnsRecordType::Mx, "mx.remote.example.", Some(5)),
            ("@", DnsRecordType::Mx, "mail.a.example.", Some(10)),
            here,
        ]);
        assert_eq!(
            detect_routing("a.example", Some(&z), None, &addrs).0,
            Some("backup")
        );
        let z = zone(&[("@", DnsRecordType::Mx, "mx.remote.example.", Some(5))]);
        assert_eq!(
            detect_routing("a.example", Some(&z), None, &addrs).0,
            Some("remote")
        );
        assert_eq!(
            detect_routing("a.example", Some(&zone(&[])), None, &addrs).0,
            None
        );
        assert_eq!(detect_routing("b.example", Some(&z), None, &addrs).0, None);
    }
}
