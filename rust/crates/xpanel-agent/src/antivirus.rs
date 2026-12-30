//! ClamAV for xWHM: account home scans and signature updates run as host jobs, and infected
//! files are quarantined, restored or deleted inside the owning account's home.
//!
//! A scan is `clamscan` over one verified account home (never a request path), run as the
//! account in its sandbox at the lowest priority, without following symlinks. Quarantine moves
//! the file, through the confined account file helper running as the account, into
//! `~/.xpanel-quarantine/` (mode 0700) and drops it to mode 0400; the rename keeps the bytes as
//! they are, whatever they hold. The agent's root-owned manifest records the owner and the original
//! path and mode, so a restore goes back only into the same account's home, again through the
//! helper, which never follows a symlink.

use std::os::unix::fs::MetadataExt;
use std::path::Path;

use serde_json::{Value, json};
use xpanel_core::protocol::AccountFileRequest;
use xpanel_core::{AccountStatus, ErrorCode, Limit, Locale, Result, StoredMessage, XpanelError};

use crate::account_files::AccountFileRunner;
use crate::error::xpanel_err;
use crate::host_jobs::{JobPlan, JobStep};
use crate::host_security_tools::{read_tool_state, write_tool_state};
use crate::ports::{AccountRecord, DurableJobRecord, is_valid_username, now_iso_utc};
use crate::routes::AgentAppState;

pub const CLAMSCAN: &str = "/usr/bin/clamscan";
pub const FRESHCLAM: &str = "/usr/bin/freshclam";
const SIGNATURE_DIR: &str = "/var/lib/clamav";
/// The system's own settings of freshclam: Debian and Ubuntu, then Enterprise Linux.
const FRESHCLAM_CONFIGS: [&str; 2] = ["/etc/clamav/freshclam.conf", "/etc/freshclam.conf"];
const WEB_CONFIG: &str = "/etc/xpanel/freshclam-web.conf";
/// Linux Malware Detect's signatures of harmful website files, which ClamAV's own hardly cover.
const WEB_SIGNATURES: [&str; 3] = [
    "https://cdn.rfxn.com/downloads/rfxn.ndb",
    "https://cdn.rfxn.com/downloads/rfxn.hdb",
    "https://cdn.rfxn.com/downloads/rfxn.yara",
];
const NICE: &str = "/usr/bin/nice";
const SCAN_SECS: u32 = 3600;
pub const SCAN_JOB_KIND: &str = "security.antivirus.scan";
pub const SIGNATURE_JOB_KIND: &str = "security.antivirus.signatures";
const SCAN_FINDINGS_LIMIT: usize = 50;
const SCAN_LIST_LIMIT: usize = 10;
const UPDATE_LIST_LIMIT: usize = 5;
const SUMMARY: &str = "----------- SCAN SUMMARY -----------";
pub const QUARANTINE_DIR: &str = ".xpanel-quarantine";
/// An owner's own scans: one job kind per account, below the root scan kind.
pub const ACCOUNT_SCAN_HISTORY: usize = 10;
pub const ACCOUNT_SCAN_COOLDOWN_MINUTES: i64 = 15;
const QUARANTINE_STATE: &str = "antivirus-quarantine";
const MAX_QUARANTINE: usize = 1000;

fn unchanged(code: ErrorCode, message: &str) -> XpanelError {
    let mut e = xpanel_err(code, message);
    e.detail.insert("stateChanged".to_owned(), json!(false));
    e
}

fn unsafe_text(s: &str) -> bool {
    s.chars().any(|c| {
        c.is_control()
            || matches!(c, '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}' | '\u{feff}')
    })
}

/// ClamAV prints the signature date in the time zone of its process and does not name it, so it runs in UTC.
fn version_command() -> Vec<String> {
    ["/usr/bin/env", "TZ=UTC", CLAMSCAN, "--version"]
        .map(str::to_owned)
        .to_vec()
}

/// The date of `version_command` in ISO 8601; a text of another form is absent, not guessed.
fn signature_date(text: &str) -> Option<String> {
    let printed = time::macros::format_description!(
        "[weekday repr:short] [month repr:short] [day padding:space] [hour]:[minute]:[second] [year]"
    );
    time::PrimitiveDateTime::parse(text.trim(), printed)
        .ok()?
        .assume_utc()
        .format(&time::format_description::well_known::Rfc3339)
        .ok()
}

/// `clamscan --version`: `ClamAV <engine>` or `ClamAV <engine>/<signatures>/<signature date>`.
pub fn parse_version(stdout: &str) -> Option<(String, Option<u64>, Option<String>)> {
    let rest = stdout.trim().strip_prefix("ClamAV ")?;
    let mut parts = rest.splitn(3, '/');
    let engine = parts.next()?;
    let ok_engine = !engine.is_empty()
        && engine.len() <= 64
        && engine.starts_with(|c: char| c.is_ascii_digit())
        && engine
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "._+~-".contains(c));
    if !ok_engine {
        return None;
    }
    match (parts.next(), parts.next()) {
        (None, None) => Some((engine.to_owned(), None, None)),
        (Some(sig), Some(date))
            if (1..=10).contains(&sig.len()) && sig.bytes().all(|b| b.is_ascii_digit()) =>
        {
            Some((engine.to_owned(), sig.parse().ok(), signature_date(date)))
        }
        _ => None,
    }
}

/// What a scan of one home reads (Antivirus Scanner Configuration).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Scope {
    pub home: bool,
    pub mail: bool,
    pub public_ftp: bool,
    pub public_web: bool,
}

impl Scope {
    fn from_value(v: &Value) -> Option<Self> {
        let flag = |k: &str| v.get(k).and_then(Value::as_bool);
        Some(Self {
            home: flag("home")?,
            mail: flag("mail")?,
            public_ftp: flag("publicFtp")?,
            public_web: flag("publicWeb")?,
        })
    }
    fn to_value(self) -> Value {
        json!({ "home": self.home, "mail": self.mail, "publicFtp": self.public_ftp, "publicWeb": self.public_web })
    }
}

const WHOLE_HOME: Scope = Scope {
    home: true,
    mail: true,
    public_ftp: true,
    public_web: true,
};

/// clamscan(1) as the account, never as root: in its slice with the system and the home
/// read-only, no new privileges and a time limit, so a parser bug or a directory swapped for a
/// link mid-scan reaches nothing the account cannot read itself. It recurses, prints infected
/// files only, never follows symlinks, bounds file sizes, and nice(1) keeps it off the panel's
/// CPU.
pub fn scan_argv(acc: &AccountRecord, target: &str, scope: Scope) -> Result<Vec<String>> {
    let mut argv: Vec<String> = [
        NICE,
        "-n",
        "19",
        CLAMSCAN,
        "--recursive",
        "--infected",
        "--follow-dir-symlinks=0",
        "--follow-file-symlinks=0",
        "--max-filesize=100M",
        "--max-scansize=400M",
    ]
    .map(str::to_owned)
    .to_vec();
    let areas = [
        (scope.mail, "mail"),
        (scope.public_ftp, "public_ftp"),
        (scope.public_web, "public_html"),
    ];
    if scope.home {
        for (on, folder) in areas {
            if !on {
                argv.push(format!("--exclude-dir=^{target}/{folder}(/|$)"));
            }
        }
        argv.push(format!(
            "--exclude-dir=^{}(/|$)",
            xpanel_os::web::account_probe_target(target)
        ));
        // What is held there was found before, and no site runs it.
        argv.push(format!("--exclude-dir=^{target}/{QUARANTINE_DIR}(/|$)"));
        argv.push(target.to_owned());
    } else {
        let before = argv.len();
        argv.extend(
            areas
                .iter()
                .filter(|(on, _)| *on)
                .map(|(_, f)| format!("{target}/{f}")),
        );
        if argv.len() == before {
            return Err(unchanged(
                ErrorCode::PreconditionFailed,
                "the antivirus scope for this account selects nothing to scan",
            ));
        }
    }
    crate::account_software::account_command(
        acc,
        &crate::account_software::AccountRun {
            unit: None,
            cwd: None,
            env: Vec::new(),
            max_secs: SCAN_SECS,
            properties: &[],
            writable_home: false,
        },
        &argv,
    )
}

#[derive(Debug, Default, PartialEq)]
pub struct Report {
    pub summary: Option<Value>,
    pub infected: Vec<(String, String)>,
    pub matched: usize,
}

/// Reads a scan log: `<path>: <signature> FOUND` lines under the target, then the summary. The
/// last summary wins, so a crafted file name printed before it cannot stand in for it.
pub fn parse_report(text: &str, target: &str) -> Report {
    let lines: Vec<&str> = text.split('\n').collect();
    let at = lines.iter().rposition(|l| *l == SUMMARY);
    let mut summary = None;
    if let Some(at) = at {
        let mut values = std::collections::HashMap::new();
        for line in lines.iter().skip(at + 1).take(15) {
            if let Some((k, v)) = line.split_once(": ") {
                values.entry(k).or_insert(v.trim());
            }
        }
        let count = |k: &str| -> Value {
            values
                .get(k)
                .filter(|v| (1..=16).contains(&v.len()) && v.bytes().all(|b| b.is_ascii_digit()))
                .and_then(|v| v.parse::<u64>().ok())
                .map_or(Value::Null, |n| json!(n))
        };
        let display = |k: &str| -> Value {
            values
                .get(k)
                .filter(|v| (1..=64).contains(&v.len()) && !unsafe_text(v))
                .map_or(Value::Null, |v| json!(v))
        };
        if let Some(infected) = count("Infected files").as_u64() {
            summary = Some(json!({
                "knownViruses": count("Known viruses"),
                "engineVersion": display("Engine version"),
                "scannedDirectories": count("Scanned directories"),
                "scannedFiles": count("Scanned files"),
                "infectedFiles": infected,
                "dataScanned": display("Data scanned"),
                "time": display("Time"),
            }));
        }
    }
    let mut report = Report {
        summary,
        ..Default::default()
    };
    let prefix = format!("{target}/");
    for line in &lines[..at.unwrap_or(lines.len())] {
        let Some(body) = line.strip_suffix(" FOUND") else {
            continue;
        };
        let Some((path, signature)) = body.rsplit_once(": ") else {
            continue;
        };
        let good_sig = (1..=160).contains(&signature.len())
            && signature
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "._:{}+-".contains(c));
        if path.starts_with(&prefix) && path.len() <= 1024 && !unsafe_text(path) && good_sig {
            report.matched += 1;
            if report.infected.len() < SCAN_FINDINGS_LIMIT {
                report
                    .infected
                    .push((path.to_owned(), signature.to_owned()));
            }
        }
    }
    report
}

/// Root scans and every owner's scans, so the root quarantine acts on both.
pub(crate) fn is_scan_kind(kind: &str) -> bool {
    kind.strip_prefix(SCAN_JOB_KIND)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with(':'))
}

pub fn account_scan_kind(account_id: &str) -> String {
    format!("{SCAN_JOB_KIND}:{account_id}")
}

fn exit_code(job: &DurableJobRecord, step: &str) -> Option<i64> {
    let steps = job.detail["steps"].as_array()?;
    steps.iter().find(|s| s["id"] == step)?["exitCode"].as_i64()
}

/// clamscan(1): 0 no virus found, 1 virus(es) found, 2 error.
pub(crate) fn scan_result(job: &DurableJobRecord) -> &'static str {
    match (job.status.as_str(), exit_code(job, "scan")) {
        ("queued" | "running", _) => "pending",
        ("cancelled", _) => "cancelled",
        _ if job.failure_class.as_deref() == Some("unknown_outcome") => "unknown",
        ("succeeded", Some(0)) => "clean",
        ("succeeded", Some(1)) => "infected",
        _ => "error",
    }
}

/// freshclam(1): 0 databases updated, 1 databases already up to date.
fn update_result(job: &DurableJobRecord) -> &'static str {
    match (job.status.as_str(), exit_code(job, "update")) {
        ("queued" | "running", _) => "pending",
        ("cancelled", _) => "cancelled",
        _ if job.failure_class.as_deref() == Some("unknown_outcome") => "unknown",
        ("succeeded", Some(0)) => "updated",
        ("succeeded", Some(1)) => "up_to_date",
        _ => "error",
    }
}

fn scan_view(state: &AgentAppState, job: &DurableJobRecord) -> Value {
    let result = scan_result(job);
    let target = job.detail["target"].as_str().unwrap_or_default();
    let account = job.detail["username"].as_str();
    let report = matches!(result, "clean" | "infected" | "error")
        .then(|| parse_report(&state.jobs.log_text(job, Locale::En), target));
    let summary = report.as_ref().and_then(|r| r.summary.clone());
    // The exit code is authoritative; a summary that contradicts it is not shown.
    let infected_files = summary.as_ref().and_then(|s| s["infectedFiles"].as_u64());
    let consistent = match (result, infected_files) {
        ("clean", Some(n)) => n == 0,
        ("infected", Some(n)) => n > 0,
        (_, Some(_)) => true,
        _ => false,
    };
    let infected: Vec<Value> = report
        .as_ref()
        .map(|r| {
            r.infected
                .iter()
                .map(|(p, s)| json!({ "path": p, "signature": s }))
                .collect()
        })
        .unwrap_or_default();
    let complete = consistent
        && report.as_ref().is_some_and(|r| {
            Some(r.matched as u64) == infected_files && r.matched <= SCAN_FINDINGS_LIMIT
        });
    json!({
        "jobId": job.id,
        "referenceCode": job.reference_code,
        "account": account,
        "target": (!target.is_empty()).then_some(target),
        "status": job.status,
        "result": result,
        "exitCode": exit_code(job, "scan"),
        "createdAt": job.created_at,
        "finishedAt": (!matches!(job.status.as_str(), "queued" | "running")).then_some(&job.updated_at),
        "summary": if consistent { summary.unwrap_or(Value::Null) } else { Value::Null },
        "infected": infected,
        "listComplete": complete,
    })
}

fn update_view(job: &DurableJobRecord) -> Value {
    let verification = &job.detail["verification"];
    let signature = if verification["ok"] == json!(true) {
        verification["detail"]["signatureVersion"].clone()
    } else {
        Value::Null
    };
    json!({
        "jobId": job.id,
        "referenceCode": job.reference_code,
        "status": job.status,
        "result": update_result(job),
        "exitCode": exit_code(job, "update"),
        "createdAt": job.created_at,
        "finishedAt": (!matches!(job.status.as_str(), "queued" | "running")).then_some(&job.updated_at),
        "signatureVersion": signature,
    })
}

async fn engine(state: &AgentAppState) -> Value {
    if !Path::new(CLAMSCAN).exists() {
        return json!({ "state": "unavailable", "reason": "package-missing", "version": null,
                       "signatureVersion": null, "signatureDate": null });
    }
    let out = state
        .executor
        .run_command(&version_command())
        .await
        .ok()
        .filter(|r| r.ok);
    match out.as_ref().and_then(|r| parse_version(&r.stdout)) {
        Some((version, sig, date)) => json!({ "state": "read", "reason": null, "version": version,
                                              "signatureVersion": sig, "signatureDate": date }),
        None => json!({ "state": "unavailable", "reason": "version-unreadable", "version": null,
                        "signatureVersion": null, "signatureDate": null }),
    }
}

fn quarantine_entries(state: &AgentAppState) -> Result<Vec<Value>> {
    Ok(read_tool_state(state, QUARANTINE_STATE)?
        .and_then(|v| v.get("entries").and_then(Value::as_array).cloned())
        .unwrap_or_default())
}

fn save_quarantine(state: &AgentAppState, entries: &[Value]) -> Result<()> {
    write_tool_state(state, QUARANTINE_STATE, &json!({ "entries": entries }))
}

pub async fn read(state: &AgentAppState) -> Result<Value> {
    let accounts: Vec<Value> = {
        let mut list = state.store.live().list_account_records()?;
        list.retain(|a| a.account.status != AccountStatus::Terminating);
        list.sort_by(|a, b| a.account.username.cmp(&b.account.username));
        list.iter()
            .map(|a| {
                json!({
                    "username": a.account.username,
                    "status": if a.account.status == AccountStatus::Suspended { "suspended" } else { "active" },
                })
            })
            .collect()
    };
    let scans: Vec<Value> = state
        .db
        .list_durable_jobs(Some(SCAN_JOB_KIND), None, SCAN_LIST_LIMIT)
        .await?
        .iter()
        .filter(|j| is_scan_kind(&j.kind))
        .map(|j| scan_view(state, j))
        .collect();
    let updates: Vec<Value> = state
        .db
        .list_durable_jobs(Some(SIGNATURE_JOB_KIND), None, UPDATE_LIST_LIMIT)
        .await?
        .iter()
        .filter(|j| j.kind == SIGNATURE_JOB_KIND)
        .map(update_view)
        .collect();
    Ok(json!({
        "observedAt": now_iso_utc(),
        "engine": engine(state).await,
        "updater": { "present": Path::new(FRESHCLAM).exists() },
        "jobsAvailable": true,
        "accounts": accounts,
        "scans": scans,
        "updates": updates,
        "quarantine": quarantine_entries(state)?,
    }))
}

fn account_by_username(state: &AgentAppState, username: Option<&str>) -> Result<AccountRecord> {
    let name = username
        .filter(|u| is_valid_username(u))
        .ok_or_else(|| unchanged(ErrorCode::Validation, "an account username is required"))?;
    state
        .store
        .live()
        .list_account_records()?
        .into_iter()
        .find(|a| a.account.username == name && a.account.status != AccountStatus::Terminating)
        .ok_or_else(|| unchanged(ErrorCode::NotFound, "account not found"))
}

/// The scan target is the stored home after realpath, a directory owned by the account.
fn verified_home(acc: &AccountRecord) -> Result<String> {
    let resolved = std::fs::canonicalize(&acc.account.home)
        .ok()
        .and_then(|p| p.to_str().map(str::to_owned));
    let ok = resolved.as_deref().filter(|p| {
        Path::new(p).file_name().and_then(|n| n.to_str()) == Some(acc.account.username.as_str())
            && p.split('/').filter(|s| !s.is_empty()).count() >= 2
            && std::fs::symlink_metadata(p).is_ok_and(|m| m.is_dir() && m.uid() == acc.account.uid)
    });
    ok.map(str::to_owned).ok_or_else(|| {
        let mut e = unchanged(
            ErrorCode::PreconditionFailed,
            "the account home is not a directory owned by the account, so it was not scanned",
        );
        e.detail
            .insert("reason".to_owned(), json!("account_home_unverified"));
        e
    })
}

fn package_missing(binary: &str) -> XpanelError {
    let mut e = unchanged(
        ErrorCode::EngineUnavailable,
        &format!("{binary} is not installed; install ClamAV from the Software center"),
    );
    e.detail
        .insert("reason".to_owned(), json!("package-missing"));
    e.detail.insert("state".to_owned(), json!("unavailable"));
    e
}

fn scope_for(state: &AgentAppState, username: &str) -> Result<Scope> {
    let policy = read_tool_state(state, "antivirus-scope")?;
    let pick = |p: &Value| {
        p.get("users")
            .and_then(|u| u.get(username))
            .and_then(Scope::from_value)
            .or_else(|| p.get("global").and_then(Scope::from_value))
    };
    Ok(policy
        .as_ref()
        .map(|p| p.get("policy").unwrap_or(p))
        .and_then(pick)
        .unwrap_or(WHOLE_HOME))
}

pub fn scan_plan(acc: &AccountRecord, target: &str, scope: Scope) -> Result<JobPlan> {
    Ok(JobPlan {
        kind: SCAN_JOB_KIND.to_owned(),
        summary: StoredMessage::new(
            "Antivirus scan of account {user}",
            json!({ "user": acc.account.username }),
        ),
        account_id: Some(acc.account.id.clone()),
        detail: json!({ "username": acc.account.username, "target": target, "scope": scope.to_value() }),
        steps: vec![
            // The scan runs as the account, and freshclam may keep its files to its own group.
            JobStep::new(
                "signatures",
                StoredMessage::new("Let the scan read the ClamAV signatures", json!({})),
                [
                    "/usr/bin/find",
                    SIGNATURE_DIR,
                    "-maxdepth",
                    "1",
                    "-type",
                    "f",
                    "!",
                    "-name",
                    "freshclam.dat",
                    "-exec",
                    "/usr/bin/chmod",
                    "a+r",
                    "{}",
                    "+",
                ]
                .map(str::to_owned)
                .to_vec(),
                60,
            ),
            // Exit 1 is a completed scan that found infected files.
            JobStep::new(
                "scan",
                StoredMessage::new("Scan the account home with ClamAV", json!({})),
                scan_argv(acc, target, scope)?,
                u64::from(SCAN_SECS) + 60,
            )
            .with_ok_codes(&[0, 1]),
        ],
        on_failure: Vec::new(),
        verify: None,
    })
}

pub async fn scan(state: &AgentAppState, body: &Value, actor: &str) -> Result<Value> {
    let acc = account_by_username(state, body.get("account").and_then(Value::as_str))?;
    if !Path::new(CLAMSCAN).exists() {
        return Err(package_missing("clamscan"));
    }
    let target = verified_home(&acc)?;
    let plan = scan_plan(&acc, &target, scope_for(state, &acc.account.username)?)?;
    let job = state.jobs.submit(plan, actor).await?;
    Ok(json!({ "job": { "id": job.id, "status": job.status, "kind": job.kind } }))
}

/// The system's settings of freshclam, its proxy among them, with the web signatures added.
fn web_config(system: &str) -> String {
    let mut text = format!("{}\n", system.trim_end());
    for url in WEB_SIGNATURES {
        text.push_str(&format!("DatabaseCustomURL {url}\n"));
    }
    text
}

pub fn update_plan(executor: std::sync::Arc<crate::executor::LinuxHostExecutor>) -> JobPlan {
    JobPlan {
        kind: SIGNATURE_JOB_KIND.to_owned(),
        summary: StoredMessage::new("Update ClamAV signatures", json!({})),
        account_id: None,
        detail: json!({}),
        // freshclam replaces a database only after it downloaded and verified it.
        steps: vec![
            JobStep::new(
                "update",
                StoredMessage::new("Download ClamAV signature updates", json!({})),
                vec![FRESHCLAM.to_owned(), "--quiet".to_owned()],
                900,
            )
            .with_ok_codes(&[0, 1]),
            // Last, so that ClamAV's own signatures are new also when this source does not answer.
            JobStep::new(
                "web",
                StoredMessage::new("Download signatures of harmful website files", json!({})),
                vec![
                    FRESHCLAM.to_owned(),
                    "--quiet".to_owned(),
                    format!("--config-file={WEB_CONFIG}"),
                ],
                900,
            )
            .with_ok_codes(&[0, 1]),
        ],
        on_failure: Vec::new(),
        verify: Some(Box::new(move || {
            Box::pin(async move {
                let out = executor
                    .run_command(&version_command())
                    .await
                    .map_err(|e| e.message)?;
                match parse_version(&out.stdout) {
                    Some((version, Some(sig), date)) if out.ok => Ok(json!({
                        "version": version, "signatureVersion": sig, "signatureDate": date,
                    })),
                    _ => Err(
                        "the ClamAV signature version could not be read after the update"
                            .to_owned(),
                    ),
                }
            })
        })),
    }
}

pub async fn update(state: &AgentAppState, actor: &str) -> Result<Value> {
    if !Path::new(FRESHCLAM).exists() {
        return Err(package_missing("freshclam"));
    }
    let system = FRESHCLAM_CONFIGS
        .iter()
        .find_map(|p| std::fs::read_to_string(p).ok())
        .unwrap_or_default();
    // It may hold the password of a proxy.
    state
        .executor
        .write_file(WEB_CONFIG, &web_config(&system), 0o600, "root", "root")
        .await?;
    let job = state
        .jobs
        .submit(update_plan(state.executor.clone()), actor)
        .await?;
    Ok(json!({ "job": { "id": job.id, "status": job.status, "kind": job.kind } }))
}

fn files(state: &AgentAppState) -> Result<&AccountFileRunner> {
    state.file_runner.as_deref().ok_or_else(|| {
        unchanged(
            ErrorCode::PreconditionFailed,
            "Confined account file helper is unavailable on this host",
        )
    })
}

/// Runs one confined file operation as the account.
async fn helper(
    state: &AgentAppState,
    acc: &AccountRecord,
    request: AccountFileRequest,
) -> Result<Value> {
    files(state)?
        .execute_request(acc, &acc.account.home, Limit::Unlimited, request)
        .await
}

/// The home-relative path and signature of an infected file the account's latest scan reported.
async fn reported_path(
    state: &AgentAppState,
    acc: &AccountRecord,
    path: &str,
) -> Result<(String, String)> {
    let jobs = state
        .db
        .list_durable_jobs(Some(SCAN_JOB_KIND), None, SCAN_LIST_LIMIT)
        .await?;
    let latest = jobs.iter().find(|j| {
        is_scan_kind(&j.kind)
            && j.account_id.as_deref() == Some(acc.account.id.as_str())
            && scan_result(j) == "infected"
    });
    let target = latest
        .and_then(|j| j.detail["target"].as_str())
        .unwrap_or_default();
    let signature = latest.and_then(|j| {
        parse_report(&state.jobs.log_text(j, Locale::En), target)
            .infected
            .into_iter()
            .find(|(p, _)| p == path)
            .map(|(_, s)| s)
    });
    let rel = path
        .strip_prefix(&format!("{target}/"))
        .filter(|r| !r.split('/').any(|s| s.is_empty() || s == "." || s == ".."));
    rel.zip(signature)
        .map(|(r, s)| (r.to_owned(), s))
        .ok_or_else(|| {
            unchanged(
                ErrorCode::NotFound,
                "the file is not an infected file reported by the account's latest scan",
            )
        })
}

/// The folder of the home that holds what was taken out of the websites; no website serves it.
pub(crate) async fn quarantine_folder(state: &AgentAppState, acc: &AccountRecord) -> Result<()> {
    let folder = AccountFileRequest::Mkdir {
        path: QUARANTINE_DIR.to_owned(),
        mode: 0o700,
    };
    match helper(state, acc, folder).await {
        Err(e) if e.code != ErrorCode::Conflict => Err(e),
        _ => Ok(()),
    }
}

pub async fn quarantine(state: &AgentAppState, body: &Value, actor: &str) -> Result<Value> {
    let acc = account_by_username(state, body.get("account").and_then(Value::as_str))?;
    let path = body
        .get("path")
        .and_then(Value::as_str)
        .ok_or_else(|| unchanged(ErrorCode::Validation, "path is required"))?;
    let (rel, signature) = reported_path(state, &acc, path).await?;
    let mut entries = quarantine_entries(state)?;
    if entries.len() >= MAX_QUARANTINE {
        return Err(unchanged(
            ErrorCode::LimitExceeded,
            "the quarantine holds 1000 files; delete or restore some first",
        ));
    }
    let (parent, name) = rel.rsplit_once('/').unwrap_or(("", rel.as_str()));
    let listing = helper(
        state,
        &acc,
        AccountFileRequest::List {
            path: parent.to_owned(),
            show_hidden: true,
        },
    )
    .await?;
    let mode = listing
        .as_array()
        .and_then(|items| {
            items
                .iter()
                .find(|e| e["name"] == json!(name) && e["kind"] == "file")
        })
        .and_then(|e| e["mode"].as_u64())
        .ok_or_else(|| unchanged(ErrorCode::NotFound, "the infected file is no longer there"))?;
    quarantine_folder(state, &acc).await?;
    let id = uuid::Uuid::new_v4().to_string();
    let held = format!("{QUARANTINE_DIR}/{id}");
    helper(
        state,
        &acc,
        AccountFileRequest::Move {
            path: rel.clone(),
            destination: held.clone(),
        },
    )
    .await?;
    let entry = json!({
        "id": id,
        "accountId": acc.account.id,
        "account": acc.account.username,
        "uid": acc.account.uid,
        "path": path,
        "relativePath": rel,
        "mode": mode & 0o7777,
        "signature": signature,
        "quarantinedAt": now_iso_utc(),
        "actor": actor,
    });
    entries.push(entry.clone());
    // The file has moved: the manifest records it even when the mode change below fails.
    save_quarantine(state, &entries)?;
    helper(
        state,
        &acc,
        AccountFileRequest::Chmod {
            path: held,
            mode: 0o400,
        },
    )
    .await?;
    Ok(json!({ "quarantined": entry }))
}

fn take_entry(state: &AgentAppState, body: &Value) -> Result<(Vec<Value>, usize, AccountRecord)> {
    let id = body
        .get("id")
        .and_then(Value::as_str)
        .filter(|i| uuid::Uuid::parse_str(i).is_ok())
        .ok_or_else(|| unchanged(ErrorCode::Validation, "a quarantine entry id is required"))?;
    let entries = quarantine_entries(state)?;
    let at = entries
        .iter()
        .position(|e| e["id"] == json!(id))
        .ok_or_else(|| unchanged(ErrorCode::NotFound, "quarantine entry not found"))?;
    let entry = &entries[at];
    // Only the original owner's home: same account id, username and uid as when it was moved.
    let acc = state
        .store
        .list_account_records()?
        .into_iter()
        .find(|a| {
            entry["accountId"] == json!(a.account.id)
                && entry["account"] == json!(a.account.username)
                && entry["uid"] == json!(a.account.uid)
                && a.account.status != AccountStatus::Terminating
        })
        .ok_or_else(|| {
            unchanged(
                ErrorCode::PreconditionFailed,
                "the account that owned this file changed; the file stays in quarantine",
            )
        })?;
    Ok((entries, at, acc))
}

pub async fn restore(state: &AgentAppState, body: &Value) -> Result<Value> {
    let (mut entries, at, acc) = take_entry(state, body)?;
    let entry = entries[at].clone();
    let rel = entry["relativePath"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    let held = format!(
        "{QUARANTINE_DIR}/{}",
        entry["id"].as_str().unwrap_or_default()
    );
    // Moves never replace an existing file, so a file put back at the path in the meantime stays.
    helper(
        state,
        &acc,
        AccountFileRequest::Move {
            path: held,
            destination: rel.clone(),
        },
    )
    .await?;
    entries.remove(at);
    save_quarantine(state, &entries)?;
    // The file helper gives no file rights for everyone; an imported one may have had them.
    let mode = entry["mode"].as_u64().unwrap_or(0o640) as u32 & 0o640;
    helper(state, &acc, AccountFileRequest::Chmod { path: rel, mode }).await?;
    Ok(json!({ "restored": entry }))
}

/// Deletes a quarantined file (`id`) or a file the latest scan reported (`account` and `path`):
/// the helper moves it to the account trash and purges that one item.
pub async fn delete(state: &AgentAppState, body: &Value) -> Result<Value> {
    let (acc, rel, entry) = if body.get("id").is_some() {
        let (mut entries, at, acc) = take_entry(state, body)?;
        let entry = entries.remove(at);
        let held = format!(
            "{QUARANTINE_DIR}/{}",
            entry["id"].as_str().unwrap_or_default()
        );
        (acc, held, Some((entries, entry)))
    } else {
        let acc = account_by_username(state, body.get("account").and_then(Value::as_str))?;
        let path = body
            .get("path")
            .and_then(Value::as_str)
            .ok_or_else(|| unchanged(ErrorCode::Validation, "path is required"))?;
        let (rel, _) = reported_path(state, &acc, path).await?;
        (acc, rel, None)
    };
    let trashed = helper(state, &acc, AccountFileRequest::Trash { path: rel.clone() }).await?;
    if let Some((entries, _)) = &entry {
        save_quarantine(state, entries)?;
    }
    files(state)?.purge_trashed(&acc, &trashed).await?;
    Ok(json!({ "deleted": { "account": acc.account.username, "path": rel } }))
}

/// The owner's scan gate: one queued or running scan per account, and every start, whatever
/// its outcome, opens a cooldown. Returns the reason and, for a cooldown, when it ends.
pub fn account_scan_gate(
    own: &[DurableJobRecord],
    now: time::OffsetDateTime,
) -> Option<(&'static str, Option<String>)> {
    if own
        .iter()
        .any(|j| matches!(j.status.as_str(), "queued" | "running"))
    {
        return Some(("scan_active", None));
    }
    let rfc = &time::format_description::well_known::Rfc3339;
    let last = own
        .iter()
        .filter_map(|j| time::OffsetDateTime::parse(&j.created_at, rfc).ok())
        .max()?;
    let open = last + time::Duration::minutes(ACCOUNT_SCAN_COOLDOWN_MINUTES);
    (now < open).then(|| ("cooldown", open.format(rfc).ok()))
}

async fn own_scans(state: &AgentAppState, acc: &AccountRecord) -> Result<Vec<DurableJobRecord>> {
    let kind = account_scan_kind(&acc.account.id);
    let mut jobs = state
        .db
        .list_durable_jobs(Some(&kind), None, ACCOUNT_SCAN_HISTORY)
        .await?;
    jobs.retain(|j| j.kind == kind && j.account_id.as_deref() == Some(acc.account.id.as_str()));
    Ok(jobs)
}

/// One owner scan with its findings relative to the scanned home (`.` is the home itself).
fn account_scan_view(state: &AgentAppState, acc: &AccountRecord, job: &DurableJobRecord) -> Value {
    let root = scan_view(state, job);
    let target = root["target"].as_str().filter(|t| {
        Path::new(t).file_name().and_then(|n| n.to_str()) == Some(&acc.account.username)
    });
    let infected: Vec<Value> = target
        .map(|t| {
            root["infected"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|f| {
                    let path = f["path"].as_str()?;
                    let rel = if path == t {
                        "."
                    } else {
                        path.strip_prefix(&format!("{t}/"))?
                    };
                    Some(json!({ "path": rel, "signature": f["signature"] }))
                })
                .collect()
        })
        .unwrap_or_default();
    json!({
        "jobId": root["jobId"],
        "status": root["status"],
        "result": root["result"],
        "createdAt": root["createdAt"],
        "finishedAt": root["finishedAt"],
        "summary": if target.is_some() { root["summary"].clone() } else { Value::Null },
        "infected": infected,
        "listComplete": target.is_some() && root["listComplete"] == json!(true),
    })
}

/// The owner's Virus Scanner page: the engine, the scan gate and the account's own scans.
pub async fn account_read(
    state: &AgentAppState,
    acc: &AccountRecord,
    started: Option<&str>,
) -> Result<Value> {
    let mut engine = engine(state).await;
    if engine["reason"] == json!("package-missing") {
        engine["state"] = json!("not_installed");
    }
    let own = own_scans(state, acc).await?;
    let gate = if engine["state"] != json!("read") {
        Some(("engine_unavailable", None))
    } else {
        account_scan_gate(&own, time::OffsetDateTime::now_utc())
    };
    Ok(json!({
        "context": { "accountId": acc.account.id, "username": acc.account.username },
        "observedAt": now_iso_utc(),
        "engine": engine,
        "jobsAvailable": true,
        "limits": {
            "history": ACCOUNT_SCAN_HISTORY,
            "cooldownMinutes": ACCOUNT_SCAN_COOLDOWN_MINUTES,
            "findingsPerScan": SCAN_FINDINGS_LIMIT,
        },
        "start": {
            "allowed": gate.is_none(),
            "reason": gate.as_ref().map(|g| g.0),
            "availableAt": gate.and_then(|g| g.1),
        },
        "scans": own.iter().map(|j| account_scan_view(state, acc, j)).collect::<Vec<_>>(),
        "started": started.map(|id| json!({ "jobId": id })),
    }))
}

/// Queues one ClamAV scan of the owner's verified home. The request takes no fields: the target
/// is never a request path. The start counts only when a re-read lists the job.
pub async fn account_scan(
    state: &AgentAppState,
    acc: &AccountRecord,
    body: &Value,
    actor: &str,
) -> Result<Value> {
    if body.as_object().is_none_or(|o| !o.is_empty()) {
        return Err(unchanged(
            ErrorCode::Validation,
            "a scan request takes no fields; the target is the account home",
        ));
    }
    if !Path::new(CLAMSCAN).exists() {
        return Err(crate::error::host_gated(
            "clamscan is not installed on this server, so nothing was started",
        ));
    }
    // One owner start at a time on this host, so two requests cannot both pass the gate.
    static START: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let _start = START.lock().await;
    let gate = account_scan_gate(
        &own_scans(state, acc).await?,
        time::OffsetDateTime::now_utc(),
    );
    if let Some((reason, available_at)) = gate {
        let (code, message) = if reason == "scan_active" {
            (
                ErrorCode::Conflict,
                "a scan of this account is already queued or running".to_owned(),
            )
        } else {
            (
                ErrorCode::LimitExceeded,
                format!("one scan can start every {ACCOUNT_SCAN_COOLDOWN_MINUTES} minutes"),
            )
        };
        let mut e = unchanged(code, &message);
        e.detail.insert("reason".to_owned(), json!(reason));
        e.detail
            .insert("availableAt".to_owned(), json!(available_at));
        return Err(e);
    }
    let target = verified_home(acc)?;
    let mut plan = scan_plan(acc, &target, scope_for(state, &acc.account.username)?)?;
    plan.kind = account_scan_kind(&acc.account.id);
    plan.summary = StoredMessage::new(
        "Antivirus scan of account {user} requested by its owner",
        json!({ "user": acc.account.username }),
    );
    let job = state.jobs.submit(plan, actor).await?;
    let view = account_read(state, acc, Some(&job.id)).await?;
    if !view["scans"]
        .as_array()
        .is_some_and(|s| s.iter().any(|j| j["jobId"] == json!(job.id)))
    {
        let mut e = xpanel_err(
            ErrorCode::ServiceUnavailable,
            "the scan was submitted but could not be read back; read the scan history before retrying",
        );
        e.detail.insert("stateChanged".to_owned(), json!(true));
        e.detail
            .insert("verificationRequired".to_owned(), json!(true));
        return Err(e);
    }
    Ok(view)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_and_reports_are_read_strictly() {
        assert_eq!(
            parse_version("ClamAV 1.4.2/27490/Tue Dec 15 09:12:00 2026\n"),
            Some((
                "1.4.2".to_owned(),
                Some(27490),
                Some("2026-12-15T09:12:00Z".to_owned())
            ))
        );
        assert_eq!(
            signature_date("Fri Dec  4 23:59:01 2026").as_deref(),
            Some("2026-12-04T23:59:01Z")
        );
        for unread in [
            "yesterday",
            "",
            "Fri Dec 34 09:12:00 2026",
            "2026-12-15 09:12",
        ] {
            assert_eq!(
                parse_version(&format!("ClamAV 1.4.2/27490/{unread}")),
                Some(("1.4.2".to_owned(), Some(27490), None)),
                "{unread}"
            );
        }
        assert_eq!(
            parse_version("ClamAV 1.4.2"),
            Some(("1.4.2".to_owned(), None, None))
        );
        assert_eq!(parse_version("clamd 1.0"), None);
        assert_eq!(parse_version("ClamAV 1.4.2/x/y"), None);

        let log = "$ /usr/bin/nice -n 19 /usr/bin/clamscan ... /home/alice\n\
            /home/alice/public_html/a.php: Php.Webshell-1 FOUND\n\
            /home/bob/b.php: Php.Webshell-1 FOUND\n\
            /home/alice/x: bad sig! FOUND\n\
            \n\
            ----------- SCAN SUMMARY -----------\n\
            Known viruses: 8700000\n\
            Engine version: 1.4.2\n\
            Scanned directories: 12\n\
            Scanned files: 340\n\
            Infected files: 1\n\
            Data scanned: 4.20 MB\n\
            Time: 3.100 sec (0 m 3 s)\n";
        let report = parse_report(log, "/home/alice");
        assert_eq!(
            report.infected,
            vec![(
                "/home/alice/public_html/a.php".to_owned(),
                "Php.Webshell-1".to_owned()
            )]
        );
        assert_eq!(report.matched, 1);
        let summary = report.summary.unwrap();
        assert_eq!(summary["infectedFiles"], json!(1));
        assert_eq!(summary["scannedFiles"], json!(340));
        assert_eq!(summary["engineVersion"], json!("1.4.2"));
    }

    #[test]
    fn scans_never_follow_links_and_honour_the_scope() {
        let alice = crate::account_software::tests::account();
        let scan_argv = |target: &str, scope: Scope| scan_argv(&alice, target, scope);
        let whole = scan_argv("/home/alice", WHOLE_HOME).unwrap();
        // The scan runs as the account, never as root, with its home read-only.
        let at = whole.iter().position(|a| a == "--").unwrap();
        let (jail, command) = (&whole[..at], &whole[at + 1..]);
        assert_eq!(jail[0], "/usr/bin/systemd-run");
        for want in [
            "--wait",
            "--uid=2001",
            "--gid=2001",
            "--property=Slice=xpanel-2001.slice",
            "--property=NoNewPrivileges=yes",
            "--property=ProtectSystem=strict",
            "--property=ProtectHome=read-only",
            "--property=RuntimeMaxSec=3600s",
        ] {
            assert!(jail.iter().any(|a| a == want), "{want} missing in {jail:?}");
        }
        assert!(
            !jail
                .iter()
                .any(|a| a.starts_with("--property=ReadWritePaths")
                    || a.starts_with("--uid=0")
                    || a == "--uid=root"),
            "{jail:?}"
        );
        assert_eq!(
            command,
            [
                "/usr/bin/nice",
                "-n",
                "19",
                "/usr/bin/clamscan",
                "--recursive",
                "--infected",
                "--follow-dir-symlinks=0",
                "--follow-file-symlinks=0",
                "--max-filesize=100M",
                "--max-scansize=400M",
                "--exclude-dir=^/home/alice/.xpanel-probe(/|$)",
                "--exclude-dir=^/home/alice/.xpanel-quarantine(/|$)",
                "/home/alice",
            ]
        );
        let no_mail = Scope {
            mail: false,
            ..WHOLE_HOME
        };
        assert!(
            scan_argv("/home/alice", no_mail)
                .unwrap()
                .contains(&"--exclude-dir=^/home/alice/mail(/|$)".to_owned())
        );
        let web_only = Scope {
            home: false,
            mail: false,
            public_ftp: false,
            public_web: true,
        };
        assert_eq!(
            scan_argv("/home/alice", web_only).unwrap().last().unwrap(),
            "/home/alice/public_html"
        );
        let nothing = Scope {
            public_web: false,
            ..web_only
        };
        assert!(scan_argv("/home/alice", nothing).is_err());
    }

    fn job(status: &str, created_at: &str) -> DurableJobRecord {
        serde_json::from_value(json!({
            "id": "j1", "kind": account_scan_kind("a1"), "status": status, "actor": "alice",
            "accountId": "a1", "createdAt": created_at, "updatedAt": created_at,
        }))
        .unwrap()
    }

    #[test]
    fn a_scan_may_read_the_signatures_and_its_own_program_decides_the_result() {
        let mut done = job("succeeded", "2026-12-16T09:40:00Z");
        let read = json!({ "id": "signatures", "exitCode": 0 });
        for (steps, result) in [
            (json!([read, { "id": "scan", "exitCode": 1 }]), "infected"),
            (json!([read, { "id": "scan", "exitCode": 0 }]), "clean"),
            (json!([{ "id": "scan", "exitCode": 1 }]), "infected"),
            (json!([read]), "error"),
        ] {
            done.detail = json!({ "steps": steps });
            assert_eq!(scan_result(&done), result);
        }
        let plan = scan_plan(
            &crate::account_software::tests::account(),
            "/home/alice",
            WHOLE_HOME,
        )
        .unwrap();
        let [signatures, scan] = &plan.steps[..] else {
            panic!("{} steps", plan.steps.len())
        };
        assert_eq!(signatures.argv[..2], ["/usr/bin/find", SIGNATURE_DIR]);
        assert!(scan.argv.contains(&CLAMSCAN.to_owned()));
    }

    #[test]
    fn the_web_signatures_keep_the_settings_of_the_system() {
        assert_eq!(
            web_config("DatabaseOwner clamav\nHTTPProxyServer proxy.test\n\n"),
            "DatabaseOwner clamav\nHTTPProxyServer proxy.test\n\
             DatabaseCustomURL https://cdn.rfxn.com/downloads/rfxn.ndb\n\
             DatabaseCustomURL https://cdn.rfxn.com/downloads/rfxn.hdb\n\
             DatabaseCustomURL https://cdn.rfxn.com/downloads/rfxn.yara\n"
        );
    }

    #[test]
    fn owner_scans_share_the_root_kind_and_start_once_per_cooldown() {
        assert_eq!(account_scan_kind("a1"), "security.antivirus.scan:a1");
        assert!(is_scan_kind(SCAN_JOB_KIND) && is_scan_kind("security.antivirus.scan:a1"));
        assert!(!is_scan_kind("security.antivirus.scanner") && !is_scan_kind(SIGNATURE_JOB_KIND));
        let rfc = &time::format_description::well_known::Rfc3339;
        let now = time::OffsetDateTime::parse("2026-12-16T10:00:00Z", rfc).unwrap();
        assert_eq!(account_scan_gate(&[], now), None);
        assert_eq!(
            account_scan_gate(&[job("running", "2026-12-16T08:00:00Z")], now),
            Some(("scan_active", None))
        );
        assert_eq!(
            account_scan_gate(&[job("failed", "2026-12-16T09:50:00Z")], now),
            Some(("cooldown", Some("2026-12-16T10:05:00Z".to_owned())))
        );
        assert_eq!(
            account_scan_gate(&[job("succeeded", "2026-12-16T09:40:00Z")], now),
            None
        );
    }
}
