//! What a zone of this server needs at the DNS provider that answers for its names: who answers
//! now, and each record of the zone beside that answer.

use std::net::IpAddr;
use std::time::{Duration, Instant};

use serde::Serialize;
use xpanel_core::{ErrorCode, Result};
use xpanel_os::types::{ZoneRecord, ZoneRecordType};

use crate::acme_dns::{ZoneHost, authority, dig, reachable};
use crate::cloudflare;
use crate::compiler::ZONE_DIR;
use crate::dns_host::{at_most, bare, parse_dig};
use crate::error::xpanel_err;
use crate::network_tools::txt_text;

/// How many names are compared, and for how long: the page waits for the answer.
const COMPARED: usize = 200;
const COMPARE_WITHIN: Duration = Duration::from_secs(15);

/// Names that country registries sell under, such as `com.ps`: no provider of a domain answers for them.
const SOLD_UNDER: [&str; 10] = [
    "ac", "co", "com", "edu", "gov", "mil", "net", "or", "org", "sch",
];

/// The networks Cloudflare answers from in place of a server behind its proxy (cloudflare.com/ips).
const PROXY_NETWORKS: [&str; 22] = [
    "173.245.48.0/20",
    "103.21.244.0/22",
    "103.22.200.0/22",
    "103.31.4.0/22",
    "141.101.64.0/18",
    "108.162.192.0/18",
    "190.93.240.0/20",
    "188.114.96.0/20",
    "197.234.240.0/22",
    "198.41.128.0/17",
    "162.158.0.0/15",
    "104.16.0.0/13",
    "104.24.0.0/14",
    "172.64.0.0/13",
    "131.0.72.0/22",
    "2400:cb00::/32",
    "2606:4700::/32",
    "2803:f800::/32",
    "2405:b500::/32",
    "2405:8100::/32",
    "2a06:98c0::/29",
    "2c0f:f248::/32",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
enum State {
    Same,
    Missing,
    Differs,
    /// The address of a proxy answers; the one behind it cannot be seen.
    Proxied,
    Unchecked,
}

/// When a record that is not there can be put there.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
enum When {
    /// It changes nothing that works today.
    Now,
    /// It moves the website or the mail to this server.
    Move,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
struct Content {
    priority: Option<u16>,
    content: String,
}

/// The records of one name and type, or a single text: texts of one name stand on their own.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
struct Set {
    name: String,
    #[serde(rename = "type")]
    kind: &'static str,
    records: Vec<Content>,
    state: State,
    when: Option<When>,
    /// What the provider answers now.
    published: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ProviderRecords {
    zone: String,
    /// The domain its provider keeps the records under; none when nobody answers for the zone.
    provider_zone: Option<String>,
    name_servers: Vec<String>,
    /// Whether another server answers for the zone; none when that could not be told.
    elsewhere: Option<bool>,
    /// Whether the zone is connected to a Cloudflare account of this server.
    connected: bool,
    records: Vec<Set>,
}

/// The name servers the internet is sent to for `zone`, with the domain they are named for.
async fn delegation(host: &impl ZoneHost, zone: &str) -> Option<(String, Vec<String>)> {
    let mut above = Some(zone);
    while let Some(name) = above.filter(|name| name.contains('.')) {
        if let Some((first, country)) = name.split_once('.')
            && country.len() == 2
            && SOLD_UNDER.contains(&first)
        {
            return None;
        }
        let (state, answers) = parse_dig(&host.run(dig(None, name, "NS")).await, "NS");
        match state {
            "answered" => {
                let servers = answers.iter().filter_map(|a| a.first()).map(|s| bare(s));
                return Some((name.to_owned(), servers.collect()));
            }
            "no-data" | "nxdomain" => above = name.split_once('.').map(|(_, rest)| rest),
            _ => return None,
        }
    }
    None
}

fn words(value: &str) -> String {
    let words = value.split_whitespace();
    let words = words.map(|w| w.strip_suffix('.').unwrap_or(w));
    words.collect::<Vec<_>>().join(" ")
}

/// One value in the form two servers can be compared by.
fn compared(kind: ZoneRecordType, value: &str) -> String {
    match kind {
        ZoneRecordType::Txt => value.split_whitespace().collect(),
        ZoneRecordType::A | ZoneRecordType::Aaaa => value
            .parse::<IpAddr>()
            .map_or_else(|_| value.to_owned(), |ip| ip.to_string()),
        _ => words(value).to_ascii_lowercase(),
    }
}

fn starts(text: &str, tag: &str) -> bool {
    text.get(..tag.len())
        .is_some_and(|t| t.eq_ignore_ascii_case(tag))
}

/// Whether a published SPF record already names every sender of ours; it may name more.
fn names_senders(published: &str, ours: &str) -> bool {
    let senders = |text: &str| -> Vec<String> {
        let terms = text.split_whitespace().skip(1);
        let terms = terms.filter(|t| {
            !t.trim_start_matches(['+', '-', '~', '?'])
                .eq_ignore_ascii_case("all")
        });
        terms
            .map(|t| t.trim_start_matches('+').to_ascii_lowercase())
            .collect()
    };
    let there = senders(published);
    senders(ours).iter().all(|s| there.contains(s))
}

fn is_proxy(address: &str) -> bool {
    xpanel_os::validate::parse_ip(address).is_some_and(|ip| {
        PROXY_NETWORKS
            .iter()
            .filter_map(|net| xpanel_os::validate::parse_cidr(net))
            .any(|net| xpanel_os::validate::cidr_contains(net, ip))
    })
}

/// What one name server answers: the values of the asked type, or the name it points to instead.
struct Answer {
    state: &'static str,
    values: Vec<String>,
    alias: Option<String>,
}

async fn ask(host: &impl ZoneHost, at: IpAddr, set: &Set, kind: ZoneRecordType) -> Answer {
    // A provider may answer an alias with its address alone, as Cloudflare does behind its proxy.
    let asked = match kind {
        ZoneRecordType::Cname => "A",
        other => other.as_str(),
    };
    let out = host.run(dig(Some(at), &set.name, asked)).await;
    let (state, answers) = parse_dig(&out, asked);
    let (_, aliases) = parse_dig(&out, "CNAME");
    let text = |rdata: Vec<String>| match kind {
        ZoneRecordType::Txt => txt_text(&rdata.join(" ")),
        _ => words(&rdata.join(" ")),
    };
    Answer {
        state,
        values: answers.into_iter().map(text).collect(),
        alias: aliases.first().and_then(|a| a.first()).map(|a| bare(a)),
    }
}

/// How the answer stands to the records of a set, and what of it to show. `aims` are the addresses
/// the zone gives the target of an alias.
fn judge(set: &Set, kind: ZoneRecordType, aims: &[String], answer: Answer) -> (State, Vec<String>) {
    let Answer {
        state,
        values,
        alias,
    } = answer;
    let ours: Vec<String> = set
        .records
        .iter()
        .map(|r| {
            let priority = r.priority.map(|p| format!("{p} ")).unwrap_or_default();
            compared(kind, &format!("{priority}{}", r.content))
        })
        .collect();
    if let Some(alias) = alias {
        let same = (kind == ZoneRecordType::Cname && ours.contains(&alias))
            || (!values.is_empty() && values.iter().all(|v| ours.contains(&compared(kind, v))));
        return if same {
            (State::Same, Vec::new())
        } else {
            (State::Differs, vec![format!("CNAME {alias}")])
        };
    }
    match state {
        "answered" => {}
        "no-data" | "nxdomain" => return (State::Missing, Vec::new()),
        _ => return (State::Unchecked, Vec::new()),
    }
    if kind == ZoneRecordType::Txt {
        let text = &set.records[0].content;
        if values.iter().any(|v| compared(kind, v) == ours[0]) {
            return (State::Same, Vec::new());
        }
        let tagged = |tag: &str| -> Vec<String> {
            let found = values.iter().filter(|v| starts(v, tag));
            found.cloned().collect()
        };
        let Some(rivals) = ["v=spf1", "v=DKIM1", "v=DMARC1"]
            .into_iter()
            .find(|tag| starts(text, tag))
            .map(|tag| (tag, tagged(tag)))
            .filter(|(_, found)| !found.is_empty())
        else {
            return (State::Missing, Vec::new());
        };
        return match rivals {
            // The policy a domain already publishes is its owner's choice.
            ("v=DMARC1", _) => (State::Same, Vec::new()),
            ("v=spf1", found) if found.iter().any(|spf| names_senders(spf, text)) => {
                (State::Same, Vec::new())
            }
            (_, found) => (State::Differs, found),
        };
    }
    let there: Vec<String> = values.iter().map(|v| compared(kind, v)).collect();
    let addresses = matches!(
        kind,
        ZoneRecordType::A | ZoneRecordType::Aaaa | ZoneRecordType::Cname
    );
    let wanted = if kind == ZoneRecordType::Cname {
        aims
    } else {
        &ours
    };
    let same = !wanted.is_empty()
        && wanted.iter().all(|v| there.contains(v))
        && there.iter().all(|v| wanted.contains(v));
    if same {
        (State::Same, Vec::new())
    } else if addresses && values.iter().all(|v| is_proxy(v)) {
        (State::Proxied, values)
    } else {
        (State::Differs, values)
    }
}

/// Whether a record tells other servers or mail programs where the mail of the domain is.
fn steers_mail(set: &Set) -> bool {
    let text = &set.records[0].content;
    let first = set.name.split('.').next().unwrap_or_default();
    set.kind == "SRV"
        || matches!(first, "autoconfig" | "autodiscover")
        || (set.kind == "TXT" && (starts(text, "v=spf1") || starts(text, "v=DMARC1")))
}

fn when(set: &Set, mail_elsewhere: bool) -> Option<When> {
    match set.state {
        State::Same | State::Proxied | State::Unchecked => None,
        State::Differs => Some(When::Move),
        State::Missing => {
            let plain = matches!(set.kind, "A" | "AAAA" | "CNAME" | "TXT" | "MX" | "SRV");
            let waits = !plain || (mail_elsewhere && steers_mail(set));
            Some(if waits { When::Move } else { When::Now })
        }
    }
}

/// The records of a published zone, as sets: its own authority is the provider's to write.
fn sets(zone: &str, records: Vec<ZoneRecord>) -> Vec<(ZoneRecordType, Set)> {
    let mut out: Vec<(ZoneRecordType, Set)> = Vec::new();
    for record in records {
        let kind = record.record_type;
        let apex = record.name == "@" || bare(&record.name) == zone;
        if kind == ZoneRecordType::Soa || (kind == ZoneRecordType::Ns && apex) {
            continue;
        }
        let name = if apex {
            zone.to_owned()
        } else {
            format!("{}.{zone}", record.name)
        };
        let content = Content {
            priority: record.priority,
            content: match kind {
                ZoneRecordType::Txt => record.content,
                _ => words(&record.content),
            },
        };
        let joined = out
            .iter_mut()
            .find(|(k, set)| *k == kind && *k != ZoneRecordType::Txt && set.name == name);
        match joined {
            Some((_, set)) => set.records.push(content),
            None => out.push((
                kind,
                Set {
                    name,
                    kind: kind.as_str(),
                    records: vec![content],
                    state: State::Unchecked,
                    when: None,
                    published: Vec::new(),
                },
            )),
        }
    }
    out
}

/// The name server of the domain that answers, and whether one of them answers with the authority
/// this server wrote. Its own is read from the file: a server without the DNS service keeps zones too.
async fn answering(
    host: &impl ZoneHost,
    zone: &str,
    servers: &[String],
    mine: &[String],
) -> Result<Option<(IpAddr, bool)>> {
    let store = host.store();
    let mut addresses = Vec::new();
    for found in at_most(servers.iter().map(|s| reachable(host, &store, s)).collect()).await {
        addresses.extend(found?);
    }
    let asked = addresses.into_iter().map(|at| async move {
        let out = host.run(dig(Some(at), zone, "SOA")).await;
        let (state, _) = parse_dig(&out, "SOA");
        matches!(state, "answered" | "no-data" | "nxdomain").then(|| (at, authority(&out)))
    });
    let answers: Vec<_> = at_most(asked.collect())
        .await
        .into_iter()
        .flatten()
        .collect();
    let here = answers
        .iter()
        .any(|(_, theirs)| theirs.as_deref() == Some(mine));
    Ok(answers.first().map(|(at, _)| (*at, here)))
}

pub(crate) async fn read(host: &impl ZoneHost, zone: &str) -> Result<ProviderRecords> {
    let file = format!("{ZONE_DIR}/{zone}.zone");
    let text = host.read(&file).await.ok_or_else(|| {
        xpanel_err(
            ErrorCode::PreconditionFailed,
            format!("this server does not answer for {zone} yet; try again after its records are published"),
        )
    })?;
    let records = xpanel_os::dns::parse_bind_zone(&text, zone)?.records;
    let soa = records
        .iter()
        .find(|r| r.record_type == ZoneRecordType::Soa);
    let soa = soa.map(|r| r.content.split_whitespace().take(2).map(bare).collect());
    let mine: Vec<String> = soa.unwrap_or_default();
    let mut sets = sets(zone, records);
    let found = delegation(host, zone).await;
    let at = match &found {
        Some((_, servers)) => answering(host, zone, servers, &mine).await?,
        None => None,
    };
    if let Some((at, false)) = at {
        let began = Instant::now();
        let asked = sets.iter().take(COMPARED).map(|(kind, set)| async move {
            if began.elapsed() > COMPARE_WITHIN {
                return None;
            }
            Some(ask(host, at, set, *kind).await)
        });
        let answers = at_most(asked.collect()).await;
        let aims: Vec<Vec<String>> = sets
            .iter()
            .map(|(kind, set)| {
                let target = (*kind == ZoneRecordType::Cname).then(|| &set.records[0].content);
                let held = sets.iter().filter(|(k, s)| {
                    *k == ZoneRecordType::A
                        && target.is_some_and(|t| s.name.eq_ignore_ascii_case(t))
                });
                held.flat_map(|(_, s)| s.records.iter().map(|r| r.content.clone()))
                    .collect()
            })
            .collect();
        for (((kind, set), aims), answer) in sets.iter_mut().zip(&aims).zip(answers) {
            if let Some(answer) = answer {
                (set.state, set.published) = judge(set, *kind, aims, answer);
            }
        }
        let mail_elsewhere = sets.iter().any(|(kind, set)| {
            *kind == ZoneRecordType::Mx && matches!(set.state, State::Differs | State::Unchecked)
        });
        for (_, set) in &mut sets {
            set.when = when(set, mail_elsewhere);
        }
    }
    let (provider_zone, name_servers) = found.unzip();
    let connected = provider_zone.as_ref().is_some_and(|name| {
        cloudflare::linked_zone(host.store().root(), std::slice::from_ref(name), name).is_ok()
    });
    Ok(ProviderRecords {
        zone: zone.to_owned(),
        provider_zone,
        name_servers: name_servers.unwrap_or_default(),
        elsewhere: at.map(|(_, here)| !here),
        connected,
        records: sets.into_iter().map(|(_, set)| set).collect(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dns_host::HostRun;
    use crate::executor::CommandResult;
    use serde_json::{Value, json};
    use std::collections::BTreeSet;
    use xpanel_state::StateStore;

    const ZONE: &str = "$ORIGIN shop.test.
$TTL 300
@ IN SOA ns1.panel.test. root.panel.test. 7 7200 3600 1209600 300
@ IN NS ns1.panel.test.
@ IN A 192.0.2.10
www IN CNAME shop.test.
blog IN A 192.0.2.10
mail IN A 192.0.2.10
@ IN MX 10 mail.shop.test.
@ IN TXT \"v=spf1 ip4:192.0.2.10 ~all\"
key._domainkey IN TXT \"v=DKIM1; k=rsa; p=AB\" \"CD\"
_dmarc IN TXT \"v=DMARC1; p=none\"
autoconfig IN A 192.0.2.10
_imaps._tcp IN SRV 0 1 993 mail.shop.test.
";
    const HERE: &str = "ns1.panel.test. root.panel.test. 7 7200 3600 1209600 300";
    const AWAY: &str = "ada.ns.cloudflare.test. dns.cloudflare.test. 9 1 1 1 1";

    struct Net {
        store: StateStore,
        /// What is answered, by server (none for the resolver), name and type.
        answers: Vec<(&'static str, &'static str)>,
        _state: (
            std::sync::Arc<crate::routes::AgentAppState>,
            xpanel_db::client::Db,
        ),
        _dir: crate::test_dir::TestDir,
    }

    fn net(answers: &[(&'static str, &'static str)]) -> Net {
        let dir = crate::test_dir::TestDir::new("xpanel-provider-records");
        let state = crate::routes::tests::test_state(&dir);
        Net {
            store: crate::autossl::open_store(&state.0),
            answers: answers.to_vec(),
            _state: state,
            _dir: dir,
        }
    }

    impl HostRun for Net {
        async fn run(&self, argv: Vec<String>) -> CommandResult {
            let server = argv.iter().find(|a| a.starts_with('@'));
            let at = argv
                .iter()
                .position(|a| a.contains('.') && !a.starts_with(['@', '/']));
            let (name, kind) = (&argv[at.unwrap()], &argv[at.unwrap() + 1]);
            let asked = format!(
                "{}{name} {kind}",
                server.map(|s| format!("{s} ")).unwrap_or_default()
            );
            let found: Vec<_> = self.answers.iter().filter(|(q, _)| *q == asked).collect();
            if found.iter().any(|(_, a)| *a == "silent") {
                return CommandResult {
                    ok: false,
                    code: 9,
                    stdout: String::new(),
                    stderr: String::new(),
                };
            }
            let lines = found.iter().map(|(_, a)| match a.strip_prefix("CNAME ") {
                Some(to) => format!("{name} 300 IN CNAME {to}\n"),
                None => format!("{name} 300 IN {kind} {a}\n"),
            });
            CommandResult {
                ok: true,
                code: 0,
                stdout: format!(
                    ";; ->>HEADER<<- opcode: QUERY, status: NOERROR, id: 1\n{}",
                    lines.collect::<String>()
                ),
                stderr: String::new(),
            }
        }

        async fn read(&self, path: &str) -> Option<String> {
            (path == "/var/lib/powerdns/zones/shop.test.zone").then(|| ZONE.to_owned())
        }
    }

    impl ZoneHost for Net {
        fn store(&self) -> StateStore {
            self.store.clone()
        }

        async fn addresses(&self, _server: &str) -> BTreeSet<IpAddr> {
            BTreeSet::from(["198.51.100.53".parse().unwrap()])
        }

        async fn texts(&self, _server: IpAddr, _name: &str) -> Option<Vec<u8>> {
            None
        }

        async fn cloudflare(&self, _: &str, _: &str, _: &str, _: Option<Value>) -> Result<Value> {
            unreachable!()
        }

        async fn publish(&self) -> Result<()> {
            unreachable!()
        }
    }

    const NS: (&str, &str) = ("shop.test NS", "ada.ns.cloudflare.test.");
    const THEIRS: (&str, &str) = ("@198.51.100.53 shop.test SOA", AWAY);

    fn of<'a>(all: &'a ProviderRecords, name: &str, kind: &str) -> &'a Set {
        let mut found = all
            .records
            .iter()
            .filter(|s| s.name == name && s.kind == kind);
        found.next().unwrap()
    }

    #[tokio::test]
    async fn a_zone_at_another_provider_is_compared_with_what_it_answers() {
        let host = net(&[
            NS,
            THEIRS,
            ("@198.51.100.53 shop.test A", "104.21.5.5"),
            ("@198.51.100.53 www.shop.test A", "104.21.5.5"),
            (
                "@198.51.100.53 blog.shop.test A",
                "CNAME blogs.example.test.",
            ),
            ("@198.51.100.53 shop.test MX", "5 mx1.other.test."),
            (
                "@198.51.100.53 shop.test TXT",
                "\"v=spf1 include:_spf.other.test ~all\"",
            ),
            (
                "@198.51.100.53 _dmarc.shop.test TXT",
                "\"v=DMARC1; p=reject\"",
            ),
            ("@198.51.100.53 autoconfig.shop.test A", "silent"),
        ]);
        let all = read(&host, "shop.test").await.unwrap();
        assert_eq!(all.elsewhere, Some(true));
        assert_eq!(all.provider_zone.as_deref(), Some("shop.test"));
        assert_eq!(all.name_servers, ["ada.ns.cloudflare.test"]);
        assert!(!all.connected);
        let told = |name, kind| {
            let set = of(&all, name, kind);
            (set.state, set.when, set.published.join("; "))
        };
        let at = |s: &str| s.to_owned();
        assert_eq!(
            told("shop.test", "A"),
            (State::Proxied, None, at("104.21.5.5"))
        );
        assert_eq!(
            told("www.shop.test", "CNAME"),
            (State::Proxied, None, at("104.21.5.5"))
        );
        assert_eq!(
            told("blog.shop.test", "A"),
            (
                State::Differs,
                Some(When::Move),
                at("CNAME blogs.example.test")
            )
        );
        assert_eq!(
            told("mail.shop.test", "A"),
            (State::Missing, Some(When::Now), at(""))
        );
        assert_eq!(
            told("shop.test", "MX"),
            (State::Differs, Some(When::Move), at("5 mx1.other.test"))
        );
        assert_eq!(
            told("shop.test", "TXT"),
            (
                State::Differs,
                Some(When::Move),
                at("v=spf1 include:_spf.other.test ~all")
            )
        );
        // A key for signing harms nothing; what sends mail programs here waits for the mail.
        let key = "key._domainkey.shop.test";
        assert_eq!(told(key, "TXT"), (State::Missing, Some(When::Now), at("")));
        assert_eq!(
            of(&all, key, "TXT").records[0].content,
            "v=DKIM1; k=rsa; p=ABCD"
        );
        assert_eq!(told("_imaps._tcp.shop.test", "SRV").1, Some(When::Move));
        assert_eq!(told("_dmarc.shop.test", "TXT").0, State::Same);
        assert_eq!(
            told("autoconfig.shop.test", "A"),
            (State::Unchecked, None, at(""))
        );
        // The authority of the zone is the provider's own.
        assert!(
            all.records
                .iter()
                .all(|s| s.kind != "SOA" && s.kind != "NS")
        );
        assert_eq!(
            json!(of(&all, "shop.test", "MX")),
            json!({
                "name": "shop.test", "type": "MX", "state": "differs", "when": "move",
                "records": [{ "priority": 10, "content": "mail.shop.test" }],
                "published": ["5 mx1.other.test"],
            })
        );
    }

    #[tokio::test]
    async fn records_already_at_the_provider_are_left_alone() {
        let host = net(&[
            NS,
            THEIRS,
            ("@198.51.100.53 shop.test A", "192.0.2.10"),
            ("@198.51.100.53 www.shop.test A", "CNAME shop.test."),
            ("@198.51.100.53 www.shop.test A", "192.0.2.10"),
            ("@198.51.100.53 blog.shop.test A", "CNAME shop.test."),
            ("@198.51.100.53 blog.shop.test A", "192.0.2.10"),
            ("@198.51.100.53 mail.shop.test A", "192.0.2.10"),
            ("@198.51.100.53 autoconfig.shop.test A", "192.0.2.10"),
            ("@198.51.100.53 shop.test MX", "10 Mail.shop.test."),
            (
                "@198.51.100.53 shop.test TXT",
                "\"v=spf1 include:news.test ip4:192.0.2.10 -all\"",
            ),
            (
                "@198.51.100.53 _dmarc.shop.test TXT",
                "\"v=DMARC1; p=none\"",
            ),
            (
                "@198.51.100.53 key._domainkey.shop.test TXT",
                "\"v=DKIM1;k=rsa;p=ABC\" \"D\"",
            ),
        ]);
        let all = read(&host, "shop.test").await.unwrap();
        let open = all.records.iter().filter(|s| s.state != State::Same);
        let open: Vec<_> = open.map(|s| (s.name.as_str(), s.when)).collect();
        // The mail is here, so what mail programs look for can be added at once.
        assert_eq!(open, [("_imaps._tcp.shop.test", Some(When::Now))]);
    }

    #[tokio::test]
    async fn a_zone_served_here_or_by_nobody_lists_its_records_uncompared() {
        let here = [NS, ("@198.51.100.53 shop.test SOA", HERE)];
        let silent = [NS, ("@198.51.100.53 shop.test SOA", "silent")];
        for (answers, elsewhere) in [
            (&here[..], Some(false)),
            (&silent[..], None),
            (&[][..], None),
        ] {
            let all = read(&net(answers), "shop.test").await.unwrap();
            assert_eq!(all.elsewhere, elsewhere);
            assert_eq!(all.records.len(), 10);
            assert!(
                all.records
                    .iter()
                    .all(|s| s.state == State::Unchecked && s.when.is_none())
            );
        }
        assert!(read(&net(&[]), "other.test").await.is_err());
    }

    #[tokio::test]
    async fn a_subdomain_is_kept_by_the_provider_of_its_domain() {
        let host = net(&[
            ("shop.ps NS", "ns.other.test."),
            ("com.ps NS", "ns.registry.test."),
        ]);
        let (name, servers) = delegation(&host, "new.shop.ps").await.unwrap();
        assert_eq!(
            (name.as_str(), servers),
            ("shop.ps", vec!["ns.other.test".to_owned()])
        );
        // Nobody registered this one: the registry of com.ps is no provider of it.
        assert!(delegation(&host, "shop.com.ps").await.is_none());
    }
}
