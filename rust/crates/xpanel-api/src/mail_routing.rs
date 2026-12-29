//! Forwarders, domain forwarders, default addresses and mailing lists of hosting accounts. Records are saved
//! only when the routing plan the server renders from accepts them, so a saved record always
//! reaches Postfix.

use std::collections::BTreeSet;

use serde_json::{Map, Value, json};
use xpanel_core::{ErrorCode, Result, XpanelError};
use xpanel_os::mail_routing::{RoutingContext, RoutingRecords, check_change};
use xpanel_os::validate::{normalize_email, normalize_hosted_email, normalize_hostname};
use xpanel_state::{MailRoutingState, MutationOptions, StateStore, now_iso_utc};

use crate::routes::CallerContext;

fn err(code: ErrorCode, msg: impl Into<String>) -> XpanelError {
    XpanelError::new(code, msg)
}

/// The saved records as the routing plan reads them.
pub(crate) fn records(routing: &MailRoutingState) -> RoutingRecords<'_> {
    RoutingRecords {
        forwarders: &routing.forwarders,
        domain_forwarders: &routing.domain_forwarders,
        default_addresses: &routing.default_addresses,
        filters: &routing.filters,
        vacations: &routing.vacations,
        autoresponders: routing.autoresponders.as_deref().unwrap_or_default(),
        mailing_lists: routing.mailing_lists.as_deref().unwrap_or_default(),
        spam_policies: routing.spam_policies.as_deref().unwrap_or_default(),
    }
}

/// Who owns which domain and mailbox, as the host compiler sees it.
pub(crate) fn context(store: &StateStore) -> Result<RoutingContext> {
    let mut ctx = RoutingContext::default();
    for d in store.list_domains(None)? {
        ctx.domain_owner
            .insert(d.name.to_ascii_lowercase(), d.account_id);
    }
    for u in store.list_stored_service_users(None)? {
        if u.services.email {
            let login = u.login.to_ascii_lowercase();
            ctx.mailbox_id.insert(login.clone(), u.id);
            ctx.mailbox_owner.insert(login, u.account_id);
        }
    }
    Ok(ctx)
}

/// Accounts the caller may route mail for: its own, a reseller's own accounts, or all for root.
pub(crate) fn scope(
    store: &StateStore,
    caller: &CallerContext,
) -> Result<Option<BTreeSet<String>>> {
    if let Some(own) = caller.account_id() {
        return Ok(Some([own.to_owned()].into()));
    }
    if caller.is_root() {
        return Ok(None);
    }
    if caller.is_reseller() {
        return Ok(Some(
            store
                .list_stored_accounts(None)?
                .into_iter()
                .filter(|a| a.owner_id.as_deref() == Some(caller.principal_id()))
                .map(|a| a.id)
                .collect(),
        ));
    }
    Err(err(
        ErrorCode::Forbidden,
        "hosting account access is required",
    ))
}

pub(crate) fn in_scope(scope: &Option<BTreeSet<String>>, account: &str) -> bool {
    scope.as_ref().is_none_or(|s| s.contains(account))
}

/// The account that owns `domain`, if the caller may act for it.
fn owner_of(
    ctx: &RoutingContext,
    scope: &Option<BTreeSet<String>>,
    domain: &str,
) -> Result<String> {
    ctx.domain_owner
        .get(domain)
        .filter(|a| in_scope(scope, a))
        .cloned()
        .ok_or_else(|| {
            err(
                ErrorCode::NotFound,
                format!("{domain} is not one of your domains"),
            )
        })
}

fn listed(records: &[Value], scope: &Option<BTreeSet<String>>) -> Vec<Value> {
    records
        .iter()
        .filter(|r| {
            in_scope(
                scope,
                r.get("accountId").and_then(Value::as_str).unwrap_or(""),
            )
        })
        .cloned()
        .collect()
}

pub fn forwarders_list(store: &StateStore, caller: &CallerContext) -> Result<Value> {
    let scope = scope(store, caller)?;
    let routing = store.get_mail_routing()?.unwrap_or_default();
    Ok(json!({ "forwarders": listed(&routing.forwarders, &scope) }))
}

pub fn domain_forwarders_list(store: &StateStore, caller: &CallerContext) -> Result<Value> {
    let scope = scope(store, caller)?;
    let routing = store.get_mail_routing()?.unwrap_or_default();
    Ok(json!({ "domainForwarders": listed(&routing.domain_forwarders, &scope) }))
}

pub fn default_addresses_get(store: &StateStore, caller: &CallerContext) -> Result<Value> {
    let scope = scope(store, caller)?;
    let routing = store.get_mail_routing()?.unwrap_or_default();
    let mut out = Vec::new();
    for d in store.list_domains(None)? {
        if !in_scope(&scope, &d.account_id) {
            continue;
        }
        let name = d.name.to_ascii_lowercase();
        let saved = routing
            .default_addresses
            .iter()
            .find(|r| r.get("domain").and_then(Value::as_str) == Some(name.as_str()));
        out.push(json!({
            "domain": name,
            "kind": saved.and_then(|r| r.get("kind")).cloned().unwrap_or(json!("reject")),
            "destination": saved.and_then(|r| r.get("destination")).cloned().unwrap_or(Value::Null),
            "updatedAt": saved.and_then(|r| r.get("updatedAt")).cloned().unwrap_or(Value::Null),
        }));
    }
    Ok(json!({ "defaultAddresses": out }))
}

fn str_field<'a>(body: &'a Value, key: &str) -> &'a str {
    body.get(key).and_then(Value::as_str).unwrap_or("")
}

fn reject_unknown(body: &Value, allowed: &[&str]) -> Result<()> {
    if let Some(k) = body
        .as_object()
        .into_iter()
        .flat_map(Map::keys)
        .find(|k| !allowed.contains(&k.as_str()))
    {
        return Err(err(ErrorCode::Validation, format!("unknown field {k}")));
    }
    Ok(())
}

pub(crate) fn forwarder_record(
    ctx: &RoutingContext,
    scope: &Option<BTreeSet<String>>,
    body: &Value,
) -> Result<Value> {
    reject_unknown(
        body,
        &["sourceAddress", "action", "destinations", "rejectMessage"],
    )?;
    let src = normalize_hosted_email(str_field(body, "sourceAddress"), "source address")?;
    let account = owner_of(ctx, scope, &src.domain)?;
    let action = match str_field(body, "action") {
        "" | "forward" => "forward",
        "reject" => "reject",
        _ => {
            return Err(err(
                ErrorCode::Validation,
                "action must be forward or reject",
            ));
        }
    };
    let id = uuid::Uuid::new_v4().to_string();
    let mut rec = json!({
        "id": id,
        "accountId": account,
        "sourceAddress": src.address,
        "action": action,
        "createdAt": now_iso_utc(),
    });
    if action == "reject" {
        rec["rejectMessage"] = json!(str_field(body, "rejectMessage").trim());
    } else {
        let mut to = Vec::new();
        for d in body
            .get("destinations")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            to.push(normalize_email(d.as_str().unwrap_or(""), "destination")?.address);
        }
        rec["destinations"] = json!(to);
    }
    Ok(rec)
}

pub fn forwarders_create(
    store: &StateStore,
    caller: &CallerContext,
    body: &Value,
    opts: &MutationOptions,
) -> Result<Value> {
    let scope = scope(store, caller)?;
    let ctx = context(store)?;
    let rec = forwarder_record(&ctx, &scope, body)?;
    store.update_mail_routing(opts, |routing| {
        let before = routing.clone();
        routing.forwarders.push(rec.clone());
        check_change(&ctx, &records(&before), &records(routing))?;
        Ok(json!({ "forwarder": rec }))
    })
}

pub fn domain_forwarders_create(
    store: &StateStore,
    caller: &CallerContext,
    body: &Value,
    opts: &MutationOptions,
) -> Result<Value> {
    reject_unknown(body, &["sourceDomain", "targetDomain"])?;
    let scope = scope(store, caller)?;
    let ctx = context(store)?;
    let rec = domain_forwarder_record(
        &ctx,
        &scope,
        str_field(body, "sourceDomain"),
        str_field(body, "targetDomain"),
    )?;
    store.update_mail_routing(opts, |routing| {
        let before = routing.clone();
        routing.domain_forwarders.push(rec.clone());
        check_change(&ctx, &records(&before), &records(routing))?;
        Ok(json!({ "domainForwarder": rec }))
    })
}

pub(crate) fn domain_forwarder_record(
    ctx: &RoutingContext,
    scope: &Option<BTreeSet<String>>,
    source: &str,
    target: &str,
) -> Result<Value> {
    let source = normalize_hostname(source, "source domain")?;
    let account = owner_of(ctx, scope, &source)?;
    let target = normalize_hostname(target, "target domain")?;
    Ok(json!({
        "id": uuid::Uuid::new_v4().to_string(),
        "accountId": account,
        "sourceDomain": source,
        "targetDomain": target,
        "createdAt": now_iso_utc(),
    }))
}

pub(crate) fn default_address_record(
    ctx: &RoutingContext,
    scope: &Option<BTreeSet<String>>,
    body: &Value,
) -> Result<Value> {
    reject_unknown(body, &["domain", "kind", "destination"])?;
    let domain = normalize_hostname(str_field(body, "domain"), "domain")?;
    let account = owner_of(ctx, scope, &domain)?;
    let kind = str_field(body, "kind");
    let mut rec =
        json!({ "accountId": account, "domain": domain, "kind": kind, "updatedAt": now_iso_utc() });
    match kind {
        "reject" | "discard" => {}
        "forward" => {
            rec["destination"] =
                json!(normalize_email(str_field(body, "destination"), "destination")?.address)
        }
        _ => {
            return Err(err(
                ErrorCode::Validation,
                "kind must be reject, forward or discard",
            ));
        }
    }
    Ok(rec)
}

pub fn default_address_put(
    store: &StateStore,
    caller: &CallerContext,
    body: &Value,
    opts: &MutationOptions,
) -> Result<Value> {
    let scope = scope(store, caller)?;
    let ctx = context(store)?;
    let rec = default_address_record(&ctx, &scope, body)?;
    let domain = str_field(&rec, "domain");
    let kind = str_field(&rec, "kind");
    store.update_mail_routing(opts, |routing| {
        let before = routing.clone();
        routing
            .default_addresses
            .retain(|r| r.get("domain").and_then(Value::as_str) != Some(domain));
        // reject is what a domain does without a record
        if kind != "reject" {
            routing.default_addresses.push(rec.clone());
        }
        check_change(&ctx, &records(&before), &records(routing))?;
        Ok(json!({ "defaultAddress": rec }))
    })
}

/// Deletes a forwarder (`domain == false`) or domain forwarder by id within the caller's scope.
pub fn delete(
    store: &StateStore,
    caller: &CallerContext,
    id: &str,
    domain: bool,
    opts: &MutationOptions,
) -> Result<Value> {
    let scope = scope(store, caller)?;
    store.update_mail_routing(opts, |routing| {
        let list = if domain {
            &mut routing.domain_forwarders
        } else {
            &mut routing.forwarders
        };
        let before = list.len();
        list.retain(|r| {
            !(r.get("id").and_then(Value::as_str) == Some(id)
                && in_scope(
                    &scope,
                    r.get("accountId").and_then(Value::as_str).unwrap_or(""),
                ))
        });
        if list.len() == before {
            return Err(err(ErrorCode::NotFound, "forwarder not found"));
        }
        Ok(json!({ "ok": true, "deletedId": id }))
    })
}

/// What a list reader sees: the saved record without the webmail ownership bindings.
fn public_list(rec: &Value) -> Value {
    let mut v = rec.clone();
    if let Some(o) = v.as_object_mut() {
        o.remove("memberAuthorities");
    }
    v
}

pub fn lists_list(store: &StateStore, caller: &CallerContext) -> Result<Value> {
    let scope = scope(store, caller)?;
    let routing = store.get_mail_routing()?.unwrap_or_default();
    let lists = listed(routing.mailing_lists.as_deref().unwrap_or_default(), &scope);
    Ok(json!({ "mailingLists": lists.iter().map(public_list).collect::<Vec<_>>() }))
}

/// One list of the caller's scope, by id or address; another account's list is not found.
fn find_list<'a>(
    lists: &'a [Value],
    scope: &Option<BTreeSet<String>>,
    id: &str,
) -> Result<(usize, &'a Value)> {
    lists
        .iter()
        .enumerate()
        .find(|(_, r)| {
            (str_field(r, "id") == id || str_field(r, "address").eq_ignore_ascii_case(id))
                && in_scope(scope, str_field(r, "accountId"))
        })
        .ok_or_else(|| err(ErrorCode::NotFound, "mailing list not found"))
}

fn list_members(body: &Value) -> Result<Vec<String>> {
    let Some(raw) = body.get("members") else {
        return Ok(Vec::new());
    };
    let items = raw
        .as_array()
        .filter(|a| a.len() <= xpanel_os::mail_routing::MAX_LIST_MEMBERS)
        .ok_or_else(|| {
            err(
                ErrorCode::Validation,
                "members must be an array of at most 1000 addresses",
            )
        })?;
    let mut out: Vec<String> = Vec::new();
    for m in items {
        let a = normalize_email(m.as_str().unwrap_or(""), "mailing list member")?.address;
        if out.contains(&a) {
            return Err(err(
                ErrorCode::Validation,
                "each mailing list member may be listed only once",
            ));
        }
        out.push(a);
    }
    Ok(out)
}

fn one_of<'a>(
    body: &'a Value,
    key: &str,
    allowed: &[&'a str],
    default: &'a str,
) -> Result<&'a str> {
    match body.get(key) {
        None => Ok(default),
        Some(v) => v.as_str().filter(|s| allowed.contains(s)).ok_or_else(|| {
            err(
                ErrorCode::Validation,
                format!("{key} must be {}", allowed.join(" or ")),
            )
        }),
    }
}

pub fn lists_create(
    store: &StateStore,
    caller: &CallerContext,
    body: &Value,
    opts: &MutationOptions,
) -> Result<Value> {
    reject_unknown(
        body,
        &[
            "accountId",
            "name",
            "domain",
            "address",
            "members",
            "moderation",
            "selfSubscription",
        ],
    )?;
    let scope = scope(store, caller)?;
    let ctx = context(store)?;
    let (rec, address) = list_record(&ctx, &scope, body)?;
    store.update_mail_routing(opts, |routing| {
        let before = routing.clone();
        add_list(routing, rec.clone(), &address)?;
        check_change(&ctx, &records(&before), &records(routing))?;
        Ok(json!({ "mailingList": public_list(&rec) }))
    })
}

/// A new mailing list of `body` for an account of `scope`, and its address.
fn list_record(
    ctx: &RoutingContext,
    scope: &Option<BTreeSet<String>>,
    body: &Value,
) -> Result<(Value, String)> {
    let raw = match str_field(body, "address").trim() {
        "" => format!(
            "{}@{}",
            str_field(body, "name").trim(),
            str_field(body, "domain").trim()
        ),
        a => a.to_owned(),
    };
    let addr = normalize_hosted_email(&raw.to_ascii_lowercase(), "mailing list address")?;
    let account = owner_of(ctx, scope, &addr.domain)?;
    if body
        .get("accountId")
        .is_some_and(|a| a.as_str() != Some(account.as_str()))
    {
        return Err(err(
            ErrorCode::NotFound,
            format!("{} is not one of your domains", addr.domain),
        ));
    }
    let name = match body.get("name") {
        None => addr.local.clone(),
        Some(v) => {
            let n = v
                .as_str()
                .filter(|n| n.chars().count() <= 128 && !n.chars().any(char::is_control))
                .ok_or_else(|| {
                    err(
                        ErrorCode::Validation,
                        "the list name is up to 128 characters on one line",
                    )
                })?
                .trim();
            if n.is_empty() {
                addr.local.clone()
            } else {
                n.to_owned()
            }
        }
    };
    let mut rec = json!({
        "id": uuid::Uuid::new_v4().to_string(),
        "accountId": account,
        "name": name,
        "domain": addr.domain,
        "address": addr.address,
        "members": list_members(body)?,
        "moderation": one_of(body, "moderation", &["open", "members", "moderated"], "members")?,
        "selfSubscription": one_of(body, "selfSubscription", &["open", "closed"], "closed")?,
        "createdAt": now_iso_utc(),
    });
    // Only an import brings posting rules with a new list.
    if body.get("policy").is_some() {
        rec["policy"] = xpanel_os::mail_routing::list_policy(body.get("policy"))
            .map_err(|m| err(ErrorCode::Validation, m))?;
    }
    Ok((rec, addr.address))
}

fn add_list(routing: &mut MailRoutingState, rec: Value, address: &str) -> Result<()> {
    let lists = routing.mailing_lists.get_or_insert_with(Vec::new);
    if lists.iter().any(|l| str_field(l, "address") == address) {
        return Err(err(
            ErrorCode::Conflict,
            "a mailing list with this address already exists",
        ));
    }
    lists.push(rec);
    Ok(())
}

/// Saves the mailing lists an import read for account `account_id`, each in the fields a new
/// list takes and with its posting `policy`. Returns for each list whether it was saved, or why not.
pub(crate) fn lists_import(
    store: &StateStore,
    account_id: &str,
    lists: &[Value],
    opts: &MutationOptions,
) -> Result<Vec<std::result::Result<(), String>>> {
    if lists.is_empty() {
        return Ok(Vec::new());
    }
    let scope = Some([account_id.to_owned()].into());
    let ctx = context(store)?;
    store.update_mail_routing(opts, |routing| {
        let mut out = Vec::with_capacity(lists.len());
        for body in lists {
            let before = routing.clone();
            let saved = list_record(&ctx, &scope, body).and_then(|(rec, address)| {
                add_list(routing, rec, &address)?;
                check_change(&ctx, &records(&before), &records(routing))
            });
            if saved.is_err() {
                *routing = before;
            }
            out.push(saved.map_err(|e| e.message));
        }
        Ok(out)
    })
}

pub fn lists_delete(
    store: &StateStore,
    caller: &CallerContext,
    id: &str,
    opts: &MutationOptions,
) -> Result<Value> {
    let scope = scope(store, caller)?;
    store.update_mail_routing(opts, |routing| {
        let lists = routing.mailing_lists.get_or_insert_with(Vec::new);
        let (i, _) = find_list(lists, &scope, id)?;
        let gone = lists.remove(i);
        if lists.is_empty() {
            routing.mailing_lists = None;
        }
        Ok(json!({ "ok": true, "deletedId": gone["id"] }))
    })
}

/// The posting rules as the list page edits them, with a revision over everything it changes.
fn moderation_view(rec: &Value) -> Result<Value> {
    let policy = xpanel_os::mail_routing::list_policy(rec.get("policy"))
        .map_err(|m| err(ErrorCode::PreconditionFailed, m))?;
    let posting = str_field(rec, "moderation");
    let gated = xpanel_os::mail_routing::list_gated(posting, &policy);
    let max_kb = policy["maxMessageKb"].as_u64().unwrap_or(0);
    let self_subscription = rec
        .get("selfSubscription")
        .cloned()
        .unwrap_or(json!("closed"));
    let revision = crate::sha256_hex_bytes(
        json!([rec["members"], posting, self_subscription, policy])
            .to_string()
            .as_bytes(),
    );
    Ok(json!({
        "id": rec["id"],
        "address": rec["address"],
        "accountId": rec["accountId"],
        "members": rec["members"],
        "moderation": posting,
        "selfSubscription": self_subscription,
        "policy": {
            "moderators": policy["moderators"],
            "moderatedMembers": policy["moderatedMembers"],
            "maxMessageBytes": max_kb * 1024,
            // the gate holds every automated post it checks
            "blockAutomated": gated,
        },
        "revision": revision,
        "gated": gated,
    }))
}

pub fn lists_moderation_get(store: &StateStore, caller: &CallerContext, id: &str) -> Result<Value> {
    let scope = scope(store, caller)?;
    let routing = store.get_mail_routing()?.unwrap_or_default();
    let (_, rec) = find_list(
        routing.mailing_lists.as_deref().unwrap_or_default(),
        &scope,
        id,
    )?;
    moderation_view(rec)
}

pub fn lists_moderation_put(
    store: &StateStore,
    caller: &CallerContext,
    id: &str,
    body: &Value,
    opts: &MutationOptions,
) -> Result<Value> {
    reject_unknown(
        body,
        &[
            "moderation",
            "selfSubscription",
            "policy",
            "expectedRevision",
        ],
    )?;
    let scope = scope(store, caller)?;
    let ctx = context(store)?;
    let edit = body.get("policy").cloned().unwrap_or(json!({}));
    reject_unknown(
        &edit,
        &[
            "moderators",
            "moderatedMembers",
            "maxMessageBytes",
            "blockAutomated",
        ],
    )?;
    store.update_mail_routing(opts, |routing| {
        let before = routing.clone();
        let lists = routing.mailing_lists.get_or_insert_with(Vec::new);
        let (i, current) = find_list(lists, &scope, id)?;
        let view = moderation_view(current)?;
        if body.get("expectedRevision").and_then(Value::as_str) != view["revision"].as_str() {
            return Err(err(
                ErrorCode::Conflict,
                "the list changed; reload before saving",
            ));
        }
        let mut rec = current.clone();
        let mut policy = xpanel_os::mail_routing::list_policy(rec.get("policy"))
            .map_err(|m| err(ErrorCode::PreconditionFailed, m))?;
        for key in ["moderators", "moderatedMembers"] {
            if let Some(v) = edit.get(key) {
                policy[key] = v.clone();
            }
        }
        if let Some(bytes) = edit.get("maxMessageBytes") {
            let b = bytes.as_u64().ok_or_else(|| {
                err(
                    ErrorCode::Validation,
                    "maxMessageBytes must be a whole number",
                )
            })?;
            policy["maxMessageKb"] = json!(b.div_ceil(1024));
        }
        if let Some(v) = edit.get("blockAutomated") {
            policy["blockAutomated"] = json!(v.as_bool().ok_or_else(|| {
                err(
                    ErrorCode::Validation,
                    "blockAutomated must be true or false",
                )
            })?);
        }
        rec["moderation"] = json!(one_of(
            body,
            "moderation",
            &["open", "members", "moderated"],
            str_field(&rec, "moderation"),
        )?);
        let current_sub = rec
            .get("selfSubscription")
            .and_then(Value::as_str)
            .unwrap_or("closed")
            .to_owned();
        rec["selfSubscription"] = json!(one_of(
            body,
            "selfSubscription",
            &["open", "closed"],
            &current_sub,
        )?);
        rec["policy"] = xpanel_os::mail_routing::list_policy(Some(&policy))
            .map_err(|m| err(ErrorCode::Validation, m))?;
        let next = moderation_view(&rec)?;
        if edit.get("blockAutomated") == Some(&Value::Bool(false)) && next["gated"] == true {
            return Err(err(
                ErrorCode::Validation,
                "a list with posting rules always holds automated posts",
            ));
        }
        lists[i] = rec;
        check_change(&ctx, &records(&before), &records(routing))?;
        Ok(next)
    })
}

/// Argon2id hashes of list administrator passwords by list id, apart from the list file that
/// every list reader parses.
const LIST_PASSWORDS: &str = "server/mail/mailing-list-passwords.json";

/// The list administrator password as cPanel keeps one per Mailman list: 8 to 1024 bytes on
/// one line.
pub fn list_password_of(body: &Value) -> Result<&str> {
    reject_unknown(body, &["password"])?;
    body.get("password")
        .and_then(Value::as_str)
        .filter(|p| (8..=1024).contains(&p.len()) && !p.chars().any(char::is_control))
        .ok_or_else(|| {
            err(
                ErrorCode::Validation,
                "the list password is 8 to 1024 bytes on one line",
            )
        })
}

/// Saves the hash for a list of the caller's scope; entries of deleted lists are dropped.
pub fn lists_password(
    store: &StateStore,
    caller: &CallerContext,
    id: &str,
    hash: &str,
    opts: &MutationOptions,
) -> Result<Value> {
    xpanel_core::validation::assert_argon2_hash(hash)?;
    let scope = scope(store, caller)?;
    let routing = store.get_mail_routing()?.unwrap_or_default();
    let lists = routing.mailing_lists.as_deref().unwrap_or_default();
    let (_, rec) = find_list(lists, &scope, id)?;
    let list_id = str_field(rec, "id").to_owned();
    let mut secrets = store
        .read_json_value(LIST_PASSWORDS)?
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_default();
    secrets.retain(|k, _| lists.iter().any(|l| str_field(l, "id") == k));
    secrets.insert(
        list_id.clone(),
        json!({ "hash": hash, "failures": 0, "lockedUntil": null, "updatedAt": now_iso_utc() }),
    );
    store.write_json(LIST_PASSWORDS, &Value::Object(secrets), 0o600, opts)?;
    Ok(json!({ "id": list_id, "address": rec["address"], "passwordSet": true }))
}

/// Root's view of every list: its account, member count and whether it has a password.
pub fn lists_admin_view(store: &StateStore) -> Result<Value> {
    let routing = store.get_mail_routing()?.unwrap_or_default();
    let secrets = store.read_json_value(LIST_PASSWORDS)?.unwrap_or_default();
    let names: std::collections::BTreeMap<String, String> = store
        .list_stored_accounts(None)?
        .into_iter()
        .map(|a| (a.id, a.username))
        .collect();
    let mut out: Vec<Value> = routing
        .mailing_lists
        .unwrap_or_default()
        .iter()
        .map(|l| {
            json!({
                "id": l["id"],
                "address": l["address"],
                "account": names.get(str_field(l, "accountId")),
                "passwordSet": secrets.get(str_field(l, "id")).is_some(),
                "members": l["members"].as_array().map_or(0, Vec::len),
            })
        })
        .collect();
    out.sort_by(|a, b| str_field(a, "address").cmp(str_field(b, "address")));
    Ok(json!({ "lists": out }))
}

/// A mailbox forwards to at most this many addresses from webmail.
const MAILBOX_FORWARD_LIMIT: usize = 10;

/// The forwarders whose source is the caller's mailbox, and the review state that blocks editing:
/// another account's record for the address, or more than one record.
fn mailbox_forwarding(
    routing: &MailRoutingState,
    mailbox: &str,
    account_id: &str,
) -> (Vec<Value>, Option<&'static str>) {
    let matching: Vec<Value> = routing
        .forwarders
        .iter()
        .filter(|r| str_field(r, "sourceAddress").eq_ignore_ascii_case(mailbox))
        .cloned()
        .collect();
    let own = matching
        .iter()
        .filter(|r| str_field(r, "accountId") == account_id)
        .count();
    let review = if own != matching.len() {
        Some("managed_elsewhere")
    } else if own > 1 || matching.iter().any(|r| str_field(r, "action") == "reject") {
        Some("duplicate_records")
    } else {
        None
    };
    (matching, review)
}

fn mailbox_forwarders_view(routing: &MailRoutingState, mailbox: &str, account_id: &str) -> Value {
    let (matching, review) = mailbox_forwarding(routing, mailbox, account_id);
    let own = matching.first().filter(|_| review.is_none());
    json!({
        "context": { "mailbox": mailbox },
        "forwarding": own.map(|r| json!({
            "id": r["id"], "destinations": r["destinations"], "keepCopy": true, "createdAt": r["createdAt"],
        })),
        "revision": xpanel_state::server_settings::revision_of(&json!({ "mailbox": mailbox, "records": matching })),
        "limit": MAILBOX_FORWARD_LIMIT,
        "review": review,
    })
}

/// The forwarding records of `mailbox`, which decide whether its forwarding is applied.
pub fn mailbox_forwarding_records(routing: &MailRoutingState, mailbox: &str) -> Value {
    json!(
        routing
            .forwarders
            .iter()
            .filter(|r| str_field(r, "sourceAddress").eq_ignore_ascii_case(mailbox))
            .collect::<Vec<_>>()
    )
}

/// The vacation records of `mailbox`, which decide whether its vacation is applied.
pub fn mailbox_vacation_records(routing: &MailRoutingState, mailbox: &str) -> Value {
    json!(
        routing
            .vacations
            .iter()
            .filter(|r| str_field(r, "mailbox").eq_ignore_ascii_case(mailbox))
            .collect::<Vec<_>>()
    )
}

/// The host state of saved routing records: `applied` when the active generation holds the same
/// records, `failed` when a later apply failed, otherwise `pending`.
pub fn routing_application(
    store: &StateStore,
    db: Option<&xpanel_db::Db>,
    pick: impl Fn(&MailRoutingState) -> Value,
) -> Result<Value> {
    use xpanel_db::repos::generations::{latest_active_generation, list_generations};
    let current = pick(&store.get_mail_routing()?.unwrap_or_default());
    let pending = json!({
        "state": "pending",
        "reason": "Saved. The host agent has not applied this change yet.",
    });
    let Some(db) = db else {
        return Ok(pending);
    };
    let active = latest_active_generation(db)?;
    // Before the first apply the host holds no routing records at all.
    let applied = match &active {
        Some(generation) => store
            .read_generation_mail_routing(generation.id as u64)?
            .map(|routing| pick(&routing)),
        None => Some(json!([])),
    };
    if applied.as_ref() == Some(&current) {
        return Ok(json!({ "state": "applied", "reason": null }));
    }
    if let Some(latest) = list_generations(db, Some(1))?.into_iter().next()
        && latest.status == xpanel_state::GenerationStatus::Failed
        && active.as_ref().is_none_or(|a| latest.id > a.id)
    {
        return Ok(json!({
            "state": "failed",
            "reason": latest
                .error
                .unwrap_or_else(|| "the last mail configuration apply failed".to_owned()),
        }));
    }
    Ok(pending)
}

/// `/api/webmail/forwarders`: the mailbox's own record in the account forwarders, which the
/// routing plan renders; Postfix keeps a copy in a mailbox it forwards.
pub fn mailbox_forwarders_get(store: &StateStore, caller: &CallerContext) -> Result<Value> {
    let (mailbox, account_id, _) = crate::mail_filters::mailbox_binding(store, caller)?;
    let routing = store.get_mail_routing()?.unwrap_or_default();
    Ok(mailbox_forwarders_view(&routing, &mailbox, &account_id))
}

pub fn mailbox_forwarders_put(
    store: &StateStore,
    caller: &CallerContext,
    body: &Value,
    opts: &MutationOptions,
) -> Result<Value> {
    reject_unknown(body, &["destinations", "keepCopy", "expectedRevision"])?;
    if body.get("keepCopy") != Some(&Value::Bool(true)) {
        return Err(err(
            ErrorCode::Validation,
            "the mail server always keeps a copy in this mailbox; forwarding without a copy is not supported",
        ));
    }
    let items = body
        .get("destinations")
        .and_then(Value::as_array)
        .ok_or_else(|| {
            err(
                ErrorCode::Validation,
                "destinations must be a list of addresses",
            )
        })?;
    if items.len() > MAILBOX_FORWARD_LIMIT {
        return Err(err(
            ErrorCode::LimitExceeded,
            format!("a mailbox forwards to at most {MAILBOX_FORWARD_LIMIT} addresses"),
        ));
    }
    let mut to: Vec<String> = Vec::new();
    for d in items {
        let a = normalize_email(d.as_str().unwrap_or(""), "destination")?.address;
        if to.contains(&a) {
            return Err(err(
                ErrorCode::Validation,
                "each destination address may appear once",
            ));
        }
        to.push(a);
    }
    let (mailbox, account_id, _) = crate::mail_filters::mailbox_binding(store, caller)?;
    let ctx = context(store)?;
    store.update_mail_routing(opts, |routing| {
        let before = routing.clone();
        let view = mailbox_forwarders_view(routing, &mailbox, &account_id);
        if body.get("expectedRevision") != Some(&view["revision"]) {
            return Err(err(
                ErrorCode::Conflict,
                "forwarding changed; reload before saving",
            ));
        }
        if view["review"] != Value::Null {
            return Err(err(
                ErrorCode::PreconditionFailed,
                "this address is forwarded from the account's Forwarders page",
            ));
        }
        let current = view["forwarding"].clone();
        routing
            .forwarders
            .retain(|r| !str_field(r, "sourceAddress").eq_ignore_ascii_case(&mailbox));
        if !to.is_empty() {
            routing.forwarders.push(json!({
                "id": current.get("id").cloned().unwrap_or_else(|| json!(uuid::Uuid::new_v4().to_string())),
                "accountId": account_id,
                "sourceAddress": mailbox,
                "action": "forward",
                "destinations": to,
                "createdAt": current.get("createdAt").cloned().unwrap_or_else(|| json!(now_iso_utc())),
            }));
        }
        check_change(&ctx, &records(&before), &records(routing))?;
        let mut out = mailbox_forwarders_view(routing, &mailbox, &account_id);
        out["stateChanged"] = json!(true);
        Ok(out)
    })
}

// ---- a mailbox's own view of its account's lists ----------------------------------------------

const LIST_ADMIN_MAX_FAILURES: u64 = 5;
const LIST_ADMIN_LOCK_SECONDS: i64 = 15 * 60;

/// The signed-in mailbox, its account and the authority a self-subscription is bound to.
fn list_mailbox(store: &StateStore, caller: &CallerContext) -> Result<(String, String, Value)> {
    let (mailbox, account_id, su_id) = crate::mail_filters::mailbox_binding(store, caller)?;
    let authority = json!({ "accountId": account_id, "serviceUserId": su_id });
    Ok((mailbox, account_id, authority))
}

/// A list of the mailbox's account on one of its domains that is not suspended.
fn list_visible(store: &StateStore, rec: &Value, account_id: &str) -> Result<bool> {
    if str_field(rec, "accountId") != account_id {
        return Ok(false);
    }
    Ok(store
        .get_domain(&str_field(rec, "domain").to_ascii_lowercase())?
        .is_some_and(|d| d.account_id == account_id && !d.suspended))
}

fn membership(rec: &Value, mailbox: &str, authority: &Value) -> &'static str {
    let present = rec["members"]
        .as_array()
        .is_some_and(|m| m.iter().any(|a| a.as_str() == Some(mailbox)));
    match (present, rec["memberAuthorities"].get(mailbox)) {
        (false, None) => "not_subscribed",
        (false, Some(_)) => "review_required",
        // a member the owner added keeps the list; a bound one must still be the same mailbox
        (true, None) => "subscribed",
        (true, Some(bound)) if bound == authority => "subscribed",
        (true, Some(_)) => "review_required",
    }
}

fn list_revision(rec: &Value, authority: &Value) -> String {
    xpanel_state::server_settings::revision_of(&json!({ "authority": authority, "list": rec }))
}

fn mailbox_lists(
    store: &StateStore,
    lists: &[Value],
    mailbox: &str,
    account_id: &str,
    authority: &Value,
) -> Result<Value> {
    let mut rows = Vec::new();
    for rec in lists {
        if !list_visible(store, rec, account_id)? {
            continue;
        }
        let member = membership(rec, mailbox, authority);
        let policy = rec["selfSubscription"].as_str().unwrap_or("closed");
        // a closed list stays hidden from a mailbox that is not on it
        if policy != "open" && member != "subscribed" {
            continue;
        }
        let count = rec["members"].as_array().map_or(0, Vec::len);
        rows.push(json!({
            "id": rec["id"], "address": rec["address"], "name": rec["name"],
            "revision": list_revision(rec, authority),
            "subscriptionPolicy": policy, "postingPolicy": rec["moderation"],
            "membership": member,
            "canSubscribe": policy == "open" && member == "not_subscribed"
                && count < xpanel_os::mail_routing::MAX_LIST_MEMBERS,
            "canUnsubscribe": member == "subscribed",
        }));
    }
    rows.sort_by(|a, b| str_field(a, "address").cmp(str_field(b, "address")));
    Ok(json!({
        "context": { "mailbox": mailbox },
        "revision": xpanel_state::server_settings::revision_of(&json!({ "authority": authority, "rows": rows })),
        "lists": rows,
        "capabilities": { "moderation": false, "delivery": "routed" },
        "application": { "status": "applied", "nativeApplied": true },
    }))
}

pub fn mailbox_lists_view(store: &StateStore, caller: &CallerContext) -> Result<Value> {
    let (mailbox, account_id, authority) = list_mailbox(store, caller)?;
    let routing = store.get_mail_routing()?.unwrap_or_default();
    mailbox_lists(
        store,
        routing.mailing_lists.as_deref().unwrap_or_default(),
        &mailbox,
        &account_id,
        &authority,
    )
}

/// Joins or leaves an open list as the signed-in mailbox; the routing plan renders the change.
pub fn mailbox_list_subscription(
    store: &StateStore,
    caller: &CallerContext,
    id: &str,
    body: &Value,
    opts: &MutationOptions,
) -> Result<Value> {
    reject_unknown(body, &["subscribed", "expectedRevision"])?;
    let subscribed = body["subscribed"].as_bool();
    let expected = body["expectedRevision"].as_str();
    let (Some(subscribed), Some(expected)) = (subscribed, expected) else {
        return Err(err(
            ErrorCode::Validation,
            "subscription requires a boolean and captured revision",
        ));
    };
    let (mailbox, account_id, authority) = list_mailbox(store, caller)?;
    let ctx = context(store)?;
    store
        .update_mail_routing(opts, |routing| {
            let before = routing.clone();
            let lists = routing.mailing_lists.get_or_insert_with(Vec::new);
            let i = lists
                .iter()
                .position(|r| str_field(r, "id") == id)
                .filter(|i| list_visible(store, &lists[*i], &account_id).unwrap_or(false))
                .ok_or_else(|| err(ErrorCode::NotFound, "mailing list not found"))?;
            let rec = &mut lists[i];
            let member = membership(rec, &mailbox, &authority);
            let open = rec["selfSubscription"] == "open";
            if member == "review_required" {
                return Err(err(
                    ErrorCode::PreconditionFailed,
                    "membership requires verified mailbox ownership review",
                ));
            }
            if member == "not_subscribed" && !open {
                return Err(err(ErrorCode::NotFound, "mailing list not found"));
            }
            if expected != list_revision(rec, &authority) {
                return Err(err(
                    ErrorCode::Conflict,
                    "mailing list changed; reload before saving",
                ));
            }
            if subscribed == (member == "subscribed") {
                return Ok(false);
            }
            let members = rec["members"].as_array().cloned().unwrap_or_default();
            if subscribed && members.len() >= xpanel_os::mail_routing::MAX_LIST_MEMBERS {
                return Err(err(ErrorCode::LimitExceeded, "the mailing list is full"));
            }
            let mut members: Vec<Value> = members
                .into_iter()
                .filter(|m| m.as_str() != Some(mailbox.as_str()))
                .collect();
            let mut bound = rec["memberAuthorities"]
                .as_object()
                .cloned()
                .unwrap_or_default();
            if subscribed {
                members.push(json!(mailbox));
                bound.insert(mailbox.clone(), authority.clone());
            } else {
                bound.remove(&mailbox);
            }
            rec["members"] = json!(members);
            rec["memberAuthorities"] = Value::Object(bound);
            check_change(&ctx, &records(&before), &records(routing))?;
            Ok(true)
        })
        .and_then(|changed| {
            let mut view = mailbox_lists_view(store, caller)?;
            view["stateChanged"] = json!(changed);
            Ok(view)
        })
}

/// The list the mailbox names by address and its saved administrator password, for the caller to
/// check; a list of another account is not found.
pub fn mailbox_list_admin_secret(
    store: &StateStore,
    caller: &CallerContext,
    address: &str,
) -> Result<Value> {
    let (_, account_id, _) = list_mailbox(store, caller)?;
    let routing = store.get_mail_routing()?.unwrap_or_default();
    let rec = routing
        .mailing_lists
        .as_deref()
        .unwrap_or_default()
        .iter()
        .find(|r| str_field(r, "address").eq_ignore_ascii_case(address))
        .filter(|r| list_visible(store, r, &account_id).unwrap_or(false))
        .ok_or_else(|| err(ErrorCode::NotFound, "mailing list not found"))?;
    let id = str_field(rec, "id");
    let secrets = store.read_json_value(LIST_PASSWORDS)?.unwrap_or_default();
    let secret = secrets.get(id).ok_or_else(|| {
        crate::mail_filters::err(
            ErrorCode::PreconditionFailed,
            "this list has no administrator password yet",
        )
    })?;
    let locked = secret["lockedUntil"].as_str().is_some_and(|t| {
        time::OffsetDateTime::parse(t, &time::format_description::well_known::Rfc3339)
            .is_ok_and(|until| until > time::OffsetDateTime::now_utc())
    });
    if locked {
        return Err(err(
            ErrorCode::Forbidden,
            "list sign-in is locked after repeated wrong passwords",
        ));
    }
    Ok(
        json!({ "id": id, "address": rec["address"], "hash": secret["hash"],
        "members": rec["members"] }),
    )
}

/// Counts a wrong list password toward the lock, or clears the count after a right one.
pub fn mailbox_list_admin_signin(
    store: &StateStore,
    caller: &CallerContext,
    id: &str,
    verified: bool,
    opts: &MutationOptions,
) -> Result<Value> {
    list_mailbox(store, caller)?;
    let mut secrets = store
        .read_json_value(LIST_PASSWORDS)?
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_default();
    let Some(secret) = secrets.get_mut(id) else {
        return Err(err(ErrorCode::NotFound, "mailing list not found"));
    };
    let failures = secret["failures"].as_u64().unwrap_or(0);
    let locked = !verified && failures + 1 >= LIST_ADMIN_MAX_FAILURES;
    if verified && failures == 0 && secret["lockedUntil"].is_null() {
        return Ok(json!({ "verified": true }));
    }
    secret["failures"] = json!(if verified || locked { 0 } else { failures + 1 });
    if verified {
        secret["lockedUntil"] = Value::Null;
    } else if locked {
        let until =
            time::OffsetDateTime::now_utc() + time::Duration::seconds(LIST_ADMIN_LOCK_SECONDS);
        secret["lockedUntil"] = json!(
            until
                .format(&time::format_description::well_known::Rfc3339)
                .unwrap_or_default()
        );
    }
    store.write_json(LIST_PASSWORDS, &Value::Object(secrets), 0o600, opts)?;
    Ok(json!({ "verified": verified, "locked": locked }))
}

/// Adds or removes one member as the list's administrator, after its password was checked.
pub fn mailbox_list_members(
    store: &StateStore,
    caller: &CallerContext,
    id: &str,
    add: bool,
    member: &str,
    opts: &MutationOptions,
) -> Result<Value> {
    let (_, account_id, _) = list_mailbox(store, caller)?;
    let member = normalize_email(member, "mailing list member")?.address;
    let ctx = context(store)?;
    store.update_mail_routing(opts, |routing| {
        let before = routing.clone();
        let lists = routing.mailing_lists.get_or_insert_with(Vec::new);
        let i = lists
            .iter()
            .position(|r| str_field(r, "id") == id)
            .filter(|i| list_visible(store, &lists[*i], &account_id).unwrap_or(false))
            .ok_or_else(|| err(ErrorCode::NotFound, "mailing list not found"))?;
        let rec = &mut lists[i];
        let mut members: Vec<String> = rec["members"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect();
        let had = members.contains(&member);
        if add && !had {
            members.push(member.clone());
        } else if !add && had {
            members.retain(|m| *m != member);
            // a removed member loses its self-subscription binding with it
            if let Some(bound) = rec["memberAuthorities"].as_object_mut() {
                bound.remove(&member);
            }
        }
        let changed = add != had;
        if changed {
            rec["members"] = json!(members);
        }
        members.sort();
        let out = json!({ "address": rec["address"], "members": members, "stateChanged": changed });
        if changed {
            check_change(&ctx, &records(&before), &records(routing))?;
        }
        Ok(out)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_list_of_an_import_keeps_who_may_write_to_it() {
        let mut ctx = RoutingContext::default();
        ctx.domain_owner
            .insert("shop.example".to_owned(), "a1".to_owned());
        let list = |more: Value| {
            let mut body = json!({ "address": "news@shop.example", "members": ["a@one.example"] });
            body.as_object_mut()
                .unwrap()
                .extend(more.as_object().unwrap().clone());
            list_record(&ctx, &None, &body)
        };
        let policy = json!({ "moderators": ["Chief@shop.example"], "nonMemberAction": "discard" });
        let (rec, _) = list(json!({ "policy": policy })).unwrap();
        assert_eq!(rec["policy"]["moderators"], json!(["chief@shop.example"]));
        assert_eq!(rec["policy"]["nonMemberAction"], "discard");
        let (rec, _) = list(json!({})).unwrap();
        assert!(rec.get("policy").is_none());
        assert!(list(json!({ "policy": { "command": "x" } })).is_err());
    }
}
