//! Host-wide evidence drives bounded, per-source recommendations. A sample is
//! never an instruction to apply policy. A real session must review and confirm.
use super::{FirewallState, OffsetDateTime, SecFloodPolicy, validate_sec_flood_policy};
use crate::session::parse_iso_ms;
use serde::Serialize;
use std::collections::BTreeMap;
use xpanel_db::{
    Db,
    repos::metrics::{MetricsScope, TrafficCounters, list_metrics_history},
};

const BASELINE: usize = 12;
const RECENT: usize = 3;
const SAMPLES: usize = BASELINE + RECENT + 1;
pub(crate) const ECHO: &str = "adapt-echo";
pub(crate) const TRANSPORT: &str = "adapt-transport";
pub(crate) const WEB: &str = "adapt-web";
pub(crate) const ACTIONS: [&str; 3] = [ECHO, TRANSPORT, WEB];

#[derive(Debug, Serialize)]
struct Signal {
    state: &'static str,
    rate: Option<u32>,
    baseline: Option<u32>,
    limit: Option<u32>,
}

impl Signal {
    fn unknown(state: &'static str) -> Self {
        Self {
            state,
            rate: None,
            baseline: None,
            limit: None,
        }
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Report {
    observed_at: Option<i64>,
    samples: usize,
    echo: Signal,
    tcp: Signal,
    udp: Signal,
    web: Signal,
    pub proposals: BTreeMap<&'static str, SecFloodPolicy>,
}

type Sample = (i64, TrafficCounters);

// Work newest first. A failed collection, counter reset, clock jump or missed
// minute breaks the series for that source, never substituting zero traffic.
fn signal(
    samples: &[Sample],
    now: i64,
    field: fn(&TrafficCounters) -> Option<u64>,
    floor: u32,
    cap: u32,
) -> Signal {
    let Some((at, latest)) = samples.first() else {
        return Signal::unknown("missing");
    };
    if !(0..=90).contains(&now.saturating_sub(*at)) {
        return Signal::unknown("stale");
    }
    if field(latest).is_none() {
        return Signal::unknown("missing");
    }
    let mut rates = [0; SAMPLES - 1];
    if samples.len() != SAMPLES {
        return Signal::unknown("learning");
    }
    for (rate, pair) in rates.iter_mut().zip(samples.windows(2)) {
        let seconds = pair[0].0.saturating_sub(pair[1].0);
        let delta = field(&pair[0].1)
            .zip(field(&pair[1].1))
            .and_then(|(new, old)| new.checked_sub(old));
        let Some(count) = delta.filter(|_| (45..=75).contains(&seconds)) else {
            return Signal::unknown("learning");
        };
        let Ok(value) = u32::try_from(count.div_ceil(seconds as u64)) else {
            return Signal::unknown("missing");
        };
        *rate = value;
    }
    let (recent, history) = rates.split_at_mut(RECENT);
    history.sort_unstable();
    // The upper median resists an isolated large sample. The threshold is
    // independent of the per-source ceiling and never follows a peak upward.
    let baseline = history[BASELINE / 2];
    let threshold = (2 * cap).max(baseline.saturating_mul(4));
    let sustained = recent.iter().all(|n| *n > threshold);
    Signal {
        state: if sustained {
            "sustained"
        } else if recent[0] > threshold {
            "spike"
        } else {
            "steady"
        },
        rate: Some(recent[0]),
        baseline: Some(baseline),
        limit: sustained.then(|| baseline.saturating_mul(2).clamp(floor, cap)),
    }
}

// A signed inverse may only restore an exact forward step for its own grant.
pub(crate) fn proposal(
    policy: &SecFloodPolicy,
    action: &str,
    limits: &SecFloodPolicy,
) -> Option<SecFloodPolicy> {
    if !editable(policy) {
        return None;
    }
    let previous = policy.effective();
    let mut next = policy.clone();
    let tighter = |current: Option<u32>, suggested: Option<u32>| {
        suggested.filter(|value| current.is_none_or(|old| *value < old))
    };
    match action {
        ECHO => {
            next.ping_per_second = Some(tighter(previous.ping_per_second, limits.ping_per_second)?);
        }
        TRANSPORT => {
            if let Some(tcp) = tighter(
                previous.new_connections_per_second,
                limits.new_connections_per_second,
            ) {
                next.new_connections_per_second = Some(tcp);
            }
            if let Some(udp) = tighter(
                previous.udp_packets_per_second,
                limits.udp_packets_per_second,
            ) {
                next.udp_packets_per_second = Some(udp);
            }
        }
        WEB => {
            next.web_requests_per_second = Some(tighter(
                previous.web_requests_per_second,
                limits.web_requests_per_second,
            )?);
        }
        _ => return None,
    }
    if &next == policy {
        return None;
    }
    next.enabled = true;
    next.network_reviewed = true;
    validate_sec_flood_policy(&next).ok()
}

fn analyze(
    samples: &[Sample],
    now: i64,
    policy: &SecFloodPolicy,
    firewall: &FirewallState,
) -> Report {
    let mut report = Report {
        observed_at: samples.first().map(|(at, _)| *at),
        samples: samples.len(),
        echo: signal(samples, now, |v| v.echo, 10, 25),
        tcp: signal(samples, now, |v| v.tcp, 30, 60),
        udp: signal(samples, now, |v| v.udp, 60, 120),
        web: signal(samples, now, |v| v.web, 20, 45),
        proposals: BTreeMap::new(),
    };
    let limits = SecFloodPolicy {
        ping_per_second: report
            .echo
            .limit
            .filter(|_| firewall.enabled && !firewall.block_ping),
        new_connections_per_second: report.tcp.limit.filter(|_| firewall.enabled),
        udp_packets_per_second: report.udp.limit.filter(|_| firewall.enabled),
        web_requests_per_second: report.web.limit,
        ..Default::default()
    };
    for action in ACTIONS {
        if let Some(next) = proposal(policy, action, &limits) {
            report.proposals.insert(action, next);
        }
    }
    report
}

pub(crate) fn editable(policy: &SecFloodPolicy) -> bool {
    policy.network_reviewed == policy.enabled
        && (policy.enabled || policy == &SecFloodPolicy::default())
        && validate_sec_flood_policy(policy).is_ok()
}

pub(super) fn observe(
    db: Option<&Db>,
    policy: &SecFloodPolicy,
    firewall: &FirewallState,
) -> Report {
    // On-demand host reads can share the same history. They have no traffic
    // counters and cannot advance the scheduled baseline.
    let samples: Vec<_> = db
        .and_then(|db| {
            list_metrics_history(db, MetricsScope::Host, None, None, Some(256), None).ok()
        })
        .unwrap_or_default()
        .into_iter()
        .filter_map(|row| {
            Some((
                parse_iso_ms(&row.at)?.div_euclid(1000),
                row.host_observation?.traffic?,
            ))
        })
        .take(SAMPLES)
        .collect();
    analyze(
        &samples,
        OffsetDateTime::now_utc().unix_timestamp(),
        policy,
        firewall,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn firewall() -> FirewallState {
        serde_json::from_value(serde_json::json!({
            "rules": [], "prefixLists": [], "enabled": true, "blockPing": false,
        }))
        .unwrap()
    }

    fn history(normal: u64, high: u64, elevated: usize) -> Vec<Sample> {
        (0..SAMPLES)
            .rev()
            .map(|minute| {
                let recent = minute.saturating_sub(SAMPLES - 1 - elevated);
                let n = 60 * (normal * (minute - recent) as u64 + high * recent as u64);
                (
                    60 * minute as i64,
                    TrafficCounters {
                        echo: Some(n),
                        tcp: Some(n),
                        udp: Some(n),
                        web: Some(n),
                    },
                )
            })
            .collect()
    }

    #[test]
    fn only_a_sustained_rise_can_propose_an_independent_bounded_rate() {
        let saved = SecFloodPolicy::default();
        for n in 0..3 {
            let report = analyze(&history(12, 1000, n), 900, &saved, &firewall());
            assert!(report.proposals.is_empty());
            assert_eq!(report.echo.state, if n == 0 { "steady" } else { "spike" });
        }
        let report = analyze(&history(12, 1000, 3), 900, &saved, &firewall());
        assert_eq!(report.echo.baseline, Some(12));
        assert_eq!(report.echo.rate, Some(1000));
        assert_eq!(report.echo.state, "sustained");
        let echo = &report.proposals["adapt-echo"];
        assert_eq!(echo.ping_per_second, Some(24));
        assert!(!echo.adaptive && echo.enabled && echo.network_reviewed);
        assert!(echo.new_connections_per_second.is_none());
        let transport = &report.proposals["adapt-transport"];
        assert_eq!(transport.new_connections_per_second, Some(30));
        assert_eq!(transport.udp_packets_per_second, Some(60));
        assert_eq!(transport.ping_per_second, None);
        let busy = analyze(&history(80, 1000, 3), 900, &saved, &firewall());
        assert_eq!(busy.web.limit, Some(45));
        assert_eq!(busy.tcp.limit, Some(60));
        assert_eq!(busy.udp.limit, Some(120));
        assert_eq!(busy.echo.limit, Some(25));
        assert!(
            analyze(&history(300, 1000, 3), 900, &saved, &firewall())
                .proposals
                .is_empty()
        );
    }

    #[test]
    fn missing_stale_reset_or_incomplete_series_are_never_actionable() {
        let inspect = |samples: &[Sample], now| {
            analyze(samples, now, &SecFloodPolicy::default(), &firewall())
        };
        let mut samples = history(12, 1000, 3);
        assert_eq!(inspect(&[], 900).web.state, "missing");
        assert_eq!(inspect(&samples[..15], 900).tcp.state, "learning");
        for t in [899, 991] {
            let report = inspect(&samples, t);
            assert_eq!(report.web.state, "stale");
            assert!(report.proposals.is_empty());
        }
        samples[0].1.web = None;
        samples[1].1.tcp = Some(0);
        samples[4].1.echo = None;
        let report = inspect(&samples, 900);
        assert_eq!(report.web.state, "missing");
        assert_eq!(report.tcp.state, "learning");
        assert_eq!(report.echo.state, "learning");
        assert_eq!(report.proposals.len(), 1);
        assert_eq!(
            report.proposals["adapt-transport"].new_connections_per_second,
            None
        );
        samples[1].0 -= 50;
        assert!(inspect(&samples, 900).proposals.is_empty());
    }

    #[test]
    fn recommendations_keep_manual_caps_and_dormant_settings_intact() {
        let samples = history(4, 1000, 3);
        let mut p = SecFloodPolicy {
            enabled: true,
            network_reviewed: true,
            adaptive: true,
            ping_per_second: Some(3),
            udp_packets_per_second: Some(5),
            new_connections_burst: Some(0),
            web_request_burst: Some(0),
            web_requests_per_second: Some(12),
            ..Default::default()
        };
        let report = analyze(&samples, 900, &p, &firewall());
        assert_eq!(report.proposals.len(), 1);
        assert_eq!(
            report.proposals["adapt-transport"],
            SecFloodPolicy {
                new_connections_per_second: Some(30),
                ..p.clone()
            }
        );
        p.network_reviewed = false;
        assert!(analyze(&samples, 900, &p, &firewall()).proposals.is_empty());
        p.enabled = false;
        assert!(analyze(&samples, 900, &p, &firewall()).proposals.is_empty());
        let mut fw = firewall();
        fw.block_ping = true;
        let empty = SecFloodPolicy::default();
        assert!(
            !analyze(&samples, 900, &empty, &fw)
                .proposals
                .contains_key("adapt-echo")
        );
        fw.enabled = false;
        let report = analyze(&samples, 900, &empty, &fw);
        assert_eq!(report.proposals.len(), 1);
        assert_eq!(
            report.proposals["adapt-web"].web_requests_per_second,
            Some(20)
        );
    }
}
