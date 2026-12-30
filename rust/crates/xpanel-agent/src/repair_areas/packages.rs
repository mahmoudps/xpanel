//! Packages of the operating system: a package manager that stopped halfway, and the updates that
//! wait. The repairs and the updates are those of [`crate::repair_center`] and
//! [`crate::system_updates`] and run as host jobs with their own log. The server is never restarted.

use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};
use xpanel_core::{ErrorCode, Result};

use super::{Found, NAMES, Need, Outcome, Step, failed};
use crate::routes::AgentAppState;
use crate::{repair_center, system_updates};

/// The kind of step that runs this repair of the package manager.
const REPAIR: &str = "packages-";

/// The steps of the package manager's own diagnostics.
async fn repairs(state: &AgentAppState) -> Result<Vec<Step>> {
    let (exec, family) = (state.executor.as_ref(), state.os.family);
    let report = repair_center::diagnostics(exec, family, None).await;
    let mut steps = Vec::new();
    for row in report["diagnostics"].as_array().into_iter().flatten() {
        let repair = &row["repair"];
        let id = repair["id"].as_str().unwrap_or_default();
        if repair["available"] != true || repair["kind"] != "job" {
            continue;
        }
        let preview = repair_center::preview(exec, family, id).await?;
        let removes = strings(&preview["remove"]);
        steps.push(Step {
            // A repair that removes packages waits until somebody has read their names.
            chosen: removes.is_empty(),
            can: preview["state"] == "ready",
            count: preview["counts"]["configure"].as_u64().filter(|n| *n > 0),
            facts: json!({ "repair": id, "removals": preview["removalFingerprint"] }),
            names: removes,
            ..Step::new(&format!("{REPAIR}{id}"), "", Need::Soon)
        });
    }
    Ok(steps)
}

fn strings(list: &Value) -> Vec<String> {
    let all = list.as_array().into_iter().flatten();
    all.filter_map(Value::as_str).map(str::to_owned).collect()
}

/// The steps of the updates that wait: those that close security faults, and the others.
fn updates(plan: &Value) -> Vec<Step> {
    let names = |security: bool| -> Vec<String> {
        let rows = plan["packages"].as_array().into_iter().flatten();
        rows.filter(|p| (p["security"] == true) == security)
            .filter_map(|p| p["name"].as_str().map(str::to_owned))
            .collect()
    };
    let step = |kind: &str, need: Need, names: Vec<String>| Step {
        count: Some(names.len() as u64),
        names: names.into_iter().take(NAMES).collect(),
        ..Step::new(kind, "", need)
    };
    [
        step("updates-security", Need::Soon, names(true)),
        step("updates-other", Need::Offer, names(false)),
    ]
    .into_iter()
    .filter(|s| s.count != Some(0))
    .collect()
}

pub(super) async fn look(state: &AgentAppState) -> Result<Found> {
    let mut steps = repairs(state).await?;
    let plan = system_updates::read_plan(&state.executor, state.os.family, false).await;
    let read = plan["state"] == "read";
    if read {
        // Updates cannot be installed before the package manager works again.
        let blocked = !steps.is_empty();
        steps.extend(updates(&plan).into_iter().map(|s| Step {
            can: !blocked,
            chosen: s.chosen && !blocked,
            ..s
        }));
    }
    let facts = json!({ "updatesRead": read, "restart": plan["rebootRequired"] });
    Ok(Found::new(steps, facts))
}

/// Waits for a host job and tells its number; its log stays on the jobs page.
async fn finished(state: &AgentAppState, id: &str) -> Result<Outcome> {
    loop {
        tokio::time::sleep(Duration::from_secs(3)).await;
        let job = state.db.get_durable_job(id).await?;
        let status = job.as_ref().map_or("", |j| j.status.as_str());
        match status {
            "queued" | "running" => {}
            "succeeded" => {
                return Ok(Outcome {
                    facts: json!({ "job": id }),
                    ..Outcome::default()
                });
            }
            _ => return Err(failed("job_failed", id)),
        }
    }
}

pub(super) async fn act(state: &Arc<AgentAppState>, step: &Step, actor: &str) -> Result<Outcome> {
    let family = state.os.family;
    let job = if step.kind.starts_with(REPAIR) {
        let preview =
            repair_center::preview(state.executor.as_ref(), family, step.fact("repair")).await?;
        // The removals are those the page showed; others refuse here.
        let body = json!({ "acceptRemovals": true, "expectedRemovals": step.facts["removals"] });
        let mut plan = repair_center::plan(&preview, &body)?;
        let (executor, repair) = (state.executor.clone(), step.fact("repair").to_owned());
        plan.verify = Some(Box::new(move || {
            Box::pin(async move { repair_center::verify_after(executor.as_ref(), &repair).await })
        }));
        state.jobs.submit(plan, actor).await?.id
    } else {
        let mode = match step.kind.as_str() {
            "updates-security" => "security",
            _ => "all",
        };
        let plan = system_updates::read_plan(&state.executor, family, false).await;
        let body = json!({ "expectedRevision": plan["revision"], "mode": mode });
        let started = system_updates::apply(state, &body, actor).await;
        // Something else, such as the system's own nightly update, installed them meanwhile.
        if let Err(e) = &started
            && e.code == ErrorCode::PreconditionFailed
            && plan["state"] == "read"
            && !updates(&plan).iter().any(|s| s.kind == step.kind)
        {
            return Ok(Outcome::default());
        }
        started?["job"]["id"]
            .as_str()
            .unwrap_or_default()
            .to_owned()
    };
    finished(state, &job).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn security_updates_are_part_of_the_repair_and_others_are_offered() {
        let plan = json!({ "packages": [
            { "name": "openssl", "security": true }, { "name": "tzdata", "security": false },
            { "name": "curl", "security": true },
        ] });
        let steps = updates(&plan);
        assert_eq!(steps[0].names, ["openssl", "curl"]);
        assert!(steps[0].chosen && !steps[1].chosen);
        assert_eq!(steps[1].count, Some(1));
        assert!(updates(&json!({ "packages": [] })).is_empty());
    }
}
