//! What a reseller may give its accounts: the limits it may leave off a plan, and, for a total it
//! may oversell, the real use of its accounts that the total is held to.

use serde_json::{Value, json};
use xpanel_core::{
    ErrorCode, Limit, PlanCaps, ResourceLimits, XpanelError, authz::ResellerAcl, msgid,
};
use xpanel_state::{AccountFilter, Plan, PlanPatch, Reseller, ResellerUsage, StateStore};

use crate::measured_usage::{self, BANDWIDTH_PATH, QUOTA_PATH};
use crate::routes::{ApiError, CallerContext};
use crate::{AppState, body_of, merged_account_limits, opt_str_param, parse_reseller_id_or_none};

const MIB: u64 = 1024 * 1024;

/// Every limit that needs a value, by name. I/O speed is not one: a plan has no I/O limit unless
/// someone sets it, here as in cPanel.
fn limits(resources: &ResourceLimits, caps: &PlanCaps) -> [(&'static str, Limit); 14] {
    [
        (msgid("disk space"), resources.disk_mb),
        (msgid("monthly bandwidth"), resources.bandwidth_mb_month),
        (msgid("memory"), resources.memory_mb),
        (msgid("processes"), resources.max_processes),
        (msgid("CPU"), resources.cpu_percent),
        (msgid("addon domains"), caps.addon_domains),
        (msgid("alias domains"), caps.alias_domains),
        (msgid("subdomains"), caps.subdomains),
        (msgid("mailboxes"), caps.mailboxes),
        (msgid("forwarders"), caps.forwarders),
        (msgid("mailing lists"), caps.mailing_lists),
        (msgid("FTP accounts"), caps.ftp_accounts),
        (msgid("databases"), caps.databases),
        (msgid("PHP workers"), caps.php_workers),
    ]
}

/// Refuses a reseller without `allow-unlimited-plans` a limit that `after` leaves off. One that
/// `before` left off already stays as it is.
pub(crate) fn assert_limited(
    store: &StateStore,
    caller: &CallerContext,
    before: Option<&Plan>,
    (resources, caps): (&ResourceLimits, &PlanCaps),
) -> xpanel_core::Result<()> {
    let Some(id) = parse_reseller_id_or_none(Some(caller)) else {
        return Ok(());
    };
    if store
        .get_reseller(&id)?
        .is_some_and(|r| r.holds(ResellerAcl::AllowUnlimitedPlans))
    {
        return Ok(());
    }
    let kept = before.map(|plan| limits(&plan.resources, &plan.caps));
    let added = limits(resources, caps)
        .into_iter()
        .enumerate()
        .find(|(i, (_, limit))| {
            limit.is_unlimited() && !kept.is_some_and(|kept| kept[*i].1.is_unlimited())
        });
    match added {
        None => Ok(()),
        Some((_, (name, _))) => Err(XpanelError::new(
            ErrorCode::Forbidden,
            format!("your reseller privileges do not include unlimited plans: {name} has no limit"),
        )),
    }
}

/// The reseller whose totals a change draws on, and what it takes of them. A change the store
/// refuses for another reason takes nothing here.
fn taken(
    store: &StateStore,
    caller: &CallerContext,
    op: &str,
    params: &Value,
) -> xpanel_core::Result<Option<(Reseller, ResellerUsage)>> {
    let body = body_of(params);
    let saved = |id: Option<&str>| id.map_or(Ok(None), |id| store.get_plan(id));
    let (owner, usage) = if op == "plans.update" {
        let (Some(id), Ok(patch)) = (
            params["id"].as_str(),
            serde_json::from_value::<PlanPatch>(body.clone()),
        ) else {
            return Ok(None);
        };
        let Some(owner) = store.get_plan(id)?.and_then(|plan| plan.owner_id) else {
            return Ok(None);
        };
        let usage = store.plan_growth(&owner, &store.patched_plan(id, &patch)?)?;
        (Some(owner), usage)
    } else if op == "accounts.create" {
        let Some(plan) = saved(body["planId"].as_str())? else {
            return Ok(None);
        };
        let owner =
            opt_str_param(body, "ownerId").or_else(|| parse_reseller_id_or_none(Some(caller)));
        (owner, ResellerUsage::of_new_account(&plan))
    } else {
        let Some(account) = params["accountId"]
            .as_str()
            .map_or(Ok(None), |id| store.get_account_by_id(id))?
        else {
            return Ok(None);
        };
        let plan_id = opt_str_param(body, "planId").filter(|_| op == "accounts.update");
        let Some(plan) = saved(Some(plan_id.as_deref().unwrap_or(&account.plan_id)))? else {
            return Ok(None);
        };
        let owner = if op == "accounts.owner" {
            opt_str_param(body, "ownerId")
        } else {
            account.owner_id.clone()
        };
        let own = (op == "accounts.limits")
            .then(|| merged_account_limits(&account, body))
            .transpose()?
            .map(Option::unwrap_or_default);
        let usage = store.account_growth(&account, owner.as_deref(), &plan, own.as_ref())?;
        (owner, usage)
    };
    Ok(match owner {
        Some(id) => store.get_reseller(&id)?.map(|reseller| (reseller, usage)),
        None => None,
    })
}

/// Refuses a change that takes more of a total its reseller may oversell once the accounts really
/// use all of it. The store holds the other totals to what is allocated.
pub(crate) async fn assert_real_use(
    state: &AppState,
    caller: &CallerContext,
    op: &str,
    params: &Value,
) -> Result<(), ApiError> {
    if !matches!(
        op,
        "accounts.create"
            | "accounts.update"
            | "accounts.owner"
            | "accounts.limits"
            | "plans.update"
    ) {
        return Ok(());
    }
    let (store, caller, op, params) = (
        state.store.clone(),
        caller.clone(),
        op.to_owned(),
        params.clone(),
    );
    let failed = |_| ApiError::unchanged(ErrorCode::ServiceUnavailable, "account lookup failed");
    let due = tokio::task::spawn_blocking(move || {
        let Some((reseller, taken)) = taken(&store, &caller, &op, &params)? else {
            return Ok(None);
        };
        let may_oversell = reseller.may_oversell();
        let due: Vec<(&str, &str, u64)> = [
            (
                "disk",
                "disk",
                may_oversell.disk,
                reseller.total_disk_mb,
                taken.disk_mb,
            ),
            (
                "traffic",
                "bandwidth",
                may_oversell.bandwidth,
                reseller.total_bandwidth_mb,
                taken.bandwidth_mb,
            ),
        ]
        .into_iter()
        .filter_map(|(key, what, oversold, total, taken)| match total {
            Limit::Bounded(total) if oversold && taken != Limit::Bounded(0) => {
                Some((key, what, total))
            }
            _ => None,
        })
        .collect();
        if due.is_empty() {
            return Ok(None);
        }
        let owner = Some(reseller.id.clone());
        let accounts = store.list_stored_accounts(Some(&AccountFilter {
            owner_id: Some(owner.clone()),
            ..Default::default()
        }))?;
        let owned: Vec<_> = accounts
            .into_iter()
            .map(|a| (owner.clone(), a.username))
            .collect();
        Ok::<_, XpanelError>(Some((reseller.id, owned, due)))
    })
    .await
    .map_err(failed)?
    .map_err(ApiError::from_xpanel)?;
    let Some((id, owned, due)) = due else {
        return Ok(());
    };
    let read = |path| state.forward_agent_json(None, axum::http::Method::GET, path, None);
    let (quota, traffic) = tokio::join!(read(QUOTA_PATH), read(BANDWIDTH_PATH));
    let used = measured_usage::per_reseller(
        std::slice::from_ref(&id),
        &owned,
        measured_usage::read_quota(quota.as_ref().ok()).as_ref(),
        measured_usage::read_traffic(traffic.as_ref().ok()).as_ref(),
    );
    for (key, what, total) in due {
        let Some(bytes) = used[&id][key]["bytes"].as_u64() else {
            return Err(ApiError::unchanged(
                ErrorCode::ServiceUnavailable,
                format!(
                    "the real {what} use of the reseller's accounts could not be read, so its total cannot be checked"
                ),
            ));
        };
        if bytes / MIB >= total {
            return Err(ApiError::unchanged(
                ErrorCode::LimitExceeded,
                format!(
                    "the reseller's accounts really use {} MB of its {what} total of {total} MB",
                    bytes / MIB
                ),
            ));
        }
    }
    Ok(())
}

/// The preflight of an account's creation with the real use of its owner's oversold totals.
pub(crate) async fn preflight_real_use(
    state: &AppState,
    caller: &CallerContext,
    query: &str,
    preflight: &mut Value,
) {
    if preflight["capacity"]["status"] != "fits" {
        return;
    }
    let asked = json!({ "body": crate::parse_query_map(query) });
    if let Err(err) = assert_real_use(state, caller, "accounts.create", &asked).await {
        preflight["capacity"]["status"] = json!(if err.code == ErrorCode::LimitExceeded.as_str() {
            "exceeds"
        } else {
            "unavailable"
        });
        preflight["capacity"]["reason"] = json!(err.message);
    }
}
