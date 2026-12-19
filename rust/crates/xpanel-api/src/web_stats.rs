//! Web statistics settings (`docs/decisions/2026-11-07-web-statistics.md`): root's policy, the
//! resellers' engine locks and the owners' Metrics Editor choices, saved as one revision-bound
//! file the agent's runs read (`xpanel_os::web_stats::CONFIG_STATE`).

use serde_json::{Value, json};
use xpanel_core::{AccountStatus, DomainKind, ErrorCode, XpanelError};
use xpanel_os::web_stats::{self as ws, GENERATORS, StatsAccount, WebStatsConfig};
use xpanel_state::StateStore;

type Result<T> = xpanel_core::Result<T>;

/// The saved configuration and its revision; a file that needs review is refused, never
/// replaced by defaults.
pub(crate) fn load(store: &StateStore) -> Result<(WebStatsConfig, String)> {
    let raw = store
        .server_settings()
        .read_value_if_exists(ws::CONFIG_STATE)?;
    let config = ws::parse_config(raw.as_ref()).ok_or_else(|| {
        XpanelError::with_detail(
            ErrorCode::PreconditionFailed,
            "the saved statistics configuration requires review; statistics runs are paused",
            [("reason".to_owned(), json!("web_stats_config_review"))].into(),
        )
    })?;
    let revision = ws::revision(&config);
    Ok((config, revision))
}

fn checked(store: &StateStore, body: &Value) -> Result<WebStatsConfig> {
    let (config, revision) = load(store)?;
    if body.get("revision").and_then(Value::as_str) != Some(revision.as_str()) {
        return Err(XpanelError::new(
            ErrorCode::Conflict,
            "saved configuration changed; reload before saving",
        ));
    }
    Ok(config)
}

fn save(store: &StateStore, config: &WebStatsConfig) -> Result<String> {
    store
        .server_settings()
        .write_json(ws::CONFIG_STATE, config)?;
    let (stored, revision) = load(store)?;
    if &stored != config {
        return Err(XpanelError::new(
            ErrorCode::ServiceUnavailable,
            "the saved statistics configuration could not be verified; reload before retrying",
        ));
    }
    Ok(revision)
}

fn refused(field: &str, message: String) -> XpanelError {
    XpanelError::with_detail(
        ErrorCode::Validation,
        message,
        [("field".to_owned(), json!(field))].into(),
    )
}

/// `GET /api/server/web-stats` without the host part the route adds.
pub(crate) fn server_view(store: &StateStore) -> Result<Value> {
    let (config, revision) = load(store)?;
    Ok(json!({ "policy": config.policy, "revision": revision }))
}

/// `PUT /api/server/web-stats` `{revision, policy}`: root's whole policy.
pub(crate) fn put_policy(store: &StateStore, body: &Value) -> Result<Value> {
    if body.as_object().is_none_or(|o| o.len() != 2) {
        return Err(refused(
            "policy",
            "revision and policy are required".to_owned(),
        ));
    }
    let mut config = checked(store, body)?;
    config.policy = ws::validate_policy(&body["policy"]).map_err(|(f, m)| refused(f, m))?;
    let revision = save(store, &config)?;
    Ok(json!({ "policy": config.policy, "revision": revision }))
}

fn available(config: &WebStatsConfig) -> Vec<&'static str> {
    GENERATORS
        .into_iter()
        .filter(|g| config.policy.engines.get(*g).is_some_and(|e| e.available))
        .collect()
}

/// `GET /api/resellers/web-stats`: the reseller's locks over the engines root offers.
pub(crate) fn reseller_view(store: &StateStore, reseller_id: &str) -> Result<Value> {
    let (config, revision) = load(store)?;
    Ok(json!({
        "locks": config.reseller_locks.get(reseller_id).cloned().unwrap_or_default(),
        "revision": revision,
        "available": available(&config),
        "actions": { "save": true },
    }))
}

/// `PUT /api/resellers/web-stats` `{revision, locks}`: holds engines on or off for every account
/// the reseller owns; an empty map releases them.
pub(crate) fn put_locks(store: &StateStore, reseller_id: &str, body: &Value) -> Result<Value> {
    if body.as_object().is_none_or(|o| o.len() != 2) {
        return Err(refused(
            "locks",
            "revision and locks are required".to_owned(),
        ));
    }
    let mut config = checked(store, body)?;
    let locks = ws::validate_locks(&body["locks"]).map_err(|(f, m)| refused(f, m))?;
    if locks.is_empty() {
        config.reseller_locks.remove(reseller_id);
    } else {
        config
            .reseller_locks
            .insert(reseller_id.to_owned(), locks.clone());
    }
    let revision = save(store, &config)?;
    Ok(json!({ "locks": locks, "revision": revision }))
}

/// The account's sites: each primary, addon and subdomain name (aliases share their site).
fn sites(store: &StateStore, aid: &str) -> Result<Vec<String>> {
    let mut sites: Vec<String> = store
        .list_domains(Some(aid))?
        .into_iter()
        .filter(|d| d.kind != DomainKind::Alias)
        .map(|d| d.name)
        .collect();
    sites.sort();
    Ok(sites)
}

/// AWStats and Webalizer share the reports page. Analog has its own traffic view.
pub(crate) fn reports_available(disabled: &[String]) -> bool {
    ws::ENGINES
        .iter()
        .any(|g| !disabled.iter().any(|id| id == ws::feature_of(g)))
}

/// `PUT /api/account/web-stats` `{revision, sites}`: the Metrics Editor choice per site. An engine
/// withheld by the plan, server or reseller keeps its state.
pub(crate) fn put_choices(store: &StateStore, aid: &str, body: &Value) -> Result<Value> {
    let acc = store
        .get_account_by_id(aid)?
        .filter(|a| a.status == AccountStatus::Active)
        .ok_or_else(|| XpanelError::new(ErrorCode::NotFound, "account not found"))?;
    let requested = body
        .get("sites")
        .and_then(Value::as_object)
        .filter(|_| body.as_object().is_some_and(|o| o.len() == 2))
        .ok_or_else(|| refused("sites", "sites must map site names to engines".to_owned()))?;
    let mut config = checked(store, body)?;
    let owned = sites(store, aid)?;
    let who = StatsAccount {
        id: &acc.id,
        username: &acc.username,
        owner_id: acc.owner_id.as_deref(),
    };
    let disabled = crate::disabled_plan_features(store, &acc.plan_id)?;
    let mut open = ws::choosable(&config, &who);
    open.retain(|g| !disabled.iter().any(|id| id == ws::feature_of(g)));
    let mut chosen = config.choices.get(aid).cloned().unwrap_or_default();
    for (site, engines) in requested {
        if !owned.contains(site) {
            return Err(XpanelError::new(ErrorCode::NotFound, "site not found"));
        }
        let list: Option<Vec<&str>> = engines.as_array().and_then(|a| {
            a.iter()
                .map(|e| e.as_str().filter(|e| GENERATORS.contains(e)))
                .collect()
        });
        let Some(list) = list.filter(|l| {
            let mut d = l.clone();
            d.sort_unstable();
            d.dedup();
            d.len() == l.len()
        }) else {
            return Err(refused(
                "sites",
                "sites must map site names to engines".to_owned(),
            ));
        };
        let current = ws::selected(&config, &who, site);
        if GENERATORS
            .iter()
            .any(|g| !open.contains(g) && list.contains(g) != current.contains(g))
        {
            return Err(XpanelError::with_detail(
                ErrorCode::Forbidden,
                "this statistics engine is set by the server or reseller policy and cannot be changed here",
                [("reason".to_owned(), json!("web_stats_choice_locked"))].into(),
            ));
        }
        let kept = GENERATORS
            .iter()
            .filter(|g| list.contains(g))
            .map(|g| (*g).to_owned())
            .collect();
        chosen.insert(site.clone(), kept);
    }
    chosen.retain(|site, _| owned.contains(site));
    config.choices.insert(aid.to_owned(), chosen.clone());
    let revision = save(store, &config)?;
    Ok(json!({ "revision": revision, "sites": chosen }))
}
