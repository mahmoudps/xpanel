//! Mail of a mailbox elsewhere, brought into one here by Dovecot itself over IMAP (dsync(1)). It
//! only reads there and only adds here: a second run brings what is new, nothing comes twice, and
//! what was deleted here stays deleted.
//!
//! The password of the other server lives in one root-only file under `/run` for as long as the run
//! takes: never in an argument, in the environment, in a log or in the job.

use std::collections::BTreeMap;
use std::io::Write as _;
use std::os::unix::fs::OpenOptionsExt;
use std::path::PathBuf;
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use xpanel_core::validation::{is_public, networks_not_public};
use xpanel_core::{ErrorCode, Result, XpanelError};
use xpanel_os::mail::SHARED_PREFIX;
use xpanel_os::mail_policy::is_host;
use xpanel_os::types::DovecotSyntax;

use crate::executor::{CommandResult, LinuxHostExecutor};
use crate::host_call::{invalid, refused};
use crate::job_progress::{self, JobSpec};
use crate::mail_messages::DOVEADM;
use crate::mail_ops::{ResolvedMailbox, resolve_mailbox_context};
use crate::ports::DurableJobRecord;
use crate::routes::AgentAppState;
use crate::systemd_run::SYSTEMD_RUN;

const KIND: &str = "mail.pull";
const STEPS: &[&str] = &["check", "messages"];
/// A look at the other server; a person waits for it.
const LOOK_MS: u64 = 60_000;
/// The longest a run takes. What came until then stays, and the next run goes on from there.
const RUN_MS: u64 = 12 * 3600 * 1000;
const MAX_OUTPUT: usize = 1024 * 1024;
const MAX_FOLDERS: usize = 2000;
/// A run that brought nothing for this long ends, so that a server that only holds the line keeps
/// no place. Dovecot may compare a large mailbox for a while before the first new message.
const STALLED: Duration = Duration::from_secs(3600);
/// Imports that work at one time on the whole server; the others wait. An account has one.
static WAYS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(4);
/// Held from the look at what runs until the new run is known.
static STARTING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// The mailbox elsewhere, as it was asked for.
#[derive(Clone)]
struct Source {
    host: String,
    port: u16,
    user: String,
    password: String,
}

impl Source {
    fn read(body: &Value) -> Result<Self> {
        let text = |field: &str, reason: &str, message: &str, max: usize| {
            let value = body[field].as_str().unwrap_or_default();
            let fits = !value.is_empty() && value.len() <= max;
            (fits && !value.chars().any(char::is_control))
                .then(|| value.to_owned())
                .ok_or_else(|| invalid(reason, message))
        };
        let host = body["host"].as_str().unwrap_or_default().trim();
        let host = host.trim_end_matches('.').to_ascii_lowercase();
        if !is_host(&host) || host.parse::<std::net::IpAddr>().is_ok() {
            return Err(invalid(
                "host",
                "the name of the other mail server is required",
            ));
        }
        let port = match body["port"].as_u64() {
            None | Some(993) => 993,
            Some(143) => 143,
            Some(_) => return Err(invalid("port", "the port must be 993 or 143")),
        };
        let user = text(
            "user",
            "user",
            "the user name at the other server is required",
            320,
        )?;
        let password = text(
            "password",
            "password",
            "the password at the other server is required",
            1024,
        )?;
        Ok(Self {
            host,
            port,
            user,
            password,
        })
    }

    /// The server is one of the outside: nobody reaches the inside of this network by a name.
    /// Dovecot resolves the name again; what it finds then is held to the same rule by its unit.
    async fn reachable(&self) -> Result<()> {
        let found: Vec<_> = tokio::net::lookup_host((self.host.as_str(), self.port))
            .await
            .map(|all| all.map(|a| a.ip()).collect())
            .unwrap_or_default();
        if found.is_empty() {
            return Err(unreached("name", NO_NAME));
        }
        if found.iter().any(|ip| !is_public(*ip)) {
            return Err(refused(
                ErrorCode::PreconditionFailed,
                "not_public",
                "the address of the other server is not a public one",
            ));
        }
        Ok(())
    }

    /// Dovecot's own settings with this source; `prefix` is the folder the others lie under there.
    fn settings(&self, dovecot: &Dovecot, prefix: Option<&str>) -> String {
        let named = dovecot.syntax == DovecotSyntax::Named;
        // Dovecot 2.3 reads `%` in the user, and only there, as the start of a variable.
        let user = if named {
            self.user.clone()
        } else {
            self.user.replace('%', "%%")
        };
        let quoted = |text: &str| {
            let text = text.replace('\\', "\\\\").replace('"', "\\\"");
            // Dovecot 2.4 reads `%{` in every setting as the start of a variable.
            let text = if named {
                text.replace("%{", "%%{")
            } else {
                text
            };
            format!("\"{text}\"")
        };
        let mut lines = dovecot.versions.clone();
        lines.push(format!("!include {}", dovecot.main));
        lines.extend([
            format!("imapc_host = {}", self.host),
            format!("imapc_port = {}", self.port),
            format!("imapc_user = {}", quoted(&user)),
            format!("imapc_password = {}", quoted(&self.password)),
            // Never without encryption, never with a certificate that is not trusted for the name.
            format!(
                "imapc_ssl = {}",
                if self.port == 993 {
                    "imaps"
                } else {
                    "starttls"
                }
            ),
            format!("ssl_client_ca_file = {}", dovecot.authorities),
            "mail_prefetch_count = 20".to_owned(),
            // One line of an answer is kept whole in memory; without this it has no end.
            "imapc_max_line_length = 16M".to_owned(),
        ]);
        if !named {
            lines.push("imapc_ssl_verify = yes".to_owned());
            lines.push("imapc_features = rfc822.size fetch-headers".to_owned());
        }
        lines.extend(prefix.map(|p| format!("imapc_list_prefix = {}", quoted(p))));
        lines.iter().map(|line| format!("{line}\n")).collect()
    }
}

/// What a run needs to know of the Dovecot of this server.
struct Dovecot {
    syntax: DovecotSyntax,
    main: String,
    /// The lines Dovecot 2.4 wants before any other.
    versions: Vec<String>,
    authorities: &'static str,
}

impl Dovecot {
    fn of(state: &AgentAppState) -> Result<Self> {
        let os = crate::host_packages::profile(state)?;
        let main = format!("{}/dovecot.conf", os.paths.dovecot_dir);
        let text = std::fs::read_to_string(&main).unwrap_or_default();
        if text.is_empty() || !std::path::Path::new(DOVEADM).is_file() {
            return Err(refused(
                ErrorCode::EngineUnavailable,
                "dovecot_unavailable",
                "Dovecot's doveadm is not installed on this server",
            ));
        }
        let version = |line: &&str| {
            let key = line.split('=').next().unwrap_or_default().trim();
            ["dovecot_config_version", "dovecot_storage_version"].contains(&key)
        };
        Ok(Self {
            syntax: os.dovecot_syntax(),
            versions: text.lines().filter(version).map(str::to_owned).collect(),
            main,
            authorities: os.trusted_authorities(),
        })
    }
}

/// The settings file of one run; it goes when the run does.
struct Settings(PathBuf);

impl Settings {
    fn write(text: &str) -> Result<Self> {
        let path = PathBuf::from(format!(
            "/run/xpanel-mail-pull-{}.conf",
            uuid::Uuid::new_v4()
        ));
        let made = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path);
        let settings = Self(path);
        made.and_then(|mut file| file.write_all(text.as_bytes()))
            .map_err(|e| XpanelError::new(ErrorCode::ServiceUnavailable, e.to_string()))?;
        Ok(settings)
    }

    /// `doveadm` with these settings, in a scope of its own: another server decides how much it
    /// reads, and it may connect only to addresses outside. It reaches Dovecot here, which also
    /// looks up the name, through local sockets. A scope runs it as the agent's own child, so it
    /// ends with the run. A crash of it leaves no image of its memory behind, which would hold
    /// the password.
    fn argv(&self, args: &[impl AsRef<str>]) -> Vec<String> {
        let mut argv = [
            SYSTEMD_RUN,
            "--quiet",
            "--scope",
            "--collect",
            "--property=BindsTo=xpanel-agent.service",
            "--property=MemoryMax=512M",
            "--property=TasksMax=16",
        ]
        .map(str::to_owned)
        .to_vec();
        // One network each: the systemd-run of Enterprise Linux 8 reads no list of them.
        argv.extend(networks_not_public().map(|n| format!("--property=IPAddressDeny={n}")));
        argv.extend(["--", "/usr/bin/prlimit", "--core=1", DOVEADM, "-c"].map(str::to_owned));
        argv.push(self.0.display().to_string());
        argv.extend(args.iter().map(|a| a.as_ref().to_owned()));
        argv
    }
}

impl Drop for Settings {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// Removes the settings of runs that a crash of the agent cut: each holds a password.
pub fn forget_cut_runs() {
    for entry in std::fs::read_dir("/run").into_iter().flatten().flatten() {
        let name = entry.file_name();
        if name.to_string_lossy().starts_with("xpanel-mail-pull-") {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

const NO_NAME: &str = "no server answers to this name";

fn unreached(reason: &str, message: &str) -> XpanelError {
    refused(ErrorCode::PreconditionFailed, reason, message)
}

/// What stopped `doveadm`, in words that help. What the other server said is never passed on.
fn stopped_by(said: &CommandResult) -> XpanelError {
    let text = &said.stderr;
    let has = |words: &[&str]| words.iter().any(|w| text.contains(w));
    if said.code == 77 || has(&["Authentication failed", "AUTHENTICATIONFAILED"]) {
        return unreached(
            "sign_in",
            "the other server refused the user name or the password",
        );
    }
    if has(&["certificate", "SSL_connect", "handshake"]) {
        return unreached(
            "certificate",
            "the other server shows no trusted certificate for this name; use the name its certificate is made for",
        );
    }
    if has(&["dns_lookup", "Name or service"]) {
        return unreached("name", NO_NAME);
    }
    if has(&["connect(", "timed out", "Timeout"]) {
        return unreached(
            "connection",
            "the other server does not answer on this port",
        );
    }
    if has(&["Quota exceeded", "quota"]) {
        return unreached(
            "full",
            "the mailbox here is full; give it more space and run the import again",
        );
    }
    interrupted()
}

fn interrupted() -> XpanelError {
    unreached(
        "interrupted",
        "the other server ended the import early; what came is kept, run it again to go on",
    )
}

/// The folders of `doveadm -f json mailbox status` with their messages.
fn folders(out: &str) -> Result<Vec<(String, u64)>> {
    let rows: Vec<Value> = serde_json::from_str(out).map_err(|_| {
        XpanelError::new(
            ErrorCode::ServiceUnavailable,
            "the folders could not be read",
        )
    })?;
    let row = |row: &Value| {
        let messages = &row["messages"];
        let count = messages
            .as_u64()
            .or_else(|| messages.as_str()?.parse().ok())?;
        Some((row["mailbox"].as_str()?.to_owned(), count))
    };
    let mut all: Vec<_> = rows.iter().filter_map(row).take(MAX_FOLDERS).collect();
    all.sort();
    Ok(all)
}

/// Some servers keep every folder below INBOX. Here they lie beside it, so `INBOX.Sent` there is
/// `Sent` here: then the prefix goes, and the names are answered without it.
fn without_prefix(all: Vec<(String, u64)>) -> (Option<&'static str>, Vec<(String, u64)>) {
    let below = |name: &str| name.strip_prefix("INBOX.").map(str::to_owned);
    let others = || {
        all.iter()
            .filter(|(name, _)| !name.eq_ignore_ascii_case("INBOX"))
    };
    if others().next().is_none() || others().any(|(name, _)| below(name).is_none()) {
        return (None, all);
    }
    let shown = all
        .into_iter()
        .map(|(name, n)| (below(&name).unwrap_or(name), n));
    (Some("INBOX"), shown.collect())
}

/// Whether a folder has a name that here belongs to the folders others share with a mailbox:
/// brought in, it would be written into their mail.
fn is_shared(name: &str) -> bool {
    format!("{name}.").starts_with(SHARED_PREFIX)
}

/// The looks of the last ten minutes. Nobody may try passwords of others from this server.
static LOOKS: Mutex<BTreeMap<String, Vec<Instant>>> = Mutex::new(BTreeMap::new());
const LOOKS_AT_MOST: usize = 10;

fn may_look(mailbox: &str) -> Result<()> {
    let mut looks = LOOKS.lock().unwrap_or_else(PoisonError::into_inner);
    let recent = |at: &Instant| at.elapsed() < Duration::from_secs(600);
    looks.retain(|_, all| {
        all.retain(recent);
        !all.is_empty()
    });
    let mine = looks.entry(mailbox.to_owned()).or_default();
    if mine.len() >= LOOKS_AT_MOST {
        return Err(refused(
            ErrorCode::LimitExceeded,
            "too_many",
            "too many tries within ten minutes; wait a little",
        ));
    }
    mine.push(Instant::now());
    Ok(())
}

/// What lies in the other mailbox.
struct Look {
    prefix: Option<&'static str>,
    folders: Vec<(String, u64)>,
}

async fn look(source: &Source, dovecot: &Dovecot, mailbox: &str) -> Result<Look> {
    source.reachable().await?;
    let settings = Settings::write(&source.settings(dovecot, None))?;
    let there = match dovecot.syntax {
        DovecotSyntax::Named => "mail_driver=imapc",
        DovecotSyntax::Unnamed => "mail_location=imapc:",
    };
    let args = [
        "-f", "json", "-o", there, "mailbox", "status", "-u", mailbox, "messages", "*",
    ];
    let done = LinuxHostExecutor::with_limits(LOOK_MS, MAX_OUTPUT)
        .run_command(&settings.argv(&args))
        .await?;
    if !done.ok {
        return Err(stopped_by(&done));
    }
    let (prefix, mut folders) = without_prefix(folders(&done.stdout)?);
    folders.retain(|(name, _)| !is_shared(name));
    Ok(Look { prefix, folders })
}

/// The arguments that bring the mail in, without the folders of others and those left out.
fn sync_args(mailbox: &str, exclude: &[String]) -> Vec<String> {
    let shared = [
        SHARED_PREFIX.trim_end_matches('.').to_owned(),
        format!("{SHARED_PREFIX}*"),
    ];
    // Newer systemd-run reads `$` in an argument as the start of a variable; `?` matches it here.
    let named = exclude.iter().map(|name| name.replace('$', "?"));
    let mut args = ["sync", "-1", "-R"].map(str::to_owned).to_vec();
    let masks = shared.into_iter().chain(named);
    args.extend(masks.flat_map(|mask| ["-x".to_owned(), mask]));
    args.extend(["-u", mailbox, "imapc:"].map(str::to_owned));
    args
}

/// The folders asked to stay out, each one there is.
fn left_out(body: &Value) -> Result<Vec<String>> {
    let names = body["exclude"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    let name = |v: &Value| {
        let name = v.as_str().filter(|n| (1..=1024).contains(&n.len()))?;
        (!name.chars().any(char::is_control)).then(|| name.to_owned())
    };
    let read: Option<Vec<_>> = names.iter().take(MAX_FOLDERS).map(name).collect();
    read.ok_or_else(|| {
        invalid(
            "exclude",
            "the folders to leave out must be a list of names",
        )
    })
}

/// The messages here of the wanted folders, as far as they can have come from there.
async fn arrived(executor: &LinuxHostExecutor, mailbox: &str, wanted: &[(String, u64)]) -> u64 {
    let args = [
        DOVEADM, "-f", "json", "mailbox", "status", "-u", mailbox, "messages", "*",
    ];
    let done = executor.run_command(&args.map(str::to_owned)).await;
    let here = done.ok().filter(|d| d.ok);
    let here = here
        .and_then(|d| folders(&d.stdout).ok())
        .unwrap_or_default();
    let count = |name: &str| here.iter().find(|(n, _)| n == name).map_or(0, |(_, n)| *n);
    wanted.iter().map(|(name, n)| count(name).min(*n)).sum()
}

async fn all_here(executor: &LinuxHostExecutor, mailbox: &str) -> Result<u64> {
    let args = [
        DOVEADM, "-f", "json", "mailbox", "status", "-u", mailbox, "messages", "*",
    ];
    let done = executor.run_command(&args.map(str::to_owned)).await?;
    Ok(folders(&done.stdout)?.iter().map(|(_, n)| n).sum())
}

/// The run itself, as the current job.
async fn pull(
    source: Source,
    dovecot: Dovecot,
    mailbox: String,
    exclude: Vec<String>,
) -> Result<Value> {
    let waits = WAYS.acquire();
    let _way = tokio::select! {
        way = waits => way.ok(),
        () = job_progress::stop_asked() => return Ok(json!({ "messages": 0 })),
    };
    let found = look(&source, &dovecot, &mailbox).await?;
    let mut wanted = found.folders;
    wanted.retain(|(name, _)| !exclude.contains(name));
    let total: u64 = wanted.iter().map(|(_, n)| n).sum();
    job_progress::phase("messages");
    let here = LinuxHostExecutor::with_limits(LOOK_MS, MAX_OUTPUT);
    let before = all_here(&here, &mailbox).await?;
    let settings = Settings::write(&source.settings(&dovecot, found.prefix))?;
    let argv = settings.argv(&sync_args(&mailbox, &exclude));
    let runner = LinuxHostExecutor::with_limits(RUN_MS, 64 * 1024);
    let mut run = std::pin::pin!(runner.run_command(&argv));
    let mut moved = (0, Instant::now());
    let done = loop {
        tokio::select! {
            done = &mut run => break Some(done?),
            () = job_progress::stop_asked() => break None,
            () = tokio::time::sleep(Duration::from_secs(3)) => {
                let now = arrived(&here, &mailbox, &wanted).await;
                job_progress::units(now, Some(total), "messages");
                if now != moved.0 {
                    moved = (now, Instant::now());
                } else if moved.1.elapsed() > STALLED {
                    return Err(interrupted());
                }
            }
        }
    };
    if let Some(done) = done.filter(|d| !d.ok) {
        return Err(stopped_by(&done));
    }
    let after = all_here(&here, &mailbox).await?;
    job_progress::units(
        arrived(&here, &mailbox, &wanted).await,
        Some(total),
        "messages",
    );
    Ok(json!({ "messages": after.saturating_sub(before), "folders": wanted.len(), "there": total }))
}

fn summary(mailbox: &str) -> String {
    format!("Bring outside mail into {mailbox}")
}

/// A run as its mailbox sees it.
fn shown(job: &DurableJobRecord) -> Value {
    json!({
        "id": job.id, "status": job.status, "startedAt": job.created_at,
        "finishedAt": (job.status != "running" && job.status != "queued").then_some(&job.updated_at),
        "meter": job.detail["meter"], "messages": job.detail["result"]["messages"],
        "error": job.error, "reason": job.detail["failure"]["detail"]["reason"],
    })
}

fn running(job: &DurableJobRecord) -> bool {
    ["queued", "running"].contains(&job.status.as_str())
}

async fn latest(state: &AgentAppState, ctx: &ResolvedMailbox) -> Result<Option<DurableJobRecord>> {
    let wanted = summary(&ctx.email);
    let mut jobs = state.db.list_durable_jobs(Some(KIND), None, 500).await?;
    jobs.retain(|job| {
        job.account_id.as_ref() == Some(&ctx.account.account.id)
            && job.summary.as_ref() == Some(&wanted)
    });
    Ok(jobs
        .into_iter()
        .max_by(|a, b| a.created_at.cmp(&b.created_at)))
}

/// `webmail.pull.status`, `.check`, `.start` and `.stop` of one mailbox.
pub async fn handle(state: &AgentAppState, op: &str, payload: &Value) -> Result<Value> {
    let ctx = resolve_mailbox_context(&state.store, payload, None, None)?;
    let body = &payload["body"];
    match op {
        "webmail.pull.check" => {
            may_look(&ctx.email)?;
            let found = look(&Source::read(body)?, &Dovecot::of(state)?, &ctx.email).await?;
            let folders = found.folders.iter();
            let folders: Vec<Value> = folders
                .map(|(name, messages)| json!({ "folder": name, "messages": messages }))
                .collect();
            Ok(json!({ "folders": folders }))
        }
        "webmail.pull.start" => {
            let (source, exclude) = (Source::read(body)?, left_out(body)?);
            let dovecot = Dovecot::of(state)?;
            may_look(&ctx.email)?;
            source.reachable().await?;
            let _starting = STARTING.lock().await;
            let jobs = state.db.list_durable_jobs(Some(KIND), None, 500).await?;
            let own = Some(&ctx.account.account.id);
            if jobs
                .iter()
                .any(|job| job.account_id.as_ref() == own && running(job))
            {
                return Err(refused(
                    ErrorCode::Conflict,
                    "running",
                    "an import into a mailbox of this account is still running",
                ));
            }
            let spec = JobSpec {
                kind: KIND,
                account_id: Some(ctx.account.account.id.clone()),
                actor: payload["actor"].as_str().unwrap_or(&ctx.email).to_owned(),
                summary: summary(&ctx.email),
                steps: STEPS,
                cancellable: true,
            };
            let work = pull(source, dovecot, ctx.email.clone(), exclude);
            let job = state.backups.tracked().start(spec, work).await?;
            Ok(json!({ "job": shown(&job) }))
        }
        "webmail.pull.stop" => {
            let job = latest(state, &ctx).await?.filter(running);
            if let Some(job) = &job {
                state.backups.tracked().cancel(&job.id).transpose()?;
            }
            Ok(json!({ "job": job.as_ref().map(shown) }))
        }
        _ => Ok(json!({ "job": latest(state, &ctx).await?.as_ref().map(shown) })),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn source(password: &str) -> Source {
        let body =
            json!({ "host": "Mail.Example.test.", "user": "a@b.test", "password": password });
        Source::read(&body).unwrap()
    }

    fn dovecot(syntax: DovecotSyntax) -> Dovecot {
        Dovecot {
            syntax,
            main: "/etc/dovecot/dovecot.conf".to_owned(),
            versions: vec!["dovecot_config_version = 2.4.0".to_owned()],
            authorities: "/etc/ssl/certs/ca-certificates.crt",
        }
    }

    #[test]
    fn a_source_is_a_named_server_with_encryption() {
        for body in [
            json!({ "host": "127.0.0.1", "user": "a", "password": "b" }),
            json!({ "host": "localhost", "user": "a", "password": "b" }),
            json!({ "host": "a.test", "port": 25, "user": "a", "password": "b" }),
            json!({ "host": "a.test", "user": "", "password": "b" }),
            json!({ "host": "a.test", "user": "a", "password": "b\nimapc_ssl = no" }),
        ] {
            assert!(Source::read(&body).is_err(), "{body}");
        }
        let made = source("pw").settings(&dovecot(DovecotSyntax::Named), Some("INBOX"));
        assert!(made.starts_with(
            "dovecot_config_version = 2.4.0\n!include /etc/dovecot/dovecot.conf\nimapc_host = mail.example.test\nimapc_port = 993\n"
        ));
        assert!(
            made.contains("imapc_ssl = imaps\n")
                && made.contains("imapc_list_prefix = \"INBOX\"\n")
        );
        assert!(!made.contains("imapc_ssl_verify"));
        assert!(made.contains("imapc_max_line_length = 16M\n"));
        let old = source("pw").settings(&dovecot(DovecotSyntax::Unnamed), None);
        assert!(old.contains("imapc_ssl_verify = yes\n") && !old.contains("imapc_list_prefix"));
    }

    #[test]
    fn a_password_reaches_dovecot_as_it_is() {
        let hard = r#"<a"b\c %{user} %u $HOME #x"#;
        let line = |syntax| {
            let made = source(hard).settings(&dovecot(syntax), None);
            made.lines()
                .find(|l| l.starts_with("imapc_password"))
                .unwrap()
                .to_owned()
        };
        assert_eq!(
            line(DovecotSyntax::Unnamed),
            r#"imapc_password = "<a\"b\\c %{user} %u $HOME #x""#
        );
        // The user name is another matter: 2.3 expands it, 2.4 only knows the form with braces.
        let user = |syntax| {
            let body = json!({ "host": "a.test", "user": "a%b.test", "password": "x" });
            let made = Source::read(&body)
                .unwrap()
                .settings(&dovecot(syntax), None);
            let line = made.lines().find(|l| l.starts_with("imapc_user"));
            line.unwrap().to_owned()
        };
        assert_eq!(user(DovecotSyntax::Unnamed), r#"imapc_user = "a%%b.test""#);
        assert_eq!(user(DovecotSyntax::Named), r#"imapc_user = "a%b.test""#);
        assert_eq!(
            line(DovecotSyntax::Named),
            r#"imapc_password = "<a\"b\\c %%{user} %u $HOME #x""#
        );
    }

    #[test]
    fn folders_below_the_inbox_lie_beside_it_here() {
        let of = |names: &[&str]| {
            let all = names.iter().map(|n| ((*n).to_owned(), 1)).collect();
            let (prefix, all) = without_prefix(all);
            (prefix, all.into_iter().map(|(n, _)| n).collect::<Vec<_>>())
        };
        assert_eq!(
            of(&["INBOX", "INBOX.Sent", "INBOX.Work.Old"]),
            (
                Some("INBOX"),
                vec!["INBOX".into(), "Sent".into(), "Work.Old".into()]
            )
        );
        assert_eq!(of(&["INBOX", "INBOX.a", "Sent"]).0, None);
        assert_eq!(of(&["INBOX"]).0, None);
        let rows = r#"[{"mailbox":"Sent","messages":"3"},{"mailbox":"INBOX","messages":"12"}]"#;
        assert_eq!(
            folders(rows).unwrap(),
            [("INBOX".to_owned(), 12), ("Sent".to_owned(), 3)]
        );
    }

    #[test]
    fn an_import_never_writes_into_the_folders_others_share() {
        for shared in ["Shared", "Shared.omar", "Shared.omar.Orders"] {
            assert!(is_shared(shared), "{shared}");
        }
        for own in ["Shared2", "shared", "Work.Shared"] {
            assert!(!is_shared(own), "{own}");
        }
        assert_eq!(
            sync_args("a@b.test", &["Old $".to_owned()]).join(" "),
            "sync -1 -R -x Shared -x Shared.* -x Old ? -u a@b.test imapc:"
        );
    }

    #[test]
    fn doveadm_runs_bounded_and_reaches_no_address_inside() {
        let argv = Settings(PathBuf::from("/nonexistent/pull.conf")).argv(&["sync"]);
        let run = argv.iter().position(|a| a == "--").unwrap();
        assert_eq!(argv[0], SYSTEMD_RUN);
        for option in [
            "--scope",
            "--property=BindsTo=xpanel-agent.service",
            "--property=MemoryMax=512M",
            "--property=TasksMax=16",
        ] {
            assert!(argv[..run].iter().any(|a| a == option), "{option}");
        }
        for network in ["127.0.0.0/8", "10.0.0.0/8", "169.254.0.0/16", "fc00::/7"] {
            let denied = format!("--property=IPAddressDeny={network}");
            assert!(argv[..run].contains(&denied), "{network}");
        }
        assert_eq!(
            argv[run + 1..],
            [
                "/usr/bin/prlimit",
                "--core=1",
                DOVEADM,
                "-c",
                "/nonexistent/pull.conf",
                "sync"
            ]
        );
    }

    #[test]
    fn nobody_tries_passwords_from_here() {
        let tries = (0..LOOKS_AT_MOST).map(|_| may_look("tries@a.test"));
        assert!(tries.into_iter().all(|t| t.is_ok()));
        assert!(may_look("tries@a.test").is_err());
        assert!(may_look("other@a.test").is_ok());
    }

    #[test]
    fn a_failure_is_named_and_never_quotes_the_other_server() {
        let reason = |code: i32, stderr: &str| {
            let said = CommandResult {
                ok: false,
                code,
                stdout: String::new(),
                stderr: stderr.to_owned(),
            };
            let error = stopped_by(&said);
            assert!(!error.message.contains("secret"));
            error.detail["reason"].as_str().unwrap().to_owned()
        };
        assert_eq!(reason(77, "secret"), "sign_in");
        assert_eq!(
            reason(134, "imapc(a:993): Authentication failed: secret"),
            "sign_in"
        );
        assert_eq!(
            reason(
                75,
                "Received invalid SSL certificate: unable to get local issuer certificate"
            ),
            "certificate"
        );
        assert_eq!(
            reason(75, "dns_lookup(a.test) failed: Name or service not known"),
            "name"
        );
        assert_eq!(
            reason(75, "connect(192.0.2.1, 993) failed: Connection refused"),
            "connection"
        );
        assert_eq!(
            reason(75, "Quota exceeded (mailbox for user is full)"),
            "full"
        );
        assert_eq!(reason(75, "disconnected"), "interrupted");
    }
}
