//! The records Google Workspace and Microsoft 365 ask for, worked into a zone
//! (`/api/dns/zones/{zone}/mail-provider`). The plan names each record it adds, changes and
//! removes and keeps every other one, so the reader compares before anything is saved.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use xpanel_core::{ErrorCode, Result, XpanelError};
use xpanel_os::mail_policy::is_host;
use xpanel_state::{DnsRecord, DnsRecordType, DnsZoneState, MutationOptions, StateStore};

use crate::account_mailx::{bare, relative_to, route_elsewhere};
use crate::mail_policy::{field_err, stored};

const TTL: u32 = 3600;

#[derive(Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Provider {
    Google,
    Microsoft,
}

/// What the reader gives: the provider and the values only its own console shows.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Wanted {
    provider: Provider,
    /// The domain in the zone; the zone itself unless given.
    #[serde(default)]
    domain: Option<String>,
    /// The mail server, where the console shows another one than the usual.
    #[serde(default)]
    server: Option<String>,
    /// The text that proves the domain to the provider.
    #[serde(default)]
    verification: Option<String>,
    /// Google: the DKIM text of the selector `google`.
    #[serde(default)]
    dkim: Option<String>,
    /// Microsoft: where `selector1._domainkey` and `selector2._domainkey` point.
    #[serde(default)]
    dkim_targets: Option<Vec<String>>,
    #[serde(default)]
    expected_zone_revision: Option<Value>,
}

#[derive(Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
struct Change {
    /// `add`, `replace`, `remove` or `keep`.
    change: &'static str,
    name: String,
    r#type: DnsRecordType,
    before: Vec<String>,
    after: Option<String>,
}

struct Plan {
    domain: String,
    /// The label of the domain in its zone, `@` for the zone itself.
    owner: String,
    changes: Vec<Change>,
    records: Vec<DnsRecord>,
}

fn given(value: Option<&String>) -> Option<&str> {
    value.map(|v| v.trim()).filter(|v| !v.is_empty())
}

/// A text of a record as a console shows it: in one or several quoted parts, or bare.
fn text(value: &str) -> String {
    match value.contains('"') {
        true => value.split('"').skip(1).step_by(2).collect(),
        false => value.to_owned(),
    }
}

fn shown(record: &DnsRecord) -> String {
    match record
        .priority
        .filter(|_| record.r#type == DnsRecordType::Mx)
    {
        Some(priority) => format!("{priority} {}", record.content),
        None => record.content.clone(),
    }
}

/// An SPF record that also lets the provider send. What it said before stays: the sites here go on
/// sending from this server.
fn spf(existing: Option<&str>, include: &str) -> String {
    let term = format!("include:{include}");
    let Some(existing) = existing else {
        return format!("v=spf1 {term} ~all");
    };
    let mut terms: Vec<&str> = existing.split_whitespace().collect();
    if terms.iter().any(|t| t.eq_ignore_ascii_case(&term)) {
        return existing.to_owned();
    }
    let ends = |t: &&str| {
        let t = t.to_ascii_lowercase();
        t.trim_start_matches(['+', '-', '~', '?']) == "all" || t.starts_with("redirect=")
    };
    let at = terms.iter().position(ends).unwrap_or(terms.len());
    terms.insert(at, &term);
    terms.join(" ")
}

impl Plan {
    /// Puts `content` in the place of the records of `label` that `replaces` names.
    fn put(
        &mut self,
        label: &str,
        r#type: DnsRecordType,
        content: String,
        priority: Option<u16>,
        replaces: impl Fn(&DnsRecord) -> bool,
    ) {
        let name = match (label, self.owner.as_str()) {
            ("", owner) => owner.to_owned(),
            (label, "@") => label.to_owned(),
            (label, owner) => format!("{label}.{owner}"),
        };
        let taken = |r: &DnsRecord| bare(&r.name) == name && replaces(r);
        let (old, mut kept): (Vec<_>, Vec<_>) = self.records.drain(..).partition(taken);
        let new = DnsRecord {
            id: (old.first()).map_or_else(|| uuid::Uuid::new_v4().to_string(), |r| r.id.clone()),
            zone: String::new(),
            name: name.clone(),
            r#type,
            ttl: old.first().map_or(TTL, |r| r.ttl),
            content,
            priority,
        };
        let before: Vec<String> = old.iter().map(shown).collect();
        let same = |r: &DnsRecord| {
            r.r#type == new.r#type
                && r.priority == new.priority
                && bare(&r.content) == bare(&new.content)
        };
        let change = match old.as_slice() {
            [] => "add",
            [one] if same(one) => "keep",
            _ => "replace",
        };
        self.changes.push(Change {
            change,
            name,
            r#type: new.r#type,
            before,
            after: Some(shown(&new)),
        });
        kept.push(if change == "keep" {
            old[0].clone()
        } else {
            new
        });
        self.records = kept;
    }
}

fn plan(zone: &DnsZoneState, wanted: &Wanted) -> Result<Plan> {
    let zone_name = bare(&zone.name);
    let domain = given(wanted.domain.as_ref()).map_or_else(|| zone_name.clone(), bare);
    let owner = relative_to(&domain, &zone_name)
        .filter(|_| is_host(&domain))
        .ok_or_else(|| field_err("domain", "the domain is not in this zone"))?;
    let name_of = |value: &str, field| {
        let name = bare(value.trim());
        let known = is_host(&name).then_some(format!("{name}."));
        known.ok_or_else(|| field_err(field, "a server name such as mx.example.com is needed"))
    };
    let mut plan = Plan {
        domain,
        owner,
        changes: Vec::new(),
        records: zone.records.clone(),
    };
    let (server, priority, include) = match wanted.provider {
        Provider::Google => ("smtp.google.com".to_owned(), 1, "_spf.google.com"),
        Provider::Microsoft => (
            format!(
                "{}.mail.protection.outlook.com",
                plan.domain.replace('.', "-")
            ),
            0,
            "spf.protection.outlook.com",
        ),
    };
    let server = name_of(given(wanted.server.as_ref()).unwrap_or(&server), "server")?;
    plan.put("", DnsRecordType::Mx, server, Some(priority), |r| {
        r.r#type == DnsRecordType::Mx
    });
    let starts = |r: &DnsRecord, with: &str| {
        r.r#type == DnsRecordType::Txt && text(&r.content).to_ascii_lowercase().starts_with(with)
    };
    let own = plan.owner.clone();
    let old_spf = (plan.records.iter()).find(|r| bare(&r.name) == own && starts(r, "v=spf1"));
    let next_spf = spf(old_spf.map(|r| text(&r.content)).as_deref(), include);
    plan.put("", DnsRecordType::Txt, next_spf, None, |r| {
        starts(r, "v=spf1")
    });
    if let Some(proof) = given(wanted.verification.as_ref()).map(text) {
        let (start, message) = match wanted.provider {
            Provider::Google => (
                "google-site-verification=",
                "the text begins with google-site-verification=",
            ),
            Provider::Microsoft => ("ms=", "the text begins with MS="),
        };
        let plain = proof.len() <= 255 && proof.bytes().all(|b| b.is_ascii_graphic());
        if !plain || !proof.to_ascii_lowercase().starts_with(start) {
            return Err(field_err("verification", message));
        }
        // A domain may be proven to several owners, so another proof stays.
        let same = proof.clone();
        plan.put("", DnsRecordType::Txt, proof, None, |r| {
            r.r#type == DnsRecordType::Txt && text(&r.content) == same
        });
    }
    let named = |r: &DnsRecord| r.r#type != DnsRecordType::Mx;
    match wanted.provider {
        Provider::Google => {
            if let Some(key) = given(wanted.dkim.as_ref()).map(text) {
                let plain = key.len() <= 2048 && key.bytes().all(|b| (b' '..=b'~').contains(&b));
                if !plain || !key.starts_with("v=DKIM1") || !key.contains("p=") {
                    return Err(field_err("dkim", "the text begins with v=DKIM1"));
                }
                plan.put("google._domainkey", DnsRecordType::Txt, key, None, named);
            }
        }
        Provider::Microsoft => {
            let target = "autodiscover.outlook.com.".to_owned();
            plan.put("autodiscover", DnsRecordType::Cname, target, None, named);
            let targets = wanted.dkim_targets.as_deref().unwrap_or_default();
            let targets: Vec<&str> = targets.iter().filter_map(|t| given(Some(t))).collect();
            if ![0, 2].contains(&targets.len()) {
                return Err(field_err("dkimTargets", "both DKIM targets are needed"));
            }
            for (n, target) in targets.iter().enumerate() {
                let label = format!("selector{}._domainkey", n + 1);
                let target = name_of(target, "dkimTargets")?;
                plan.put(&label, DnsRecordType::Cname, target, None, named);
            }
        }
    }
    Ok(plan)
}

fn wanted(body: &Value) -> Result<Wanted> {
    serde_json::from_value(body.clone())
        .map_err(|e| XpanelError::new(ErrorCode::Validation, e.to_string()))
}

fn zone_named(store: &StateStore, name: &str) -> Result<DnsZoneState> {
    store
        .get_zone(name)?
        .ok_or_else(|| XpanelError::new(ErrorCode::NotFound, "zone not found"))
}

/// How mail for `domain` is routed here, when the holder of the zone hosts the domain: the domain
/// of another account under the zone is not theirs to route.
fn route_of(store: &StateStore, zone: &DnsZoneState, domain: &str) -> Result<Option<Value>> {
    let held = store.list_domains(zone.account_id.as_deref())?;
    let hosted = held.iter().any(|d| {
        bare(&d.name) == domain
            && (zone.account_id.is_none() || zone.account_id.as_deref() == Some(&*d.account_id))
    });
    let routing = stored(store, "routing")?.unwrap_or_default();
    let mut rows = routing["policy"]["domains"]
        .as_array()
        .into_iter()
        .flatten();
    let row = rows.find(|r| r["domain"] == domain);
    Ok(hosted.then(|| row.map_or(json!("local"), |r| r["mode"].clone())))
}

fn answer(store: &StateStore, zone: &DnsZoneState, plan: &Plan) -> Result<Value> {
    let route = route_of(store, zone, &plan.domain)?;
    Ok(json!({
        "zone": bare(&zone.name),
        "domain": plan.domain,
        "revision": crate::zone_revision(Some(zone)),
        "changes": plan.changes,
        // Without it the sites here would go on delivering to the mailboxes on this server.
        "routing": route.map(|before| json!({ "before": before, "after": "remote" })),
    }))
}

/// `POST /api/dns/zones/{zone}/mail-provider`: what would change; nothing is saved.
pub fn preview(store: &StateStore, name: &str, body: &Value) -> Result<Value> {
    let zone = zone_named(store, name)?;
    let plan = plan(&zone, &wanted(body)?)?;
    answer(store, &zone, &plan)
}

/// `PUT /api/dns/zones/{zone}/mail-provider`: saves the plan over the zone it was compared with.
pub fn apply(
    store: &StateStore,
    actor: &str,
    name: &str,
    body: &Value,
    opts: &MutationOptions,
) -> Result<Value> {
    let zone = zone_named(store, name)?;
    let wanted = wanted(body)?;
    if wanted.expected_zone_revision.is_none() {
        return Err(XpanelError::new(
            ErrorCode::Validation,
            "expectedZoneRevision is required",
        ));
    }
    crate::check_zone_revision(body, Some(&zone))?;
    let mut plan = plan(&zone, &wanted)?;
    for record in &mut plan.records {
        record.zone = zone.name.clone();
    }
    let next = DnsZoneState {
        serial: zone.serial.saturating_add(1),
        records: std::mem::take(&mut plan.records),
        ..zone
    };
    let saved = store.upsert_zone(&next, opts)?;
    let mut out = answer(store, &saved, &plan)?;
    if route_of(store, &saved, &plan.domain)?.is_some_and(|mode| mode != "remote") {
        let row = json!({ "domain": plan.domain, "mode": "remote" });
        route_elsewhere(store, actor, &[row], opts)?;
    }
    out["records"] = json!(saved.records);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn zone() -> DnsZoneState {
        let record = |name: &str, kind: &str, content: &str, priority: Option<u16>| {
            json!({ "id": format!("{name}-{kind}-{content}"), "name": name, "type": kind,
                "ttl": 300, "content": content, "priority": priority })
        };
        serde_json::from_value(json!({
            "id": "z", "accountId": null, "name": "a-b.test", "serial": 4,
            "records": [
                record("@", "MX", "mail.a-b.test", Some(10)),
                record("@", "MX", "mail2.a-b.test", Some(20)),
                record("@", "TXT", "v=spf1 a mx ip4:192.0.2.1 ~all", None),
                record("@", "TXT", "google-site-verification=old", None),
                record("autodiscover", "A", "192.0.2.1", None),
                record("www", "CNAME", "a-b.test", None),
                record("shop", "MX", "mail.a-b.test", Some(10)),
            ],
        }))
        .unwrap()
    }

    fn made(body: Value) -> Vec<(&'static str, String, Option<String>)> {
        let plan = plan(&zone(), &wanted(&body).unwrap()).unwrap_or_else(|e| panic!("{e:?}"));
        let of = |c: Change| (c.change, c.name, c.after);
        plan.changes.into_iter().map(of).collect()
    }

    #[test]
    fn google_takes_the_place_of_the_mail_servers_and_joins_the_spf_record() {
        let body = json!({ "provider": "google", "verification": "google-site-verification=new",
            "dkim": "\"v=DKIM1; k=rsa; \" \"p=abc\"" });
        let said = |s: &str| Some(s.to_owned());
        assert_eq!(
            made(body.clone()),
            [
                ("replace", "@".into(), said("1 smtp.google.com.")),
                (
                    "replace",
                    "@".into(),
                    said("v=spf1 a mx ip4:192.0.2.1 include:_spf.google.com ~all")
                ),
                ("add", "@".into(), said("google-site-verification=new")),
                (
                    "add",
                    "google._domainkey".into(),
                    said("v=DKIM1; k=rsa; p=abc")
                ),
            ]
        );
        let next = plan(&zone(), &wanted(&body).unwrap()).unwrap();
        let has = |content: &str| next.records.iter().any(|r| r.content == content);
        assert!(has("google-site-verification=old") && !has("mail2.a-b.test"));
        // Applied twice it changes nothing more.
        let again = DnsZoneState {
            records: next.records,
            ..zone()
        };
        let again = plan(&again, &wanted(&body).unwrap()).unwrap();
        assert!(again.changes.iter().all(|c| c.change == "keep"));
    }

    #[test]
    fn microsoft_names_its_server_by_the_domain() {
        let body = json!({ "provider": "microsoft", "domain": "shop.a-b.test",
            "dkimTargets": ["s1.dkim.test", "s2.dkim.test"] });
        let changes = made(body);
        let server = "0 shop-a-b-test.mail.protection.outlook.com.";
        assert_eq!(changes[0].0, "replace");
        assert_eq!(changes[0].2.as_deref(), Some(server));
        assert_eq!(
            changes[1].2.as_deref(),
            Some("v=spf1 include:spf.protection.outlook.com ~all")
        );
        assert_eq!(changes[2].1, "autodiscover.shop");
        assert_eq!(changes[4].1, "selector2._domainkey.shop");
        let whole = made(json!({ "provider": "microsoft" }));
        assert_eq!(
            (whole[2].0, whole[2].1.as_str()),
            ("replace", "autodiscover")
        );
    }

    #[test]
    fn wrong_values_are_named() {
        for (body, field) in [
            (
                json!({ "provider": "google", "domain": "other.test" }),
                "domain",
            ),
            (
                json!({ "provider": "google", "server": "no name" }),
                "server",
            ),
            (json!({ "provider": "google", "dkim": "p=abc" }), "dkim"),
            (
                json!({ "provider": "microsoft", "verification": "x" }),
                "verification",
            ),
            (
                json!({ "provider": "microsoft", "dkimTargets": ["a.test"] }),
                "dkimTargets",
            ),
        ] {
            let Err(e) = plan(&zone(), &wanted(&body).unwrap()) else {
                panic!("{field} was taken");
            };
            assert!(format!("{e:?}").contains(field), "{field}: {e:?}");
        }
    }

    #[test]
    fn an_spf_record_keeps_what_it_said() {
        assert_eq!(spf(None, "x.test"), "v=spf1 include:x.test ~all");
        let named = "v=spf1 include:X.test -all";
        assert_eq!(spf(Some(named), "x.test"), named);
        let sent_on = "v=spf1 redirect=y.test";
        assert_eq!(
            spf(Some(sent_on), "x.test"),
            "v=spf1 include:x.test redirect=y.test"
        );
        assert_eq!(spf(Some("v=spf1 a"), "x.test"), "v=spf1 a include:x.test");
    }
}
