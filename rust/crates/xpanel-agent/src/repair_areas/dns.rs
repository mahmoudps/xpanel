//! DNS of this server: zones its own name server does not answer for, and records whose target no
//! longer exists. A target counts as gone only when the name servers of the world say so twice:
//! a zone kept here may be answered for somewhere else, with records this server never saw.

use std::collections::BTreeSet;
use std::sync::Arc;

use futures::StreamExt;
use serde_json::{Value, json};
use xpanel_core::Result;

use super::{Found, Need, Outcome, Step, Undo, failed};
use crate::autossl::open_store;
use crate::dns_host::{self, SavedZone, bare};
use crate::ports::{DnsZoneRecord, StateSnapshot};
use crate::routes::AgentAppState;

/// Names asked for at one time.
const AT_ONCE: usize = 8;

const SILENT: &str = "zone-silent";
const GONE: &str = "record-gone";

/// The whole name of a record of `zone`.
fn whole(zone: &str, name: &str) -> String {
    match name {
        "@" | "" => zone.to_owned(),
        name => format!("{name}.{zone}"),
    }
}

/// The records that lead to another name: the zone, the record's place in it and the target.
fn leading(zones: &[DnsZoneRecord]) -> Vec<(&DnsZoneRecord, usize, String)> {
    let mut out = Vec::new();
    for zone in zones {
        for (at, record) in zone.records.iter().enumerate() {
            if matches!(record.record_type.as_str(), "CNAME" | "MX") {
                out.push((zone, at, bare(&record.content)));
            }
        }
    }
    out
}

/// Whether a zone of this server answers for `target`: some name of it, or a name below it.
/// `None` when no zone here holds the name.
fn held_here(zones: &[DnsZoneRecord], target: &str) -> Option<bool> {
    let inside = |z: &&DnsZoneRecord| target == z.name || target.ends_with(&format!(".{}", z.name));
    let zone = zones.iter().filter(inside).max_by_key(|z| z.name.len())?;
    let below = format!(".{target}");
    Some(zone.records.iter().any(|r| {
        let name = whole(&zone.name, &r.name);
        name == target
            || name.ends_with(&below)
            || name
                .strip_prefix('*')
                .is_some_and(|parent| target.ends_with(parent))
    }))
}

/// The names of `all` that do not exist in the world.
async fn missing(state: &AgentAppState, all: BTreeSet<String>) -> BTreeSet<String> {
    let ask = |name: String| async move {
        let argv = crate::network_tools::dig_argv(&name, "A");
        let answer = state.executor.run_command(&argv).await.ok()?;
        let read = crate::network_tools::parse_dig(answer.code, &answer.stdout, "A");
        (read["status"] == "nxdomain").then_some(name)
    };
    let asked: Vec<_> = all.into_iter().map(ask).collect();
    let found: Vec<Option<String>> = futures::stream::iter(asked)
        .buffer_unordered(AT_ONCE)
        .collect()
        .await;
    found.into_iter().flatten().collect()
}

/// The records of the saved zones that lead nowhere.
async fn gone(state: &AgentAppState, snapshot: &StateSnapshot) -> Vec<Step> {
    let all = leading(&snapshot.zones);
    let targets: BTreeSet<&String> = all.iter().map(|(.., target)| target).collect();
    let asked = targets.into_iter().filter(|target| {
        held_here(&snapshot.zones, target) != Some(true) && dns_host::is_host(target)
    });
    let once = missing(state, asked.cloned().collect()).await;
    let twice = missing(state, once).await;
    let step = |(zone, at, target): (&DnsZoneRecord, usize, String)| {
        let record = &zone.records[at];
        let what = format!(
            "{} {} {target}",
            whole(&zone.name, &record.name),
            record.record_type
        );
        Step {
            // Mail of a name whose only server is gone has nowhere else to go.
            chosen: record.record_type == "CNAME",
            can: record.id.is_some(),
            undo: true,
            facts: json!({ "zone": zone.name, "record": record }),
            ..Step::new(GONE, what, Need::Soon)
        }
    };
    let gone = all
        .into_iter()
        .filter(|(.., target)| twice.contains(target));
    gone.map(step).collect()
}

/// The zones of which this server's own name server says nothing, or something old.
async fn silent(state: &AgentAppState, zones: &[SavedZone]) -> Result<Vec<Step>> {
    let folder = crate::compiler::ZONE_DIR;
    let mut steps = Vec::new();
    let (mut page, mut pages) = (1, 1);
    while page <= pages {
        let asked = page.to_string();
        let seen =
            dns_host::compare_zones(state.executor.as_ref(), zones, Some(&asked), folder).await?;
        pages = seen["pages"].as_u64().unwrap_or(1);
        let old = |row: &&Value| {
            let drift = row["drift"].as_array().into_iter().flatten();
            let said: Vec<&str> = drift.filter_map(Value::as_str).collect();
            said.iter()
                .any(|d| matches!(*d, "not-answered" | "serial-differs-from-file"))
                && !said.contains(&"file-not-parsed")
        };
        let rows = seen["zones"].as_array().into_iter().flatten().filter(old);
        steps.extend(rows.filter_map(|r| Some(Step::new(SILENT, r["zone"].as_str()?, Need::Now))));
        page += 1;
    }
    Ok(steps)
}

pub(super) async fn look(state: &AgentAppState, down: bool) -> Result<Found> {
    let snapshot = crate::site_cleaner::snapshot(state)?;
    let zones = dns_host::saved_zones(&snapshot.zones);
    let records: usize = snapshot.zones.iter().map(|z| z.records.len()).sum();
    let facts = json!({ "zones": zones.len(), "records": records });
    let installed = std::path::Path::new("/usr/bin/pdns_control").exists();
    let mut steps = Vec::new();
    if !down && installed && !zones.is_empty() {
        steps = silent(state, &zones).await?;
    }
    steps.extend(gone(state, &snapshot).await);
    Ok(Found::new(steps, facts))
}

pub(super) async fn act(state: &Arc<AgentAppState>, step: &Step, actor: &str) -> Result<Outcome> {
    if step.kind == SILENT {
        let argv = dns_host::bind_reload_argv(&step.what);
        let done = state.executor.run_command(&argv).await?;
        let snapshot = crate::site_cleaner::snapshot(state)?;
        let mut zones = dns_host::saved_zones(&snapshot.zones);
        zones.retain(|z| z.name == step.what);
        return match silent(state, &zones).await?.is_empty() {
            true => Ok(Outcome::default()),
            false => Err(failed("zone_stays_silent", done.stderr.trim())),
        };
    }
    let record = &step.facts["record"];
    let target = bare(record["content"].as_str().unwrap_or_default());
    let snapshot = crate::site_cleaner::snapshot(state)?;
    if held_here(&snapshot.zones, &target) == Some(true)
        || missing(state, BTreeSet::from([target])).await.is_empty()
    {
        return Err(failed("target_is_back", &step.what));
    }
    let (zone, id) = (step.fact("zone"), record["id"].as_str().unwrap_or_default());
    open_store(state).delete_dns_record(zone, id, &Default::default())?;
    if let Err(e) = apply(state, actor).await {
        // What did not reach the name server does not stay removed in the settings.
        if let Err(lost) = add(state, zone, record) {
            tracing::error!(zone, %record, error = %lost.message, "removed record not added again");
        }
        return Err(e);
    }
    Ok(Outcome {
        undo: Some(Undo::Record {
            zone: zone.to_owned(),
            record: record.clone(),
        }),
        ..Outcome::default()
    })
}

async fn apply(state: &AgentAppState, actor: &str) -> Result<()> {
    let scope = crate::ports::LiveEventScope::default();
    state
        .reconciler
        .reconcile_async(false, actor, scope)
        .await?;
    Ok(())
}

fn add(state: &AgentAppState, zone: &str, record: &Value) -> Result<()> {
    let text = |key: &str| record[key].as_str().unwrap_or_default();
    let kind = serde_json::from_value(record["type"].clone());
    open_store(state).add_dns_record(
        zone,
        text("name"),
        kind.map_err(|e| failed("undo_failed", &e.to_string()))?,
        record["ttl"].as_u64().map_or(3600, |n| n as u32),
        text("content"),
        record["priority"].as_u64().map(|n| n as u16),
        &Default::default(),
    )?;
    Ok(())
}

pub(super) async fn put_back(state: &AgentAppState, zone: &str, record: &Value) -> Result<()> {
    add(state, zone, record)?;
    apply(state, "admin").await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn zone(name: &str, records: &[(&str, &str, &str)]) -> DnsZoneRecord {
        let records: Vec<Value> = records
            .iter()
            .map(|(name, kind, content)| json!({ "name": name, "type": kind, "content": content }))
            .collect();
        serde_json::from_value(json!({ "id": "z", "name": name, "records": records })).unwrap()
    }

    #[test]
    fn a_target_on_this_server_is_read_from_its_own_zones() {
        let zones = [
            zone(
                "cedar.example",
                &[
                    ("@", "A", "192.0.2.1"),
                    ("a.b", "A", "192.0.2.1"),
                    ("*.apps", "A", "192.0.2.1"),
                ],
            ),
            zone("shop.cedar.example", &[("@", "A", "192.0.2.1")]),
        ];
        let held = |name| held_here(&zones, name);
        assert_eq!(held("cedar.example"), Some(true));
        assert_eq!(held("old.cedar.example"), Some(false));
        // A name between two others exists although it has no record of its own.
        assert_eq!(held("b.cedar.example"), Some(true));
        assert_eq!(held("x.apps.cedar.example"), Some(true));
        // The zone below answers for its own names.
        assert_eq!(held("www.shop.cedar.example"), Some(false));
        assert_eq!(held("elsewhere.example"), None);
    }

    #[test]
    fn only_records_that_lead_to_a_name_are_asked_for() {
        let zones = [zone(
            "cedar.example",
            &[
                ("@", "A", "192.0.2.1"),
                ("www", "CNAME", "Cedar.example."),
                ("@", "MX", "mail.cedar.example"),
                ("@", "TXT", "v=spf1 -all"),
            ],
        )];
        let targets: Vec<String> = leading(&zones).into_iter().map(|(.., t)| t).collect();
        assert_eq!(targets, ["cedar.example", "mail.cedar.example"]);
        assert_eq!(whole("cedar.example", "@"), "cedar.example");
        assert_eq!(whole("cedar.example", "www"), "www.cedar.example");
    }
}
