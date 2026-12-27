//! Which of the account's domains keep their mail on another server. cPanel saves a choice only
//! where somebody made one; otherwise the server detects it from the MX records and keeps the
//! answer in `/etc/remotedomains` and `/etc/secondarymx`.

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
}
