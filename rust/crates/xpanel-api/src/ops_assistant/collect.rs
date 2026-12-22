use super::{Endpoint, Summary};
use crate::{AgentClient, session::parse_iso_ms};
use axum::http::Method;
use std::{fs::File, io::Read};
use xpanel_core::AuditOutcome;
use xpanel_db::{
    Db,
    repos::{
        audit::{AuditQuery, list_audit},
        metrics::{HostMetricsObservation, MetricsScope, list_metrics_history},
    },
};

/// What the host's own HTTPS request to each panel listener found; unknown when it could not ask.
pub(super) async fn listeners(state: &crate::AppState, principal: &str) -> [Endpoint; 3] {
    let mut seen = state
        .agent
        .call_json(Method::GET, "/host/ops/https", Some(principal), None)
        .await
        .unwrap_or_default();
    ["xpanel", "xwhm", "xmail"]
        .map(|id| serde_json::from_value(seen[id].take()).unwrap_or_default())
}

/// Everything the panel reads about itself; its listeners are asked apart ([`listeners`]).
pub(super) async fn collect(state: &crate::AppState) -> Summary {
    let db = state.db.clone();
    let agent = state.agent.clone();
    let (sample, backup_at, agent_listening) = tokio::task::spawn_blocking(move || {
        (
            db.as_deref().and_then(latest_sample),
            db.as_deref().and_then(last_backup),
            listening(&agent),
        )
    })
    .await
    .unwrap_or_default();
    let (disk_percent, memory_percent) = sample
        .as_ref()
        .map(|(_, obs)| usage(obs))
        .unwrap_or_default();
    Summary {
        measured_at: time::OffsetDateTime::now_utc().unix_timestamp(),
        resources_at: sample.map(|(at, _)| at),
        disk_percent,
        memory_percent,
        api_responding: Some(true),
        agent_listening,
        backup_at,
        ..Summary::default()
    }
}

fn latest_sample(db: &Db) -> Option<(i64, HostMetricsObservation)> {
    let row = list_metrics_history(db, MetricsScope::Host, None, None, Some(1), None)
        .ok()?
        .pop()?;
    Some((
        parse_iso_ms(&row.at)?.div_euclid(1000),
        row.host_observation?,
    ))
}

fn last_backup(db: &Db) -> Option<i64> {
    let query = AuditQuery {
        action: Some("backups.run.completed".into()),
        target: Some("host:backups".into()),
        outcome: Some(AuditOutcome::Ok),
        limit: Some(1),
        ..AuditQuery::default()
    };
    Some(parse_iso_ms(&list_audit(db, &query).ok()?.pop()?.at)?.div_euclid(1000))
}

fn usage(obs: &HostMetricsObservation) -> (Option<u8>, Option<u8>) {
    let percent = |used: u64, total: u64| {
        (total > 0 && used <= total)
            .then(|| ((u128::from(used) * 100 + u128::from(total / 2)) / u128::from(total)) as u8)
    };
    // Same root filesystem denominator as the server health check, excluding reserved blocks.
    let disk = obs
        .disk_used_bytes
        .zip(obs.disk_available_bytes)
        .and_then(|(used, available)| percent(used, used.checked_add(available)?));
    let memory = obs
        .memory_total_bytes
        .zip(obs.memory_available_bytes)
        .and_then(|(total, available)| percent(total.checked_sub(available)?, total));
    (disk, memory)
}

fn listening(agent: &AgentClient) -> Option<bool> {
    const LIMIT: u64 = 1024 * 1024;
    if agent.assert_socket_path().is_err() {
        return std::fs::symlink_metadata(&agent.socket_path)
            .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
            .then_some(false);
    }
    let mut table = String::new();
    File::open("/proc/net/unix")
        .ok()?
        .take(LIMIT + 1)
        .read_to_string(&mut table)
        .ok()?;
    if table.len() > LIMIT as usize {
        return None;
    }
    listener_in(&table, agent.socket_path.to_str()?)
}

fn listener_in(table: &str, path: &str) -> Option<bool> {
    let mut lines = table.lines();
    if !table.ends_with('\n')
        || !lines.next()?.split_ascii_whitespace().eq([
            "Num", "RefCount", "Protocol", "Flags", "Type", "St", "Inode", "Path",
        ])
    {
        return None;
    }
    for row in lines {
        let mut fields = row.split_ascii_whitespace();
        let flags = u32::from_str_radix(fields.nth(3)?, 16).ok()?;
        let stream = fields.next()? == "0001";
        let unconnected = fields.next()? == "01";
        fields.next()?;
        // A connected stream can retain the same pathname. Only SO_ACCEPTCON marks a listener.
        if stream
            && unconnected
            && flags & 0x10000 != 0
            && row
                .strip_suffix(path)
                .and_then(|s| s.strip_suffix(' '))
                .is_some_and(|s| s.split_ascii_whitespace().count() == 7)
        {
            return Some(true);
        }
    }
    Some(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn usage_keeps_missing_and_invalid_measurements_unknown() {
        let mut obs = HostMetricsObservation {
            disk_total_bytes: Some(120),
            disk_used_bytes: Some(80),
            disk_available_bytes: Some(20),
            memory_total_bytes: Some(8),
            memory_available_bytes: Some(3),
            ..Default::default()
        };
        assert_eq!(usage(&obs), (Some(80), Some(63)));
        obs.disk_available_bytes = None;
        obs.memory_available_bytes = Some(9);
        assert_eq!(usage(&obs), (None, None));
    }

    #[test]
    fn only_a_listening_stream_at_the_exact_path_counts() {
        let header = "Num RefCount Protocol Flags Type St Inode Path\n";
        let rows = format!(
            "{header}0: 2 0 00000000 0001 03 10 /run/test.sock\n0: 2 0 00010000 0001 01 11 /run/test.sock.other\n"
        );
        assert_eq!(listener_in(&rows, "/run/test.sock"), Some(false));
        assert_eq!(listener_in(&rows, "/run/test.sock.other"), Some(true));
        assert_eq!(listener_in(rows.trim_end(), "/run/test.sock"), None);
        assert_eq!(listener_in("", "/run/test.sock"), None);
    }
}
