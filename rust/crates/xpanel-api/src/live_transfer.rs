//! Live transfer: an account moves between linked servers with a short cutover. It extends the
//! reviewed transfer (`transfer_runs`): the session, the package, the signed manifest, the
//! verified fetch and the restore are the same; a `live` session adds phases.
//!
//! Destination (orchestrates): first copy, then `freeze` on the source, a final package of what
//! changed since the first (`base`), its incremental restore, then `cutover` on the source. A
//! failure after the freeze requests `revert` on the source. Keep the destination when it
//! may have received traffic or the source cannot confirm the reversal.
//!
//! Source (`POST /api/server/nodes/peer/live/<user>/<step>`, a linked node's token with
//! `nodes:write`, over its pinned channel): `freeze` suspends the account and marks it moved with
//! no address, so its mail is deferred, then sends on what Postfix already holds for it; `cutover`
//! keeps its zones as they are, moves their A records at this server's address to the destination
//! with a 300 s TTL and marks it moved to that address, so its sites proxy there, its mail is
//! relayed there and its IMAP and POP3 logins pass through; `revert` restores the kept zones,
//! clears the mark and unsuspends. Each step writes its record first
//! (`server/live-transfers/<accountId>.json`), so the source can be released even when
//! the destination never comes back, and each is repeatable. Every change is saved, then applied
//! to the host by the compiler and reconciler, which roll back a configuration that fails its test.

use std::collections::BTreeMap;

use axum::http::Method;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use xpanel_core::{AccountStatus, ErrorCode, Result, XpanelError};
use xpanel_state::paths::AccountSetting;
use xpanel_state::{DnsRecord, DnsRecordType, DnsZoneState, MutationOptions, StateStore};

use crate::AppState;
use crate::routes::{ApiError, CallerContext};

/// Short enough that resolvers follow the move soon, and follow a revert as soon.
pub(crate) const CUTOVER_TTL: u32 = 300;

type Api<T> = std::result::Result<T, ApiError>;

fn refuse(code: ErrorCode, message: impl Into<String>, reason: Option<&str>) -> XpanelError {
    let mut detail = BTreeMap::from([("stateChanged".to_owned(), json!(false))]);
    if let Some(r) = reason {
        detail.insert("reason".to_owned(), json!(r));
    }
    XpanelError::with_detail(code, message, detail)
}

fn api(e: XpanelError) -> ApiError {
    ApiError::from_xpanel(e)
}

fn account_rel(dir: &str, aid: &str) -> Result<String> {
    if aid.is_empty() || !aid.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
        return Err(refuse(ErrorCode::Validation, "account id is invalid", None));
    }
    Ok(format!("{dir}/{aid}.json"))
}

fn record_rel(aid: &str) -> Result<String> {
    account_rel("live-transfers", aid)
}

/// What the source keeps of a live transfer, written before each step changes anything.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct SourceRecord {
    pub version: u8,
    pub account_id: String,
    pub username: String,
    pub session: String,
    pub node: String,
    pub stage: String,
    pub frozen_at: String,
    pub cutover_at: Option<String>,
    /// The account's zones as they were, kept before the first one changes.
    pub zones: Vec<DnsZoneState>,
}

fn read_record(store: &StateStore, aid: &str) -> Result<Option<SourceRecord>> {
    let Some(raw) = store
        .server_settings()
        .read_value_if_exists(&record_rel(aid)?)?
    else {
        return Ok(None);
    };
    serde_json::from_value::<SourceRecord>(raw)
        .ok()
        .filter(|r| {
            r.version == 1
                && r.account_id == aid
                && ["frozen", "cutover"].contains(&r.stage.as_str())
        })
        .map(Some)
        .ok_or_else(|| {
            refuse(
                ErrorCode::PreconditionFailed,
                "the saved live transfer requires inspection",
                Some("live_record_invalid"),
            )
        })
}

fn write_record(store: &StateStore, record: &SourceRecord) -> Result<()> {
    store
        .server_settings()
        .write_json_with_mode(&record_rel(&record.account_id)?, record, 0o600)
}

/// The account's live transfer mark (`AccountSetting::EdgeMoved`), read by the agent's compiler
/// while the account is suspended: `ipv4` null while frozen, the destination's address once cut
/// over.
fn moved_rel(store: &StateStore, aid: &str) -> Result<Option<String>> {
    store.account_setting_path(aid, AccountSetting::EdgeMoved)
}

fn write_moved(store: &StateStore, aid: &str, ipv4: Option<&str>, hostname: &str) -> Result<()> {
    let rel = moved_rel(store, aid)?
        .ok_or_else(|| refuse(ErrorCode::NotFound, "account not found", None))?;
    store.write_setting_json(
        &rel,
        &json!({ "version": 1, "ipv4": ipv4, "hostname": hostname, "movedAt": xpanel_state::now_iso_utc() }),
        0o640,
    )
}

/// Unsuspending an account ends its proxying: the mark is honoured only while it is suspended.
pub(crate) fn clear_moved(store: &StateStore, aid: &str) -> Result<()> {
    match moved_rel(store, aid)? {
        Some(rel) => store.remove_setting(&rel),
        None => Ok(()),
    }
}

/// A removed account takes its live transfer state with it.
pub(crate) fn forget(store: &StateStore, aid: &str) -> Result<()> {
    clear_moved(store, aid)?;
    store.server_settings().remove(&record_rel(aid)?)
}

/// A records at the source address move to the destination; everything else, MX targets
/// included, follows those names.
pub(crate) fn moved_zone_records(records: &[DnsRecord], from: &str, to: &str) -> Vec<DnsRecord> {
    records
        .iter()
        .map(|r| match r.r#type {
            DnsRecordType::A if r.content == from => DnsRecord {
                content: to.to_owned(),
                ttl: CUTOVER_TTL,
                ..r.clone()
            },
            _ => r.clone(),
        })
        .collect()
}

/// A serial past `previous` in the date form (`YYYYMMDDnn`) when today's first one is past it.
pub(crate) fn next_serial(previous: u32, now_iso: &str) -> u32 {
    let day: String = now_iso
        .chars()
        .take(10)
        .filter(char::is_ascii_digit)
        .collect();
    let dated = day
        .parse::<u32>()
        .ok()
        .and_then(|d| d.checked_mul(100))
        .map(|d| d + 1);
    dated.unwrap_or(0).max(previous.saturating_add(1))
}

/// The desired state a copy was built from, without the account record and its plan: a change
/// between the first and the final package means the copy here is not the account.
pub(crate) fn state_digest(bundle: &Value) -> String {
    let mut rest = bundle.as_object().cloned().unwrap_or_default();
    rest.remove("account");
    rest.remove("plan");
    hex::encode(Sha256::digest(Value::Object(rest).to_string().as_bytes()))
}

fn param<'a>(params: &'a Value, key: &str) -> Result<&'a str> {
    params[key]
        .as_str()
        .ok_or_else(|| refuse(ErrorCode::Validation, format!("{key} is required"), None))
}

/// The record of this session and node, or a refusal when another transfer holds the account.
fn held(store: &StateStore, aid: &str, params: &Value) -> Result<Option<SourceRecord>> {
    let record = read_record(store, aid)?;
    if let Some(r) = &record
        && (r.session != param(params, "session")? || r.node != param(params, "node")?)
    {
        return Err(refuse(
            ErrorCode::Conflict,
            "another live transfer holds this account",
            Some("live_transfer_running"),
        ));
    }
    Ok(record)
}

pub(crate) fn ensure_idle(store: &StateStore, aid: &str) -> Result<()> {
    if read_record(store, aid)?.is_some()
        || moved_rel(store, aid)?
            .map(|p| store.read_json_value(&p))
            .transpose()?
            .flatten()
            .is_some()
    {
        return Err(refuse(
            ErrorCode::Conflict,
            "a live transfer holds this account",
            None,
        ));
    }
    Ok(())
}

fn account(store: &StateStore, aid: &str) -> Result<xpanel_state::StoredAccount> {
    store
        .get_account_by_id(aid)?
        .filter(|a| a.trash.is_none())
        .ok_or_else(|| {
            refuse(
                ErrorCode::NotFound,
                "account not found",
                Some("account_not_found"),
            )
        })
}

/// `transfers.live.freeze`: the record, the mark without an address (mail waits from now), then
/// the suspension. Asking again finishes a freeze whose suspension did not complete.
pub(crate) fn freeze(store: &StateStore, params: &Value, opts: &MutationOptions) -> Result<Value> {
    let aid = param(params, "accountId")?;
    let acc = account(store, aid)?;
    let record = held(store, aid, params)?;
    let hostname = param(params, "hostname")?;
    if record.is_none() {
        if acc.status != AccountStatus::Active {
            return Err(refuse(
                ErrorCode::Conflict,
                "only an active account can be moved live",
                Some("account_not_active"),
            ));
        }
        write_record(
            store,
            &SourceRecord {
                version: 1,
                account_id: aid.to_owned(),
                username: acc.username.clone(),
                session: param(params, "session")?.to_owned(),
                node: param(params, "node")?.to_owned(),
                stage: "frozen".to_owned(),
                frozen_at: xpanel_state::now_iso_utc(),
                cutover_at: None,
                zones: Vec::new(),
            },
        )?;
    }
    if record.as_ref().is_none_or(|r| r.stage == "frozen") {
        write_moved(store, aid, None, hostname)?;
    }
    let acc = match acc.status {
        AccountStatus::Active => {
            store.suspend_account(aid, &format!("Live transfer to {hostname}"), opts)?
        }
        _ => acc,
    };
    Ok(json!({ "frozen": true, "repeated": record.is_some(), "_accountId": acc.id }))
}

/// `transfers.live.cutover`: the zones kept in the record, then moved, then the mark with the
/// destination's address.
pub(crate) fn cutover(store: &StateStore, params: &Value, opts: &MutationOptions) -> Result<Value> {
    let aid = param(params, "accountId")?;
    let acc = account(store, aid)?;
    let Some(mut record) = held(store, aid, params)? else {
        return Err(refuse(
            ErrorCode::PreconditionFailed,
            "the account is not frozen for this transfer",
            Some("live_transfer_not_frozen"),
        ));
    };
    if record.stage == "cutover" {
        return Ok(
            json!({ "cutover": true, "repeated": true, "zones": record.zones.len(), "_accountId": aid }),
        );
    }
    let ipv4 = param(params, "ipv4")?;
    let zones = store.list_zones(Some(aid))?;
    let now = xpanel_state::now_iso_utc();
    record.stage = "cutover".to_owned();
    record.cutover_at = Some(now.clone());
    record.zones = zones.clone();
    write_record(store, &record)?;
    for zone in zones {
        store.upsert_zone(
            &DnsZoneState {
                serial: next_serial(zone.serial, &now),
                records: moved_zone_records(&zone.records, &acc.ipv4, ipv4),
                ..zone
            },
            opts,
        )?;
    }
    write_moved(store, aid, Some(ipv4), param(params, "hostname")?)?;
    Ok(
        json!({ "cutover": true, "repeated": false, "zones": record.zones.len(), "_accountId": aid }),
    )
}

/// `transfers.live.revert`: the kept zones come back with a newer serial, the mark goes, the
/// account is unsuspended (or applied, when root already unsuspended it), the record last.
pub(crate) fn revert(store: &StateStore, params: &Value, opts: &MutationOptions) -> Result<Value> {
    let aid = param(params, "accountId")?;
    let acc = account(store, aid)?;
    let Some(record) = held(store, aid, params)? else {
        return Ok(json!({ "reverted": false, "_accountId": aid }));
    };
    let now = xpanel_state::now_iso_utc();
    for zone in &record.zones {
        let current = store.get_zone(&zone.name)?.map_or(0, |z| z.serial);
        store.upsert_zone(
            &DnsZoneState {
                serial: next_serial(zone.serial.max(current), &now),
                ..zone.clone()
            },
            opts,
        )?;
    }
    clear_moved(store, aid)?;
    if acc.status == AccountStatus::Suspended {
        store.unsuspend_account(aid, opts)?;
    }
    store.server_settings().remove(&record_rel(aid)?)?;
    Ok(json!({ "reverted": true, "stage": record.stage, "_accountId": aid }))
}

// ---- Source: the peer routes -------------------------------------------------------------------

fn is_uuid(v: &str) -> bool {
    uuid::Uuid::parse_str(v).is_ok_and(|u| u.hyphenated().to_string() == v)
}

/// `POST /api/server/nodes/peer/live/<user>/<freeze|cutover|revert>` from linked node `from`.
pub(crate) async fn peer(
    state: &AppState,
    caller: &CallerContext,
    from: &Value,
    rest: &str,
    method: &Method,
    body: &Value,
) -> Api<Value> {
    let mut parts = rest.split('/');
    let (Some("live"), Some(username), Some(step), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err(ApiError::unchanged(
            ErrorCode::NotFound,
            "unknown node peer route",
        ));
    };
    if !["freeze", "cutover", "revert"].contains(&step)
        || xpanel_core::validation::validate_username(username).is_err()
    {
        return Err(ApiError::unchanged(
            ErrorCode::NotFound,
            "unknown node peer route",
        ));
    }
    if method != Method::POST {
        return Err(ApiError::unchanged(
            ErrorCode::NotFound,
            "unknown node peer route",
        ));
    }
    let keys: &[&str] = if step == "cutover" {
        &["session", "ipv4"]
    } else {
        &["session"]
    };
    crate::server_nodes::exact(body, keys, &[]).map_err(api)?;
    let session = body["session"]
        .as_str()
        .filter(|s| is_uuid(s))
        .ok_or_else(|| api(refuse(ErrorCode::Validation, "a session is required", None)))?;
    let ipv4 = match step {
        "cutover" => Some(
            body["ipv4"]
                .as_str()
                .and_then(|ip| ip.parse::<std::net::Ipv4Addr>().ok())
                .filter(|ip| !ip.is_unspecified() && !ip.is_loopback() && !ip.is_broadcast())
                .map(|ip| ip.to_string())
                .ok_or_else(|| {
                    api(refuse(
                        ErrorCode::Validation,
                        "the destination address is required",
                        None,
                    ))
                })?,
        ),
        _ => None,
    };
    let acc = state
        .store
        .get_account(username)
        .map_err(api)?
        .filter(|a| a.status != AccountStatus::Terminating)
        .ok_or_else(|| {
            api(refuse(
                ErrorCode::NotFound,
                "account not found",
                Some("account_not_found"),
            ))
        })?;
    let hostname = from["hostname"].as_str().unwrap_or_default().to_owned();
    let params = json!({
        "accountId": acc.id, "session": session, "node": from["id"], "hostname": hostname, "ipv4": ipv4,
    });
    let mut out = state
        .store_mutate(caller, &format!("transfers.live.{step}"), params)
        .await?;
    if let Some(o) = out.as_object_mut() {
        o.remove("_accountId");
    }
    if step == "freeze" {
        // Mail Postfix accepted before the freeze would land after the final sync read the
        // mailboxes, and be lost.
        let domains: Vec<String> = state
            .store
            .list_domains(Some(&acc.id))
            .map_err(api)?
            .into_iter()
            .map(|d| d.name)
            .collect();
        let queue = state
            .forward_agent_json(
                Some(caller),
                Method::POST,
                "/host/mail/queue/drain",
                Some(json!({ "domains": domains })),
            )
            .await?;
        if queue["drained"] != json!(true) {
            return Err(api(XpanelError::with_detail(
                ErrorCode::PreconditionFailed,
                "mail for this account is still queued here",
                BTreeMap::from([
                    ("stateChanged".to_owned(), json!(true)),
                    ("reason".to_owned(), json!("live_mail_queued")),
                    ("remaining".to_owned(), queue["remaining"].clone()),
                ]),
            )));
        }
    }
    let action = match step {
        "freeze" => "transfer.live.frozen",
        "cutover" => "transfer.live.cutover",
        _ => "transfer.live.reverted",
    };
    if step != "revert" || out["reverted"] == json!(true) {
        crate::server_nodes::audit(
            state,
            Some(caller),
            action,
            format!("account:{username}"),
            json!({ "session": session, "node": hostname, "ipv4": ipv4, "zones": out.get("zones") }),
            true,
        )
        .await;
    }
    Ok(out)
}

// ---- Destination -------------------------------------------------------------------------------

/// The linked node a live session's source address names: a live move needs the pinned channel
/// and the link token, never only the transfer credential.
pub(crate) fn source_node(store: &StateStore, url: &str) -> Result<Value> {
    let parsed = url::Url::parse(url)
        .map_err(|_| refuse(ErrorCode::Validation, "invalid source url", None))?;
    let host = parsed
        .host_str()
        .unwrap_or_default()
        .trim_matches(['[', ']']);
    let port = parsed.port_or_known_default().unwrap_or(443);
    crate::server_nodes::nodes(store)?
        .into_iter()
        .find(|n| n["hostname"] == host && n["port"] == port)
        .ok_or_else(|| {
            refuse(
                ErrorCode::PreconditionFailed,
                "a live transfer needs a linked server as its source; link it under Linked Server Nodes first",
                Some("node_not_linked"),
            )
        })
}

/// One source step of a live transfer, over the node's pinned channel under its link token.
pub(crate) async fn step(
    state: &AppState,
    node: &Value,
    username: &str,
    step: &str,
    body: Value,
) -> Api<Value> {
    let reply = crate::server_nodes::call_node(
        state,
        node,
        "POST",
        &format!("/api/server/nodes/peer/live/{username}/{step}"),
        Some(body),
    )
    .await?;
    if !confirmed(step, &reply) {
        return Err(unconfirmed_step());
    }
    Ok(reply)
}

fn unconfirmed_step() -> ApiError {
    ApiError::with_detail(
        ErrorCode::PreconditionFailed,
        "the source did not confirm the live transfer step; review both servers",
        BTreeMap::from([
            ("stateChanged".to_owned(), json!(true)),
            ("reason".to_owned(), json!("live_step_unconfirmed")),
        ]),
    )
}

// An acknowledged transport is not proof of the requested state. In particular,
// a missing source record returns HTTP 200 with reverted=false.
fn confirmed(step: &str, reply: &Value) -> bool {
    match step {
        "freeze" => reply["frozen"] == true && reply["repeated"] == false,
        "cutover" => {
            reply["cutover"] == true && reply["repeated"] == false && reply["zones"].is_u64()
        }
        "revert" => {
            reply["reverted"] == true
                && matches!(reply["stage"].as_str(), Some("frozen" | "cutover"))
        }
        _ => false,
    }
}

/// Edge settings of the copy saved after `cutover_at` (kept on the destination after reversal), or
/// None when one cannot be read.
fn edge_after(store: &StateStore, aid: &str, cutover_at: &str) -> Option<Vec<&'static str>> {
    let cut = crate::session::parse_iso_ms(cutover_at)?;
    let mut changed = Vec::new();
    for (name, setting) in [
        ("cache", AccountSetting::EdgeCache),
        // IP Blocker entries, redirects, error pages and MIME types share one record.
        ("webExtras", AccountSetting::WebExtras),
        ("proxyRules", AccountSetting::EdgeProxyRules),
    ] {
        let Some(saved) = store.read_account_setting::<Value>(aid, setting).ok()? else {
            continue;
        };
        let at = saved["updatedAt"]
            .as_str()
            .and_then(crate::session::parse_iso_ms)?;
        if at > cut {
            changed.push(name);
        }
    }
    changed.sort_unstable();
    Some(changed)
}

/// What reverting the cutover of `account` would drop here, observed now: the mail and files the
/// copy's home gained, its databases (their changes cannot be measured cheaply), the zones whose
/// serial moved and the edge settings saved since. A category this server cannot read is
/// `unknown`, never zero. `digest` binds a confirmation to exactly this observation.
async fn observe_impact(
    state: &AppState,
    caller: &CallerContext,
    account: &str,
    result: &Value,
) -> Api<(Value, xpanel_state::StoredAccount)> {
    let live = &result["live"];
    let cutover_at = live["cutoverAt"].as_str().ok_or_else(|| {
        api(refuse(
            ErrorCode::NotFound,
            format!(
                "{} was not moved live; only a live transfer's cutover can be reverted",
                account.chars().take(32).collect::<String>()
            ),
            None,
        ))
    })?;
    if !live["revertedAt"].is_null() {
        return Err(api(refuse(
            ErrorCode::Conflict,
            "this cutover has already been reverted",
            None,
        )));
    }
    let target = result["createdAccountId"]
        .as_str()
        .map(|id| state.store.get_account_by_id(id))
        .transpose()
        .map_err(api)?
        .flatten()
        .ok_or_else(|| {
            api(refuse(
                ErrorCode::PreconditionFailed,
                "the transferred account is no longer here",
                None,
            ))
        })?;
    let since = crate::session::parse_iso_ms(cutover_at)
        .map(|ms| ms / 1000)
        .unwrap_or(0);
    let home = crate::transfer_runs::host_task(
        state,
        caller,
        json!({ "kind": "home-changes", "username": target.username, "since": since }),
    )
    .await
    .ok()
    .map(|(_, r)| r)
    .filter(|r| r["files"].is_u64() && r["mail"].is_array());
    let snap = state.store.read_snapshot().map_err(api)?;
    let zones: Vec<&DnsZoneState> = snap
        .zones
        .iter()
        .filter(|z| z.account_id.as_deref() == Some(target.id.as_str()))
        .collect();
    let zone_impact = live["zoneSerials"].as_object().map(|serials| {
        let changed = zones
            .iter()
            .filter(|z| serials.get(&z.name).and_then(Value::as_u64) != Some(u64::from(z.serial)))
            .count()
            + serials
                .keys()
                .filter(|n| !zones.iter().any(|z| &&z.name == n))
                .count();
        json!({ "changed": changed, "total": zones.len() })
    });
    let observed = json!({
        "account": account,
        "destination": target.username,
        "destinationId": target.id,
        "cutoverAt": cutover_at,
        "mail": home.as_ref().map_or(json!("unknown"), |h| h["mail"].clone()),
        "files": home.as_ref().map_or(json!("unknown"), |h| h["files"].clone()),
        "databases": {
            "onCopy": snap.databases.iter().filter(|d| d.account_id == target.id).count(),
            "changes": "unknown",
        },
        "zones": zone_impact.unwrap_or(json!("unknown")),
        "edgeNotCarriedBack": edge_after(&state.store, &target.id, cutover_at).map_or(json!("unknown"), |e| json!(e)),
    });
    let mut impact = observed.clone();
    impact["digest"] = json!(hex::encode(Sha256::digest(observed.to_string().as_bytes())));
    Ok((impact, target))
}

/// Confirm the impact, release the source, then retain the destination in account trash.
/// Any ambiguous step leaves the persistent recovery guard in place.
pub(crate) async fn revert_cutover(
    state: &AppState,
    caller: &CallerContext,
    id: &str,
    body: &Value,
) -> Api<Value> {
    if !caller.is_root() || !caller.in_person() {
        return Err(crate::routes::ApiError::unchanged(
            ErrorCode::Forbidden,
            "a direct root session is required",
        ));
    }
    let confirm = body["action"] == "revert";
    let optional: &[&str] = if confirm { &["confirmation"] } else { &[] };
    crate::server_nodes::exact(body, &["action", "account"], optional).map_err(api)?;
    let account = body["account"].as_str().ok_or_else(|| {
        api(refuse(
            ErrorCode::Validation,
            "an account is required",
            None,
        ))
    })?;
    if confirm
        && !body["confirmation"].as_str().is_some_and(|c| {
            c.len() == 64 && c.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        })
    {
        return Err(api(refuse(
            ErrorCode::PreconditionFailed,
            "preview the effects of reverting and confirm that preview first",
            Some("revert_preview_required"),
        )));
    }
    let session = crate::transfer_sessions::get(&state.store, id).map_err(api)?;
    if crate::transfer_runs::is_running(id) {
        return Err(api(refuse(
            ErrorCode::Conflict,
            "the transfer is running; wait for it to finish",
            None,
        )));
    }
    let result = session.results.get(account).cloned().unwrap_or(Value::Null);
    if result["recoveryRequired"] == true {
        return Err(api(refuse(
            ErrorCode::Conflict,
            "review the live transfer on both servers before making any more changes",
            Some("live_step_unconfirmed"),
        )));
    }
    let (impact, target) = observe_impact(state, caller, account, &result).await?;
    if !confirm {
        return Ok(json!({ "preview": impact }));
    }
    if body["confirmation"] != impact["digest"] {
        let mut e = refuse(
            ErrorCode::Conflict,
            "the destination changed since the preview; preview it again",
            Some("revert_preview_stale"),
        );
        e.detail.insert("preview".to_owned(), impact);
        return Err(api(e));
    }
    let node = source_node(&state.store, &session.auth.url).map_err(api)?;
    let mut pending = result.clone();
    pending["recoveryRequired"] = json!(true);
    crate::transfer_runs::save_result(&state.store, id, account, &result, pending.clone())
        .map_err(api)?;
    let reply = step(state, &node, account, "revert", json!({ "session": id })).await;
    if !reply.is_ok_and(|r| r["stage"] == "cutover") {
        return Err(unconfirmed_step());
    }
    let revision = state.store.authority().map_err(api)?.revision;
    crate::routes::xwhm::change_account_trash(
        state,
        caller,
        serde_json::Map::from_iter([
            ("action".into(), json!("trash")),
            ("accountId".into(), json!(target.id)),
            ("confirmUsername".into(), json!(target.username)),
            ("expectedRevision".into(), json!(revision)),
        ]),
    )
    .await?;
    let reverted_at = xpanel_state::now_iso_utc();
    let mut live = result["live"].clone();
    if let Some(o) = live.as_object_mut() {
        o.remove("zoneSerials");
        o.insert("revertedAt".to_owned(), json!(reverted_at));
        o.insert("retained".to_owned(), impact.clone());
    }
    crate::server_nodes::audit(
        state,
        Some(caller),
        "transfer.account.live_reverted",
        format!("account:{}", target.username),
        json!({ "accountId": target.id, "retained": true, "previewDigest": impact["digest"] }),
        true,
    )
    .await;
    let mut finished = result;
    finished["live"] = live;
    crate::transfer_runs::save_result(&state.store, id, account, &pending, finished).map_err(api)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn live_transfer_steps_require_positive_evidence_before_advancing_or_removing_a_copy() {
        for reply in [Value::Null, json!({"ok":true}), json!({"reverted":false})] {
            for step in ["freeze", "cutover", "revert"] {
                assert!(!confirmed(step, &reply));
            }
        }
        assert!(!confirmed("revert", &json!({"reverted":true})));
        assert!(!confirmed(
            "cutover",
            &json!({"cutover":true,"repeated":false})
        ));
        assert!(!confirmed(
            "cutover",
            &json!({"cutover":true,"repeated":true,"zones":1})
        ));
        assert!(confirmed(
            "revert",
            &json!({"reverted":true,"stage":"frozen"})
        ));
        assert!(confirmed(
            "revert",
            &json!({"reverted":true,"stage":"cutover"})
        ));
    }

    fn record(name: &str, kind: DnsRecordType, content: &str) -> DnsRecord {
        DnsRecord {
            id: uuid::Uuid::new_v4().to_string(),
            zone: "alice.example.test".to_owned(),
            name: name.to_owned(),
            r#type: kind,
            ttl: 14400,
            content: content.to_owned(),
            priority: None,
        }
    }

    #[test]
    fn only_a_records_at_the_source_address_move_with_a_short_ttl() {
        let records = [
            record("@", DnsRecordType::A, "203.0.113.5"),
            record("@", DnsRecordType::Txt, "203.0.113.5"),
            record("elsewhere", DnsRecordType::A, "198.51.100.9"),
        ];
        let moved = moved_zone_records(&records, "203.0.113.5", "192.0.2.10");
        let seen: Vec<(&str, u32)> = moved.iter().map(|r| (r.content.as_str(), r.ttl)).collect();
        assert_eq!(
            seen,
            [
                ("192.0.2.10", CUTOVER_TTL),
                ("203.0.113.5", 14400),
                ("198.51.100.9", 14400)
            ]
        );
    }

    #[test]
    fn a_serial_always_grows_and_takes_the_date_form() {
        assert_eq!(next_serial(5, "2026-12-17T06:00:00.000Z"), 2026121701);
        assert_eq!(
            next_serial(2026121701, "2026-12-17T06:00:00.000Z"),
            2026121702
        );
        assert_eq!(
            next_serial(4_000_000_000, "2026-12-17T06:00:00.000Z"),
            4_000_000_001
        );
    }

    #[test]
    fn the_state_digest_ignores_the_account_record_and_sees_any_other_change() {
        let bundle =
            json!({ "account": { "ipv4": "1.2.3.4" }, "plan": {}, "domains": [], "cron": [] });
        let mut moved = bundle.clone();
        moved["account"]["ipv4"] = json!("5.6.7.8");
        assert_eq!(state_digest(&bundle), state_digest(&moved));
        let mut cron = bundle.clone();
        cron["cron"] = json!([{ "schedule": "@daily" }]);
        assert_ne!(state_digest(&bundle), state_digest(&cron));
    }

    #[test]
    fn an_unknown_account_is_not_frozen_and_a_damaged_record_needs_inspection() {
        const AID: &str = "44444444-4444-4444-8444-444444444444";
        let dir = crate::test_dir::TestDir::new("xpanel-live");
        let store = StateStore::new(xpanel_state::StateStoreConfig {
            root: dir.to_path_buf(),
            state_gid: None,
        });
        let opts = MutationOptions::default();
        let params = json!({ "accountId": AID, "session": uuid::Uuid::new_v4().to_string(),
                             "node": "node_x", "hostname": "dest.example.test" });
        assert_eq!(
            freeze(&store, &params, &opts).unwrap_err().code,
            ErrorCode::NotFound
        );
        assert!(read_record(&store, AID).unwrap().is_none());
        assert!(!dir.join(xpanel_state::paths::ACCOUNTS_DIR).exists());
        store
            .server_settings()
            .write_json(
                &format!("live-transfers/{AID}.json"),
                &json!({ "version": 2 }),
            )
            .unwrap();
        assert_eq!(
            read_record(&store, AID).unwrap_err().detail["reason"],
            json!("live_record_invalid")
        );
        assert!(moved_rel(&store, "../x").is_err());
    }
}
