//! The release channel. Once a night, at a minute of its own, the agent reads one static file that
//! names the published releases, checks its signature with the release keys, and keeps it. The
//! request carries nothing about this server. A release of that index is fetched as one host job
//! that ends with the release extracted under `/opt/xpanel/releases`, where an upgrade starts.
//!
//! An index that is not signed, or older than the last accepted one, changes nothing: the accepted
//! one stays, and the page shows why the last check failed and when the shown index was issued.

use std::collections::BTreeMap;
use std::fs::{self, DirBuilder, OpenOptions};
use std::io::ErrorKind;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, chown};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;
use tokio::sync::Mutex;
use xpanel_core::{AuditOutcome, ErrorCode, Result, StoredMessage, XpanelError, msgid};
use xpanel_db::NewAuditEntry;
use xpanel_lifecycle::release::MAX_COMPRESSED_BYTES;
use xpanel_lifecycle::release_index::{IndexedRelease, ReleaseIndex, SIGNING_DOMAIN, parse};
use xpanel_state::update_policy::version;

use crate::error::{xpanel_err, xpanel_err_detail};
use crate::host_jobs::{JobPlan, JobStep};
use crate::lifecycle_client::MIN_UPGRADE_FREE_BYTES;
use crate::routes::AgentAppState;
use crate::schedulers::iso;
use crate::site_software::{
    CatalogPaths, RELEASE_KEYS, read_floor_at, read_trust, verified_payload, write_atomic,
};
use crate::state_store::{atomic_write_json, read_json_if_exists};

const INDEX_URL: &str = "https://xpanel.atyaf.co/releases/index.json";
const INDEX_MAX_BYTES: u64 = 1024 * 1024;
const PAYLOAD_MAX_BYTES: usize = 512 * 1024;
const CHECK_SECS: u32 = 25;
pub const JOB_KIND: &str = "panel.release.fetch";
const DOWNLOAD_SECS: u64 = 1800;
const RELEASES: &str = "/opt/xpanel/releases";
const STAGING: &str = "/opt/xpanel/staging";
const CTL: &str = "/opt/xpanel/current/rust/bin/xpanel-ctl";
const HMAC_KEY: &str = "/etc/xpanel/release-hmac.key";

/// One check or one new fetch at a time.
static TURN: Mutex<()> = Mutex::const_new(());

/// Why an index was not taken.
type Refusal = &'static str;
const UNREACHABLE: Refusal = "index_unreachable";
const NOT_PUBLISHED: Refusal = "index_not_published";
const KEYS_UNAVAILABLE: Refusal = "release_keys_unavailable";
const UNTRUSTED: Refusal = "index_signer_untrusted";
const INVALID: Refusal = "index_invalid";
const OLDER: Refusal = "index_older";
const NOT_STORED: Refusal = "index_not_stored";

/// What the last check did and when the next one is due.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct LastCheck {
    checked_at: Option<String>,
    /// Why the last check took no index.
    reason: Option<String>,
    next_check_at: Option<String>,
}

fn envelope(paths: &CatalogPaths) -> PathBuf {
    paths.dir.join("releases.signed.json")
}

fn floor(paths: &CatalogPaths) -> PathBuf {
    paths.dir.join("releases.sequence")
}

fn last_check(paths: &CatalogPaths) -> PathBuf {
    paths.dir.join("releases.check.json")
}

fn verify(paths: &CatalogPaths, text: &str) -> std::result::Result<ReleaseIndex, Refusal> {
    let payload = verified_payload(
        text,
        &read_trust(&paths.keys),
        SIGNING_DOMAIN,
        PAYLOAD_MAX_BYTES,
        "the release index signer is not trusted",
        || xpanel_err(ErrorCode::Validation, "the release index is malformed"),
    )
    .map_err(|e| match e.code {
        ErrorCode::PreconditionFailed => KEYS_UNAVAILABLE,
        ErrorCode::Forbidden => UNTRUSTED,
        _ => INVALID,
    })?
    .1;
    let index = parse(&payload).map_err(|_| INVALID)?;
    match read_floor_at(&floor(paths)) {
        Ok(floor) if index.sequence >= floor => Ok(index),
        Ok(_) => Err(OLDER),
        Err(_) => Err(NOT_STORED),
    }
}

/// Verifies a new index, stores it, then raises the floor: a failed write keeps the stored index
/// readable.
fn accept(paths: &CatalogPaths, text: &str) -> std::result::Result<ReleaseIndex, Refusal> {
    let index = verify(paths, text)?;
    write_atomic(&envelope(paths), text.as_bytes())
        .and_then(|()| write_atomic(&floor(paths), format!("{}\n", index.sequence).as_bytes()))
        .map_err(|_| NOT_STORED)?;
    Ok(index)
}

/// The accepted index, verified again; `None` before the first one.
fn stored(paths: &CatalogPaths) -> std::result::Result<Option<ReleaseIndex>, Refusal> {
    match fs::read_to_string(envelope(paths)) {
        Ok(text) => verify(paths, &text).map(Some),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(_) => Err(NOT_STORED),
    }
}

/// The published releases newer than `current`, newest first.
pub fn offered(paths: &CatalogPaths, current: &str) -> Vec<IndexedRelease> {
    let index = stored(paths).ok().flatten();
    newer(index, current)
}

fn newer(index: Option<ReleaseIndex>, current: &str) -> Vec<IndexedRelease> {
    let mut releases = index.map(|i| i.releases).unwrap_or_default();
    releases.retain(|r| version(r.version()) > version(current));
    releases
}

/// The `channel` of `GET /host/upgrade`.
pub fn view(paths: &CatalogPaths, current: &str, staged: &[String]) -> Value {
    let last: LastCheck = read_json_if_exists(&last_check(paths))
        .ok()
        .flatten()
        .unwrap_or_default();
    let (index, unread) = match stored(paths) {
        Ok(index) => (index, None),
        Err(reason) => (None, Some(reason.to_owned())),
    };
    let state = match (&index, &last.checked_at) {
        (Some(_), _) => "read",
        (None, None) if unread.is_none() => "not_checked",
        _ => "unavailable",
    };
    json!({
        "state": state,
        "reason": last.reason.or(unread),
        "checkedAt": last.checked_at,
        "nextCheckAt": last.next_check_at,
        "sequence": index.as_ref().map(|i| i.sequence),
        "issuedAt": index.as_ref().map(|i| i.issued_at.clone()),
        "releases": newer(index, current)
            .iter()
            .map(|r| json!({
                "version": r.version(),
                "date": r.date,
                "security": r.security,
                "staged": staged.iter().any(|v| v == r.version()),
            }))
            .collect::<Vec<_>>(),
    })
}

fn view_of(st: &AgentAppState) -> Value {
    view(
        &CatalogPaths::default(),
        &st.lifecycle.current_version,
        &st.lifecycle.staged_releases(),
    )
}

async fn audit(
    st: &AgentAppState,
    actor: &str,
    action: &str,
    target: &str,
    detail: Value,
    outcome: AuditOutcome,
) {
    let detail: BTreeMap<String, Value> = serde_json::from_value(detail).unwrap_or_default();
    let entry = NewAuditEntry {
        actor: actor.to_owned(),
        action: action.to_owned(),
        target: target.to_owned(),
        detail,
        outcome,
        principal_id: None,
        ip: None,
    };
    if let Err(e) = st.db.append_audit(entry).await {
        tracing::warn!(action, error = %e.message, "an audit entry was not written");
    }
}

async fn download(st: &AgentAppState) -> std::result::Result<String, Refusal> {
    match crate::alerts::https_get_bounded(&st.executor, INDEX_URL, CHECK_SECS, INDEX_MAX_BYTES)
        .await
    {
        Ok((200, body)) => Ok(body),
        Ok((404, _)) => Err(NOT_PUBLISHED),
        _ => Err(UNREACHABLE),
    }
}

/// Reads the published index now. A refusal is part of the answer, not an error.
async fn check_now(st: &AgentAppState, actor: &str, next: String) -> Result<Option<Refusal>> {
    let paths = CatalogPaths::default();
    let before = stored(&paths).ok().flatten().map(|i| i.sequence);
    let taken = match download(st).await {
        Ok(text) => accept(&paths, &text),
        Err(reason) => Err(reason),
    };
    let told = async |target: &str, detail, outcome| {
        audit(st, actor, "panel.release.index", target, detail, outcome).await;
    };
    match &taken {
        Ok(index) if before != Some(index.sequence) => {
            let detail = json!({ "sequence": index.sequence, "issuedAt": index.issued_at });
            told("accepted", detail, AuditOutcome::Ok).await;
        }
        Err(reason) if [UNTRUSTED, INVALID, OLDER].contains(reason) => {
            told("refused", json!({ "reason": reason }), AuditOutcome::Denied).await;
        }
        _ => {}
    }
    let reason = taken.err();
    let last = LastCheck {
        checked_at: Some(iso(OffsetDateTime::now_utc())),
        reason: reason.map(str::to_owned),
        next_check_at: Some(next),
    };
    fs::create_dir_all(&paths.dir)
        .map_err(|e| xpanel_err(ErrorCode::ServiceUnavailable, e.to_string()))?;
    atomic_write_json(&last_check(&paths), &last, 0o600)?;
    Ok(reason)
}

/// `POST /host/upgrade/check`.
pub async fn check(st: &AgentAppState, actor: &str) -> Result<Value> {
    let _turn = TURN.lock().await;
    let next = crate::nightly::next_moment(OffsetDateTime::now_utc());
    check_now(st, actor, next).await?;
    Ok(view_of(st))
}

/// Serves the nightly check once its minute has come; true when an index was accepted just now. A
/// server that never checked picks its minute first.
pub async fn nightly(st: &AgentAppState, actor: &str, now: OffsetDateTime) -> Result<bool> {
    let _turn = TURN.lock().await;
    let path = last_check(&CatalogPaths::default());
    let last: LastCheck = read_json_if_exists(&path)
        .ok()
        .flatten()
        .unwrap_or_default();
    let next = crate::nightly::next_moment(now);
    match due(&last, now) {
        Some(true) => Ok(check_now(st, actor, next).await?.is_none()),
        Some(false) => Ok(false),
        None => {
            let picked = LastCheck {
                next_check_at: Some(next),
                ..last
            };
            fs::create_dir_all(path.parent().unwrap_or(Path::new("/")))
                .map_err(|e| xpanel_err(ErrorCode::ServiceUnavailable, e.to_string()))?;
            atomic_write_json(&path, &picked, 0o600)?;
            Ok(false)
        }
    }
}

/// Whether the saved moment has come; `None` while none is saved, or when the clock went back past
/// the night it was saved for.
fn due(last: &LastCheck, now: OffsetDateTime) -> Option<bool> {
    let at = OffsetDateTime::parse(last.next_check_at.as_deref()?, &Rfc3339).ok()?;
    (at - now <= time::Duration::days(2)).then_some(at <= now)
}

fn refused(code: ErrorCode, reason: &str, message: &str) -> XpanelError {
    crate::host_call::refused(code, reason, message)
}

/// `POST /host/upgrade/fetch`: brings one release of the index to this server as a host job.
pub async fn fetch(st: &AgentAppState, target: &str, actor: &str) -> Result<Value> {
    let _turn = TURN.lock().await;
    let release = offered(&CatalogPaths::default(), &st.lifecycle.current_version)
        .into_iter()
        .find(|r| r.version() == target)
        .ok_or_else(|| {
            refused(
                ErrorCode::PreconditionFailed,
                "release_not_offered",
                msgid(
                    "the release index names no such newer release; check for new releases first",
                ),
            )
        })?;
    let version = release.version().to_owned();
    if st.lifecycle.staged_releases().contains(&version) {
        return Err(refused(
            ErrorCode::Conflict,
            "release_staged",
            msgid("this release is already on the server"),
        ));
    }
    for status in ["queued", "running"] {
        let jobs = st.db.list_durable_jobs(Some(JOB_KIND), Some(status), 1);
        if !jobs.await?.is_empty() {
            return Err(refused(
                ErrorCode::Conflict,
                "fetch_running",
                msgid("a release is already being fetched"),
            ));
        }
    }
    // The archive, the release beside it, and what the upgrade itself asks for.
    let required = MIN_UPGRADE_FREE_BYTES + 2 * release.manifest.bytes;
    let free = crate::disk_room::free_bytes(Path::new(RELEASES)).unwrap_or(0);
    if free < required {
        return Err(xpanel_err_detail(
            ErrorCode::PreconditionFailed,
            msgid("there is not enough free disk space to fetch this release"),
            &[
                ("reason", json!("disk_space")),
                ("freeBytes", json!(free)),
                ("requiredBytes", json!(required)),
                ("stateChanged", json!(false)),
            ],
        ));
    }
    let manifest = serde_json::to_vec(&release.manifest)
        .map_err(|e| xpanel_err(ErrorCode::ServiceUnavailable, e.to_string()))?;
    let folder = tokio::task::spawn_blocking(move || prepare(Path::new(STAGING), &manifest))
        .await
        .map_err(|e| xpanel_err(ErrorCode::ServiceUnavailable, e.to_string()))?
        .map_err(|e| {
            xpanel_err(
                ErrorCode::ServiceUnavailable,
                format!("the folder for the release could not be made: {e}"),
            )
        })?;
    let lifecycle = st.lifecycle.clone();
    let plan = JobPlan {
        kind: JOB_KIND.to_owned(),
        summary: StoredMessage::new("Fetch xPanel {version}", json!({ "version": version })),
        account_id: None,
        detail: json!({ "version": version, "security": release.security }),
        steps: steps(&release, &folder),
        on_failure: Vec::new(),
        verify: Some(Box::new({
            let version = version.clone();
            move || {
                Box::pin(async move {
                    if lifecycle.staged_releases().contains(&version) {
                        Ok(json!({ "version": version }))
                    } else {
                        Err(format!("{version} is not under {RELEASES}"))
                    }
                })
            }
        })),
    };
    let cleanup = Box::pin({
        let folder = folder.clone();
        async move {
            let _ = tokio::fs::remove_dir_all(folder).await;
        }
    });
    let job = match st.jobs.submit_then(plan, actor, Some(cleanup)).await {
        Ok(job) => job,
        Err(e) => {
            let _ = fs::remove_dir_all(&folder);
            return Err(e);
        }
    };
    audit(
        st,
        actor,
        JOB_KIND,
        &version,
        json!({ "jobId": job.id, "security": release.security, "sha256": release.manifest.sha256 }),
        AuditOutcome::Ok,
    )
    .await;
    Ok(json!({ "version": version, "job": { "id": job.id, "status": job.status } }))
}

/// A private folder under `staging` with the publisher manifest and the empty archive file, after
/// removing what a fetch cut by a restart left. Root's own group and closed modes throughout: the
/// release retention stops at a leftover that another group may write.
fn prepare(staging: &Path, manifest: &[u8]) -> std::io::Result<PathBuf> {
    let own = |path: &Path| {
        if nix::unistd::geteuid().is_root() {
            chown(path, Some(0), Some(0))?;
        }
        Ok::<_, std::io::Error>(())
    };
    if !staging.exists() {
        DirBuilder::new().mode(0o755).create(staging)?;
        own(staging)?;
    }
    for entry in fs::read_dir(staging)? {
        let entry = entry?;
        if entry.file_name().to_string_lossy().starts_with("fetch-") {
            fs::remove_dir_all(entry.path())?;
        }
    }
    let folder = staging.join(format!("fetch-{}", crate::host_call::new_id()));
    DirBuilder::new().mode(0o700).create(&folder)?;
    own(&folder)?;
    for (name, bytes) in [("manifest.json", manifest), ("archive.tar.gz", b"")] {
        let path = folder.join(name);
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)?;
        std::io::Write::write_all(&mut file, bytes)?;
        own(&path)?;
    }
    Ok(folder)
}

/// Downloads the archive, lets the installed release tool verify and extract it beside the
/// download, and moves the whole release into place, so a job that is cut leaves no part of one.
fn steps(release: &IndexedRelease, folder: &Path) -> Vec<JobStep> {
    let version = release.version();
    let at = |name: &str| folder.join(name).display().to_string();
    let argv = |words: &[&str]| words.iter().map(|w| (*w).to_owned()).collect::<Vec<_>>();
    let title = |text| StoredMessage::new(text, json!({ "version": version }));
    vec![
        JobStep::new(
            "download",
            title("Download xPanel {version}"),
            argv(&[
                "/usr/bin/curl",
                "-q",
                "--fail",
                "--silent",
                "--show-error",
                "--globoff",
                "--location",
                "--max-redirs",
                "5",
                "--proto",
                "=https",
                "--proto-redir",
                "=https",
                "--tlsv1.2",
                "--user-agent",
                "xPanel",
                "--connect-timeout",
                "20",
                "--speed-limit",
                "1024",
                "--speed-time",
                "60",
                "--retry",
                "3",
                "--max-filesize",
                &MAX_COMPRESSED_BYTES.to_string(),
                "--output",
                &at("archive.tar.gz"),
                &release.url,
            ]),
            DOWNLOAD_SECS,
        )
        .in_own_folder(),
        JobStep::new(
            "release",
            title("Check the signature of xPanel {version} and extract it"),
            argv(&[
                CTL,
                "release",
                "extract",
                "--archive",
                &at("archive.tar.gz"),
                "--manifest",
                &at("manifest.json"),
                "--sha256",
                &release.manifest.sha256,
                "--hmac-key-file",
                HMAC_KEY,
                "--keys-file",
                RELEASE_KEYS,
                "--dest",
                &at("release"),
            ]),
            600,
        )
        .in_own_folder(),
        JobStep::new(
            "place",
            title("Put xPanel {version} beside the running release"),
            argv(&[
                "/usr/bin/mv",
                "-T",
                &at("release"),
                &format!("{RELEASES}/{version}"),
            ]),
            60,
        ),
    ]
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::site_software::tests::{sandbox, signer};
    use ed25519_dalek::{Signer, SigningKey};
    use std::os::unix::fs::PermissionsExt;
    use time::macros::datetime;

    fn release(version: &str, security: bool) -> Value {
        json!({
            "date": "2027-01-05", "security": security,
            "url": format!("https://example.com/xpanel-release-{version}.tar.gz"),
            "manifest": { "version": version, "schemaVersion": 2, "sha256": "ab".repeat(32),
                "bytes": 1000, "keyId": "rel-1", "signature": "cd".repeat(64) },
        })
    }

    fn signed(key: &SigningKey, key_id: &str, sequence: u64, releases: &[Value]) -> String {
        let payload = json!({ "schemaVersion": 1, "sequence": sequence,
            "issuedAt": "2027-01-05T10:00:00Z", "releases": releases })
        .to_string();
        let bytes = [SIGNING_DOMAIN.as_bytes(), payload.as_bytes()].concat();
        let signature = hex::encode(key.sign(&bytes).to_bytes());
        json!({ "keyId": key_id, "payload": payload, "signature": signature }).to_string()
    }

    #[test]
    fn an_index_is_taken_only_when_it_is_signed_and_not_older() {
        let (_dir, paths) = sandbox();
        assert_eq!(stored(&paths), Ok(None));
        let list = [release("0.2.0", false), release("0.3.0", true)];
        let good = signed(&signer(), "rel-1", 5, &list);
        assert_eq!(accept(&paths, &good).unwrap().sequence, 5);

        let other = SigningKey::from_bytes(&[8; 32]);
        for (text, reason) in [
            (signed(&other, "rel-1", 6, &list), INVALID),
            (signed(&other, "rel-2", 6, &list), UNTRUSTED),
            (good.replace("0.3.0", "0.4.0"), INVALID),
            (signed(&signer(), "rel-1", 4, &list), OLDER),
            ("<html>".to_owned(), INVALID),
        ] {
            assert_eq!(accept(&paths, &text).unwrap_err(), reason);
            assert_eq!(stored(&paths).unwrap().unwrap().sequence, 5);
        }
        // An older index put in the place of the accepted one is refused as well.
        fs::write(envelope(&paths), signed(&signer(), "rel-1", 4, &list)).unwrap();
        assert_eq!(stored(&paths), Err(OLDER));
        fs::remove_file(&paths.keys).unwrap();
        assert_eq!(accept(&paths, &good), Err(KEYS_UNAVAILABLE));
    }

    #[test]
    fn the_view_lists_what_is_newer_and_says_why_a_check_failed() {
        let (_dir, paths) = sandbox();
        assert_eq!(view(&paths, "0.2.0", &[])["state"], "not_checked");
        let list = ["0.10.0", "0.2.0", "0.3.0"].map(|v| release(v, v == "0.3.0"));
        accept(&paths, &signed(&signer(), "rel-1", 1, &list)).unwrap();
        let failed = LastCheck {
            checked_at: Some("2027-01-06T02:10:00Z".to_owned()),
            reason: Some(UNREACHABLE.to_owned()),
            next_check_at: None,
        };
        atomic_write_json(&last_check(&paths), &failed, 0o600).unwrap();
        let seen = view(&paths, "0.2.0", &["0.3.0".to_owned()]);
        assert_eq!(
            (&seen["state"], &seen["reason"]),
            (&json!("read"), &json!(UNREACHABLE))
        );
        let rows = seen["releases"].as_array().unwrap();
        let row = |i: usize| {
            let r = &rows[i];
            (
                r["version"].as_str().unwrap(),
                r["security"] == true,
                r["staged"] == true,
            )
        };
        assert_eq!(rows.len(), 2);
        assert_eq!(row(0), ("0.10.0", false, false));
        assert_eq!(row(1), ("0.3.0", true, true));
        // Nothing is offered from an index that cannot be verified any more.
        fs::remove_file(&paths.keys).unwrap();
        assert!(offered(&paths, "0.2.0").is_empty());
        assert_eq!(view(&paths, "0.2.0", &[])["state"], "unavailable");
    }

    #[test]
    fn the_check_waits_for_its_own_minute_of_the_night() {
        let now = datetime!(2027-01-05 12:00 UTC);
        assert_eq!(due(&LastCheck::default(), now), None);
        let last = LastCheck {
            next_check_at: Some("2027-01-06T02:17:09Z".to_owned()),
            ..Default::default()
        };
        assert_eq!(due(&last, now), Some(false));
        assert_eq!(due(&last, datetime!(2027-01-06 02:17:09 UTC)), Some(true));
        assert_eq!(due(&last, datetime!(2026-12-05 12:00 UTC)), None);
    }

    #[test]
    fn a_fetch_works_in_a_closed_folder_of_its_own() {
        let dir = crate::test_dir::TestDir::new("xpanel-fetch");
        let staging = dir.join("staging");
        let cut = prepare(&staging, b"{}").unwrap();
        fs::create_dir(staging.join("other")).unwrap();
        let folder = prepare(&staging, b"{}").unwrap();
        assert!(!cut.exists() && staging.join("other").exists());
        for (path, mode) in [
            (folder.clone(), 0o700),
            (folder.join("manifest.json"), 0o600),
            (folder.join("archive.tar.gz"), 0o600),
        ] {
            assert_eq!(
                fs::metadata(path).unwrap().permissions().mode() & 0o777,
                mode
            );
        }
        let release = serde_json::from_value(release("0.3.0", true)).unwrap();
        let steps = steps(&release, &folder);
        assert_eq!(steps.len(), 3);
        for step in &steps {
            crate::executor::LinuxHostExecutor::validate_argv(&step.argv).unwrap();
        }
        assert_eq!(steps[0].argv.last().unwrap(), &release.url);
        assert_eq!(steps[2].argv[3], "/opt/xpanel/releases/0.3.0");
        // Only the last step writes outside the folder of the fetch.
        assert!(steps[0].own_folder && steps[1].own_folder && !steps[2].own_folder);
    }
}
