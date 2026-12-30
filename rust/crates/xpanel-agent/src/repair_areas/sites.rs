//! Websites that do not answer on this server, PHP pools without their socket, and certificates
//! that end soon.

use std::sync::Arc;
use std::time::Duration;

use futures::StreamExt;
use serde_json::json;
use xpanel_core::{AccountStatus, Result};

use super::{Found, Need, Outcome, Step, failed, services};
use crate::ports::{AccountRecord, DomainRecord, StateSnapshot};
use crate::routes::AgentAppState;
use crate::{autossl, site_cleaner, site_health};

/// Websites asked at one time.
const AT_ONCE: usize = 8;

/// Every website that should answer, with its account.
fn websites(snapshot: &StateSnapshot) -> Vec<(&AccountRecord, &DomainRecord)> {
    let active = |d: &&DomainRecord| !d.suspended;
    let account = |d: &DomainRecord| {
        let owner = |a: &&AccountRecord| {
            a.account.id == d.account_id && a.account.status == AccountStatus::Active
        };
        snapshot.accounts.iter().find(owner)
    };
    let all = snapshot.domains.iter().filter(active);
    all.filter_map(|d| Some((account(d)?, d))).collect()
}

/// Whether a website answers this, or nothing, is a fault of the website.
fn is_silent(answer: Option<u16>) -> bool {
    answer.is_none_or(|status| status >= 500)
}

async fn silent(
    snapshot: &StateSnapshot,
    acc: &AccountRecord,
    domain: &DomainRecord,
) -> Option<Step> {
    site_health::port(snapshot, acc, domain)?;
    let mut answer = site_health::answer(snapshot, acc, domain).await;
    if is_silent(answer) {
        // A pool that was asleep, or a service that restarts.
        tokio::time::sleep(Duration::from_secs(3)).await;
        answer = site_health::answer(snapshot, acc, domain).await;
    }
    is_silent(answer).then(|| Step {
        can: false,
        chosen: false,
        facts: json!({ "status": answer, "account": acc.account.username }),
        ..Step::new("site-silent", &domain.name, Need::Now)
    })
}

fn certificate(snapshot: &StateSnapshot, domain: &DomainRecord, now_ms: i64) -> Option<Step> {
    let seen = site_health::certificate_check(domain, domain, snapshot, now_ms);
    let need = match seen["cause"].as_str() {
        Some("expired") => Need::Now,
        Some("expiring") => Need::Soon,
        _ => return None,
    };
    let detail = &seen["detail"];
    let ours = detail["source"] == "acme";
    Some(Step {
        // One that somebody brought is replaced only when asked for.
        chosen: ours,
        can: !domain.name.starts_with("*."),
        facts: json!({ "daysLeft": detail["daysLeft"], "account": domain.account_id }),
        ..Step::new("certificate", &domain.name, need)
    })
}

pub(super) async fn look(state: &AgentAppState) -> Result<Found> {
    let snapshot = site_cleaner::snapshot(state)?;
    let waiting = state.reconciler.waiting.get().pools;
    let pools = crate::host_watch::pools_without_socket(state, &waiting).await;
    let mut steps: Vec<Step> = pools
        .iter()
        .map(|(user, version)| Step {
            facts: json!({ "user": user, "version": version }),
            ..Step::new("php-pool", format!("{user} PHP {version}"), Need::Now)
        })
        .collect();
    let all = websites(&snapshot);
    let asks: Vec<_> = all
        .iter()
        .map(|(acc, domain)| silent(&snapshot, acc, domain))
        .collect();
    let asked: Vec<Option<Step>> = futures::stream::iter(asks)
        .buffered(AT_ONCE)
        .collect()
        .await;
    steps.extend(asked.into_iter().flatten());
    let now_ms = crate::host_watch::now_ms();
    let ending = all
        .iter()
        .filter_map(|(_, d)| certificate(&snapshot, d, now_ms));
    steps.extend(ending);
    let facts = json!({ "sites": all.len(), "certificates": snapshot.certificates.len() });
    Ok(Found::new(steps, facts))
}

pub(super) async fn act(state: &Arc<AgentAppState>, step: &Step) -> Result<Outcome> {
    if step.kind == "php-pool" {
        let paths = xpanel_os::web_backend::fpm_paths(step.fact("user"), step.fact("version"))?;
        services::started(state, "restart", &paths.unit).await?;
        if !std::path::Path::new(&paths.socket).exists() {
            return Err(failed("service_stays_down", &paths.unit));
        }
        return Ok(Outcome::default());
    }
    let request = autossl::prepare_issue(state, step.fact("account"), &step.what, None)?;
    let issued = autossl::issue(state, request).await;
    issued.map_err(|e| match e.detail.get("reason") {
        Some(_) => e,
        None => failed("certificate_refused", &e.message),
    })?;
    Ok(Outcome::default())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_website_that_says_no_still_answers() {
        assert!(is_silent(None) && is_silent(Some(502)));
        assert!(!is_silent(Some(200)) && !is_silent(Some(403)) && !is_silent(Some(301)));
    }
}
