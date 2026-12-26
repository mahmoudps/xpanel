//! WHM account moves: site address changes (one account, many, or the IP migration wizard) and
//! the journaled conversion of an addon domain into its own account.

use std::collections::BTreeSet;

use axum::http::Method;
use serde_json::{Map, Value, json};
use xpanel_core::{Account, ErrorCode, Result, ShellAccess, XpanelError};
use xpanel_db::repos::principals::{
    create_user_principal, delete_principal, find_principal_by_account_id,
    find_principal_by_username, move_mailbox_principals,
};
use xpanel_state::account_moves::{AddonConversion, IpChange, addon_subtree};
use xpanel_state::validate::{default_doc_root, validate_username};
use xpanel_state::{Domain, MutationOptions, StateStore};

use crate::AppState;
use crate::routes::{ApiError, CallerContext, is_canonical_uuid};

fn invalid(message: impl Into<String>) -> XpanelError {
    let mut err = XpanelError::new(ErrorCode::Validation, message);
    err.detail.insert("stateChanged".to_owned(), json!(false));
    err
}

fn only(body: &Value, keys: &[&str], what: &str) -> Result<Map<String, Value>> {
    let map = body
        .as_object()
        .ok_or_else(|| invalid(format!("{what} needs a JSON object")))?;
    if map.keys().any(|k| !keys.contains(&k.as_str())) {
        return Err(invalid(format!("{what} accepts only: {}", keys.join(", "))));
    }
    Ok(map.clone())
}

/// `ipv4` and/or `ipv6` of one change; `ipv6: null` removes the IPv6 address.
fn ip_fields(map: &Map<String, Value>) -> Result<(Option<String>, Option<Option<String>>)> {
    let ipv4 = match map.get("ipv4") {
        None => None,
        Some(Value::String(s)) => Some(s.clone()),
        Some(_) => return Err(invalid("ipv4 must be an address")),
    };
    let ipv6 = match map.get("ipv6") {
        None => None,
        Some(Value::Null) => Some(None),
        Some(Value::String(s)) => Some(Some(s.clone())),
        Some(_) => return Err(invalid("ipv6 must be an address or null")),
    };
    if ipv4.is_none() && ipv6.is_none() {
        return Err(invalid("an IP change sets ipv4 and/or ipv6"));
    }
    Ok((ipv4, ipv6))
}

/// Change a Site's IP Address (`POST /api/accounts/:id/ip`).
pub(crate) fn change_ip(
    store: &StateStore,
    account_id: &str,
    body: &Value,
    opts: &MutationOptions,
) -> Result<Value> {
    let (ipv4, ipv6) = ip_fields(&only(body, &["ipv4", "ipv6"], "an IP change")?)?;
    let mut results = store.change_account_ips(
        &[IpChange {
            account_id: account_id.to_owned(),
            ipv4,
            ipv6,
        }],
        opts,
    )?;
    let result = results.remove(0);
    Ok(json!({ "account": Account::from(&result.account), "held": result.held }))
}

/// Assign IPv6 Addresses (`POST /api/accounts/:id/ipv6`): the next free address of a saved range.
pub(crate) fn assign_ipv6(
    store: &StateStore,
    account_id: &str,
    body: &Value,
    opts: &MutationOptions,
) -> Result<Value> {
    let map = only(body, &["rangeId"], "an IPv6 assignment")?;
    let range_id = map
        .get("rangeId")
        .and_then(Value::as_str)
        .filter(|id| is_canonical_uuid(id))
        .ok_or_else(|| invalid("rangeId must be an IPv6 range id"))?;
    let (result, ip) = store.assign_account_ipv6_from_range(account_id, range_id, opts)?;
    Ok(json!({ "account": Account::from(&result.account), "held": result.held, "ip": ip }))
}

/// Change Multiple Sites' IP Addresses (`POST /api/ips/change-many`): one journaled change.
pub(crate) fn change_many(
    store: &StateStore,
    body: &Value,
    opts: &MutationOptions,
) -> Result<Value> {
    let map = only(body, &["changes"], "a bulk IP change")?;
    let items = map
        .get("changes")
        .and_then(Value::as_array)
        .ok_or_else(|| invalid("list 1 to 256 account IP changes"))?;
    let changes = items
        .iter()
        .map(|item| {
            let m = only(item, &["accountId", "ipv4", "ipv6"], "each change")?;
            let account_id = m
                .get("accountId")
                .and_then(Value::as_str)
                .filter(|id| is_canonical_uuid(id))
                .ok_or_else(|| invalid("each change names an account id"))?;
            let (ipv4, ipv6) = ip_fields(&m)?;
            Ok(IpChange {
                account_id: account_id.to_owned(),
                ipv4,
                ipv6,
            })
        })
        .collect::<Result<Vec<_>>>()?;
    let results = store.change_account_ips(&changes, opts)?;
    Ok(json!({
        "results": results
            .iter()
            .map(|r| json!({
                "accountId": r.account.id,
                "account": Account::from(&r.account),
                "held": r.held,
            }))
            .collect::<Vec<_>>(),
    }))
}

/// IP Migration Wizard (`POST /api/ips/migrate`).
pub(crate) fn migrate(store: &StateStore, body: &Value, opts: &MutationOptions) -> Result<Value> {
    let map = only(body, &["mappings"], "an IP migration")?;
    let pairs = map
        .get("mappings")
        .and_then(Value::as_array)
        .ok_or_else(|| invalid("an IP migration lists 1 to 256 address pairs"))?
        .iter()
        .map(|item| {
            let m = only(item, &["from", "to"], "each migration pair")?;
            match (m.get("from"), m.get("to")) {
                (Some(Value::String(from)), Some(Value::String(to))) => {
                    Ok((from.clone(), to.clone()))
                }
                _ => Err(invalid("each migration pair is { from, to }")),
            }
        })
        .collect::<Result<Vec<_>>>()?;
    let (moved, held) = store.migrate_ips(&pairs, opts)?;
    Ok(json!({ "moved": moved, "held": held }))
}

// ---------------------------------------------------------------------------------------------
// Convert an addon domain to an account
// ---------------------------------------------------------------------------------------------

const JOURNAL: &str = "transfers/convert-addon.json";
const JOURNAL_LIMIT: usize = 200;

/// One conversion at a time: each step reads the journal and the saved state it changes.
static CONVERSIONS: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn inside(path: &str, dir: &str) -> bool {
    path == dir || path.starts_with(&format!("{dir}/"))
}

/// The strict journal: nothing saved is an empty journal; anything unreadable stops new conversions.
fn read_journal(store: &StateStore) -> Result<Vec<Value>> {
    let Some(raw) = store.server_settings().read_if_exists::<Value>(JOURNAL)? else {
        return Ok(Vec::new());
    };
    match (
        raw.get("version"),
        raw.get("conversions").and_then(Value::as_array),
    ) {
        (Some(v), Some(list))
            if v == &json!(1)
                && list.len() <= JOURNAL_LIMIT
                && list
                    .iter()
                    .all(|e| e["id"].is_string() && e["state"].is_string()) =>
        {
            Ok(list.clone())
        }
        _ => {
            let mut err = XpanelError::new(
                ErrorCode::PreconditionFailed,
                "the addon conversion journal requires review",
            );
            err.detail.insert("stateChanged".to_owned(), json!(false));
            Err(err)
        }
    }
}

/// `GET /api/transfers/convert-addon`: candidates, plans, capabilities and the latest conversions.
pub(crate) fn read_view(store: &StateStore) -> Result<Value> {
    let accounts = store.list_stored_accounts(None)?;
    let mut candidates: Vec<Value> = store
        .list_domains(None)?
        .into_iter()
        .filter(|d| d.kind == xpanel_core::DomainKind::Addon)
        .filter_map(|d| {
            let owner = accounts.iter().find(|a| a.id == d.account_id)?;
            Some(json!({
                "domainId": d.id,
                "domain": d.name,
                "docRoot": d.doc_root,
                "account": { "id": owner.id, "username": owner.username, "status": owner.status },
            }))
        })
        .collect();
    candidates.sort_by(|a, b| a["domain"].as_str().cmp(&b["domain"].as_str()));
    let mut plans: Vec<Value> = store
        .list_plans(None)?
        .into_iter()
        .filter(|p| p.owner_id.is_none())
        .map(|p| json!({ "id": p.id, "name": p.name }))
        .collect();
    plans.sort_by(|a, b| a["name"].as_str().cmp(&b["name"].as_str()));
    let journal: Vec<Value> = read_journal(store)?.into_iter().rev().take(20).collect();
    Ok(json!({
        "candidates": candidates,
        "plans": plans,
        "capabilities": { "preview": true, "apply": true, "reason": "journaled-move" },
        "journal": journal,
    }))
}

pub(crate) struct ConvertInput {
    domain_id: String,
    username: String,
    plan_id: String,
    expected_revision: Option<String>,
}

pub(crate) fn parse_input(body: &Map<String, Value>, apply: bool) -> Result<ConvertInput> {
    let mut keys: Vec<&str> = body.keys().map(String::as_str).collect();
    keys.sort_unstable();
    let expected: &[&str] = if apply {
        &["domainId", "expectedRevision", "planId", "username"]
    } else {
        &["domainId", "planId", "username"]
    };
    if keys != expected {
        return Err(invalid(if apply {
            "exactly domainId, username, planId and expectedRevision are required"
        } else {
            "exactly domainId, username and planId are required"
        }));
    }
    let text = |k: &str| body[k].as_str().unwrap_or_default().to_owned();
    let (domain_id, plan_id, username) = (text("domainId"), text("planId"), text("username"));
    if !is_canonical_uuid(&domain_id) || !is_canonical_uuid(&plan_id) {
        return Err(invalid("select one addon domain and one plan"));
    }
    if username.is_empty()
        || username.len() > 32
        || !username
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
    {
        return Err(invalid(
            "the new account username must be lower-case letters and digits",
        ));
    }
    let expected_revision = if apply {
        let rev = text("expectedRevision");
        if rev.len() != 64
            || !rev
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        {
            return Err(invalid("the reviewed revision is required"));
        }
        Some(rev)
    } else {
        None
    };
    Ok(ConvertInput {
        domain_id,
        username,
        plan_id,
        expected_revision,
    })
}

/// What would move with the addon domain and what blocks it, the original domain records, and
/// the revision that binds the review to every saved fact it was derived from.
struct Review {
    plan: Value,
    revision: String,
    originals: Vec<Domain>,
    source_home: String,
}

fn review(store: &StateStore, input: &ConvertInput) -> Result<Review> {
    let domains = store.list_domains(None)?;
    let addon = domains
        .iter()
        .find(|d| d.id == input.domain_id && d.kind == xpanel_core::DomainKind::Addon)
        .ok_or_else(|| {
            let mut e = XpanelError::new(ErrorCode::NotFound, "addon domain not found");
            e.detail.insert("stateChanged".to_owned(), json!(false));
            e
        })?;
    let account = store.get_account_by_id(&addon.account_id)?.ok_or_else(|| {
        XpanelError::new(
            ErrorCode::PreconditionFailed,
            "the addon domain has no saved owner account",
        )
    })?;
    let moved = addon_subtree(&domains, addon);
    let moved_ids: BTreeSet<&str> = moved.iter().map(|d| d.id.as_str()).collect();
    let names: BTreeSet<&str> = moved.iter().map(|d| d.name.as_str()).collect();
    let staying: Vec<&Domain> = domains
        .iter()
        .filter(|d| d.account_id == account.id && !moved_ids.contains(d.id.as_str()))
        .collect();
    let mut conflicts: Vec<Value> = Vec::new();
    let mut conflict =
        |kind: &str, value: &str| conflicts.push(json!({ "kind": kind, "value": value }));
    let username = validate_username(&input.username).ok();
    match &username {
        None => conflict("username-invalid", &input.username),
        Some(u) => {
            let taken = store
                .list_stored_accounts(None)?
                .iter()
                .any(|a| &a.username == u)
                || store.get_reseller_by_username(u)?.is_some()
                || store
                    .list_resellers()?
                    .iter()
                    .any(|r| r.username.eq_ignore_ascii_case(u));
            if taken {
                conflict("username-taken", u);
            }
        }
    }
    let plan = store
        .get_plan(&input.plan_id)?
        .filter(|p| p.owner_id.is_none());
    if plan.is_none() {
        conflict("plan-missing", &input.plan_id);
    }
    if account.status != xpanel_core::AccountStatus::Active {
        conflict("account-inactive", &account.username);
    }
    if !inside(&addon.doc_root, &account.home) || addon.doc_root == account.home {
        conflict("docroot-outside-home", &addon.doc_root);
    } else if staying
        .iter()
        .flat_map(|d| std::iter::once(&d.doc_root).chain(&d.wildcard_doc_root))
        .any(|root| inside(root, &addon.doc_root) || inside(&addon.doc_root, root))
    {
        conflict("docroot-shared", &addon.doc_root);
    }
    for d in &moved {
        if !inside(&d.doc_root, &addon.doc_root) {
            conflict("subdomain-docroot-outside", &d.name);
        }
        if d.wildcard_doc_root
            .as_ref()
            .is_some_and(|root| !inside(root, &addon.doc_root))
        {
            conflict("subdomain-docroot-outside", &format!("*.{}", d.name));
        }
    }
    let users: Vec<_> = store
        .list_stored_service_users(Some(&account.id))?
        .into_iter()
        .filter(|u| moved_ids.contains(u.domain_id.as_str()))
        .collect();
    for u in &users {
        if u.services.ftp || u.services.webdisk {
            conflict("service-user-not-mail", &u.login);
        }
    }
    let certs: BTreeSet<&str> = moved
        .iter()
        .filter_map(|d| d.certificate_id.as_deref())
        .collect();
    for d in &staying {
        if d.certificate_id
            .as_deref()
            .is_some_and(|c| certs.contains(c))
        {
            conflict("certificate-shared", &d.name);
        }
    }
    for c in store.list_domain_custom_configs(Some(&account.id))? {
        if let Some(d) = moved.iter().find(|d| d.id == c.domain_id) {
            conflict("custom-configuration", &d.name);
        }
    }
    if let Some(p) = &plan {
        let over = |cap: xpanel_core::Limit, n: usize| matches!(cap, xpanel_core::Limit::Bounded(c) if n as u64 > c);
        let count = |k: xpanel_core::DomainKind| moved.iter().filter(|d| d.kind == k).count();
        if over(p.caps.subdomains, count(xpanel_core::DomainKind::Subdomain)) {
            conflict("plan-capacity", "subdomains");
        }
        if over(p.caps.alias_domains, count(xpanel_core::DomainKind::Alias)) {
            conflict("plan-capacity", "aliasDomains");
        }
        if over(
            p.caps.mailboxes,
            users.iter().filter(|u| u.services.email).count(),
        ) {
            conflict("plan-capacity", "mailboxes");
        }
    }
    let home = username.as_ref().map(|u| format!("/home/{u}"));
    let document_root = match (&home, &username) {
        (Some(h), Some(u)) => {
            default_doc_root(h, u, xpanel_core::DomainKind::Primary, &addon.name).ok()
        }
        _ => None,
    };
    let mut mailboxes: Vec<&str> = users
        .iter()
        .filter(|u| u.services.email)
        .map(|u| u.login.as_str())
        .collect();
    let mut others: Vec<&str> = users
        .iter()
        .filter(|u| !u.services.email)
        .map(|u| u.login.as_str())
        .collect();
    mailboxes.sort_unstable();
    others.sort_unstable();
    let zones: Vec<_> = store
        .list_zones(None)?
        .into_iter()
        .filter(|z| names.contains(z.name.as_str()))
        .collect();
    let plan_view = json!({
        "source": {
            "accountId": account.id,
            "username": account.username,
            "domainId": addon.id,
            "domain": addon.name,
            "docRoot": addon.doc_root,
        },
        "target": {
            "username": username.clone().unwrap_or_else(|| input.username.clone()),
            "planId": input.plan_id,
            "planName": plan.as_ref().map(|p| p.name.clone()),
            "home": home,
            "documentRoot": document_root,
        },
        "domains": moved
            .iter()
            .map(|d| json!({ "id": d.id, "name": d.name, "kind": d.kind, "docRoot": d.doc_root }))
            .collect::<Vec<_>>(),
        "mail": { "mailboxes": mailboxes, "otherServiceUsers": others },
        "dns": zones
            .iter()
            .map(|z| json!({ "zone": z.name, "records": z.records.len() }))
            .collect::<Vec<_>>(),
        "certificates": moved.iter().filter(|d| d.certificate_id.is_some()).count(),
        "conflicts": conflicts,
    });
    let account_domains: Vec<&Domain> = domains
        .iter()
        .filter(|d| d.account_id == account.id)
        .collect();
    let all_users = store.list_stored_service_users(Some(&account.id))?;
    let facts = json!([plan_view, account, account_domains, all_users, zones, plan]);
    let revision = crate::session::sha256_hex(&facts.to_string());
    Ok(Review {
        plan: plan_view,
        revision,
        originals: moved.into_iter().cloned().collect(),
        source_home: account.home.clone(),
    })
}

/// `POST /api/transfers/convert-addon/preview`.
pub(crate) fn preview(store: &StateStore, body: &Map<String, Value>) -> Result<Value> {
    let input = parse_input(body, false)?;
    let r = review(store, &input)?;
    Ok(json!({
        "plan": r.plan,
        "revision": r.revision,
        "capabilities": { "preview": true, "apply": true, "reason": "journaled-move" },
    }))
}

fn api(code: ErrorCode, message: &str, detail: Value) -> ApiError {
    let mut err = ApiError::new(code, message);
    if let Value::Object(map) = detail {
        err.detail.extend(map);
    }
    err
}

/// One conversion's journal entry, saved after each stage it reaches.
struct Entry {
    value: Value,
}

impl Entry {
    async fn save(&mut self, state: &AppState, patch: Value) -> std::result::Result<(), ApiError> {
        if let (Some(entry), Value::Object(patch)) = (self.value.as_object_mut(), patch) {
            entry.extend(patch);
            entry.insert("updatedAt".to_owned(), json!(xpanel_state::now_iso_utc()));
        }
        let store = state.store.clone();
        let entry = self.value.clone();
        tokio::task::spawn_blocking(move || {
            let mut list: Vec<Value> = read_journal(&store)?
                .into_iter()
                .filter(|e| e["id"] != entry["id"])
                .collect();
            list.push(entry);
            let skip = list.len().saturating_sub(JOURNAL_LIMIT);
            let list: Vec<Value> = list.into_iter().skip(skip).collect();
            store
                .server_settings()
                .write_json(JOURNAL, &json!({ "version": 1, "conversions": list }))
        })
        .await
        .map_err(|_| {
            ApiError::new(
                ErrorCode::ServiceUnavailable,
                "the conversion journal worker failed",
            )
        })?
        .map_err(ApiError::from_xpanel)
    }

    /// The outcome cannot be proven: it stays listed for review with the stage it reached.
    async fn unknown(&mut self, state: &AppState, reason: &str) -> ApiError {
        let _ = self
            .save(state, json!({ "state": "unknown", "reason": reason }))
            .await;
        api(
            ErrorCode::ServiceUnavailable,
            "the conversion outcome requires review; see the conversion journal",
            json!({
                "stateChanged": true,
                "unknownOutcome": true,
                "verificationRequired": true,
                "stage": self.value["stage"],
                "conversion": self.value["id"],
                "reason": reason,
            }),
        )
    }
}

async fn blocking<T: Send + 'static>(
    f: impl FnOnce() -> Result<T> + Send + 'static,
) -> std::result::Result<T, ApiError> {
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|_| {
            ApiError::new(
                ErrorCode::ServiceUnavailable,
                "the conversion worker failed",
            )
        })?
        .map_err(ApiError::from_xpanel)
}

/// `POST /api/transfers/convert-addon/apply`: the reviewed plan is re-derived and must match its
/// revision. Then, in order: one journaled state move to a new account, host apply and panel
/// sign-in identity, the copy of the document root and Maildirs from the source account to the
/// new one (read as the source user, written as the new user, read back), and the copied-from
/// trees moved to the source account's trash. A failure before the copy lands reverts the state
/// move; anything that cannot be proven is reported as unknown with the stage it reached.
pub(crate) async fn apply(
    state: &AppState,
    caller: &CallerContext,
    body: Map<String, Value>,
) -> std::result::Result<Value, ApiError> {
    let input = parse_input(&body, true).map_err(ApiError::from_xpanel)?;
    let _serial = CONVERSIONS.lock().await;
    let store = state.store.clone();
    let (input, review, revision) = blocking(move || {
        // An unreadable journal stops here, before anything changes.
        read_journal(&store)?;
        let revision = store.authority()?.revision;
        let review = review(&store, &input)?;
        Ok((input, review, revision))
    })
    .await?;
    let plan = &review.plan;
    let domain = plan["source"]["domain"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    if input.expected_revision.as_deref() != Some(review.revision.as_str()) {
        return Err(ApiError::unchanged(
            ErrorCode::Conflict,
            "the saved account, domain, mail or DNS state changed; preview again",
        ));
    }
    if plan["conflicts"].as_array().is_some_and(|c| !c.is_empty()) {
        return Err(api(
            ErrorCode::PreconditionFailed,
            "resolve the listed conflicts before converting",
            json!({ "stateChanged": false, "conflicts": plan["conflicts"] }),
        ));
    }
    let source_username = plan["source"]["username"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    let source_id = plan["source"]["accountId"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    let now = xpanel_state::now_iso_utc();
    let mut entry = Entry {
        value: json!({
            "id": uuid::Uuid::new_v4().to_string(),
            "startedAt": now,
            "updatedAt": now,
            "actor": caller.username(),
            "domain": domain,
            "sourceUsername": source_username,
            "targetUsername": input.username,
            "accountId": null,
            "stage": "prepared",
            "state": "running",
            "files": null,
            "reason": null,
        }),
    };
    entry.save(state, json!({})).await?;

    let password_hash =
        crate::auth::hash_password_argon2id(&crate::auth::random_token_b64url(32)).await?;
    let conversion = AddonConversion {
        source_account_id: source_id.clone(),
        domain_id: input.domain_id.clone(),
        username: input.username.clone(),
        plan_id: input.plan_id.clone(),
        contact_email: format!("{}@{domain}", input.username),
        shell: ShellAccess::Jailed,
    };
    let store = state.store.clone();
    let moved = match blocking(move || {
        store.convert_addon_domain(
            &conversion,
            &MutationOptions {
                expected_revision: Some(revision),
                ..MutationOptions::default()
            },
        )
    })
    .await
    {
        Ok(moved) => moved,
        Err(err) => {
            // The state journal restores every preimage on an ordinary failure.
            if err.code == ErrorCode::ServiceUnavailable.as_str() {
                return Err(entry.unknown(state, "state_move_unproven").await);
            }
            entry
                .save(state, json!({ "state": "refused", "reason": err.code }))
                .await?;
            return Err(err);
        }
    };
    let account = moved.account.clone();
    let mailboxes: Vec<String> = moved
        .service_users
        .iter()
        .map(|login| crate::session::mailbox_principal_username(login))
        .collect();
    entry
        .save(
            state,
            json!({ "stage": "state-moved", "accountId": account.id }),
        )
        .await?;

    let roll_back = async |entry: &mut Entry, reason: &str, host_applied: bool| -> ApiError {
        let store = state.store.clone();
        let db = state.db.clone();
        let (aid, sid, originals, mailboxes) = (
            account.id.clone(),
            source_id.clone(),
            review.originals.clone(),
            mailboxes.clone(),
        );
        let reverted = blocking(move || {
            if let Some(db) = &db
                && let Some(p) = find_principal_by_account_id(db, &aid)?
            {
                delete_principal(db, &p.id)?;
            }
            store.revert_addon_conversion(&aid, &sid, &originals, &MutationOptions::default())?;
            match &db {
                Some(db) => move_mailbox_principals(db, &mailboxes, &sid),
                None => Ok(()),
            }
        })
        .await;
        let reapplied = match (&reverted, host_applied) {
            (Err(_), _) => false,
            (Ok(_), false) => true,
            (Ok(_), true) => state
                .forward_agent_json(Some(caller), Method::POST, "/state/apply", Some(json!({})))
                .await
                .is_ok(),
        };
        if !reapplied {
            return entry
                .unknown(state, &format!("{reason}; rollback_unproven"))
                .await;
        }
        let _ = entry
            .save(state, json!({ "state": "rolled-back", "reason": reason }))
            .await;
        let mut detail = json!({
            "stateChanged": host_applied,
            "rolledBack": true,
            "verificationRequired": host_applied,
            "reason": reason,
            "conversion": entry.value["id"],
        });
        // The new Linux user and home stay on the host: removing them needs the account purge.
        if host_applied {
            detail["hostResidue"] = json!(account.home);
        }
        api(
            ErrorCode::PreconditionFailed,
            "the conversion failed and its saved state was rolled back",
            detail,
        )
    };

    if state
        .forward_agent_json(Some(caller), Method::POST, "/state/apply", Some(json!({})))
        .await
        .is_err()
    {
        return Err(roll_back(&mut entry, "host_apply_failed", true).await);
    }
    let identity = match state.db.clone() {
        Some(db) => {
            let (name, aid, hash) = (account.username.clone(), account.id.clone(), password_hash);
            let mailboxes = mailboxes.clone();
            blocking(move || {
                if find_principal_by_username(&db, &name)?.is_some() {
                    return Err(XpanelError::new(
                        ErrorCode::Conflict,
                        "the sign-in name is already taken",
                    ));
                }
                create_user_principal(&db, None, &name, &hash, &aid, Some(true), false)?;
                move_mailbox_principals(&db, &mailboxes, &aid)
            })
            .await
        }
        None => Err(ApiError::new(
            ErrorCode::ServiceUnavailable,
            "the panel identity store is unavailable",
        )),
    };
    if identity.is_err() {
        return Err(roll_back(&mut entry, "panel_identity_failed", true).await);
    }
    entry
        .save(state, json!({ "stage": "host-applied" }))
        .await?;

    let source_home = &review.source_home;
    let from_root = review.originals[0]
        .doc_root
        .strip_prefix(&format!("{source_home}/"))
        .map(str::to_owned);
    let to_root = plan["target"]["documentRoot"]
        .as_str()
        .and_then(|d| d.strip_prefix(&format!("{}/", account.home)))
        .map(str::to_owned);
    let (Some(from_root), Some(to_root)) = (from_root, to_root) else {
        return Err(roll_back(&mut entry, "document_root_unmapped", true).await);
    };
    let mut items = vec![json!({ "from": from_root, "to": to_root })];
    for d in &review.originals {
        items.push(json!({ "from": format!("mail/{}", d.name), "to": format!("mail/{}", d.name) }));
    }
    let copied = match state
        .forward_agent_json(
            Some(caller),
            Method::POST,
            "/transfers/convert-addon/copy",
            Some(json!({ "source": source_username, "target": account.username, "items": items })),
        )
        .await
    {
        Ok(v) => v,
        Err(err) if err.detail.get("stateChanged") == Some(&json!(false)) => {
            return Err(roll_back(&mut entry, "file_copy_refused", true).await);
        }
        Err(_) => return Err(entry.unknown(state, "file_copy_unproven").await),
    };
    let (Some(files), Some(bytes), Some(digest), Some(skipped)) = (
        copied["files"].as_u64(),
        copied["bytes"].as_u64(),
        copied["digest"].as_str(),
        copied["skipped"].as_array(),
    ) else {
        return Err(entry.unknown(state, "file_copy_reply_unverified").await);
    };
    let files_view = json!({ "files": files, "bytes": bytes, "digest": digest });
    entry
        .save(
            state,
            json!({ "stage": "files-copied", "files": files_view }),
        )
        .await?;

    let paths: Vec<&Value> = items
        .iter()
        .map(|i| &i["from"])
        .filter(|from| !skipped.contains(from))
        .collect();
    let cleaned = state
        .forward_agent_json(
            Some(caller),
            Method::POST,
            "/transfers/convert-addon/cleanup",
            Some(json!({ "source": source_username, "paths": paths })),
        )
        .await;
    if !cleaned.is_ok_and(|c| c["complete"] == json!(true)) {
        return Err(entry.unknown(state, "source_cleanup_incomplete").await);
    }
    entry
        .save(
            state,
            json!({ "stage": "source-cleaned", "state": "completed" }),
        )
        .await?;
    Ok(json!({
        "converted": true,
        "conversion": entry.value["id"],
        "account": {
            "id": account.id,
            "username": account.username,
            "primaryDomain": account.primary_domain,
        },
        "moved": {
            "domains": moved.domains,
            "serviceUsers": moved.service_users,
            "zones": moved.zones,
            "certificates": moved.certificates.len(),
        },
        "files": files_view,
        "sourceCleanup": "moved-to-trash",
        "passwordResetRequired": true,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_input_takes_exact_fields() {
        let body = |v: Value| v.as_object().unwrap().clone();
        let id = "11111111-1111-4111-8111-111111111111";
        assert!(
            parse_input(
                &body(json!({ "domainId": id, "planId": id, "username": "shop" })),
                false
            )
            .is_ok()
        );
        assert!(
            parse_input(
                &body(json!({ "domainId": id, "planId": id, "username": "Shop" })),
                false
            )
            .is_err()
        );
        assert!(
            parse_input(
                &body(json!({ "domainId": id, "planId": id, "username": "shop", "x": 1 })),
                false
            )
            .is_err()
        );
        let rev = "a".repeat(64);
        assert!(parse_input(&body(json!({ "domainId": id, "planId": id, "username": "shop", "expectedRevision": rev })), true).is_ok());
        assert!(parse_input(&body(json!({ "domainId": id, "planId": id, "username": "shop", "expectedRevision": rev, "confirm": "convert a.test" })), true).is_err());
        assert!(parse_input(&body(json!({ "domainId": id, "planId": id, "username": "shop", "expectedRevision": "A".repeat(64) })), true).is_err());
    }
}
