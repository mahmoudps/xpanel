//! xWHM Domain Forwarding: root saves a 301 for a domain no account hosts. Each forward takes
//! the next free IPv4 pool address; the agent renders one nginx server per forward and issues
//! its certificate on request (`POST /host/domain-forwards/certificate`).

use std::collections::BTreeSet;

use axum::http::Method;
use serde_json::{Value, json};
use xpanel_core::{ErrorCode, XpanelError};
use xpanel_state::domain_forwards::{
    DOMAIN_FORWARDS_FILE, DOMAIN_FORWARDS_MAX, DomainForward, parse_forwards, validate_forward_url,
};
use xpanel_state::validate::{panel_config_revision, validate_domain_name};
use xpanel_state::{IpOwnerKind, IpRole, MutationOptions, StateStore, now_iso_utc};

use crate::AppState;
use crate::domain_ops::{Preimage, apply_or_restore, audit, blocking};
use crate::routes::{ApiError, CallerContext};

fn rel() -> String {
    format!("server/{DOMAIN_FORWARDS_FILE}")
}

fn unchanged(code: ErrorCode, message: &str, reason: Option<&str>) -> XpanelError {
    let mut e = XpanelError::new(code, message);
    e.detail.insert("stateChanged".into(), json!(false));
    if let Some(r) = reason {
        e.detail.insert("reason".into(), json!(r));
    }
    e
}

/// The saved list and its revision.
pub(crate) fn read(store: &StateStore) -> xpanel_core::Result<(Vec<DomainForward>, String)> {
    let raw = store.read_json_value(&rel())?;
    let rev = panel_config_revision("domain-forwards", raw.as_ref().unwrap_or(&Value::Null));
    Ok((parse_forwards(raw.as_ref())?, rev))
}

/// `GET /api/server/domain-forwards`.
pub(crate) fn list_view(store: &StateStore) -> xpanel_core::Result<Value> {
    let (forwards, revision) = read(store)?;
    Ok(json!({ "revision": revision, "forwards": forwards }))
}

fn expected(body: &Value) -> Result<String, ApiError> {
    body["expectedRevision"]
        .as_str()
        .map(str::to_owned)
        .ok_or_else(|| ApiError::unchanged(ErrorCode::Validation, "expectedRevision is required"))
}

fn check_revision(current: &str, expected: &str) -> xpanel_core::Result<()> {
    if current == expected {
        Ok(())
    } else {
        Err(unchanged(
            ErrorCode::Conflict,
            "domain forwards changed; reload and retry",
            None,
        ))
    }
}

/// The next IPv4 pool address nothing uses: never the primary, a reserved, releasing, mail or
/// assigned address, nor one an account, domain or another forward already uses.
fn next_forwarder_ip(store: &StateStore, list: &[DomainForward]) -> xpanel_core::Result<String> {
    let mut used: BTreeSet<String> = list.iter().map(|f| f.ip.clone()).collect();
    for a in store.list_stored_accounts(None)? {
        used.insert(a.ipv4);
        used.extend(a.ipv6);
        used.extend(a.extra_ips.unwrap_or_default());
    }
    for d in store.list_domains(None)? {
        used.extend(d.ipv4);
        used.extend(d.ipv6);
    }
    store
        .get_ip_pool()?
        .into_iter()
        .find(|e| {
            e.version == 4
                && !e.is_primary
                && e.reserved != Some(true)
                && e.releasing.is_none()
                && e.role != IpRole::Mail
                && e.owner_kind == IpOwnerKind::Root
                && !used.contains(&e.address)
        })
        .map(|e| e.address)
        .ok_or_else(|| {
            unchanged(
                ErrorCode::PreconditionFailed,
                "no free address is left in the IP pool for a domain forward",
                Some("NO_FREE_IP"),
            )
        })
}

fn save(store: &StateStore, next: &[DomainForward]) -> xpanel_core::Result<Preimage> {
    let pre = Preimage::capture(store, &[rel()])?;
    store.write_json(
        &rel(),
        &json!({ "forwards": next }),
        0o640,
        &MutationOptions::default(),
    )?;
    Ok(pre)
}

/// `POST /api/server/domain-forwards`: `{ domain, url, expectedRevision }`.
pub(crate) async fn create(
    state: &AppState,
    caller: &CallerContext,
    body: Value,
) -> Result<Value, ApiError> {
    let mut keys: Vec<&str> = body
        .as_object()
        .map(|o| o.keys().map(String::as_str).collect())
        .unwrap_or_default();
    keys.sort_unstable();
    if keys != ["domain", "expectedRevision", "url"] {
        return Err(ApiError::unchanged(
            ErrorCode::Validation,
            "exactly domain, url and expectedRevision are required",
        ));
    }
    let expected = expected(&body)?;
    let domain = validate_domain_name(body["domain"].as_str().unwrap_or_default())
        .map_err(ApiError::from_xpanel)?;
    let url = validate_forward_url(body["url"].as_str().unwrap_or_default())
        .map_err(ApiError::from_xpanel)?;
    let store = state.store.clone();
    let name = domain.clone();
    let (forward, pre) = blocking(move || {
        let (list, rev) = read(&store)?;
        check_revision(&rev, &expected)?;
        if store.get_domain(&name)?.is_some() {
            return Err(unchanged(
                ErrorCode::Conflict,
                "this domain is hosted on an account of this server",
                Some("forward_domain_hosted"),
            ));
        }
        if list.iter().any(|f| f.domain == name) {
            return Err(unchanged(
                ErrorCode::Conflict,
                "this domain already has a forward",
                Some("forward_exists"),
            ));
        }
        if list.len() >= DOMAIN_FORWARDS_MAX {
            return Err(unchanged(
                ErrorCode::Validation,
                "at most 256 domain forwards are saved",
                None,
            ));
        }
        let forward = DomainForward {
            domain: name,
            url,
            ip: next_forwarder_ip(&store, &list)?,
            created_at: now_iso_utc(),
        };
        let mut next = list;
        next.push(forward.clone());
        Ok((forward, save(&store, &next)?))
    })
    .await?;
    apply_or_restore(state, caller, None, pre).await?;
    audit(
        state,
        caller,
        "server.domain_forward.created",
        format!("domain:{domain}"),
        json!({ "ip": forward.ip }),
    )
    .await;
    let store = state.store.clone();
    let mut out = blocking(move || list_view(&store)).await?;
    out["forward"] = json!(forward);
    out["reconcile"] = json!("applied");
    Ok(out)
}

/// `DELETE /api/server/domain-forwards/{domain}`: `{ expectedRevision }`.
pub(crate) async fn delete(
    state: &AppState,
    caller: &CallerContext,
    domain: &str,
    body: Value,
) -> Result<Value, ApiError> {
    let expected = expected(&body)?;
    let store = state.store.clone();
    let name = domain.to_owned();
    let pre = blocking(move || {
        let (list, rev) = read(&store)?;
        let next: Vec<DomainForward> = list.iter().filter(|f| f.domain != name).cloned().collect();
        if next.len() == list.len() {
            return Err(unchanged(
                ErrorCode::NotFound,
                "no forward exists for that domain",
                None,
            ));
        }
        check_revision(&rev, &expected)?;
        save(&store, &next)
    })
    .await?;
    apply_or_restore(state, caller, None, pre).await?;
    audit(
        state,
        caller,
        "server.domain_forward.removed",
        format!("domain:{domain}"),
        json!({}),
    )
    .await;
    let store = state.store.clone();
    let mut out = blocking(move || list_view(&store)).await?;
    out["reconcile"] = json!("applied");
    Ok(out)
}

/// `POST /api/server/domain-forwards/{domain}/certificate`: the agent issues the certificate,
/// records it without an account and applies the HTTPS server; its refusal reaches the caller.
pub(crate) async fn certificate(
    state: &AppState,
    caller: &CallerContext,
    domain: &str,
) -> Result<Value, ApiError> {
    let store = state.store.clone();
    let name = domain.to_owned();
    blocking(move || {
        let (list, _) = read(&store)?;
        if list.iter().any(|f| f.domain == name) {
            Ok(())
        } else {
            Err(unchanged(
                ErrorCode::NotFound,
                "no forward exists for that domain",
                None,
            ))
        }
    })
    .await?;
    let reply = state
        .forward_agent_json(
            Some(caller),
            Method::POST,
            "/host/domain-forwards/certificate",
            Some(json!({ "domain": domain })),
        )
        .await?;
    let not_after = reply["certificate"]["notAfter"]
        .as_str()
        .ok_or_else(|| {
            let mut e = ApiError::unchanged(
                ErrorCode::ServiceUnavailable,
                "the certificate outcome could not be verified",
            );
            e.detail.insert("stateChanged".into(), json!(true));
            e.detail.insert("verificationRequired".into(), json!(true));
            e
        })?
        .to_owned();
    audit(
        state,
        caller,
        "server.domain_forward.certificate",
        format!("domain:{domain}"),
        json!({ "notAfter": not_after }),
    )
    .await;
    Ok(json!({ "domain": domain, "notAfter": not_after, "reconcile": "applied" }))
}
