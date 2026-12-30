//! The panel's own configuration: files somebody changed outside the panel, configurations the
//! services refuse, and changed files of the installed release, which only an update brings back.

use std::path::Path;
use std::sync::Arc;

use serde_json::{Value, json};
use xpanel_core::Result;

use super::{Found, NAMES, Need, Outcome, Step, failed, make_kept};
use crate::host_call::HostCall;
use crate::host_ops::{host_configuration_health, repair_configuration_target};
use crate::routes::AgentAppState;

pub(super) async fn look(state: &Arc<AgentAppState>) -> Result<Found> {
    let health =
        host_configuration_health(&state.executor, &state.store, &state.reconciler).await?;
    let mut steps = Vec::new();
    for target in health["targets"].as_array().into_iter().flatten() {
        let path = target["path"].as_str().unwrap_or_default();
        steps.push(Step {
            can: health["canRepair"] == true,
            facts: json!({ "reason": target["reason"] }),
            ..Step::new("config-file", path, Need::Soon)
        });
    }
    let tests = health["tests"].as_array().into_iter().flatten();
    for test in tests.filter(|t| t["state"] == "failed") {
        steps.push(Step {
            can: false,
            chosen: false,
            ..Step::new(
                "config-test",
                test["name"].as_str().unwrap_or_default(),
                Need::Now,
            )
        });
    }
    let release = crate::nightly::view(HostCall::internal(state.clone())).await?;
    let names = |key: &str| {
        let all = release[key].as_array().into_iter().flatten();
        all.filter_map(Value::as_str).map(str::to_owned)
    };
    let changed: Vec<String> = names("modified").chain(names("missing")).collect();
    if !changed.is_empty() {
        steps.push(Step {
            can: false,
            chosen: false,
            count: Some(changed.len() as u64),
            names: changed.into_iter().take(NAMES).collect(),
            ..Step::new("release-files", "", Need::Soon)
        });
    }
    let facts = json!({ "files": health["managedFiles"], "releaseChecked": release["at"] });
    Ok(Found::new(steps, facts))
}

/// Writes one configuration file back; what it held stays for a while.
pub(super) async fn act(state: &Arc<AgentAppState>, step: &Step, id: &str) -> Result<Outcome> {
    let health =
        host_configuration_health(&state.executor, &state.store, &state.reconciler).await?;
    let targets = health["targets"].as_array().into_iter().flatten();
    let path = step.what.as_str();
    if !targets.into_iter().any(|t| t["path"] == path) {
        // An apply since the check wrote it already.
        return Ok(Outcome::default());
    }
    if Path::new(path).is_file() {
        let folder = make_kept(id)?.display().to_string();
        let argv = ["/usr/bin/cp", "--preserve=all", "--", path, &folder].map(str::to_owned);
        let copied = state.executor.run_command(&argv).await?;
        if !copied.ok {
            return Err(failed("keep_failed", copied.stderr.trim()));
        }
    }
    let body = json!({
        "target": path,
        "expectedGenerationId": health["generation"]["id"],
        "expectedGenerationChecksum": health["generation"]["checksum"],
    });
    repair_configuration_target(&state.executor, &state.store, &state.reconciler, &body)
        .await
        .map_err(|e| failed("config_not_written", &e.message))?;
    Ok(Outcome::default())
}
