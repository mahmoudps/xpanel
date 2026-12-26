//! Server mail policy on the host: the saved sections the compiler renders, the spam filter the
//! host runs, and the observed state of each saved section.

use std::path::Path;

use serde_json::{Value, json};
use xpanel_core::{ErrorCode, Result, XpanelError};
use xpanel_os::XpanelOsProfile;
use xpanel_os::mail_policy::{self, MailPolicy, SpamEngine};

use crate::executor::LinuxHostExecutor;
use crate::ports::StateSnapshot;

/// Every saved section and the archive policy of each of `snapshot`'s accounts, validated again;
/// a malformed file stops the generation for review.
pub fn read_saved(state_root: &Path, snapshot: &StateSnapshot) -> Result<MailPolicy> {
    let store = xpanel_state::ServerSettingsStore::from_root(state_root);
    let mut policy = MailPolicy::default();
    for section in mail_policy::SECTIONS {
        let Some(saved) = store.read_value_if_exists(&mail_policy::section_path(section))? else {
            continue;
        };
        let parsed = mail_policy::parse(section, &saved["policy"]).map_err(|field| {
            XpanelError::new(
                ErrorCode::PreconditionFailed,
                format!("the saved {section} mail policy needs review ({field})"),
            )
        })?;
        if section == "relay" {
            policy.relay_password = saved["secret"]["password"]
                .as_str()
                .filter(|p| mail_policy::is_relay_password(p))
                .map(str::to_owned);
        }
        policy.sections.insert(section.to_string(), parsed);
    }
    for acc in &snapshot.accounts {
        let id = &acc.account.id;
        let Some(saved) = crate::state_store::read_json_if_exists::<Value>(&state_root.join(
            xpanel_state::paths::account_setting(
                &acc.account.username,
                xpanel_state::paths::AccountSetting::MailArchive,
            ),
        ))?
        else {
            continue;
        };
        let parsed = mail_policy::parse_archive(&saved["policy"])
            .ok()
            .filter(|_| saved["accountId"] == id.as_str())
            .ok_or_else(|| {
                XpanelError::new(
                    ErrorCode::PreconditionFailed,
                    format!("the saved archive policy of account {id} needs review"),
                )
            })?;
        policy.archives.insert(id.clone(), parsed);
    }
    Ok(policy)
}

/// Resolves the networks of the blocked countries from the installed GeoIP database (`database`,
/// described by `source`). No blocked country needs no database; a blocked one without an
/// installed or readable database stops the generation, so no filter is guessed or dropped.
pub fn resolve_country(policy: &mut MailPolicy, database: &Path, source: &Path) -> Result<()> {
    let blocked: std::collections::BTreeSet<String> = policy
        .sections
        .get("country")
        .and_then(|c| c["blocked"].as_array())
        .into_iter()
        .flatten()
        .filter_map(|c| c.as_str().map(str::to_owned))
        .collect();
    if blocked.is_empty() {
        policy.country = None;
        return Ok(());
    }
    let unavailable = || {
        XpanelError::with_detail(
            ErrorCode::PreconditionFailed,
            "the country database is not installed on this server, so the country filter cannot be applied",
            [("reason".to_string(), json!("geoip_unavailable"))].into(),
        )
    };
    let status = std::fs::read(source)
        .ok()
        .and_then(|t| serde_json::from_slice::<Value>(&t).ok())
        .and_then(|v| xpanel_os::geoip::parse_status(&v))
        .ok_or_else(unavailable)?;
    let db = std::fs::read(database).map_err(|_| unavailable())?;
    let networks = xpanel_os::geoip::Reader::new(&db)?.networks(&blocked)?;
    policy.country = Some(mail_policy::CountryTable {
        month: status.month,
        networks,
    });
    Ok(())
}

fn admission(
    snapshot: &StateSnapshot,
    account_id: &str,
    domain: &str,
    mailbox: &str,
) -> &'static str {
    mail_policy::archive_admission(
        snapshot.accounts.iter().any(|a| {
            a.account.id == account_id && a.account.status == xpanel_core::AccountStatus::Active
        }),
        snapshot
            .domains
            .iter()
            .any(|d| d.account_id == account_id && d.name.eq_ignore_ascii_case(domain)),
        snapshot.service_users.iter().any(|u| {
            u.account_id == account_id && u.services.email && u.login.eq_ignore_ascii_case(mailbox)
        }),
    )
}

/// Keeps only the archive rows the host can serve: an active account copying to its own
/// mailbox on its own domain. Other rows stay saved and show their admission on the page.
pub fn admit_archives(policy: &mut MailPolicy, snapshot: &StateSnapshot) {
    for (account, archive) in policy.archives.iter_mut() {
        if let Some(rows) = archive["domains"].as_array_mut() {
            rows.retain(|r| {
                admission(
                    snapshot,
                    account,
                    r["domain"].as_str().unwrap_or(""),
                    r["mailbox"].as_str().unwrap_or(""),
                ) == "eligible"
            });
        }
    }
}

const SYSTEMD_DIRS: [&str; 5] = [
    "etc/systemd/system",
    // The engine's unit where its package ships an init script.
    "usr/local/lib/systemd/system",
    "usr/lib/systemd/system",
    "lib/systemd/system",
    // Units systemd makes from the init scripts a package still ships, as pure-ftpd's on Ubuntu.
    "run/systemd/generator.late",
];

/// Whether systemd has a unit file named `unit` on this host.
pub(crate) fn unit_installed(unit: &str) -> bool {
    unit_under(Path::new("/"), unit)
}

/// Whether this host has the service `name`, given without its suffix.
pub(crate) fn service_installed(name: &str) -> bool {
    unit_installed(&format!("{name}.service"))
}

fn unit_under(root: &Path, unit: &str) -> bool {
    SYSTEMD_DIRS
        .iter()
        .any(|d| root.join(d).join(unit).exists())
}

/// rspamd when its configuration is installed; otherwise SpamAssassin with its site directory.
pub fn spam_engine() -> Option<SpamEngine> {
    if Path::new("/etc/rspamd/rspamd.conf").is_file() {
        return Some(SpamEngine::Rspamd);
    }
    let dir = ["/etc/spamassassin", "/etc/mail/spamassassin"]
        .into_iter()
        .find(|d| Path::new(&format!("{d}/local.cf")).is_file())?;
    let unit = ["spamd.service", "spamassassin.service"]
        .into_iter()
        .find(|u| unit_installed(u))?;
    Some(SpamEngine::SpamAssassin {
        dir: dir.to_string(),
        unit: unit.to_string(),
    })
}

const ENGINE_UNITS: [&str; 3] = ["rspamd.service", "spamassassin.service", "spamd.service"];

async fn unit_state(executor: &LinuxHostExecutor, unit: &str) -> &'static str {
    let argv: Vec<String> = [
        "/usr/bin/systemctl",
        "show",
        "--no-pager",
        "--property=LoadState,ActiveState",
        "--",
        unit,
    ]
    .map(str::to_owned)
    .into();
    let Ok(res) = executor.run_command(&argv).await else {
        return "unknown";
    };
    if !res.ok {
        return "unknown";
    }
    let prop = |name: &str| {
        res.stdout
            .lines()
            .find_map(|l| l.strip_prefix(name))
            .unwrap_or("")
            .trim()
    };
    match (prop("LoadState="), prop("ActiveState=")) {
        ("not-found", _) => "not-installed",
        (_, "active") => "active",
        ("loaded", _) => "inactive",
        _ => "unknown",
    }
}

/// The value of one main.cf parameter inside the managed block, or None when it is not there.
fn block_value<'a>(main_cf: &'a str, key: &str) -> Option<&'a str> {
    let start = main_cf.find(xpanel_os::mail::MANAGED_BLOCK_BEGIN)?;
    let end = start + main_cf[start..].find(xpanel_os::mail::MANAGED_BLOCK_END)?;
    main_cf[start..end].lines().find_map(|l| {
        let (k, v) = l.split_once('=')?;
        (k.trim() == key).then(|| v.trim())
    })
}

/// Observed state of the saved sections: applied only when every rendered parameter sits in
/// the managed main.cf block and every rendered file reads back exactly.
pub async fn observe(
    executor: &LinuxHostExecutor,
    state_root: &Path,
    snapshot: &StateSnapshot,
    os: &XpanelOsProfile,
) -> Result<Value> {
    let postfix_dir = &os.paths.postfix_dir;
    let mut policy = read_saved(state_root, snapshot)?;
    admit_archives(&mut policy, snapshot);
    let engine = spam_engine();
    let mut units = serde_json::Map::new();
    for unit in ENGINE_UNITS {
        units.insert(unit.to_string(), json!(unit_state(executor, unit).await));
    }
    let main_cf = executor
        .read_file(&format!("{postfix_dir}/main.cf"))
        .await
        .ok()
        .flatten();
    let wiring = match (&main_cf, &engine) {
        (Some(text), Some(SpamEngine::Rspamd)) => {
            if block_value(text, "smtpd_milters")
                .is_some_and(|v| v.contains(mail_policy::RSPAMD_MILTER))
            {
                "wired"
            } else {
                "not-wired"
            }
        }
        _ => "unknown",
    };
    let geoip = xpanel_os::geoip::installed_status();
    let blocking = policy
        .sections
        .get("country")
        .is_some_and(|c| c["blocked"].as_array().is_some_and(|b| !b.is_empty()));
    // the header names the countries and the month, so the table is compared without a tree walk
    policy.country = geoip.as_ref().map(|g| mail_policy::CountryTable {
        month: g.month.clone(),
        networks: vec![],
    });
    let render = mail_policy::render(
        &policy,
        &format!("{postfix_dir}/xpanel/mailx"),
        Some(os),
        engine.as_ref(),
        &Default::default(),
    );
    // applied only when every rendered parameter sits in the managed block and every
    // rendered file reads back exactly
    let applied = |text: &str, tags: &[&str]| {
        let settings = render
            .settings
            .iter()
            .filter(|(s, _, _)| tags.contains(s))
            .all(|(_, k, _)| {
                // a later section that sets the same parameter wins, as in the generation
                let effective = render.settings.iter().rev().find(|(_, key, _)| key == k);
                block_value(text, k) == effective.map(|(_, _, v)| v.as_str())
            });
        // the routing recipients depend on hosted mailboxes; their table is compared by the generation
        let files: Vec<&mail_policy::PolicyFile> = render
            .files
            .iter()
            .filter(|f| tags.contains(&f.section) && !f.file.path.ends_with("/relay_recipients"))
            .collect();
        (settings, files)
    };
    let mut sections = serde_json::Map::new();
    let archived = policy
        .archives
        .values()
        .any(|a| a["domains"].as_array().is_some_and(|r| !r.is_empty()));
    for section in mail_policy::SECTIONS.into_iter().chain(["archive"]) {
        let saved = if section == "archive" {
            archived
        } else {
            policy.sections.contains_key(section)
        };
        // the archive rows share the BCC tables with the administrator's BCC section
        let tags: &[&str] = if section == "archive" {
            &["archive", "bcc"]
        } else {
            &[section]
        };
        let state = if !saved {
            "not-saved"
        } else if mail_policy::needs_engine(section, engine.as_ref())
            || (section == "country" && blocking && geoip.is_none())
        {
            "unavailable"
        } else if let Some(text) = &main_cf {
            let (mut ok, files) = applied(text, tags);
            for f in files {
                let on_disk = executor.read_file(&f.file.path).await.ok().flatten();
                ok &= if f.section == "country" {
                    let head = |t: &str| t.lines().take(2).collect::<Vec<_>>().join("\n");
                    on_disk.as_deref().map(head) == Some(head(&f.file.content))
                } else {
                    on_disk.as_deref() == Some(f.file.content.as_str())
                };
            }
            if ok { "applied" } else { "pending" }
        } else {
            "unavailable"
        };
        sections.insert(section.to_string(), json!(state));
    }
    let engine_name = match engine {
        Some(SpamEngine::Rspamd) => json!("rspamd"),
        Some(SpamEngine::SpamAssassin { .. }) => json!("spamassassin"),
        None => Value::Null,
    };
    Ok(json!({
        "observedAt": xpanel_state::now_iso_utc(),
        "postfix": if main_cf.is_some() { "read" } else { "unavailable" },
        "engine": { "engine": engine_name, "units": units, "wiring": wiring },
        "sections": sections,
        "geoip": { "installed": geoip.is_some(), "month": geoip.as_ref().map(|g| g.month.clone()) },
    }))
}

fn host_gated(message: impl Into<String>) -> XpanelError {
    XpanelError::with_detail(
        ErrorCode::EngineUnavailable,
        message,
        [("reason".to_string(), json!("host_gated"))].into(),
    )
}

fn binary_present(path: &str) -> bool {
    Path::new(path).is_file()
}

/// One account's view of the host: the server sections its own settings live in, and whether
/// archive retention and filter training can run on this host.
pub async fn account_state(
    executor: &LinuxHostExecutor,
    state_root: &Path,
    snapshot: &StateSnapshot,
    os: &XpanelOsProfile,
) -> Result<Value> {
    let all = observe(executor, state_root, snapshot, os).await?;
    let learning = spam_engine().is_some_and(|e| {
        binary_present(match e {
            SpamEngine::Rspamd => mail_policy::RSPAMC,
            SpamEngine::SpamAssassin { .. } => mail_policy::SA_LEARN,
        })
    });
    let section = |s: &str| all["sections"][s].clone();
    Ok(json!({
        "observedAt": all["observedAt"],
        "engine": { "engine": all["engine"]["engine"], "wiring": all["engine"]["wiring"] },
        "sections": { "greylist": section("greylist"), "routing": section("routing"), "archive": section("archive") },
        "retention": binary_present(mail_policy::DOVEADM),
        "learning": learning,
    }))
}

/// Removes the archived copies older than the saved retention period from the archive mailbox
/// of one of the account's domains. doveadm runs the expunge as that mailbox's own user.
pub async fn archive_retention(
    executor: &LinuxHostExecutor,
    state_root: &Path,
    snapshot: &StateSnapshot,
    account_id: &str,
    domain: &str,
) -> Result<Value> {
    let username = snapshot
        .accounts
        .iter()
        .find(|a| a.account.id == account_id)
        .map(|a| a.account.username.as_str())
        .ok_or_else(|| XpanelError::new(ErrorCode::NotFound, "account not found"))?;
    let saved = crate::state_store::read_json_if_exists::<Value>(&state_root.join(
        xpanel_state::paths::account_setting(
            username,
            xpanel_state::paths::AccountSetting::MailArchive,
        ),
    ))?
    .unwrap_or_default();
    let policy = mail_policy::parse_archive(&saved["policy"]).unwrap_or_default();
    let row = policy["domains"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|r| r["domain"] == domain)
        .ok_or_else(|| XpanelError::new(ErrorCode::NotFound, "archive domain not found"))?;
    let mailbox = row["mailbox"].as_str().unwrap_or("");
    let admitted = admission(snapshot, account_id, domain, mailbox);
    if admitted != "eligible" {
        return Err(XpanelError::with_detail(
            ErrorCode::PreconditionFailed,
            "the archive mailbox of this domain is not available",
            [("reason".to_string(), json!(admitted))].into(),
        ));
    }
    let days = row["retentionDays"].as_i64().unwrap_or(0);
    let argv = mail_policy::archive_expunge_argv(mailbox, days).ok_or_else(|| {
        XpanelError::new(
            ErrorCode::Validation,
            "this archive keeps its copies; save a retention period first",
        )
    })?;
    if !binary_present(mail_policy::DOVEADM) {
        return Err(host_gated(
            "Dovecot's doveadm is not installed on this server",
        ));
    }
    let res = executor.run_command(&argv).await?;
    if !res.ok {
        return Err(XpanelError::new(
            ErrorCode::ServiceUnavailable,
            "the archive retention cleanup failed",
        ));
    }
    Ok(json!({
        "job": { "id": uuid::Uuid::new_v4().to_string(), "status": "completed" },
        "domain": domain,
        "retentionDays": days,
    }))
}

/// Trains the spam filter with one mailbox's Junk folder (spam) or inbox (ham), run as the
/// hosting account so it reads nothing the account cannot read itself.
pub async fn learn(
    executor: &LinuxHostExecutor,
    snapshot: &StateSnapshot,
    account: &xpanel_core::Account,
    mailbox: &str,
    spam: bool,
) -> Result<Value> {
    let mailbox = mailbox.to_ascii_lowercase();
    if !snapshot.service_users.iter().any(|u| {
        u.account_id == account.id && u.services.email && u.login.eq_ignore_ascii_case(&mailbox)
    }) {
        return Err(XpanelError::new(ErrorCode::NotFound, "mailbox not found"));
    }
    let engine =
        spam_engine().ok_or_else(|| host_gated("no spam filter is installed on this server"))?;
    let folder = mail_policy::learn_folder(&account.home, &mailbox, spam)
        .ok_or_else(|| XpanelError::new(ErrorCode::Validation, "invalid mailbox"))?;
    let argv = mail_policy::learn_argv(&engine, spam, &account.home, &folder);
    let program = argv
        .iter()
        .find(|a| a.ends_with("rspamc") || a.ends_with("sa-learn"));
    if !program.is_some_and(|p| binary_present(p)) {
        return Err(host_gated(
            "the spam filter's training program is not installed on this server",
        ));
    }
    let res = executor
        .run_command_as(&argv, Some(&account.username))
        .await?;
    if !res.ok {
        return Err(XpanelError::new(
            ErrorCode::ServiceUnavailable,
            "the spam filter training failed",
        ));
    }
    Ok(json!({ "job": { "id": uuid::Uuid::new_v4().to_string(), "status": "completed" } }))
}

const LOG_STATUSES: [&str; 4] = ["sent", "deferred", "bounced", "expired"];
const LOG_MAX_MESSAGES: usize = 500;

fn journal_time(t: time::OffsetDateTime) -> String {
    let t = t.to_offset(time::UtcOffset::UTC);
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02} UTC",
        t.year(),
        u8::from(t.month()),
        t.day(),
        t.hour(),
        t.minute(),
        t.second()
    )
}

/// The value between `key=<` and `>` (an address) or up to the next `, ` (a field).
fn log_field<'a>(rest: &'a str, key: &str) -> Option<&'a str> {
    let at = rest.find(&format!("{key}="))? + key.len() + 1;
    let v = &rest[at..];
    if let Some(addr) = v.strip_prefix('<') {
        return addr.split_once('>').map(|(a, _)| a);
    }
    Some(v.split([',', ' ']).next().unwrap_or(""))
}

/// Postfix delivery events of mail from or to the account's own domains, from the mail log.
/// Lines of other accounts never leave the host.
pub fn account_deliveries(lines: &str, domains: &[String], query: &LogQuery) -> Vec<Value> {
    let own = |addr: &str| {
        addr.rsplit_once('@')
            .is_some_and(|(_, d)| domains.iter().any(|o| o.eq_ignore_ascii_case(d)))
    };
    let mut senders: std::collections::HashMap<&str, &str> = Default::default();
    let mut out = Vec::new();
    for line in lines.lines() {
        let Some((head, rest)) = line.split_once("]: ") else {
            continue;
        };
        if !head.contains(" postfix/") {
            continue;
        }
        let Some((queue, rest)) = rest.split_once(": ") else {
            continue;
        };
        if queue.is_empty() || !queue.bytes().all(|b| b.is_ascii_alphanumeric()) {
            continue;
        }
        if let Some(from) = rest.strip_prefix("from=<").and_then(|r| r.split_once('>')) {
            senders.insert(queue, from.0);
            continue;
        }
        let (Some(to), Some(status)) = (log_field(rest, "to"), log_field(rest, "status")) else {
            continue;
        };
        let from = senders.get(queue).copied().unwrap_or("");
        if !(own(to) || own(from))
            || query
                .recipient
                .as_deref()
                .is_some_and(|r| !to.eq_ignore_ascii_case(r))
            || !query.statuses.iter().any(|s| s == status)
        {
            continue;
        }
        out.push(json!({
            "at": head.split(' ').next().unwrap_or(""),
            "queueId": queue,
            "sender": from,
            "recipient": to,
            "status": status,
            "dsn": log_field(rest, "dsn"),
            "relay": log_field(rest, "relay"),
        }));
    }
    let skip = out.len().saturating_sub(LOG_MAX_MESSAGES);
    out.split_off(skip)
}

/// One delivery result of campaign mail, by its Message-ID.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CampaignOutcome {
    pub message_id: String,
    pub recipient: String,
    pub status: String,
}

/// What the mail log shows since `from`: each sender's remote deliveries (by authenticated user,
/// else envelope sender) and the results of campaign mail. Earlier lines of the window only name a
/// message's sender, client login and Message-ID; campaign mail is not counted as a sender's.
pub fn log_outcomes(
    lines: &str,
    from: time::OffsetDateTime,
) -> (Vec<xpanel_state::mail_outbound::Sent>, Vec<CampaignOutcome>) {
    use std::collections::{BTreeMap, HashMap};
    let mut senders: HashMap<&str, &str> = HashMap::new();
    let mut logins: HashMap<&str, &str> = HashMap::new();
    let mut ids: HashMap<&str, &str> = HashMap::new();
    let mut usage: BTreeMap<String, (String, u64)> = BTreeMap::new();
    let mut campaign = Vec::new();
    for line in lines.lines() {
        let Some((head, rest)) = line.split_once("]: ") else {
            continue;
        };
        if !head.contains(" postfix/") {
            continue;
        }
        let Some((queue, rest)) = rest.split_once(": ") else {
            continue;
        };
        if queue.is_empty() || !queue.bytes().all(|b| b.is_ascii_alphanumeric()) {
            continue;
        }
        if let Some(id) = rest
            .strip_prefix("message-id=<")
            .and_then(|r| r.split_once('>'))
        {
            ids.insert(queue, id.0);
            continue;
        }
        if let Some(sender) = rest.strip_prefix("from=<").and_then(|r| r.split_once('>')) {
            senders.insert(queue, sender.0);
            continue;
        }
        if rest.starts_with("client=") {
            if let Some(login) = log_field(rest, "sasl_username") {
                logins.insert(queue, login);
            }
            continue;
        }
        let (Some(to), Some(status)) = (log_field(rest, "to"), log_field(rest, "status")) else {
            continue;
        };
        let at = head.split(' ').next().unwrap_or("");
        let at = time::OffsetDateTime::parse(at, &time::format_description::well_known::Rfc3339)
            .or_else(|_| {
                time::OffsetDateTime::parse(
                    at,
                    time::macros::format_description!(
                        "[year]-[month]-[day]T[hour]:[minute]:[second][offset_hour sign:mandatory][offset_minute]"
                    ),
                )
            });
        if !at.is_ok_and(|at| at >= from) {
            continue;
        }
        let id = ids.get(queue).copied().unwrap_or("");
        if id.starts_with(xpanel_state::mail_marketing::MESSAGE_PREFIX) {
            if campaign.len() < 20_000 {
                campaign.push(CampaignOutcome {
                    message_id: id.to_owned(),
                    recipient: to.to_ascii_lowercase(),
                    status: status.to_owned(),
                });
            }
            continue;
        }
        if !head.contains(" postfix/smtp[") || status == "deferred" {
            continue;
        }
        let sender = senders.get(queue).copied().unwrap_or("");
        let user = logins
            .get(queue)
            .copied()
            .unwrap_or(sender)
            .to_ascii_lowercase();
        if user.is_empty() {
            continue;
        }
        let of = |a: &str| {
            a.rsplit_once('@')
                .map_or("", |(_, d)| d)
                .to_ascii_lowercase()
        };
        let domain = if user.contains('@') {
            of(&user)
        } else {
            of(sender)
        };
        usage.entry(user).or_insert((domain, 0)).1 += 1;
    }
    let sent = usage
        .into_iter()
        .map(
            |(user, (domain, recipients))| xpanel_state::mail_outbound::Sent {
                user,
                domain,
                recipients,
            },
        )
        .collect();
    (sent, campaign)
}

/// A delivery search: a window of at most 7 days, an optional recipient and the statuses.
#[derive(Debug, Clone, PartialEq)]
pub struct LogQuery {
    pub since: time::OffsetDateTime,
    pub until: time::OffsetDateTime,
    pub recipient: Option<String>,
    pub statuses: Vec<String>,
}

impl LogQuery {
    /// Each selector at most once: `since`/`until` (RFC 3339, last 24 hours by default),
    /// `recipient` (one address) and `statuses` (comma separated).
    pub fn parse(raw: &str, now: time::OffsetDateTime) -> Result<Self> {
        let invalid = |m: &str| XpanelError::new(ErrorCode::Validation, m.to_string());
        let mut seen = std::collections::BTreeMap::new();
        for (k, v) in url::form_urlencoded::parse(raw.as_bytes()) {
            if !["since", "until", "recipient", "statuses"].contains(&k.as_ref())
                || seen.insert(k.into_owned(), v.into_owned()).is_some()
            {
                return Err(invalid("unsupported or repeated delivery selector"));
            }
        }
        let at = |k: &str| -> Result<Option<time::OffsetDateTime>> {
            seen.get(k)
                .map(|v| {
                    time::OffsetDateTime::parse(v, &time::format_description::well_known::Rfc3339)
                        .map_err(|_| invalid("since and until must be RFC 3339 times"))
                })
                .transpose()
        };
        let until = at("until")?.unwrap_or(now);
        let since = at("since")?.unwrap_or(until - time::Duration::days(1));
        if since >= until || until - since > time::Duration::days(7) {
            return Err(invalid(
                "the search window must be positive and at most 7 days",
            ));
        }
        let recipient = seen.get("recipient").map(|r| r.to_ascii_lowercase());
        if recipient
            .as_deref()
            .is_some_and(|r| !mail_policy::is_address(r))
        {
            return Err(invalid("recipient must be one email address"));
        }
        let statuses: Vec<String> = match seen.get("statuses") {
            None => LOG_STATUSES.map(str::to_owned).into(),
            Some(s) => s.split(',').map(str::to_owned).collect(),
        };
        if statuses.is_empty() || statuses.iter().any(|s| !LOG_STATUSES.contains(&s.as_str())) {
            return Err(invalid(
                "statuses must be sent, deferred, bounced or expired",
            ));
        }
        Ok(Self {
            since,
            until,
            recipient,
            statuses,
        })
    }

    /// The mail log of the window, oldest line first; `None` when the journal cannot be read.
    pub async fn read(&self, executor: &LinuxHostExecutor) -> Option<String> {
        let res = executor.run_command(&self.argv()).await.ok()?;
        res.ok.then(|| crate::journal::oldest_first(&res.stdout))
    }

    /// journalctl(1) over the mail facility in the window, UTC timestamps, newest first.
    fn argv(&self) -> Vec<String> {
        [
            "/usr/bin/journalctl".to_owned(),
            "SYSLOG_FACILITY=2".to_owned(),
            format!("--since={}", journal_time(self.since)),
            format!("--until={}", journal_time(self.until)),
            "--output=short-iso".to_owned(),
            "--utc".to_owned(),
            "--no-pager".to_owned(),
            "--reverse".to_owned(),
            format!("--lines={LOG_LINES}"),
        ]
        .into()
    }
}

/// Track Delivery for a whole hosting account: delivery events of its own domains only.
pub async fn account_log(
    executor: &LinuxHostExecutor,
    snapshot: &StateSnapshot,
    account: &xpanel_core::Account,
    query: &LogQuery,
) -> Result<Value> {
    let domains: Vec<String> = snapshot
        .domains
        .iter()
        .filter(|d| d.account_id == account.id)
        .map(|d| d.name.to_ascii_lowercase())
        .collect();
    let (state, messages) = match query.read(executor).await {
        Some(log) => ("read", account_deliveries(&log, &domains, query)),
        None => ("unavailable", Vec::new()),
    };
    let iso = |t: time::OffsetDateTime| xpanel_state::format_iso_utc(t);
    Ok(json!({
        "scope": "account",
        "account": account.username,
        "state": state,
        "observedAt": xpanel_state::now_iso_utc(),
        "window": { "since": iso(query.since), "until": iso(query.until) },
        "messages": messages,
    }))
}

const MAILBOX_MAX_MESSAGES: usize = 200;
const MAILBOX_MAX_EVENTS: usize = 20;
const LOG_LINES: usize = 20_000;

/// The delivery of one queued message as one mailbox sees it.
#[derive(Default)]
struct Queued {
    first: String,
    last: String,
    sender: Option<String>,
    size: Option<u64>,
    recipients: Vec<Value>,
    events: Vec<Value>,
}

/// Postfix's delivery of mail from or to one mailbox, grouped by queue ID. A mailbox that only
/// received a message sees its own recipient line and a count of the others.
pub fn mailbox_deliveries(lines: &str, mailbox: &str) -> (Vec<Value>, usize) {
    let mut queues: Vec<(String, Queued)> = Vec::new();
    for line in lines.lines() {
        let Some((head, rest)) = line.split_once("]: ") else {
            continue;
        };
        if !head.contains(" postfix/") {
            continue;
        }
        let Some((queue, rest)) = rest.split_once(": ") else {
            continue;
        };
        if queue.is_empty() || !queue.bytes().all(|b| b.is_ascii_alphanumeric()) {
            continue;
        }
        let at = head.split(' ').next().unwrap_or("").to_owned();
        let index = match queues.iter().position(|(q, _)| q == queue) {
            Some(i) => i,
            None => {
                queues.push((
                    queue.to_owned(),
                    Queued {
                        first: at.clone(),
                        ..Default::default()
                    },
                ));
                queues.len() - 1
            }
        };
        let q = &mut queues[index].1;
        q.last = at.clone();
        if let Some(from) = rest.strip_prefix("from=<").and_then(|r| r.split_once('>')) {
            q.sender = Some(from.0.to_ascii_lowercase());
            q.size = log_field(rest, "size").and_then(|s| s.parse().ok());
            q.events.push(json!({ "at": at, "kind": "queued" }));
        } else if let (Some(to), Some(status)) = (log_field(rest, "to"), log_field(rest, "status"))
        {
            let dsn = log_field(rest, "dsn");
            let response = rest
                .split_once(&format!("status={status} ("))
                .and_then(|(_, r)| r.rsplit_once(')'))
                .map(|(r, _)| r.to_owned());
            let to = to.to_ascii_lowercase();
            match q
                .recipients
                .iter_mut()
                .find(|r| r["address"] == to.as_str())
            {
                Some(r) => {
                    r["status"] = json!(status);
                    r["dsn"] = json!(dsn);
                    r["relay"] = json!(log_field(rest, "relay"));
                    r["response"] = json!(response);
                    r["at"] = json!(at);
                    r["attempts"] = json!(r["attempts"].as_u64().unwrap_or(0) + 1);
                }
                None => q.recipients.push(json!({
                    "address": to, "status": status, "dsn": dsn, "relay": log_field(rest, "relay"),
                    "response": response, "at": at, "attempts": 1,
                })),
            }
            q.events
                .push(json!({ "at": at, "kind": "delivery", "status": status, "dsn": dsn }));
        } else if rest.starts_with("removed") {
            q.events.push(json!({ "at": at, "kind": "removed" }));
        }
    }
    let mut out: Vec<Value> = queues
        .into_iter()
        .filter_map(|(queue, q)| {
            let sent_by = q.sender.as_deref() == Some(mailbox);
            let received = q.recipients.iter().any(|r| r["address"] == mailbox);
            if !sent_by && !received {
                return None;
            }
            let all = q.recipients.len();
            let shown: Vec<Value> = if sent_by {
                q.recipients
            } else {
                q.recipients.into_iter().filter(|r| r["address"] == mailbox).collect()
            };
            let statuses: Vec<&str> = shown.iter().filter_map(|r| r["status"].as_str()).collect();
            let status = ["bounced", "expired", "deferred"]
                .into_iter()
                .find(|s| statuses.contains(s))
                .unwrap_or(if statuses.is_empty() { "queued" } else { "sent" });
            let dsn = shown.iter().rev().find_map(|r| r["dsn"].as_str().map(str::to_owned));
            let events_omitted = q.events.len().saturating_sub(MAILBOX_MAX_EVENTS);
            let events: Vec<Value> = q.events.into_iter().skip(events_omitted).collect();
            Some(json!({
                "queueId": queue,
                "role": match (sent_by, received) { (true, true) => "both", (true, false) => "sender", _ => "recipient" },
                "firstSeen": q.first,
                "lastSeen": q.last,
                "sender": if sent_by { q.sender.clone() } else { q.sender.clone().filter(|_| received) },
                "size": q.size,
                "status": status,
                "dsn": dsn,
                "otherRecipients": all - shown.len(),
                "recipients": shown,
                "events": events,
                "eventsOmitted": events_omitted,
            }))
        })
        .collect();
    let omitted = out.len().saturating_sub(MAILBOX_MAX_MESSAGES);
    let out = out.split_off(omitted);
    (out, omitted)
}

/// Track Delivery for one mailbox: its own messages in the window, read from the mail log.
pub async fn mailbox_log(
    executor: &LinuxHostExecutor,
    mailbox: &str,
    query: &Value,
) -> Result<Value> {
    let raw = {
        let mut raw = url::form_urlencoded::Serializer::new(String::new());
        for (k, v) in query.as_object().into_iter().flatten() {
            if !["since", "until"].contains(&k.as_str()) {
                return Err(XpanelError::new(
                    ErrorCode::Validation,
                    "track delivery accepts only since and until",
                ));
            }
            raw.append_pair(k, v.as_str().unwrap_or(""));
        }
        raw.finish()
    };
    let query = LogQuery::parse(&raw, time::OffsetDateTime::now_utc())?;
    let iso = |t: time::OffsetDateTime| xpanel_state::format_iso_utc(t);
    let mut view = json!({
        "scope": "mailbox",
        "mailbox": mailbox,
        "observedAt": xpanel_state::now_iso_utc(),
        "window": { "since": iso(query.since), "until": iso(query.until) },
    });
    match query.read(executor).await {
        Some(log) => {
            let (messages, omitted) = mailbox_deliveries(&log, &mailbox.to_ascii_lowercase());
            view["state"] = json!("read");
            view["complete"] = json!(log.lines().count() < LOG_LINES && omitted == 0);
            view["messages"] = json!(messages);
            view["omittedMessages"] = json!(omitted);
        }
        None => {
            view["state"] = json!("unavailable");
            view["reason"] = json!("the mail log (journalctl) could not be read on this server");
            view["complete"] = json!(false);
            view["messages"] = json!([]);
            view["omittedMessages"] = json!(0);
        }
    }
    Ok(view)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Ubuntu 22.04 and 24.04 ship pure-ftpd with an init script and no unit file.
    #[test]
    fn a_unit_outside_the_package_folders_is_installed() {
        let dir = crate::test_dir::TestDir::new("xpanel-units");
        assert!(!unit_under(&dir.join(""), "pure-ftpd.service"));
        for (folder, unit) in [
            ("run/systemd/generator.late", "pure-ftpd.service"),
            ("usr/local/lib/systemd/system", "lshttpd.service"),
        ] {
            let made = dir.join(folder);
            std::fs::create_dir_all(&made).unwrap();
            std::fs::write(made.join(unit), "").unwrap();
            assert!(unit_under(&dir.join(""), unit), "{folder}");
        }
        assert!(!unit_under(&dir.join(""), ".service"));
    }

    #[test]
    fn blocked_countries_become_the_postfix_cidr_table_from_the_installed_database() {
        let dir = crate::test_dir::TestDir::new("xpanel-country");
        let (db, source) = (dir.join("country.mmdb"), dir.join("source.json"));
        let mut policy = MailPolicy::default();
        policy.sections.insert(
            "country".into(),
            mail_policy::parse("country", &json!({ "blocked": ["AA"] })).unwrap(),
        );
        // No database: the compile stops instead of rendering an empty filter.
        let err = resolve_country(&mut policy, &db, &source).unwrap_err();
        assert_eq!(err.detail.get("reason"), Some(&json!("geoip_unavailable")));

        std::fs::write(&db, xpanel_os::geoip::fixtures::ipv4_database()).unwrap();
        std::fs::write(
            &source,
            json!({ "month": "2026-12", "sha256": "a".repeat(64), "installedAt": "2026-12-16T00:00:00Z" })
                .to_string(),
        )
        .unwrap();
        resolve_country(&mut policy, &db, &source).unwrap();
        let rendered = mail_policy::render(
            &policy,
            "/etc/postfix/xpanel/mailx",
            None,
            None,
            &Default::default(),
        );
        let table = rendered
            .files
            .iter()
            .find(|f| f.section == "country")
            .unwrap();
        assert_eq!(table.file.path, "/etc/postfix/xpanel/mailx/country_block");
        assert_eq!(
            table.file.content.lines().skip(1).collect::<Vec<_>>(),
            [
                "# xpanel-country 2026-12 AA",
                "128.0.0.0/2 REJECT 5.7.1 Mail from this network location is not accepted here",
            ]
        );
        assert!(rendered.settings.iter().any(|(s, k, v)| *s == "country"
            && k == "smtpd_client_restrictions"
            && v.contains("check_client_access cidr:/etc/postfix/xpanel/mailx/country_block")));

        // Nothing blocked: no table and no database read.
        policy.sections.insert(
            "country".into(),
            mail_policy::parse("country", &json!({ "blocked": [] })).unwrap(),
        );
        resolve_country(&mut policy, &db, &source).unwrap();
        assert!(policy.country.is_none());
    }

    #[test]
    fn account_deliveries_keep_only_the_accounts_own_domains() {
        let now = time::OffsetDateTime::parse(
            "2026-12-16T12:00:00Z",
            &time::format_description::well_known::Rfc3339,
        )
        .unwrap();
        let log = "\
2026-12-16T10:00:00+00:00 mx postfix/qmgr[1]: AAA111: from=<info@alice.example>, size=10, nrcpt=1 (queue active)
2026-12-16T10:00:01+00:00 mx postfix/smtp[2]: AAA111: to=<x@remote.example>, relay=r.example[192.0.2.1]:25, delay=1, dsn=2.0.0, status=sent (250 ok)
2026-12-16T10:00:02+00:00 mx postfix/qmgr[1]: BBB222: from=<bob@foreign.example>, size=10, nrcpt=1 (queue active)
2026-12-16T10:00:03+00:00 mx postfix/smtp[2]: BBB222: to=<y@remote.example>, relay=none, delay=1, dsn=4.4.1, status=deferred (refused)
2026-12-16T10:00:04+00:00 mx postfix/lmtp[3]: CCC333: to=<sales@alice.example>, relay=lmtp, delay=0, dsn=2.0.0, status=sent (saved)
";
        let q = LogQuery::parse("", now).unwrap();
        let rows = account_deliveries(log, &["alice.example".into()], &q);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0]["sender"], "info@alice.example");
        assert_eq!(rows[0]["relay"], "r.example[192.0.2.1]:25");
        assert_eq!(rows[1]["recipient"], "sales@alice.example");
        let q = LogQuery::parse("statuses=deferred", now).unwrap();
        assert!(account_deliveries(log, &["alice.example".into()], &q).is_empty());
        assert_eq!(
            q.argv()[2..4],
            [
                "--since=2026-12-15 12:00:00 UTC",
                "--until=2026-12-16 12:00:00 UTC"
            ]
        );
        for bad in [
            "account=bob",
            "since=yesterday",
            "recipient=a&recipient=b",
            "statuses=all",
        ] {
            assert!(LogQuery::parse(bad, now).is_err(), "{bad}");
        }
    }

    #[test]
    fn log_outcomes_count_remote_deliveries_per_sender_and_read_back_campaign_mail() {
        let from = time::OffsetDateTime::parse(
            "2026-12-16T10:00:00Z",
            &time::format_description::well_known::Rfc3339,
        )
        .unwrap();
        let log = "\
2026-12-16T09:59:50+00:00 mx postfix/submission/smtpd[1]: AAA111: client=c[192.0.2.9], sasl_method=PLAIN, sasl_username=news@alice.example
2026-12-16T09:59:50+00:00 mx postfix/qmgr[1]: AAA111: from=<bounce@alice.example>, size=10, nrcpt=3 (queue active)
2026-12-16T09:59:59+00:00 mx postfix/smtp[2]: AAA111: to=<old@remote.example>, relay=r[192.0.2.1]:25, delay=1, dsn=2.0.0, status=sent (250 ok)
2026-12-16T10:00:01+00:00 mx postfix/smtp[2]: AAA111: to=<x@remote.example>, relay=r[192.0.2.1]:25, delay=1, dsn=2.0.0, status=sent (250 ok)
2026-12-16T10:00:02+00:00 mx postfix/smtp[2]: AAA111: to=<y@remote.example>, relay=r[192.0.2.1]:25, delay=1, dsn=4.4.1, status=deferred (later)
2026-12-16T10:00:02+00:00 mx postfix/lmtp[3]: AAA111: to=<z@alice.example>, relay=lmtp, delay=0, dsn=2.0.0, status=sent (saved)
2026-12-16T10:00:03+0000 mx postfix/qmgr[1]: BBB222: from=<bob@bob.example>, size=10, nrcpt=1 (queue active)
2026-12-16T10:00:04+0000 mx postfix/smtp[2]: BBB222: to=<w@remote.example>, relay=r[192.0.2.1]:25, delay=1, dsn=5.1.1, status=bounced (unknown)
2026-12-16T10:00:05+00:00 mx postfix/cleanup[4]: CCC333: message-id=<xpm-c0123abcd-7@alice.example>
2026-12-16T10:00:05+00:00 mx postfix/qmgr[1]: CCC333: from=<news@alice.example>, size=10, nrcpt=1 (queue active)
2026-12-16T10:00:06+00:00 mx postfix/smtp[2]: CCC333: to=<Sub@Remote.example>, relay=r[192.0.2.1]:25, delay=1, dsn=5.1.1, status=bounced (unknown)
";
        let (sent, campaign) = log_outcomes(log, from);
        assert_eq!(
            sent,
            [
                xpanel_state::mail_outbound::Sent {
                    user: "bob@bob.example".into(),
                    domain: "bob.example".into(),
                    recipients: 1
                },
                xpanel_state::mail_outbound::Sent {
                    user: "news@alice.example".into(),
                    domain: "alice.example".into(),
                    recipients: 1
                },
            ]
        );
        assert_eq!(
            campaign,
            [CampaignOutcome {
                message_id: "xpm-c0123abcd-7@alice.example".into(),
                recipient: "sub@remote.example".into(),
                status: "bounced".into(),
            }]
        );
    }

    #[test]
    fn block_value_reads_only_the_managed_block() {
        let text = "relayhost = old\n# xpanel-managed-begin\nrelayhost = [r.example]:587\nalways_bcc =\n# xpanel-managed-end\n";
        assert_eq!(block_value(text, "relayhost"), Some("[r.example]:587"));
        assert_eq!(block_value(text, "always_bcc"), Some(""));
        assert_eq!(block_value(text, "myhostname"), None);
    }

    #[test]
    fn malformed_saved_policy_stops_for_review() {
        let dir = crate::test_dir::TestDir::new("xpanel-mailpolicy");
        let store = xpanel_state::ServerSettingsStore::from_root(dir.to_path_buf());
        store
            .write_json(
                "mailx/marketing.json",
                &json!({ "section": "marketing", "policy": { "rateWindow": 1 } }),
            )
            .unwrap();
        let err = read_saved(&dir, &StateSnapshot::default()).unwrap_err();
        assert_eq!(err.code, ErrorCode::PreconditionFailed);
        store
            .write_json("mailx/relay.json", &json!({ "section": "relay", "policy": mail_policy::defaults("relay"), "secret": null }))
            .unwrap();
        store.remove("mailx/marketing.json").unwrap();
        let policy = read_saved(&dir, &StateSnapshot::default()).unwrap();
        assert_eq!(policy.sections.keys().collect::<Vec<_>>(), ["relay"]);
    }

    #[test]
    fn mailbox_deliveries_show_only_the_mailboxs_own_lines() {
        let log = "2026-12-16T10:00:00+00:00 h postfix/qmgr[1]: AB12: from=<ann@x.test>, size=900, nrcpt=2 (queue active)\n\
2026-12-16T10:00:01+00:00 h postfix/smtp[2]: AB12: to=<me@y.test>, relay=mx.y.test[1.2.3.4]:25, delay=1, dsn=2.0.0, status=sent (250 2.0.0 Ok: queued)\n\
2026-12-16T10:00:01+00:00 h postfix/smtp[2]: AB12: to=<other@z.test>, relay=mx.z.test[1.2.3.5]:25, delay=1, dsn=4.4.1, status=deferred (connect timed out)\n\
2026-12-16T10:01:00+00:00 h postfix/qmgr[1]: CD34: from=<me@y.test>, size=100, nrcpt=1 (queue active)\n\
2026-12-16T10:01:02+00:00 h postfix/smtp[2]: CD34: to=<bob@z.test>, relay=none, delay=2, dsn=5.1.1, status=bounced (user unknown)\n\
2026-12-16T10:02:00+00:00 h postfix/qmgr[1]: EF56: from=<x@q.test>, size=1, nrcpt=1 (queue active)\n";
        let (rows, omitted) = mailbox_deliveries(log, "me@y.test");
        assert_eq!(omitted, 0);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0]["queueId"], "AB12");
        assert_eq!(rows[0]["role"], "recipient");
        assert_eq!(rows[0]["status"], "sent");
        assert_eq!(rows[0]["recipients"].as_array().unwrap().len(), 1);
        assert_eq!(rows[0]["otherRecipients"], 1);
        assert_eq!(rows[0]["recipients"][0]["response"], "250 2.0.0 Ok: queued");
        assert_eq!(rows[1]["role"], "sender");
        assert_eq!(rows[1]["status"], "bounced");
        assert_eq!(rows[1]["size"], 100);
        assert_eq!(rows[1]["recipients"][0]["dsn"], "5.1.1");
    }
}
