//! Which of the account's domains keep their mail on another server. cPanel saves a choice only
//! where somebody made one; otherwise the server detects it from the MX records and keeps the
//! answer in `/etc/remotedomains` and `/etc/secondarymx`. A domain that nothing at the source
//! tells about is asked of the DNS.

use std::time::Duration;

use super::*;

/// This server only passes the mail on to the one that keeps it.
const REMOTE: &str = "remote";
/// This server takes the mail while the one that keeps it is away.
const BACKUP: &str = "backup";

pub(super) const REMOTE_LIST: &str = "/etc/remotedomains";
pub(super) const BACKUP_LIST: &str = "/etc/secondarymx";

/// `{ "<domain>": "remote" | "backup" }` of the server's lists; cPanel names a backup domain in
/// both.
pub(crate) fn routes(remote: &[String], backup: &[String]) -> Value {
    let mut out = serde_json::Map::new();
    for (domains, mode) in [(remote, REMOTE), (backup, BACKUP)] {
        out.extend(domains.iter().map(|d| (d.clone(), json!(mode))));
    }
    Value::Object(out)
}

/// Asks the DNS for each name and record type; an answer is as `network_tools::parse_dig` reads it.
pub type Ask<'a> = dyn Fn(&[(String, &'static str)]) -> Vec<Value> + 'a;

/// How long the domains of one account are asked for, each of the two times.
pub(crate) const LIMIT: Duration = Duration::from_secs(10);

/// The domains of the plan that wait for [`look_up`].
const UNSAID: &str = "mailUnsaid";

/// Leaves to the DNS the domains whose mail nothing at the source tells about: `listed` has no
/// answer for them, and the plan holds no zone, mailbox or forwarder of them.
pub(super) fn leave_to_dns(plan: &mut Value, listed: impl Fn(&str) -> bool) {
    let rows = |key: &str| plan[key].as_array().into_iter().flatten();
    let zoned = |name: &str| {
        rows("dnsZones")
            .filter_map(|z| name.strip_suffix(z["zone"].as_str()?))
            .any(|label| label.is_empty() || label.ends_with('.'))
    };
    let names: Vec<&str> = rows("domains")
        .filter_map(|d| d["name"].as_str())
        .filter(|name| !name.starts_with('*') && !listed(name) && !zoned(name))
        .filter(|name| !kept_here(plan, name) && !rows("mail").any(|m| m["domain"] == **name))
        .collect();
    plan[UNSAID] = json!(names);
}

/// Asks the DNS where the mail of the domains goes that nothing at the source tells about. One
/// whose first MX record names another server than the source keeps its mail there; `own` are the
/// addresses of this server, where the domain can lead already. Names what was not answered.
pub(crate) fn look_up(read: &mut ReadResult, own: &BTreeSet<String>, ask: &Ask<'_>) {
    let unsaid = read.plan.as_object_mut().and_then(|p| p.remove(UNSAID));
    let names: Vec<String> = unsaid
        .as_ref()
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|n| n.as_str().map(str::to_owned))
        .collect();
    if names.is_empty() {
        return;
    }
    let answers = |questions: &[(String, &'static str)]| {
        let silent = std::iter::repeat(Value::Null);
        ask(questions)
            .into_iter()
            .chain(silent)
            .take(questions.len())
    };
    let questions: Vec<_> = names.into_iter().map(|name| (name, "MX")).collect();
    let mut unsure = Vec::new();
    let mut hosts = Vec::new();
    for ((name, _), said) in questions.iter().zip(answers(&questions)) {
        match records(&said).map(|mx| first_host(&mx)) {
            // Without an MX record, or with the one that says so, the domain gets no mail.
            Some(None) => {}
            // The name comes from the domain's own DNS: only one that is a name is asked for.
            Some(Some(host)) if crate::mail_quality::is_name(&host) && !host.starts_with('-') => {
                hosts.push((name, host));
            }
            _ => unsure.push(name.as_str()),
        }
    }
    let questions: Vec<_> = hosts
        .iter()
        .flat_map(|(name, host)| [(host.clone(), "A"), ((*name).clone(), "A")])
        .collect();
    let said: Vec<Value> = answers(&questions).collect();
    let mut elsewhere = Vec::new();
    for ((name, host), said) in hosts.iter().zip(said.chunks(2)) {
        let (Some(host_at), Some(site_at)) = (records(&said[0]), records(&said[1])) else {
            unsure.push(name);
            continue;
        };
        let source = &read.plan["account"]["sourceIps"];
        // The source can sit behind an address that it does not know: its website is there too.
        let here = |ip: &String| {
            own.contains(ip)
                || site_at.contains(ip)
                || source
                    .as_array()
                    .is_some_and(|ips| ips.iter().any(|x| x == ip))
        };
        if !host_at.iter().any(here) {
            elsewhere.push((name.as_str(), host.as_str()));
        }
    }
    if !elsewhere.is_empty() {
        let rows = elsewhere
            .iter()
            .map(|(name, _)| json!({ "domain": name, "mode": REMOTE }));
        match read.plan["mailRoutes"].as_array_mut() {
            Some(routes) => routes.extend(rows),
            None => read.plan["mailRoutes"] = rows.collect(),
        }
        let named: Vec<String> = elsewhere
            .iter()
            .map(|(name, host)| format!("{name} ({host})"))
            .collect();
        read.note(
            "review",
            "mail-elsewhere",
            format!(
                "the old server does not say where the mail of these domains is, and their MX records name another mail server, so this server passes their mail on to it; change Mail Routing of each whose mail comes here: {}",
                clip(&named.join(", "), 1000)
            ),
        );
    }
    if !unsure.is_empty() {
        read.note(
            "review",
            "mail-routing-unsure",
            format!(
                "the old server does not say where the mail of these domains is, and the DNS gave no answer, so this server takes their mail itself; check Mail Routing of each: {}",
                clip(&unsure.join(", "), 1000)
            ),
        );
    }
}

/// The records of an answer, none where the name has none, or `None` without an answer.
fn records(said: &Value) -> Option<Vec<String>> {
    match said["status"].as_str()? {
        "answer" => serde_json::from_value(said["records"].clone()).ok(),
        "nodata" | "nxdomain" => Some(Vec::new()),
        _ => None,
    }
}

/// The host that gets the mail first, of MX records written `<priority> <host>`.
fn first_host(mx: &[String]) -> Option<String> {
    mx.iter()
        .filter_map(|r| r.split_once(' '))
        .min_by_key(|(priority, _)| priority.parse().unwrap_or(u16::MAX))
        .map(|(_, host)| host.to_ascii_lowercase())
        .filter(|host| !host.is_empty())
}

/// Names in the plan the domains whose mail the source passed on. `server` is [`routes`] of the
/// source, or null where only an archive is at hand: that one holds the choices of the owner, and
/// for a domain without one the MX records of its zone.
pub(super) fn settle(read: &mut ReadResult, server: &Value) {
    let Some(chosen) = read
        .plan
        .as_object_mut()
        .and_then(|p| p.remove("mailChoices"))
    else {
        return;
    };
    let mut rows = Vec::new();
    let mut unsure = Vec::new();
    for d in read.plan["domains"].as_array().into_iter().flatten() {
        let name = d["name"].as_str().unwrap_or_default();
        let known = match server {
            Value::Null => &chosen[name],
            _ => &server[name],
        };
        match known.as_str() {
            Some(mode @ (REMOTE | BACKUP)) => rows.push(json!({ "domain": name, "mode": mode })),
            Some(_) => {}
            None if server.is_null() && kept_here(&read.plan, name) => {
                if let Some(host) = other_exchanger(&read.plan, name) {
                    unsure.push(format!("{name} ({host})"));
                }
            }
            None => {}
        }
    }
    if !unsure.is_empty() {
        read.note(
            "partial",
            "mail-routing-unsure",
            format!(
            "the MX records of {} name another mail server, and this backup does not say whether the old server still took mail for the domain; check Mail Routing of each",
            clip(&unsure.join(", "), 400)
        ));
    }
    read.plan["mailRoutes"] = json!(rows);
    if server.is_null() {
        leave_to_dns(&mut read.plan, |name| chosen[name].is_string());
    }
}

/// The choice the owner made for `domain` in the account's record; cPanel writes `0` and `1` for
/// this server too.
pub(super) fn choice(cp: &BTreeMap<String, String>, domain: &str) -> Option<&'static str> {
    match cp.get(&format!("MXCHECK-{domain}"))?.as_str() {
        "0" | "1" | "local" => Some("local"),
        "remote" => Some(REMOTE),
        "secondary" | "backup" => Some(BACKUP),
        _ => None,
    }
}

/// Whether the account has a mailbox on `domain`: without one, this server passes its mail on.
fn kept_here(plan: &Value, domain: &str) -> bool {
    plan["mailboxes"].as_array().into_iter().flatten().any(|m| {
        m["address"]
            .as_str()
            .and_then(|a| a.rsplit_once('@'))
            .is_some_and(|(_, d)| d == domain)
    })
}

/// The first MX host of `domain` when it is no address of the source that its zone names.
pub(super) fn other_exchanger(plan: &Value, domain: &str) -> Option<String> {
    let zone = plan["dnsZones"]
        .as_array()?
        .iter()
        .find(|z| z["zone"] == domain)?;
    let records = |kind: &str, owner: &str| {
        zone["records"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|r| r["type"] == kind && r["name"] == owner)
            .collect::<Vec<_>>()
    };
    let first = records("MX", "@")
        .into_iter()
        .min_by_key(|r| r["priority"].as_u64())?;
    let host = first["content"].as_str()?.trim_end_matches('.');
    let owner = match host.strip_suffix(domain) {
        Some("") => "@",
        Some(label) => label.strip_suffix('.').unwrap_or(host),
        None => return Some(host.to_owned()),
    };
    let own = |r: &&Value| {
        plan["account"]["sourceIps"]
            .as_array()
            .is_some_and(|ips| ips.contains(&r["content"]))
    };
    // `mail` is an address of its own or another name of the domain.
    let here = records("A", owner).iter().any(own) || !records("CNAME", owner).is_empty();
    (!here).then(|| host.to_owned())
}

/// Names in the plan the routes of a panel whose mail server keeps a list of the domains it takes
/// mail for: mail of the domains not on it goes to the server their MX records name.
pub(super) fn off_the_list(
    plan: &mut Value,
    own: &BTreeSet<String>,
    listed: impl Fn(&str) -> bool,
) {
    let routes: Value = own
        .iter()
        .filter(|d| !listed(d) && other_exchanger(plan, d).is_some())
        .map(|d| json!({ "domain": d, "mode": REMOTE }))
        .collect();
    plan["mailRoutes"] = routes;
    leave_to_dns(plan, listed);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(choices: Value, mx: &str) -> ReadResult {
        ReadResult {
            plan: json!({
                "account": { "sourceIps": ["192.0.2.1"] },
                "domains": [{ "name": "a.example" }, { "name": "b.example" }, { "name": "c.example" }],
                "mailboxes": [{ "address": "info@a.example" }],
                "dnsZones": [{ "zone": "a.example", "records": [
                    { "name": "@", "type": "MX", "priority": 20, "content": "mail.a.example." },
                    { "name": "@", "type": "MX", "priority": 10, "content": mx },
                    { "name": "mail", "type": "A", "content": "192.0.2.1" },
                    { "name": "far", "type": "A", "content": "198.51.100.7" },
                ] }],
                "mailChoices": choices, "warnings": [],
            }),
            unmapped: Vec::new(),
            certificates: Vec::new(),
            dkim: BTreeMap::new(),
            user_ini: Vec::new(),
        }
    }

    #[test]
    fn the_source_says_whose_mail_it_passes_on() {
        let list = |names: &[&str]| names.iter().map(|n| (*n).to_owned()).collect::<Vec<_>>();
        let said = routes(&list(&["a.example", "b.example"]), &list(&["b.example"]));
        let mut r = read(json!({ "c.example": "remote" }), "mx.other.example.");
        settle(&mut r, &said);
        // The lists are what the server did, whatever the record says.
        assert_eq!(
            r.plan["mailRoutes"],
            json!([{ "domain": "a.example", "mode": "remote" }, { "domain": "b.example", "mode": "backup" }])
        );
        assert!(r.unmapped.is_empty() && r.plan.get("mailChoices").is_none());
    }

    #[test]
    fn an_archive_alone_gives_the_owners_choices_and_names_what_it_does_not_say() {
        for (mx, unsure) in [
            ("mail.a.example.", false),
            ("mx.other.example.", true),
            ("far.a.example.", true),
        ] {
            let mut r = read(json!({ "b.example": "backup", "c.example": "local" }), mx);
            settle(&mut r, &Value::Null);
            assert_eq!(
                r.plan["mailRoutes"],
                json!([{ "domain": "b.example", "mode": "backup" }])
            );
            assert_eq!(r.unmapped.len(), usize::from(unsure), "{mx}");
        }
        let mut chosen = read(json!({ "a.example": "local" }), "mx.other.example.");
        settle(&mut chosen, &Value::Null);
        assert!(chosen.unmapped.is_empty());
    }

    #[test]
    fn the_dns_is_asked_only_for_a_domain_the_source_says_nothing_of() {
        let asked = |mut plan: Value, listed: &str| {
            leave_to_dns(&mut plan, |name| name == listed);
            plan[UNSAID].clone()
        };
        let plan = json!({
            "domains": [
                { "name": "zone.example" }, { "name": "shop.zone.example" }, { "name": "other-zone.example" },
                { "name": "box.example" }, { "name": "forward.example" }, { "name": "listed.example" },
                { "name": "*.star.example" },
            ],
            "dnsZones": [{ "zone": "zone.example", "records": [] }],
            "mailboxes": [{ "address": "info@box.example" }],
            "mail": [{ "domain": "forward.example", "forwarders": [{ "local": "a", "to": ["a@far.example"] }] }],
        });
        assert_eq!(asked(plan, "listed.example"), json!(["other-zone.example"]));
    }

    #[test]
    fn mail_stays_at_the_server_the_first_mx_record_names() {
        let answer = |records: &[&str]| json!({ "status": "answer", "records": records });
        let none = || json!({ "status": "nodata", "records": [] });
        let ask = |questions: &[(String, &'static str)]| -> Vec<Value> {
            let one = |(name, kind): &(String, &'static str)| match (name.as_str(), *kind) {
                ("far.example", "MX") => answer(&["20 mail.far.example", "10 MX.post.example"]),
                ("here.example" | "moved.example" | "mapped.example", "MX") => {
                    answer(&[format!("0 mail.{name}").as_str()])
                }
                ("closed.example", "MX") => answer(&["0 "]),
                ("odd.example", "MX") => answer(&["0 @192.0.2.66"]),
                ("lost.example", "MX") => answer(&["0 mx.lost.example"]),
                ("dark.example", "MX") => json!({ "status": "timeout", "records": [] }),
                ("mx.post.example", "A") => answer(&["198.51.100.7"]),
                ("mail.here.example", "A") => answer(&["192.0.2.1"]),
                ("mail.moved.example", "A") => answer(&["203.0.113.5"]),
                ("mail.mapped.example" | "mapped.example", "A") => answer(&["198.51.100.9"]),
                ("mx.lost.example", "A") => json!({ "status": "servfail", "records": [] }),
                (name, _) if name.starts_with('@') => panic!("{name} was asked for"),
                _ => none(),
            };
            questions.iter().map(one).collect()
        };
        let names = [
            "far", "here", "moved", "mapped", "closed", "odd", "lost", "dark", "bare",
        ];
        let names: Vec<String> = names.iter().map(|n| format!("{n}.example")).collect();
        let mut r = read(json!({}), "mail.a.example.");
        r.plan[UNSAID] = json!(names);
        let own = BTreeSet::from(["203.0.113.5".to_owned()]);
        look_up(&mut r, &own, &ask);
        let far = json!([{ "domain": "far.example", "mode": "remote" }]);
        assert_eq!(r.plan["mailRoutes"], far);
        assert!(r.plan.get(UNSAID).is_none());
        let said: Vec<&str> = r
            .unmapped
            .iter()
            .filter_map(|n| n["message"].as_str()?.rsplit(": ").next())
            .collect();
        assert_eq!(
            said,
            [
                "far.example (mx.post.example)",
                "odd.example, dark.example, lost.example"
            ]
        );
        // A second route joins the ones the source gave, and no answer at all is named too.
        r.plan[UNSAID] = json!(["far.example"]);
        look_up(&mut r, &own, &ask);
        assert_eq!(r.plan["mailRoutes"].as_array().unwrap().len(), 2);
        r.plan[UNSAID] = json!(["far.example"]);
        look_up(&mut r, &own, &|_| Vec::new());
        assert_eq!(r.unmapped.last().unwrap()["code"], "mail-routing-unsure");
    }
}
