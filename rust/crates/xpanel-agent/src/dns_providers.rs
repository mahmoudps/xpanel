//! DNS provider accounts of the server owner (Cloudflare): the saved API tokens, the domains
//! linked to their zones, and the records of a linked zone. A token or link is saved only after
//! Cloudflare confirmed it, and a token never leaves its file except on the way to Cloudflare.

use std::net::IpAddr;
use std::sync::Arc;

use axum::Router;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use xpanel_core::{ErrorCode, Result, XpanelError};
use xpanel_os::validate::normalize_hostname;

use crate::cloudflare::{self, is_token};
use crate::error::xpanel_err_detail;
use crate::host_call::{
    self as call, HostCall, invalid, new_id, plain_text, refused, revision, save, saved,
};
use crate::ports::now_iso_utc;
use crate::routes::AgentAppState;

const FILE: &str = "security-tools/dns-providers.json";
const ACCOUNTS_MAX: usize = 16;
const RECORD_TYPES: [&str; 5] = ["A", "AAAA", "CNAME", "TXT", "MX"];
const RECORD_PAGES: u32 = 5;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Account {
    id: String,
    #[serde(default = "cloudflare_name")]
    provider: String,
    label: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    token: String,
    #[serde(default)]
    token_id: String,
    #[serde(default)]
    created_at: String,
    #[serde(default)]
    verified_at: String,
}

fn cloudflare_name() -> String {
    "cloudflare".to_owned()
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Link {
    domain: String,
    account_id: String,
    #[serde(default)]
    zone_id: String,
    #[serde(default)]
    zone_name: String,
    #[serde(default)]
    linked_at: String,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
struct Providers {
    #[serde(default)]
    accounts: Vec<Account>,
    #[serde(default)]
    links: Vec<Link>,
}

pub(crate) fn routes() -> Router<Arc<AgentAppState>> {
    const BASE: &str = "/host/security-tools/dns-providers";
    let at = |path: &str| format!("{BASE}{path}");
    Router::new()
        .route(BASE, call::get(view))
        .route(&at("/accounts"), call::post(account_add))
        .route(&at("/accounts/remove"), call::post(account_remove))
        .route(&at("/links"), call::post(link_add))
        .route(&at("/links/remove"), call::post(link_remove))
        .route(&at("/zone"), call::get(zone_view))
        .route(&at("/purge"), call::post(purge))
        .route(&at("/records"), call::get(records_view))
        .route(
            &at("/records/create"),
            call::post(|op| record_write(op, true)),
        )
        .route(
            &at("/records/update"),
            call::post(|op| record_write(op, false)),
        )
        .route(&at("/records/remove"), call::post(record_remove))
}

fn load(op: &HostCall) -> Result<Providers> {
    Ok(saved(&op.state, FILE)?.unwrap_or_default())
}

/// The saved accounts and links without a token; the revision covers the same.
fn public(all: &Providers) -> Value {
    let mut shown = all.clone();
    for account in &mut shown.accounts {
        account.token.clear();
    }
    json!(shown)
}

fn shown(op: &HostCall, all: &Providers) -> Result<Value> {
    let mut view = public(all);
    let mut domains: Vec<String> = op
        .state
        .store
        .live()
        .list_domains(None)?
        .into_iter()
        .map(|d| d.name)
        .collect();
    domains.sort();
    domains.dedup();
    view["revision"] = json!(revision(&public(all)));
    view["domains"] = json!(domains);
    Ok(view)
}

async fn view(op: HostCall) -> Result<Value> {
    shown(&op, &load(&op)?)
}

fn change(op: &HostCall, edit: impl FnOnce(&mut Providers) -> Result<()>) -> Result<Value> {
    let mut all = load(op)?;
    op.require_revision(&revision(&public(&all)))?;
    edit(&mut all)?;
    save(&op.state, FILE, &all)?;
    shown(op, &all)
}

fn unknown_entry() -> XpanelError {
    refused(
        ErrorCode::NotFound,
        "entry_unknown",
        "this entry no longer exists",
    )
}

/// One provider account at Cloudflare's API.
struct Api<'a> {
    op: &'a HostCall,
    address: IpAddr,
    token: String,
}

impl<'a> Api<'a> {
    async fn new(op: &'a HostCall, token: &str) -> Result<Self> {
        Ok(Self {
            op,
            address: cloudflare::address().await?,
            token: token.to_owned(),
        })
    }

    async fn call(&self, method: &str, path: &str, body: Option<&Value>) -> Result<Value> {
        let body = body.map(Value::to_string);
        let executor = &self.op.state.executor;
        let body = body.as_deref();
        cloudflare::api_call(executor, self.address, &self.token, method, path, body).await
    }
}

/// The token an operator pasted. `/user/tokens/verify` answers only for user tokens, so an
/// account token is refused before any request.
fn user_token(pasted: &str) -> Result<&str> {
    let token = pasted.trim();
    if token.starts_with("cfat_") {
        return Err(invalid(
            "token_of_account",
            "this is a Cloudflare account API token; create a user API token in your Cloudflare profile",
        ));
    }
    if !is_token(token) {
        return Err(invalid(
            "token_invalid",
            "a Cloudflare user API token is required",
        ));
    }
    Ok(token)
}

fn is_provider_id(id: &str) -> bool {
    id.len() == 32 && id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

async fn account_add(op: HostCall) -> Result<Value> {
    let label = plain_text(&op.body, "label", 64)?;
    if label.is_empty() {
        return Err(invalid("name_required", "a name is required"));
    }
    let token = user_token(op.body["token"].as_str().unwrap_or(""))?.to_owned();
    op.require_revision(&revision(&public(&load(&op)?)))?;
    let api = Api::new(&op, &token).await?;
    let verified = api.call("GET", "/user/tokens/verify", None).await?;
    let token_id = verified["id"].as_str().filter(|id| is_provider_id(id));
    let Some(token_id) = token_id.filter(|_| verified["status"] == "active") else {
        return Err(refused(
            ErrorCode::PreconditionFailed,
            "token_inactive",
            "this Cloudflare token is not active",
        ));
    };
    let now = now_iso_utc();
    change(&op, |all| {
        if all.accounts.len() >= ACCOUNTS_MAX {
            return Err(refused(
                ErrorCode::Conflict,
                "list_full",
                "the list is full",
            ));
        }
        if all.accounts.iter().any(|a| a.token == token) {
            return Err(refused(
                ErrorCode::Conflict,
                "token_saved",
                "this token is already saved",
            ));
        }
        all.accounts.push(Account {
            id: new_id(),
            provider: cloudflare_name(),
            label,
            token_id: token_id.to_owned(),
            created_at: now.clone(),
            verified_at: now,
            token,
        });
        Ok(())
    })
}

async fn account_remove(op: HostCall) -> Result<Value> {
    let id = op.body["accountId"].as_str().unwrap_or("").to_owned();
    change(&op, |all| {
        let before = all.accounts.len();
        all.accounts.retain(|a| a.id != id);
        all.links.retain(|l| l.account_id != id);
        if all.accounts.len() == before {
            return Err(unknown_entry());
        }
        Ok(())
    })
}

fn domain_of(value: &Value) -> Result<String> {
    normalize_hostname(value.as_str().unwrap_or(""), "domain")
}

async fn link_add(op: HostCall) -> Result<Value> {
    let domain = domain_of(&op.body["domain"])?;
    let hosted = op.state.store.list_domains(None)?;
    if !hosted.iter().any(|d| d.name == domain) {
        return Err(refused(
            ErrorCode::NotFound,
            "domain_unknown",
            "this domain is not hosted on this server",
        ));
    }
    let all = load(&op)?;
    op.require_revision(&revision(&public(&all)))?;
    let wanted = op.body["accountId"].as_str().unwrap_or("");
    let account = all.accounts.iter().find(|a| a.id == wanted);
    let account = account.ok_or_else(unknown_entry)?.clone();
    if !is_token(&account.token) {
        return Err(no_token());
    }
    let api = Api::new(&op, &account.token).await?;
    let path = format!("/zones?name={domain}&per_page=5");
    let zones = cloudflare::zone_ids_named(&api.call("GET", &path, None).await?, &domain);
    let [zone_id] = zones.as_slice() else {
        return Err(refused(
            ErrorCode::NotFound,
            "zone_not_found",
            "this Cloudflare account has no zone with exactly this name",
        ));
    };
    change(&op, |all| {
        all.links.retain(|l| l.domain != domain);
        all.links.push(Link {
            account_id: account.id,
            zone_id: zone_id.clone(),
            zone_name: domain.clone(),
            linked_at: now_iso_utc(),
            domain,
        });
        all.links.sort_by(|a, b| a.domain.cmp(&b.domain));
        Ok(())
    })
}

fn no_token() -> XpanelError {
    refused(
        ErrorCode::PreconditionFailed,
        "token_missing",
        "this provider account has no saved API token; connect it again",
    )
}

async fn link_remove(op: HostCall) -> Result<Value> {
    let domain = domain_of(&op.body["domain"])?;
    change(&op, |all| {
        let before = all.links.len();
        all.links.retain(|l| l.domain != domain);
        if all.links.len() == before {
            return Err(unknown_entry());
        }
        Ok(())
    })
}

fn asked_domain(op: &HostCall) -> Result<String> {
    domain_of(&json!(op.query.get("domain")))
}

async fn zone_view(op: HostCall) -> Result<Value> {
    let domain = asked_domain(&op)?;
    let zones = op.state.store.list_dns_zones(None)?;
    let local = zones.iter().find(|z| z.name == domain);
    cloudflare::zone(
        &op.state.executor,
        op.state.store.root_dir(),
        std::slice::from_ref(&domain),
        &domain,
        local.map(|z| z.records.as_slice()),
    )
    .await
}

async fn purge(op: HostCall) -> Result<Value> {
    let domain = domain_of(&op.body["domain"])?;
    let root = op.state.store.root_dir();
    let owned = std::slice::from_ref(&domain);
    cloudflare::purge(&op.state.executor, root, owned, &domain).await
}

// Records

/// The zone of a linked domain and the API that writes into it.
async fn zone_of<'a>(op: &'a HostCall, domain: &str) -> Result<(String, Api<'a>)> {
    let owned = [domain.to_owned()];
    let (zone, token) = cloudflare::linked_zone(op.state.store.root_dir(), &owned, domain)?;
    Ok((zone, Api::new(op, &token).await?))
}

/// The fields of one record the page shows and sends back; `None` for a type it does not edit.
fn record_row(row: &Value) -> Option<Value> {
    let id = row["id"].as_str().filter(|id| is_provider_id(id))?;
    let kind = row["type"].as_str().filter(|t| RECORD_TYPES.contains(t))?;
    let content = row["content"].as_str().filter(|c| c.len() <= 4096)?;
    Some(json!({
        "recordId": id,
        "type": kind,
        "host": row["name"].as_str()?,
        "content": content,
        "ttl": row["ttl"].as_u64()?,
        "proxied": row["proxied"] == true,
        "proxiable": row["proxiable"] == true,
        "priority": row["priority"].as_u64(),
        "comment": row["comment"].as_str().unwrap_or(""),
    }))
}

async fn records_view(op: HostCall) -> Result<Value> {
    if !op.query.contains_key("domain") {
        return Ok(json!({ "domain": null, "zoneId": null, "records": [], "truncated": false }));
    }
    let domain = asked_domain(&op)?;
    let (zone_id, api) = zone_of(&op, &domain).await?;
    let (mut records, mut truncated) = (Vec::new(), false);
    for page in 1..=RECORD_PAGES {
        let path = format!("/zones/{zone_id}/dns_records?per_page=100&page={page}");
        let answer = api.call("GET", &path, None).await?;
        let rows = answer.as_array().ok_or_else(cloudflare::unrecognized)?;
        records.extend(rows.iter().filter_map(record_row));
        if rows.len() < 100 {
            break;
        }
        truncated = page == RECORD_PAGES;
    }
    Ok(json!({
        "domain": domain, "zoneId": zone_id, "records": records, "truncated": truncated,
    }))
}

/// One record as Cloudflare stores it, checked against its zone.
fn record_fields(body: &Value, zone: &str) -> Result<Value> {
    let bad = |message: &str| invalid("record_invalid", message);
    let kind = body["type"].as_str().unwrap_or("");
    if !RECORD_TYPES.contains(&kind) {
        return Err(bad("the record type must be A, AAAA, CNAME, TXT or MX"));
    }
    let name = body["host"].as_str().unwrap_or("").trim().to_lowercase();
    let label = |l: &str| {
        l == "*"
            || ((1..=63).contains(&l.len())
                && l.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_')))
    };
    let inside = name == zone || name.ends_with(&format!(".{zone}"));
    if !inside || name.len() > 253 || !name.split('.').all(label) {
        return Err(bad("the record name must be inside the zone"));
    }
    let proxied = body["proxied"] == true;
    if proxied && !matches!(kind, "A" | "AAAA" | "CNAME") {
        return Err(bad("only A, AAAA and CNAME records can be proxied"));
    }
    let content = body["content"].as_str().unwrap_or("").trim();
    let fits = match kind {
        "A" => content.parse::<std::net::Ipv4Addr>().is_ok(),
        "AAAA" => content.parse::<std::net::Ipv6Addr>().is_ok(),
        "TXT" => (1..=2048).contains(&content.len()) && !content.chars().any(char::is_control),
        _ => {
            content.len() <= 253
                && content.contains('.')
                && content.trim_end_matches('.').split('.').all(label)
        }
    };
    if !fits {
        return Err(bad("the record value does not fit its type"));
    }
    let ttl = body["ttl"].as_u64().unwrap_or(0);
    if ttl != 1 && !(60..=86_400).contains(&ttl) {
        return Err(bad(
            "the TTL must be 1 (automatic) or from 60 to 86400 seconds",
        ));
    }
    let mut record = json!({
        "type": kind,
        "name": name,
        "content": content,
        // A proxied record always has the automatic TTL.
        "ttl": if proxied { 1 } else { ttl },
        "proxied": proxied,
        "comment": plain_text(body, "comment", 100)?,
    });
    if kind == "MX" {
        let priority = body["priority"].as_u64().filter(|p| *p <= 65_535);
        let priority =
            priority.ok_or_else(|| bad("an MX record needs a priority from 0 to 65535"))?;
        record["priority"] = json!(priority);
    }
    Ok(record)
}

fn unknown_outcome() -> XpanelError {
    xpanel_err_detail(
        ErrorCode::ServiceUnavailable,
        "the record outcome is unknown; check the Cloudflare dashboard before retrying",
        &[
            ("stateChanged", json!(true)),
            ("verificationRequired", json!(true)),
            ("unknownOutcome", json!(true)),
        ],
    )
}

/// A write that got no answer may still have reached Cloudflare.
fn unanswered(e: XpanelError) -> XpanelError {
    if e.detail.get("reason") == Some(&json!("provider_unreachable")) {
        return unknown_outcome();
    }
    e
}

fn record_id(op: &HostCall) -> Result<&str> {
    let id = op.body["recordId"].as_str().filter(|id| is_provider_id(id));
    id.ok_or_else(|| invalid("record_invalid", "a Cloudflare record id is required"))
}

async fn record_write(op: HostCall, create: bool) -> Result<Value> {
    let domain = domain_of(&op.body["domain"])?;
    let record = record_fields(&op.body, &domain)?;
    let (zone_id, api) = zone_of(&op, &domain).await?;
    let base = format!("/zones/{zone_id}/dns_records");
    let sent = if create {
        api.call("POST", &base, Some(&record)).await
    } else {
        let path = format!("{base}/{}", record_id(&op)?);
        api.call("PUT", &path, Some(&record)).await
    };
    let sent = sent.map_err(unanswered)?;
    let id = sent["id"].as_str().filter(|id| is_provider_id(id));
    let path = format!("{base}/{}", id.ok_or_else(unknown_outcome)?);
    let back = api.call("GET", &path, None).await;
    let back = back.map_err(|_| unknown_outcome())?;
    let same = ["type", "name", "ttl", "proxied"]
        .iter()
        .all(|field| back[*field] == record[*field]);
    let saved = record_row(&back).filter(|_| same);
    let saved = saved.ok_or_else(unknown_outcome)?;
    Ok(json!({ "domain": domain, "record": saved }))
}

async fn record_remove(op: HostCall) -> Result<Value> {
    let domain = domain_of(&op.body["domain"])?;
    let id = record_id(&op)?;
    let (zone_id, api) = zone_of(&op, &domain).await?;
    let path = format!("/zones/{zone_id}/dns_records/{id}");
    let gone = api.call("DELETE", &path, None).await.map_err(unanswered)?;
    if gone["id"] != json!(id) {
        return Err(unknown_outcome());
    }
    Ok(json!({ "domain": domain, "removed": id }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_saved_token_is_never_shown_and_changes_no_revision() {
        let mut all: Providers = serde_json::from_value(json!({
            "accounts": [{ "id": "a", "label": "Main", "token": "t".repeat(40) }], "links": [],
        }))
        .unwrap();
        let first = revision(&public(&all));
        assert!(!public(&all).to_string().contains("tttt"));
        all.accounts[0].token = "u".repeat(40);
        assert_eq!(revision(&public(&all)), first);
    }

    #[test]
    fn a_user_token_is_taken_in_both_formats_and_an_account_token_is_not() {
        let body = "Ab3_-".repeat(8);
        for token in [body.clone(), format!("cfut_{body}1a2B3c4D")] {
            assert_eq!(user_token(&format!(" {token}\n")).unwrap(), token);
        }
        let account = user_token(&format!("cfat_{body}1a2B3c4D")).unwrap_err();
        assert_eq!(account.detail["reason"], "token_of_account");
        for bad in [
            body[1..].to_owned(),
            "a".repeat(129),
            format!("cfut_{body} 1a2B"),
            format!("cfut_{body}\n1a2B"),
        ] {
            let refused = user_token(&bad).unwrap_err();
            assert_eq!(refused.detail["reason"], "token_invalid", "{bad:?}");
        }
    }

    #[test]
    fn a_record_stays_in_its_zone_and_fits_its_type() {
        let of = |kind: &str, host: &str, content: &str| {
            let body = json!({
                "type": kind, "host": host, "content": content, "ttl": 300,
                "proxied": false, "priority": 10, "comment": "",
            });
            record_fields(&body, "example.com")
        };
        assert_eq!(of("A", "www.example.com", "192.0.2.1").unwrap()["ttl"], 300);
        assert_eq!(
            of("MX", "example.com", "mx.example.net").unwrap()["priority"],
            10
        );
        assert!(of("TXT", "*.example.com", "v=spf1 -all").is_ok());
        for (kind, host, content) in [
            ("A", "www.example.net", "192.0.2.1"),
            ("A", "badexample.com", "192.0.2.1"),
            ("A", "www.example.com", "2001:db8::1"),
            ("CNAME", "www.example.com", "not a name"),
            ("NS", "example.com", "ns.example.net"),
        ] {
            assert!(of(kind, host, content).is_err(), "{kind} {host} {content}");
        }
    }
}
