//! Whether a secondary name server has the zones of this server: it compares the SOA serial the
//! peer answers for each zone with the one this server publishes.

use std::collections::{BTreeMap, BTreeSet};
use std::net::IpAddr;
use std::sync::Arc;

use axum::Router;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use xpanel_core::{ErrorCode, Result};

use crate::dns_cluster::serial_behind;
use crate::dns_host::{at_most, dig_argv, parse_dig};
use crate::executor::CommandResult;
use crate::host_call::{self as call, HostCall, refused, saved};
use crate::ports::now_iso_millis_utc;
use crate::routes::AgentAppState;

const FILE: &str = "security-tools/dns-cluster.json";
const ZONES_MAX: usize = 200;

/// The part of the saved secondary servers that the comparison reads.
#[derive(Default, Deserialize)]
struct Peers {
    peers: Vec<Peer>,
}

#[derive(Serialize, Deserialize)]
struct Peer {
    name: String,
    address: IpAddr,
}

pub(crate) fn routes() -> Router<Arc<AgentAppState>> {
    Router::new().route("/host/security-tools/dns-cluster/verify", call::get(verify))
}

fn zones(op: &HostCall) -> Result<Vec<String>> {
    let names = op.state.store.list_dns_zones(None)?;
    let names: BTreeSet<String> = names.into_iter().map(|z| z.name).collect();
    Ok(names.into_iter().collect())
}

/// The SOA serial a server answers for a zone, or why there is none.
async fn soa(op: &HostCall, server: Option<IpAddr>, zone: &str) -> (Option<u32>, &'static str) {
    let mut ask = dig_argv(zone, "SOA");
    if let (Some(server), Some(at)) = (server, ask.get_mut(1)) {
        *at = format!("@{server}");
    }
    match op.state.executor.run_command(&ask).await {
        Ok(done) => read_soa(&done),
        Err(_) => (None, "unreachable"),
    }
}

fn read_soa(done: &CommandResult) -> (Option<u32>, &'static str) {
    let (state, answers) = parse_dig(done, "SOA");
    let serial = answers.first().and_then(|words| words.get(2)?.parse().ok());
    let state = match state {
        "answered" if serial.is_some() => "answered",
        "no-data" | "nxdomain" | "servfail" => "not_served",
        "refused" => "refused",
        _ => "unreachable",
    };
    (serial, state)
}

fn compare(mine: Option<u32>, theirs: (Option<u32>, &'static str)) -> &'static str {
    match (mine, theirs) {
        (None, _) => "local_unavailable",
        (_, (None, why)) => why,
        (Some(a), (Some(b), _)) if a == b => "in_sync",
        (Some(a), (Some(b), _)) if serial_behind(b, a) => "behind",
        _ => "ahead",
    }
}

async fn verify(op: HostCall) -> Result<Value> {
    let all: Peers = saved(&op.state, FILE)?.unwrap_or_default();
    let asked = op.query.get("peer").map(String::as_str).unwrap_or("");
    let peer = all.peers.iter().find(|p| p.name == asked).ok_or_else(|| {
        refused(
            ErrorCode::NotFound,
            "entry_unknown",
            "this entry no longer exists",
        )
    })?;
    let mut names = zones(&op)?;
    let truncated = names.len() > ZONES_MAX;
    names.truncate(ZONES_MAX);
    let checks = names.iter().map(|zone| {
        let op = &op;
        async move {
            let (mine, theirs) =
                tokio::join!(soa(op, None, zone), soa(op, Some(peer.address), zone));
            let state = compare(mine.0, theirs);
            json!({
                "zone": zone, "localSerial": mine.0, "peerSerial": theirs.0, "state": state,
            })
        }
    });
    let rows = at_most(checks.collect()).await;
    let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
    for row in &rows {
        *counts
            .entry(row["state"].as_str().unwrap_or(""))
            .or_default() += 1;
    }
    Ok(json!({
        "peer": peer,
        "counts": counts,
        "zones": rows,
        "truncated": truncated,
        "observedAt": now_iso_millis_utc(),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_peer_is_compared_by_serial() {
        assert_eq!(compare(Some(5), (Some(5), "answered")), "in_sync");
        assert_eq!(compare(Some(5), (Some(4), "answered")), "behind");
        assert_eq!(compare(Some(5), (Some(6), "answered")), "ahead");
        assert_eq!(compare(Some(5), (None, "refused")), "refused");
        assert_eq!(compare(None, (Some(5), "answered")), "local_unavailable");
    }
}
