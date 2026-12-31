//! Services that should run and do not. Each belongs to the area whose customers miss it.

use std::sync::Arc;

use serde_json::json;
use xpanel_core::Result;

use super::{Area, Need, Outcome, Step, failed};
use crate::routes::AgentAppState;
use crate::server_health::{held_ports, stopped_services};

const SYSTEMCTL: &str = "/usr/bin/systemctl";

fn area_of(service: &str) -> Area {
    match service {
        "mariadb" | "postgresql" => Area::Databases,
        "nginx" | "apache" => Area::Sites,
        "postfix" | "dovecot" | "opendkim" => Area::Mail,
        "pdns" => Area::Dns,
        _ => Area::Panel,
    }
}

/// The stopped services of an area. One whose port another program holds cannot simply start.
pub(super) async fn steps(state: &AgentAppState, area: Area) -> Result<Vec<Step>> {
    let services = crate::host_info::read_services(&state.executor).await?;
    let stopped = stopped_services(&state.executor, &services).await;
    let mut rows = services.rows;
    rows.retain(|r| area_of(&r.id) == area);
    let held = held_ports(&state.executor, &rows, &stopped).await;
    let down = rows
        .iter()
        .filter(|r| r.state == "failed" || stopped.contains(&r.id));
    let step = |row: &crate::host_info::HostServiceStatus| {
        let holder = held.get(&row.id);
        let kind = if holder.is_some() {
            "service-port"
        } else {
            "service-start"
        };
        Step {
            can: holder.is_none(),
            facts: json!({ "unit": row.unit, "holder": holder }),
            ..Step::new(kind, &row.label, Need::Now)
        }
    };
    Ok(down.map(step).collect())
}

/// Runs `systemctl` for a unit and says whether the unit runs afterwards.
pub(super) async fn started(state: &AgentAppState, verb: &str, unit: &str) -> Result<()> {
    let systemctl = |verb: &str| {
        let argv = [SYSTEMCTL, verb, "--", unit].map(str::to_owned);
        async move { state.executor.run_command(&argv).await }
    };
    // A unit that failed too often in a short time refuses to start before this.
    let _ = systemctl("reset-failed").await;
    let done = systemctl(verb).await?;
    if done.ok && systemctl("is-active").await?.ok {
        return Ok(());
    }
    Err(failed("service_stays_down", done.stderr.trim()))
}

pub(super) async fn start(state: &Arc<AgentAppState>, step: &Step) -> Result<Outcome> {
    started(state, "start", step.fact("unit")).await?;
    Ok(Outcome::default())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_service_belongs_to_those_who_miss_it() {
        assert_eq!(area_of("mariadb"), Area::Databases);
        assert_eq!(area_of("dovecot"), Area::Mail);
        assert_eq!(area_of("pdns"), Area::Dns);
        assert_eq!(area_of("ssh"), Area::Panel);
    }
}
