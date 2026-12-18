//! Campaign sending (WHM, Email, Campaigns). Each minute the agent sends every started campaign
//! at its own rate and runs the due flow steps, through the local MTA; delivery results come back
//! from the mail log (`outbound_usage`). Every message carries a signed unsubscribe link to the
//! public `/mail/unsubscribe` page, whose key only root can read.

use std::collections::{HashMap, HashSet};
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use hmac::{Hmac, KeyInit, Mac};
use serde_json::{Value, json};
use sha2::Sha256;
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;
use xpanel_core::{ErrorCode, Locale, Result, XpanelError};
use xpanel_state::mail_marketing::{
    Counters, FILE, FlowEntry, MAX_FLOW_RUNS, MAX_SUPPRESSED, MESSAGE_PREFIX, MarketingFile,
    MarketingRun, RUN_FILE, Step, Suppressed, Template, UNSUBSCRIBE_PATH, html_value, read,
    read_run, render,
};
use xpanel_state::{MutationOptions, StateStore, format_iso_utc};

use crate::crypto_util::{constant_time_eq, hex_encode};
use crate::mail_policy::CampaignOutcome;
use crate::routes::AgentAppState;

pub const INTERVAL_SECS: u64 = 60;
const KEY_FILE: &str = "mail/marketing-key";
/// Due flow steps one tick runs.
const FLOW_STEPS_PER_TICK: usize = 60;

/// The agent's changes to the workspace and run files: the tick, the log tick and the page.
static FILES: Mutex<()> = Mutex::new(());

fn server_dir(store: &StateStore) -> PathBuf {
    store.root().join(xpanel_state::paths::SERVER_DIR)
}

fn change_file<T>(store: &StateStore, change: impl FnOnce(&mut MarketingFile) -> T) -> Result<T> {
    let _guard = FILES.lock().unwrap_or_else(|p| p.into_inner());
    let (mut file, _) = read(store)?;
    let out = change(&mut file);
    store.write_json(
        &format!("server/{FILE}"),
        &file,
        0o640,
        &MutationOptions::default(),
    )?;
    Ok(out)
}

fn change_run<T>(store: &StateStore, change: impl FnOnce(&mut MarketingRun) -> T) -> Result<T> {
    let _guard = FILES.lock().unwrap_or_else(|p| p.into_inner());
    let mut run = read_run(store);
    let out = change(&mut run);
    crate::state_store::atomic_write_json(&server_dir(store).join(RUN_FILE), &run, 0o640)?;
    Ok(out)
}

fn unhex(s: &str) -> Option<Vec<u8>> {
    (s.len().is_multiple_of(2) && s.bytes().all(|b| b.is_ascii_hexdigit()))
        .then(|| {
            (0..s.len())
                .step_by(2)
                .map(|i| u8::from_str_radix(&s[i..i + 2], 16).ok())
                .collect()
        })
        .flatten()
}

/// The unsubscribe signing key, created on first use: 32 random bytes, root-only.
fn signing_key(store: &StateStore) -> Result<Vec<u8>> {
    let path = server_dir(store).join(KEY_FILE);
    let _guard = FILES.lock().unwrap_or_else(|p| p.into_inner());
    if let Some(key) = std::fs::read_to_string(&path)
        .ok()
        .and_then(|t| unhex(t.trim()))
        .filter(|k| k.len() == 32)
    {
        return Ok(key);
    }
    let mut key = vec![0u8; 32];
    std::fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut key))
        .map_err(|_| {
            XpanelError::new(
                ErrorCode::ServiceUnavailable,
                "no random source for the unsubscribe key",
            )
        })?;
    crate::state_store::atomic_write_root_only(
        &path,
        format!("{}\n", hex_encode(&key)).as_bytes(),
    )?;
    Ok(key)
}

fn mac(key: &[u8], group: &str, address: &str) -> String {
    let mut m = <Hmac<Sha256> as KeyInit>::new_from_slice(key).expect("hmac accepts any key");
    m.update(format!("mail-unsubscribe\0{group}\0{address}").as_bytes());
    hex_encode(&m.finalize().into_bytes())
}

/// A signed capability for one address in one group: `<group>.<hex address>.<hex HMAC>`. It
/// carries no account and only `[0-9a-f.-]`.
pub fn token(key: &[u8], group: &str, address: &str) -> String {
    format!(
        "{group}.{}.{}",
        hex_encode(address.as_bytes()),
        mac(key, group, address)
    )
}

/// The group and address a token signs, or `None` for anything else.
pub fn read_token(key: &[u8], token: &str) -> Option<(String, String)> {
    let mut parts = token.split('.');
    let (Some(group), Some(address), Some(sig), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return None;
    };
    if token.len() > 1024 || group.is_empty() {
        return None;
    }
    let address = String::from_utf8(unhex(address)?).ok()?;
    constant_time_eq(mac(key, group, &address).as_bytes(), sig.as_bytes())
        .then(|| (group.to_owned(), address))
}

fn page(locale: Locale, title: &str, form: &str) -> String {
    let title = html_value(title);
    format!(
        "<!doctype html><html lang=\"{}\" dir=\"{}\"><head><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width\"><meta name=\"robots\" content=\"noindex\"><title>{title}</title></head><body><h1>{title}</h1>{form}</body></html>",
        locale.as_str(),
        if locale == Locale::Ar { "rtl" } else { "ltr" },
    )
}

/// `GET|POST /mail/unsubscribe?t=<token>&lang=<en|ar>`: a link scanner's GET only shows the
/// button; the recipient's POST, or a mail client's RFC 8058 one-click POST, unsubscribes the
/// address from the group. Returns the status and the page; an unknown token is a bare 404.
pub fn unsubscribe(store: &StateStore, post: bool, query: &str) -> (u16, String) {
    let mut token = String::new();
    let mut locale = Locale::En;
    for (k, v) in url::form_urlencoded::parse(query.as_bytes()) {
        match k.as_ref() {
            "t" => token = v.into_owned(),
            "lang" => locale = xpanel_core::i18n::lookup_locale(&v).unwrap_or(Locale::En),
            _ => {}
        }
    }
    let t = xpanel_core::translator(locale);
    let Ok(key) = signing_key(store) else {
        return (503, String::new());
    };
    let Some((group, address)) = read_token(&key, &token) else {
        return (404, String::new());
    };
    if !post {
        let form = format!(
            "<form method=\"post\" action=\"{}\"><button type=\"submit\">{}</button></form>",
            html_value(&format!("{UNSUBSCRIBE_PATH}?t={token}")),
            html_value(&t.t("Unsubscribe")),
        );
        return (
            200,
            page(locale, &t.t("Unsubscribe from this list?"), &form),
        );
    }
    let done = change_file(store, |f| {
        if let Some(s) = f.subscribers.iter_mut().find(|s| s.address == address) {
            s.groups.retain(|g| *g != group);
        }
    });
    match done {
        Ok(()) => (
            200,
            page(locale, &t.t("You are unsubscribed from this list."), ""),
        ),
        Err(_) => (503, String::new()),
    }
}

/// `POST /host/mail/marketing/prepare`: before a campaign starts or a flow turns on, the host
/// must have a local MTA, and the unsubscribe key must exist.
pub fn prepare(store: &StateStore) -> Result<Value> {
    if !Path::new(crate::schedulers::SENDMAIL).exists() {
        return Err(XpanelError::with_detail(
            ErrorCode::EngineUnavailable,
            "campaign mail needs the local mail server, and /usr/sbin/sendmail is not installed",
            [("reason".to_owned(), json!("host_gated"))].into(),
        ));
    }
    signing_key(store)?;
    Ok(json!({ "ok": true }))
}

/// One campaign or flow message, ready for the MTA.
pub(crate) struct Outgoing<'a> {
    pub from_name: &'a str,
    pub from_address: &'a str,
    pub to: &'a str,
    pub message: Value,
    pub message_id: String,
    pub unsubscribe: String,
}

/// Where the tick sends: the local MTA and public HTTPS in production, a recorder in tests.
pub(crate) trait Outbox {
    /// `Err("refused")` fails this recipient only; any other error stops the minute.
    async fn send(&mut self, m: &Outgoing<'_>) -> std::result::Result<(), &'static str>;
    /// The webhook's HTTP status.
    async fn webhook(&mut self, url: &str, body: &str) -> std::result::Result<u16, &'static str>;
}

struct HostOutbox<'a>(&'a crate::executor::LinuxHostExecutor);

impl Outbox for HostOutbox<'_> {
    async fn send(&mut self, m: &Outgoing<'_>) -> std::result::Result<(), &'static str> {
        let list = format!("<{}>", m.unsubscribe);
        let composed = crate::schedulers::compose(
            m.from_name,
            m.from_address,
            m.to,
            m.message["subject"].as_str().unwrap_or(""),
            m.message["text"].as_str().unwrap_or(""),
            m.message["html"].as_str(),
            &[
                ("Message-ID", &m.message_id),
                ("List-Unsubscribe", &list),
                ("List-Unsubscribe-Post", "List-Unsubscribe=One-Click"),
                ("Precedence", "bulk"),
            ],
        )
        .map_err(|_| "refused")?;
        crate::schedulers::deliver(self.0, composed)
            .await
            .map_err(|_| "unreachable")
    }

    async fn webhook(&mut self, url: &str, body: &str) -> std::result::Result<u16, &'static str> {
        let headers = [("content-type".to_owned(), "application/json".to_owned())];
        let req = crate::alerts::HttpsRequest {
            method: "POST",
            url,
            headers: &headers,
            body: Some(body),
        };
        crate::alerts::https_request(self.0, &req)
            .await
            .map(|(status, _)| status)
            .map_err(|(code, _)| code)
    }
}

fn domain_of(address: &str) -> &str {
    address.rsplit_once('@').map_or("", |(_, d)| d)
}

fn message_id(kind: char, id: &str, sequence: u64, from: &str) -> String {
    let short = id.get(..8).unwrap_or(id);
    format!(
        "<{MESSAGE_PREFIX}{kind}{short}-{sequence}@{}>",
        domain_of(from)
    )
}

/// The scheduler: one minute of sending.
pub async fn tick(st: &AgentAppState) -> Result<String> {
    let store = crate::autossl::open_store(st);
    run(
        &store,
        OffsetDateTime::now_utc(),
        &mut HostOutbox(&st.executor),
    )
    .await
}

/// Each due campaign sends up to its rate, then due flow steps run. Nothing here waits for
/// delivery; the log tick reads the results back.
pub(crate) async fn run(
    store: &StateStore,
    now: OffsetDateTime,
    outbox: &mut impl Outbox,
) -> Result<String> {
    let (file, _) = read(store)?;
    if file.campaigns.is_empty() && file.flows.is_empty() {
        return Ok("idle".to_owned());
    }
    let key = signing_key(store)?;
    let link = |group: &str, to: &str| {
        file.origin
            .as_ref()
            .map(|o| format!("{o}{UNSUBSCRIBE_PATH}?t={}", token(&key, group, to)))
    };
    let blocked: HashSet<&str> = file.suppressed.iter().map(|s| s.address.as_str()).collect();
    let templates: HashMap<&str, &Template> =
        file.templates.iter().map(|t| (t.id.as_str(), t)).collect();
    let now_iso = format_iso_utc(now);
    let at = |iso: &str| OffsetDateTime::parse(iso, &Rfc3339).ok();
    let (mut sent, mut failed) = (0u64, 0u64);

    // Counters of removed campaigns and flows go; members who joined an enabled flow's group
    // since the last tick start it.
    change_run(store, |r| {
        r.campaigns
            .retain(|id, _| file.campaigns.iter().any(|c| c.id == *id));
        r.flows
            .retain(|id, _| file.flows.iter().any(|f| f.id == *id));
        r.runs
            .retain(|e| file.flows.iter().any(|f| f.id == e.flow_id));
        for flow in &file.flows {
            let row = r.flows.entry(flow.id.clone()).or_default();
            if !flow.enabled {
                row.members = None;
                continue;
            }
            let members: Vec<String> = file
                .subscribers
                .iter()
                .filter(|s| s.groups.contains(&flow.group_id))
                .map(|s| s.address.clone())
                .collect();
            if let Some(seen) = &row.members {
                let seen: HashSet<&String> = seen.iter().collect();
                for address in members.iter().filter(|m| !seen.contains(m)) {
                    if r.runs.len() < MAX_FLOW_RUNS {
                        r.runs.push(FlowEntry {
                            flow_id: flow.id.clone(),
                            address: address.clone(),
                            step: 0,
                            due_at: now_iso.clone(),
                        });
                    }
                }
            }
            row.members = Some(members);
        }
    })?;

    let due = file.campaigns.iter().filter(|c| {
        c.status == "sending"
            || (c.status == "scheduled"
                && c.scheduled_at
                    .as_deref()
                    .and_then(at)
                    .is_some_and(|t| t <= now))
    });
    for c in due {
        let template = templates.get(c.template_id.as_str());
        let (Some(template), Some(_)) = (template, &file.origin) else {
            let reason = if template.is_some() {
                "public_origin_required"
            } else {
                "template_missing"
            };
            change_run(store, |r| {
                r.campaigns.entry(c.id.clone()).or_default().last_error = Some(reason.to_owned())
            })?;
            continue;
        };
        let mut audience: Vec<&str> = file
            .subscribers
            .iter()
            .filter(|s| s.status == "subscribed" && s.groups.contains(&c.group_id))
            .map(|s| s.address.as_str())
            .collect();
        audience.sort_unstable();
        let progress = read_run(store)
            .campaigns
            .get(&c.id)
            .cloned()
            .unwrap_or_default();
        let left: Vec<&str> = audience
            .into_iter()
            .filter(|a| progress.cursor.as_deref().is_none_or(|cur| *a > cur))
            .collect();
        let (mut tally, mut error, mut offset) = (Counters::default(), None, 0u64);
        let mut cursor = progress.cursor.clone();
        for to in left.iter().take(c.rate_per_minute as usize) {
            if blocked.contains(to) {
                tally.skipped += 1;
            } else {
                let unsubscribe = link(&c.group_id, to).unwrap_or_default();
                let out = Outgoing {
                    from_name: &c.from_name,
                    from_address: &c.from_address,
                    to,
                    message: render(template, &c.subject, to, &unsubscribe),
                    message_id: message_id('c', &c.id, progress.position + offset, &c.from_address),
                    unsubscribe,
                };
                match outbox.send(&out).await {
                    Ok(()) => tally.sent += 1,
                    Err("refused") => {
                        tally.failed += 1;
                        error = Some("refused");
                    }
                    // A mail server that cannot take mail stops this minute; the next continues.
                    Err(e) => {
                        error = Some(e);
                        break;
                    }
                }
            }
            offset += 1;
            cursor = Some((*to).to_owned());
        }
        let finished = offset as usize >= left.len();
        (sent, failed) = (sent + tally.sent, failed + tally.failed);
        change_run(store, |r| {
            let row = r.campaigns.entry(c.id.clone()).or_default();
            row.position = progress.position + offset;
            row.cursor = cursor;
            row.counters.sent += tally.sent;
            row.counters.failed += tally.failed;
            row.counters.skipped += tally.skipped;
            row.last_error = error.map(str::to_owned);
        })?;
        if finished || c.status == "scheduled" {
            change_file(store, |f| {
                if let Some(row) = f.campaigns.iter_mut().find(|x| x.id == c.id)
                    && row.status != "paused"
                {
                    row.status = if finished { "finished" } else { "sending" }.into();
                }
            })?;
        }
    }

    let due: Vec<FlowEntry> = read_run(store)
        .runs
        .into_iter()
        .filter(|e| at(&e.due_at).is_some_and(|t| t <= now))
        .take(FLOW_STEPS_PER_TICK)
        .collect();
    for entry in due {
        let flow = file.flows.iter().find(|f| f.id == entry.flow_id);
        let step = flow.and_then(|f| f.steps.get(entry.step));
        let eligible = flow.is_some_and(|f| {
            f.enabled
                && file.subscribers.iter().any(|s| {
                    s.address == entry.address
                        && s.status == "subscribed"
                        && s.groups.contains(&f.group_id)
                })
        }) && !blocked.contains(entry.address.as_str());
        let mut next_at = now;
        let (mut flow_sent, mut flow_failed, mut hooks) = (0, 0, 0);
        match (flow, step) {
            (Some(_), Some(Step::Delay { minutes })) if eligible => {
                next_at = now + time::Duration::minutes(*minutes as i64);
            }
            (Some(f), Some(Step::Send { template_id })) if eligible => {
                let sequence = change_run(store, |r| {
                    r.sequence += 1;
                    r.sequence
                })?;
                let delivered = match (
                    templates.get(template_id.as_str()),
                    link(&f.group_id, &entry.address),
                ) {
                    (Some(t), Some(unsubscribe)) => {
                        let out = Outgoing {
                            from_name: &f.from_name,
                            from_address: &f.from_address,
                            to: &entry.address,
                            message: render(t, "", &entry.address, &unsubscribe),
                            message_id: message_id('f', &f.id, sequence, &f.from_address),
                            unsubscribe,
                        };
                        outbox.send(&out).await.is_ok()
                    }
                    _ => false,
                };
                if delivered {
                    flow_sent = 1;
                } else {
                    flow_failed = 1;
                }
            }
            (Some(f), Some(Step::Webhook { url })) if eligible => {
                let body = json!({ "event": "mail.flow.step", "flow": f.name, "address": entry.address, "at": now_iso }).to_string();
                match outbox.webhook(url, &body).await {
                    Ok(status) if (200..300).contains(&status) => hooks = 1,
                    _ => flow_failed = 1,
                }
            }
            _ => {}
        }
        (sent, failed) = (sent + flow_sent, failed + flow_failed);
        let last = flow.map_or(0, |f| f.steps.len());
        change_run(store, |r| {
            if let Some(f) = flow {
                let row = r.flows.entry(f.id.clone()).or_default();
                row.counters.sent += flow_sent;
                row.counters.failed += flow_failed;
                row.webhooks += hooks;
            }
            let Some(at) = r.runs.iter().position(|e| *e == entry) else {
                return;
            };
            if !eligible || entry.step + 1 >= last {
                r.runs.remove(at);
            } else {
                r.runs[at].step += 1;
                r.runs[at].due_at = format_iso_utc(next_at);
            }
        })?;
    }
    Ok(format!("{sent} sent, {failed} failed"))
}

/// Delivery results from the log feed the counters; a bounced or expired message suppresses
/// its address.
pub fn apply_outcomes(store: &StateStore, rows: &[CampaignOutcome], now: &str) -> Result<()> {
    let (file, _) = read(store)?;
    if rows.is_empty() || (file.campaigns.is_empty() && file.flows.is_empty()) {
        return Ok(());
    }
    let owner = |id: &str| {
        let rest = id.strip_prefix(MESSAGE_PREFIX)?;
        let (kind, short) = (rest.get(..1)?, rest.get(1..9)?);
        match kind {
            "c" => file
                .campaigns
                .iter()
                .find(|c| c.id.starts_with(short))
                .map(|c| ('c', c.id.clone())),
            "f" => file
                .flows
                .iter()
                .find(|f| f.id.starts_with(short))
                .map(|f| ('f', f.id.clone())),
            _ => None,
        }
    };
    change_run(store, |r| {
        for row in rows.iter().filter(|r| r.status != "deferred") {
            let counters = match owner(&row.message_id) {
                Some(('c', id)) => &mut r.campaigns.entry(id).or_default().counters,
                Some((_, id)) => &mut r.flows.entry(id).or_default().counters,
                None => continue,
            };
            if row.status == "sent" {
                counters.delivered += 1;
            } else {
                counters.bounced += 1;
            }
        }
    })?;
    let failed: Vec<&CampaignOutcome> = rows
        .iter()
        .filter(|r| matches!(r.status.as_str(), "bounced" | "expired"))
        .filter(|r| owner(&r.message_id).is_some())
        .filter(|r| !file.suppressed.iter().any(|s| s.address == r.recipient))
        .collect();
    if !failed.is_empty() {
        change_file(store, |f| {
            for row in failed {
                if f.suppressed.len() < MAX_SUPPRESSED
                    && !f.suppressed.iter().any(|s| s.address == row.recipient)
                {
                    f.suppressed.push(Suppressed {
                        address: row.recipient.clone(),
                        reason: if row.status == "expired" {
                            "deferred"
                        } else {
                            "bounced"
                        }
                        .into(),
                        at: now.to_owned(),
                    });
                }
            }
        })?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use time::macros::datetime;

    #[derive(Default)]
    struct Recorder {
        sent: Vec<(String, String, String)>,
        hooks: Vec<(String, String)>,
    }

    impl Outbox for Recorder {
        async fn send(&mut self, m: &Outgoing<'_>) -> std::result::Result<(), &'static str> {
            if m.to.starts_with("refused") {
                return Err("refused");
            }
            self.sent.push((
                m.to.to_owned(),
                m.message_id.clone(),
                m.message["text"].as_str().unwrap_or("").to_owned(),
            ));
            Ok(())
        }

        async fn webhook(
            &mut self,
            url: &str,
            body: &str,
        ) -> std::result::Result<u16, &'static str> {
            self.hooks.push((url.to_owned(), body.to_owned()));
            Ok(204)
        }
    }

    fn store() -> (StateStore, PathBuf) {
        let dir = std::env::temp_dir().join(format!("xp-marketing-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        (StateStore::from_root(&dir), dir)
    }

    #[tokio::test]
    async fn the_tick_sends_at_the_rate_from_a_cursor_and_reads_results_back() {
        let (store, dir) = store();
        let subscriber = |a: &str, g: &str| json!({ "address": a, "groups": [g], "status": "subscribed", "addedAt": "2026-12-16T00:00:00.000Z" });
        let file = json!({
            "version": 1,
            "origin": "https://panel.example.test:2087",
            "groups": [{ "id": "g1", "name": "News" }, { "id": "g2", "name": "Trial" }],
            "subscribers": [
                subscriber("c@x.test", "g1"), subscriber("a@x.test", "g1"),
                subscriber("b@x.test", "g1"), subscriber("refused@x.test", "g1"),
                subscriber("old@x.test", "g2"),
            ],
            "suppressed": [{ "address": "b@x.test", "reason": "manual", "at": "2026-12-16T00:00:00.000Z" }],
            "templates": [{ "id": "t1", "name": "T", "subject": "Hi", "text": "Hello {address}", "html": "" }],
            "campaigns": [{
                "id": "0123abcd-0000-4000-8000-000000000000", "name": "Launch", "fromAddress": "news@shop.test",
                "fromName": "Shop", "subject": "", "groupId": "g1", "templateId": "t1", "ratePerMinute": 2,
                "scheduledAt": null, "status": "sending", "createdAt": "2026-12-16T00:00:00.000Z",
            }],
            "flows": [{
                "id": "f0000000-0000-4000-8000-000000000000", "name": "Welcome", "groupId": "g2",
                "fromAddress": "news@shop.test", "fromName": "Shop", "enabled": true,
                "steps": [{ "type": "webhook", "url": "https://hooks.example.com/x" }, { "type": "send", "templateId": "t1" }],
            }],
        });
        store.server_settings().write_json(FILE, &file).unwrap();
        let now = datetime!(2026-12-16 10:00 UTC);
        let mut out = Recorder::default();

        // First minute: two addresses in order, the suppressed one skipped; the flow only notes
        // who is already in its group.
        assert_eq!(
            run(&store, now, &mut out).await.unwrap(),
            "1 sent, 0 failed"
        );
        assert_eq!(out.sent.len(), 1);
        assert_eq!(out.sent[0].0, "a@x.test");
        assert_eq!(out.sent[0].1, "<xpm-c0123abcd-0@shop.test>");
        let link = out.sent[0].2.rsplit('\n').next().unwrap().to_owned();
        let token = link
            .strip_prefix("https://panel.example.test:2087/mail/unsubscribe?t=")
            .unwrap();
        let key = signing_key(&store).unwrap();
        assert_eq!(
            read_token(&key, token),
            Some(("g1".to_owned(), "a@x.test".to_owned()))
        );
        assert_eq!(read_token(&key, &token.replace("g1.", "g2.")), None);
        let r = read_run(&store);
        let c = &r.campaigns["0123abcd-0000-4000-8000-000000000000"];
        assert_eq!((c.position, c.cursor.as_deref()), (2, Some("b@x.test")));
        assert_eq!((c.counters.sent, c.counters.skipped), (1, 1));
        assert!(r.runs.is_empty());

        // A new member starts the flow; the second minute finishes the campaign.
        let mut f = read(&store).unwrap().0;
        f.subscribers[0].groups.push("g2".into());
        store.server_settings().write_json(FILE, &f).unwrap();
        let later = now + time::Duration::minutes(1);
        assert_eq!(
            run(&store, later, &mut out).await.unwrap(),
            "1 sent, 1 failed"
        );
        assert_eq!(out.sent[1].0, "c@x.test");
        assert_eq!(out.hooks.len(), 1);
        assert!(out.hooks[0].1.contains(r#""address":"c@x.test""#));
        let r = read_run(&store);
        let c = &r.campaigns["0123abcd-0000-4000-8000-000000000000"];
        assert_eq!((c.counters.sent, c.counters.failed), (2, 1));
        assert_eq!(c.last_error.as_deref(), Some("refused"));
        assert_eq!(read(&store).unwrap().0.campaigns[0].status, "finished");
        assert_eq!(r.runs.len(), 1);
        assert_eq!(r.runs[0].step, 1);
        assert_eq!(r.flows["f0000000-0000-4000-8000-000000000000"].webhooks, 1);

        // Results from the log: a delivery counts, a bounce counts and suppresses.
        let outcome = |id: &str, to: &str, status: &str| CampaignOutcome {
            message_id: id.into(),
            recipient: to.into(),
            status: status.into(),
        };
        apply_outcomes(
            &store,
            &[
                outcome("xpm-c0123abcd-0@shop.test", "a@x.test", "sent"),
                outcome("xpm-c0123abcd-3@shop.test", "c@x.test", "bounced"),
                outcome("xpm-c0123abcd-1@shop.test", "z@x.test", "deferred"),
            ],
            "2026-12-16T10:02:00.000Z",
        )
        .unwrap();
        let c = read_run(&store).campaigns["0123abcd-0000-4000-8000-000000000000"].clone();
        assert_eq!((c.counters.delivered, c.counters.bounced), (1, 1));
        let suppressed = read(&store).unwrap().0.suppressed;
        assert_eq!(
            (
                suppressed[1].address.as_str(),
                suppressed[1].reason.as_str()
            ),
            ("c@x.test", "bounced")
        );

        // The page: GET shows the button, POST leaves the group.
        let (status, html) = unsubscribe(&store, false, &format!("t={token}&lang=ar"));
        assert_eq!(status, 200);
        assert!(html.contains(r#"dir="rtl""#) && html.contains("<form method=\"post\""));
        assert_eq!(unsubscribe(&store, true, "t=g1.00.00").0, 404);
        assert_eq!(unsubscribe(&store, true, &format!("t={token}")).0, 200);
        let f = read(&store).unwrap().0;
        assert!(
            f.subscribers
                .iter()
                .any(|s| s.address == "a@x.test" && s.groups.is_empty())
        );
        let _ = std::fs::remove_dir_all(dir);
    }
}
