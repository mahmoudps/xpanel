//! Cumulative protocol counts. Keep individual failures visible and never retain peer data.
use crate::executor::LinuxHostExecutor;
use std::time::Duration;
use xpanel_db::repos::metrics::TrafficCounters;

pub(super) async fn counters(executor: &LinuxHostExecutor) -> TrafficCounters {
    let (snmp, snmp6, nginx) = tokio::join!(
        executor.read_file("/proc/net/snmp"),
        executor.read_file("/proc/net/snmp6"),
        tokio::time::timeout(Duration::from_secs(2), crate::web_status::nginx_status()),
    );
    let mut sample = protocols(
        snmp.ok().flatten().as_deref().unwrap_or_default(),
        snmp6.ok().flatten().as_deref().unwrap_or_default(),
    );
    sample.web = nginx.ok().flatten().and_then(|v| v["requests"].as_u64());
    sample
}

fn protocols(snmp: &str, snmp6: &str) -> TrafficCounters {
    // Linux exposes TCP totals across both families and separate ICMP and UDP totals.
    let counter = |protocol: &str, field: &str| -> Option<u64> {
        let mut lines = snmp.lines().filter_map(|line| line.strip_prefix(protocol));
        let names = lines.next()?.split_ascii_whitespace();
        let values = lines.next()?.split_ascii_whitespace();
        if lines.next().is_some() || names.clone().count() != values.clone().count() {
            return None;
        }
        let mut found = names.zip(values).filter(|(name, _)| *name == field);
        let value = found.next()?.1.parse().ok()?;
        found.next().is_none().then_some(value)
    };
    let both = |protocol: &str, field: &str, ipv6: &str| -> Option<u64> {
        let mut matches = snmp6
            .lines()
            .map(str::split_ascii_whitespace)
            .filter(|words| words.clone().next() == Some(ipv6));
        let mut row = matches.next()?;
        let value = row.nth(1)?.parse().ok()?;
        if row.next().is_some() || matches.next().is_some() {
            return None;
        }
        counter(protocol, field)?.checked_add(value)
    };
    TrafficCounters {
        echo: both("Icmp:", "InEchos", "Icmp6InEchos"),
        tcp: counter("Tcp:", "PassiveOpens"),
        udp: both("Udp:", "InDatagrams", "Udp6InDatagrams"),
        web: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uses_exact_ingress_counters_and_does_not_infer_missing_families() {
        let v4 = "Icmp: InEchos InEchoReps\nIcmp: 100 200\nTcp: ActiveOpens PassiveOpens\nTcp: 31 90\nUdp: InDatagrams NoPorts\nUdp: 74 40\n";
        let v6 = "Icmp6InEchos 11\nIcmp6InEchoReplies 32\nUdp6InDatagrams 12\n";
        let sample = protocols(v4, v6);
        assert_eq!(sample.echo, Some(111));
        assert_eq!(sample.tcp, Some(90));
        assert_eq!(sample.udp, Some(86));
        assert_eq!(sample.web, None);
        assert_eq!(protocols(v4, "").echo, None);
        assert_eq!(protocols(v4, "").udp, None);
        assert_eq!(protocols(&v4.replace("31 90", "31"), v6).tcp, None);
        assert_eq!(protocols(v4, &v6.repeat(2)).echo, None);
        assert_eq!(
            protocols(v4, &v6.replace("11", &u64::MAX.to_string())).echo,
            None
        );
    }
}
