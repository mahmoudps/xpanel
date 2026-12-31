//! Server mail policy on the host: the saved sections the compiler renders, the spam filter the
//! host runs, and the observed state of each saved section.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;

use serde_json::{Value, json};
use xpanel_core::{ErrorCode, Result, XpanelError};
use xpanel_os::XpanelOsProfile;
use xpanel_os::mail_policy::{self, MailPolicy, SpamEngine};

use crate::executor::LinuxHostExecutor;
use crate::journal::{Journal, journal_time, postfix_matches};
use crate::ports::{LiveEventScope, StateSnapshot};
use crate::routes::AgentAppState;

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
    policy.account_spam = account_spam(snapshot);
    Ok(policy)
}

/// The saved spam settings of the account of each domain that has some. A record that does not
/// hold is named by the routing plan.
fn account_spam(snapshot: &StateSnapshot) -> BTreeMap<String, Value> {
    let saved: HashMap<&str, Value> = snapshot
        .mail_routing
        .as_ref()
        .and_then(|routing| routing.get("spamPolicies"))
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|rec| rec["scope"] == "account")
        .filter_map(|rec| {
            let settings = xpanel_os::mail_spam::account_record(rec).ok()?;
            Some((rec["accountId"].as_str()?, settings))
        })
        .collect();
    snapshot
        .domains
        .iter()
        .filter_map(|d| {
            let settings = saved.get(d.account_id.as_str())?;
            Some((d.name.to_ascii_lowercase(), settings.clone()))
        })
        .collect()
}

/// What an account without spam settings of its own gets, while rspamd filters for this server.
pub fn spam_defaults(policy: &MailPolicy, engine: Option<&SpamEngine>) -> Option<Value> {
    let server = policy.sections.get("spam")?;
    (engine == Some(&SpamEngine::Rspamd))
        .then(|| xpanel_os::mail_spam::account_defaults(Some(server)))
}

/// The spam filter follows its package: one that was just installed takes the server's saved
/// settings, or the defaults the pages show, and a removed one leaves the mail server. Until this
/// ran, Postfix knows nothing of the filter.
pub(crate) async fn follow_filter(
    state: &AgentAppState,
    actor: &str,
) -> std::result::Result<(), String> {
    if spam_engine() == Some(SpamEngine::Rspamd) {
        save_missing_sections(state.store.root_dir(), actor).map_err(|e| e.message)?;
    }
    state
        .reconciler
        .reconcile_async(false, actor, LiveEventScope::default())
        .await
        .map(|_| ())
        .map_err(|e| e.message)
}

fn save_missing_sections(state_root: &Path, actor: &str) -> Result<()> {
    let store = xpanel_state::ServerSettingsStore::from_root(state_root);
    for section in ["spam", "spamd"] {
        let path = mail_policy::section_path(section);
        if store.read_value_if_exists(&path)?.is_none() {
            let saved = json!({
                "section": section,
                "policy": mail_policy::defaults(section),
                "updatedAt": xpanel_state::now_iso_utc(),
                "updatedBy": actor,
            });
            crate::state_store::write_state_setting(
                state_root,
                &xpanel_state::paths::server_file(&path),
                &saved,
                0o640,
            )?;
        }
    }
    Ok(())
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
pub(crate) const RSPAMADM: &str = "/usr/bin/rspamadm";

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

/// rspamd when it is installed; otherwise SpamAssassin with its site directory. The configuration
/// of a removed rspamd stays behind, and nothing is left to check or to load it.
pub fn spam_engine() -> Option<SpamEngine> {
    if Path::new("/etc/rspamd/rspamd.conf").is_file() && Path::new(RSPAMADM).is_file() {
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

pub(crate) const ENGINE_UNITS: [&str; 3] =
    ["rspamd.service", "spamassassin.service", "spamd.service"];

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

/// The messages one training takes: the newest, as many as fit.
const LEARN_MESSAGES: usize = 500;
const LEARN_MESSAGE_BYTES: u64 = 1024 * 1024;
const LEARN_BYTES: u64 = 24 * 1024 * 1024;

/// The names to take of a listing with one `time size name` in each line.
fn newest_messages(listing: &str) -> Vec<String> {
    let mut rows: Vec<(f64, u64, &str)> = listing
        .lines()
        .filter_map(|line| {
            let mut parts = line.splitn(3, ' ');
            let (at, size) = (parts.next()?.parse().ok()?, parts.next()?.parse().ok()?);
            Some((at, size, parts.next()?))
        })
        .collect();
    rows.sort_by(|a, b| b.0.total_cmp(&a.0));
    let mut left = LEARN_BYTES;
    rows.into_iter()
        .take(LEARN_MESSAGES)
        .take_while(|(_, size, _)| {
            // A tar pads each file to whole blocks after a header.
            let room = left.checked_sub(size + 1024);
            left = room.unwrap_or(0);
            room.is_some()
        })
        .map(|(_, _, name)| name.to_owned())
        .collect()
}

/// Puts the regular files of `tar` in the folder `to`, under names of our own.
fn keep_messages(tar: &[u8], to: &Path) -> std::io::Result<usize> {
    let mut kept = 0;
    for entry in tar::Archive::new(tar).entries()? {
        let mut entry = entry?;
        if entry.header().entry_type().is_file() {
            std::io::copy(
                &mut entry,
                &mut std::fs::File::create(to.join(kept.to_string()))?,
            )?;
            kept += 1;
        }
    }
    Ok(kept)
}

/// Copies the newest messages of `folder` to `to`. Both programs run as the account, so they read
/// nothing it cannot read itself, and a link in the folder stays a link.
async fn copy_messages(
    executor: &LinuxHostExecutor,
    user: &str,
    folder: &str,
    to: &Path,
) -> Result<usize> {
    let failed = || {
        XpanelError::new(
            ErrorCode::ServiceUnavailable,
            "the messages of this mailbox could not be read",
        )
    };
    // A mailbox without junk so far has no such folder.
    if !Path::new(folder).is_dir() {
        return Ok(0);
    }
    let limit = format!("-{LEARN_MESSAGE_BYTES}c");
    let argv = [
        "/usr/bin/find",
        folder,
        "-maxdepth",
        "1",
        "-type",
        "f",
        "-size",
        &limit,
        "-printf",
        "%T@ %s %f\\n",
    ];
    let listing = executor
        .for_file_listing()
        .run_command_as(&argv.map(str::to_owned), Some(user))
        .await?;
    if !listing.ok {
        return Err(failed());
    }
    let names = newest_messages(&listing.stdout);
    if names.is_empty() {
        return Ok(0);
    }
    let mut argv: Vec<String> = ["/usr/bin/tar", "-C", folder, "-cf", "-", "--"]
        .map(str::to_owned)
        .into();
    argv.extend(names);
    let tar = LinuxHostExecutor::with_limits(60_000, 2 * LEARN_BYTES as usize)
        .run_command_bytes(&argv, Some(user))
        .await?
        .ok_or_else(failed)?;
    keep_messages(&tar, to).map_err(|_| failed())
}

/// Trains the spam filter with one mailbox's Junk folder (spam) or inbox (ham). SpamAssassin runs
/// as the hosting account; rspamd takes orders from root only, over copies of the messages.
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
    let controller =
        Some(mail_policy::RSPAMD_CONTROLLER).filter(|socket| Path::new(socket).exists());
    let copies = (engine == SpamEngine::Rspamd)
        .then(|| crate::host_call::scratch("mail-training"))
        .transpose()?;
    let read_from = copies
        .as_ref()
        .map_or(folder.clone(), |dir| dir.0.display().to_string());
    let argv = mail_policy::learn_argv(&engine, spam, &account.home, &read_from, controller);
    let program = argv
        .iter()
        .find(|a| a.ends_with("rspamc") || a.ends_with("sa-learn"));
    if !program.is_some_and(|p| binary_present(p)) {
        return Err(host_gated(
            "the spam filter's training program is not installed on this server",
        ));
    }
    let res = match &copies {
        Some(dir) => {
            if copy_messages(executor, &account.username, &folder, &dir.0).await? == 0 {
                return Err(XpanelError::new(
                    ErrorCode::NotFound,
                    "this folder has no message to learn from",
                ));
            }
            executor.run_command(&argv).await?
        }
        None => {
            executor
                .run_command_as(&argv, Some(&account.username))
                .await?
        }
    };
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
/// The count is of the older ones left out.
pub fn account_deliveries(
    lines: &str,
    domains: &[String],
    query: &LogQuery,
) -> (Vec<Value>, usize) {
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
    let omitted = out.len().saturating_sub(LOG_MAX_MESSAGES);
    (out.split_off(omitted), omitted)
}

/// One delivery result of campaign mail, by its Message-ID.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CampaignOutcome {
    pub message_id: String,
    pub recipient: String,
    pub status: String,
}

/// The most waiting messages whose system user is kept: about 500 kB in the saved record.
pub const MAX_QUEUED: usize = 20_000;
/// The most messages whose names are kept twice over, a few megabytes. A removed message goes at
/// once; one whose removal is not in the log goes with the older half.
const MAX_NAMED: usize = 10_000;

/// What the log said about one message before its delivery; empty: not known.
#[derive(Default)]
struct Named {
    sender: String,
    login: String,
    /// The Message-ID when it has the form of campaign mail.
    campaign: String,
}

/// What the mail log shows since `from`: each sender's remote deliveries (by authenticated user,
/// else envelope sender, with the system user of a local program) and the results of campaign mail.
/// Earlier lines only name a message's sender, client login, system user and Message-ID; campaign
/// mail, which root sends, is not counted as a sender's. It takes the log line by line and lives
/// from one run to the next: a message can wait for hours.
pub struct LogOutcomes {
    from: time::OffsetDateTime,
    /// The system user of each message in the queue.
    uids: HashMap<String, u32>,
    /// `uids` had no room for a message that may still wait.
    full: bool,
    /// Messages that left the queue, as long as the log gives their ID to no other one.
    gone: HashSet<String>,
    named: [HashMap<String, Named>; 2],
    usage: BTreeMap<(String, Option<u32>), (String, u64)>,
    campaign: Vec<CampaignOutcome>,
}

impl LogOutcomes {
    pub fn new(from: time::OffsetDateTime, queued: BTreeMap<String, u32>) -> Self {
        Self {
            from,
            full: queued.len() >= MAX_QUEUED,
            uids: queued.into_iter().take(MAX_QUEUED).collect(),
            gone: HashSet::new(),
            named: Default::default(),
            usage: BTreeMap::new(),
            campaign: Vec::new(),
        }
    }

    fn sent_by(&mut self, queue: &str, uid: u32) {
        // A new message is counted when it leaves, so one that waits makes room for it.
        if self.uids.len() >= MAX_QUEUED
            && let Some(other) = self.uids.keys().next().cloned()
        {
            self.uids.remove(&other);
            self.full = true;
        }
        self.uids.insert(queue.to_owned(), uid);
    }

    fn named(&mut self, queue: &str) -> &mut Named {
        if !self.named[0].contains_key(queue) {
            let known = self.named[1].remove(queue).unwrap_or_default();
            if self.named[0].len() >= MAX_NAMED {
                self.named[1] = std::mem::take(&mut self.named[0]);
            }
            self.named[0].insert(queue.to_owned(), known);
        }
        self.named[0].entry(queue.to_owned()).or_default()
    }

    /// Postfix gives the queue ID of a removed message to a later one.
    fn forget(&mut self, queue: &str) -> Option<u32> {
        self.named.iter_mut().for_each(|n| drop(n.remove(queue)));
        self.gone.remove(queue);
        let uid = self.uids.remove(queue);
        self.full &= self.uids.len() > MAX_QUEUED / 2;
        uid
    }

    /// The messages that were in the queue no more when it was listed, before the log is read on.
    pub fn left(&mut self, gone: HashSet<String>) {
        self.gone = gone;
    }

    /// Forgets the messages of `left`, after the log was read past that listing.
    pub fn forget_left(&mut self) {
        for queue in std::mem::take(&mut self.gone) {
            self.forget(&queue);
        }
    }

    /// One line of the log, written at `at`.
    pub fn line(&mut self, at: time::OffsetDateTime, line: &str) {
        let Some((head, rest)) = line.split_once("]: ") else {
            return;
        };
        if !head.contains(" postfix/") {
            return;
        }
        let Some((queue, rest)) = rest.split_once(": ") else {
            return;
        };
        if queue.is_empty() || !queue.bytes().all(|b| b.is_ascii_alphanumeric()) {
            return;
        }
        if let Some((id, _)) = rest
            .strip_prefix("message-id=<")
            .and_then(|r| r.split_once('>'))
        {
            if id.starts_with(xpanel_state::mail_marketing::MESSAGE_PREFIX) {
                self.named(queue).campaign = id.to_owned();
            }
            return;
        }
        if let Some((sender, _)) = rest.strip_prefix("from=<").and_then(|r| r.split_once('>')) {
            self.named(queue).sender = sender.to_owned();
            return;
        }
        if rest == "removed" {
            self.forget(queue);
            return;
        }
        if rest.starts_with("client=") {
            self.forget(queue);
            if let Some(login) = log_field(rest, "sasl_username") {
                self.named(queue).login = login.to_owned();
            }
            return;
        }
        if head.contains(" postfix/pickup[")
            && let Some((uid, _)) = rest.strip_prefix("uid=").and_then(|r| r.split_once(' '))
        {
            let known = self.forget(queue);
            // A message put into the queue again comes from Postfix's own user, with its old ID.
            let old = rest
                .rsplit_once("> orig_id=")
                .filter(|(_, old)| old.bytes().all(|b| b.is_ascii_alphanumeric()));
            let uid = match old {
                // The first run after a start reads this line again, when the old ID is gone.
                Some((_, old)) => self.forget(old).or(known),
                None => uid.parse().ok(),
            };
            if let Some(uid) = uid {
                self.sent_by(queue, uid);
            }
            return;
        }
        let (Some(to), Some(status)) = (log_field(rest, "to"), log_field(rest, "status")) else {
            return;
        };
        if at < self.from {
            return;
        }
        let uid = self.uids.get(queue).copied();
        let unknown = Named::default();
        let named = self.named.iter().find_map(|n| n.get(queue));
        let named = named.unwrap_or(&unknown);
        // A program gives its mail any Message-ID and any sender, an empty one too.
        if uid == Some(0) && !named.campaign.is_empty() {
            if self.campaign.len() < 20_000 {
                self.campaign.push(CampaignOutcome {
                    message_id: named.campaign.clone(),
                    recipient: to.to_ascii_lowercase(),
                    status: status.to_owned(),
                });
            }
            return;
        }
        if !head.contains(" postfix/smtp[") || status == "deferred" {
            return;
        }
        let login = !named.login.is_empty();
        let user = if login { &named.login } else { &named.sender };
        let user = user.to_ascii_lowercase();
        // The full record can miss this message: the sender alone would name the wrong account.
        if uid.is_none() && (user.is_empty() || (self.full && !login)) {
            return;
        }
        let of = |a: &str| {
            a.rsplit_once('@')
                .map_or("", |(_, d)| d)
                .to_ascii_lowercase()
        };
        let domain = if user.contains('@') {
            of(&user)
        } else {
            of(&named.sender)
        };
        self.usage.entry((user, uid)).or_insert((domain, 0)).1 += 1;
    }

    /// Takes what was counted since the last call: each sender's remote deliveries and the results
    /// of campaign mail.
    pub fn take(&mut self) -> (Vec<xpanel_state::mail_outbound::Sent>, Vec<CampaignOutcome>) {
        let sent = std::mem::take(&mut self.usage).into_iter();
        let sent =
            sent.map(
                |((user, uid), (domain, recipients))| xpanel_state::mail_outbound::Sent {
                    user,
                    domain,
                    uid,
                    recipients,
                },
            );
        (sent.collect(), std::mem::take(&mut self.campaign))
    }

    /// The system user of each message that still waits, for the saved record.
    pub fn queued(&self) -> BTreeMap<String, u32> {
        self.uids.iter().map(|(q, uid)| (q.clone(), *uid)).collect()
    }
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

    /// The newest lines of the window's mail log, oldest first, and whether older ones were left
    /// out; `None` when the journal cannot be read.
    async fn read(&self, journal: &Journal<'_>) -> Option<(String, bool)> {
        journal.newest(self.args(), LOG_LINES).await
    }

    /// journalctl(1) over Postfix's lines in the window, UTC timestamps.
    fn args(&self) -> Vec<String> {
        let mut args = vec![
            format!("--since={}", journal_time(self.since)),
            format!("--until={}", journal_time(self.until)),
            "--output=short-iso".to_owned(),
            "--utc".to_owned(),
            "--no-pager".to_owned(),
        ];
        args.extend(postfix_matches());
        args
    }
}

/// Track Delivery for a whole hosting account: delivery events of its own domains only.
pub async fn account_log(
    journal: &Journal<'_>,
    username: &str,
    domains: &[String],
    query: &LogQuery,
) -> Value {
    let (state, messages, complete) = match query.read(journal).await {
        Some((log, cut)) => {
            let (messages, omitted) = account_deliveries(&log, domains, query);
            ("read", messages, !cut && omitted == 0)
        }
        None => ("unavailable", Vec::new(), false),
    };
    let iso = |t: time::OffsetDateTime| xpanel_state::format_iso_utc(t);
    json!({
        "scope": "account",
        "account": username,
        "state": state,
        "observedAt": xpanel_state::now_iso_utc(),
        "window": { "since": iso(query.since), "until": iso(query.until) },
        "complete": complete,
        "messages": messages,
    })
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
pub async fn mailbox_log(journal: &Journal<'_>, mailbox: &str, query: &Value) -> Result<Value> {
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
    match query.read(journal).await {
        Some((log, cut)) => {
            let (messages, omitted) = mailbox_deliveries(&log, &mailbox.to_ascii_lowercase());
            view["state"] = json!("read");
            view["complete"] = json!(!cut && omitted == 0);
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
        let (rows, omitted) = account_deliveries(log, &["alice.example".into()], &q);
        assert_eq!((rows.len(), omitted), (2, 0));
        assert_eq!(rows[0]["sender"], "info@alice.example");
        assert_eq!(rows[0]["relay"], "r.example[192.0.2.1]:25");
        assert_eq!(rows[1]["recipient"], "sales@alice.example");
        let q = LogQuery::parse("statuses=deferred", now).unwrap();
        let (rows, _) = account_deliveries(log, &["alice.example".into()], &q);
        assert!(rows.is_empty());
        assert_eq!(
            q.args()[..2],
            [
                "--since=2026-12-15 12:00:00 UTC",
                "--until=2026-12-16 12:00:00 UTC"
            ]
        );
        for unit in ["postfix.service", "postfix@-.service"] {
            assert!(q.args().contains(&format!("_SYSTEMD_UNIT={unit}")));
        }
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
    fn the_log_counts_remote_deliveries_per_sender_and_reads_back_campaign_mail() {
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
2026-12-16T10:00:05+00:00 mx postfix/pickup[5]: CCC333: uid=0 from=<news@alice.example>
2026-12-16T10:00:05+00:00 mx postfix/cleanup[4]: CCC333: message-id=<xpm-c0123abcd-7@alice.example>
2026-12-16T10:00:05+00:00 mx postfix/qmgr[1]: CCC333: from=<news@alice.example>, size=10, nrcpt=1 (queue active)
2026-12-16T10:00:06+00:00 mx postfix/smtp[2]: CCC333: to=<Sub@Remote.example>, relay=r[192.0.2.1]:25, delay=1, dsn=5.1.1, status=bounced (unknown)
2026-12-16T10:00:07+0000 mx postfix/pickup[5]: DDD444: uid=20002 from=<shop>
2026-12-16T10:00:07+0000 mx postfix/qmgr[1]: DDD444: from=<shop@mx.example>, size=10, nrcpt=1 (queue active)
2026-12-16T10:00:08+0000 mx postfix/smtp[2]: DDD444: to=<w@remote.example>, relay=r[192.0.2.1]:25, delay=1, dsn=2.0.0, status=sent (250 ok)
2026-12-16T10:00:08+0000 mx postfix/smtp[2]: DDD444: to=<v@remote.example>, relay=r[192.0.2.1]:25, delay=1, dsn=2.0.0, status=sent (250 ok)
2026-12-16T10:00:09+0000 mx postfix/submission/smtpd[1]: DDD444: client=c[192.0.2.9], sasl_method=PLAIN, sasl_username=bob@bob.example
2026-12-16T10:00:09+0000 mx postfix/qmgr[1]: DDD444: from=<bob@bob.example>, size=10, nrcpt=1 (queue active)
2026-12-16T10:00:09+0000 mx postfix/smtp[2]: DDD444: to=<w@remote.example>, relay=r[192.0.2.1]:25, delay=1, dsn=2.0.0, status=sent (250 ok)
";
        let mut read = LogOutcomes::new(from, BTreeMap::new());
        for line in log.lines() {
            read.line(crate::journal::logged_at(line).unwrap(), line);
        }
        let (sent, campaign) = read.take();
        assert_eq!(
            sent,
            [
                xpanel_state::mail_outbound::Sent {
                    user: "bob@bob.example".into(),
                    domain: "bob.example".into(),
                    uid: None,
                    recipients: 2
                },
                xpanel_state::mail_outbound::Sent {
                    user: "news@alice.example".into(),
                    domain: "alice.example".into(),
                    uid: None,
                    recipients: 1
                },
                xpanel_state::mail_outbound::Sent {
                    user: "shop@mx.example".into(),
                    domain: "mx.example".into(),
                    uid: Some(20002),
                    recipients: 2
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
    fn a_new_filter_takes_the_defaults_and_keeps_what_was_saved() {
        let dir = crate::test_dir::TestDir::new("xpanel-spam-defaults");
        let store = xpanel_state::ServerSettingsStore::from_root(dir.to_path_buf());
        let mut own = mail_policy::defaults("spam");
        own["headerScore"] = json!(7);
        store
            .write_json(
                "mailx/spam.json",
                &json!({ "section": "spam", "policy": own }),
            )
            .unwrap();
        save_missing_sections(&dir, "root").unwrap();
        let policy = read_saved(&dir, &StateSnapshot::default()).unwrap();
        assert_eq!(policy.sections.get("spam").unwrap()["headerScore"], 7.0);
        assert_eq!(
            policy.sections.get("spamd"),
            Some(&mail_policy::defaults("spamd"))
        );
        let unsaved = spam_defaults(&policy, Some(&SpamEngine::Rspamd)).unwrap();
        assert_eq!(unsaved["addHeaderScore"], 7.0);
        assert_eq!(spam_defaults(&policy, None), None);
        assert_eq!(
            spam_defaults(&Default::default(), Some(&SpamEngine::Rspamd)),
            None
        );
    }

    #[test]
    fn each_domain_of_an_account_has_the_accounts_saved_scores() {
        let domain = |name: &str, account: &str| {
            serde_json::from_value(json!({
                "id": name, "accountId": account, "name": name, "kind": "primary",
                "docRoot": "public_html", "siteType": "static",
            }))
            .unwrap()
        };
        let snapshot = StateSnapshot {
            domains: vec![
                domain("A.example", "alice"),
                domain("b.example", "alice"),
                domain("c.example", "bob"),
            ],
            mail_routing: Some(json!({ "spamPolicies": [
                { "scope": "account", "accountId": "alice", "updatedAt": "2026-12-31T00:00:00Z",
                  "enabled": true, "addHeaderScore": 3 },
                { "scope": "mailbox", "mailbox": "x@c.example", "inherit": true },
            ] })),
            ..Default::default()
        };
        let scores = account_spam(&snapshot);
        assert_eq!(
            scores.keys().collect::<Vec<_>>(),
            ["a.example", "b.example"]
        );
        assert_eq!(scores["a.example"]["addHeaderScore"], 3.0);
    }

    #[test]
    fn training_takes_the_newest_messages_that_fit() {
        assert_eq!(
            newest_messages("10.5 100 old\n30.1 100 new name:2,S\n20.0 100 mid\nbroken\n"),
            ["new name:2,S", "mid", "old"]
        );
        let many: String = (0..600).map(|n| format!("{n}.0 10 m{n}\n")).collect();
        let taken = newest_messages(&many);
        assert_eq!((taken.len(), taken[0].as_str()), (LEARN_MESSAGES, "m599"));
        let big: String = (0..40)
            .map(|n| format!("{n}.0 {LEARN_MESSAGE_BYTES} m{n}\n"))
            .collect();
        assert_eq!(newest_messages(&big).len(), 23);
        assert!(newest_messages("").is_empty());
    }

    #[test]
    fn training_keeps_regular_files_only_under_its_own_names() {
        let mut tar = tar::Builder::new(Vec::new());
        let mut add = |name: &str, kind: tar::EntryType, body: &[u8]| {
            let mut header = tar::Header::new_gnu();
            header.set_entry_type(kind);
            header.set_size(body.len() as u64);
            header.set_mode(0o777);
            if kind == tar::EntryType::Symlink {
                header.set_link_name("/etc/shadow").unwrap();
            }
            tar.append_data(&mut header, name, body).unwrap();
        };
        add("cur/one", tar::EntryType::Regular, b"first");
        add("link", tar::EntryType::Symlink, b"");
        add("two", tar::EntryType::Regular, b"second");
        let bytes = tar.into_inner().unwrap();
        let dir = crate::test_dir::TestDir::new("xpanel-learn-copy");
        assert_eq!(keep_messages(&bytes, &dir).unwrap(), 2);
        let mut names: Vec<_> = std::fs::read_dir(&*dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        assert_eq!(names, ["0", "1"]);
        assert_eq!(std::fs::read(dir.join("1")).unwrap(), b"second");
    }

    #[tokio::test]
    async fn a_long_log_shows_its_newest_deliveries_and_says_that_older_ones_are_left_out() {
        let dir = crate::test_dir::TestDir::new("xpanel-delivery-log");
        let executor = LinuxHostExecutor::default();
        let file = dir.join("journal");
        // Newest first, as the journal is asked for it.
        let log: String = (0..15_000)
            .rev()
            .map(|n| {
                let at = format!("2026-12-16T{:02}:{:02}:{:02}+0000", n / 3600, n / 60 % 60, n % 60);
                format!(
                    "{at} mx postfix/smtp[2]: Q{n}: to=<x@remote.example>, relay=r.example[192.0.2.1]:25, delay=1, delays=0.1/0/0.5/0.4, dsn=2.0.0, status=sent (250 2.0.0 Ok)\n\
                     {at} mx postfix/qmgr[1]: Q{n}: from=<info@alice.example>, size=10, nrcpt=1 (queue active)\n"
                )
            })
            .collect();
        let newest: Vec<&str> = log.lines().take(LOG_LINES).collect();
        assert!(newest.join("\n").len() > crate::executor::DEFAULT_MAX_OUTPUT_BYTES);
        std::fs::write(&file, newest.join("\n")).unwrap();
        let journal = Journal::of_file(&executor, &file);

        let query = LogQuery::parse("", time::OffsetDateTime::now_utc()).unwrap();
        let view = account_log(&journal, "alice", &["alice.example".into()], &query).await;
        let mailbox = mailbox_log(&journal, "info@alice.example", &json!({}))
            .await
            .unwrap();
        for (view, last) in [(view, 499), (mailbox, 199)] {
            assert_eq!(
                (&view["state"], &view["complete"]),
                (&json!("read"), &json!(false))
            );
            assert_eq!(view["messages"][last]["queueId"], "Q14999");
        }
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
