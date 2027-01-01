//! MTA-STS for mail that leaves: Postfix asks this program, over a socket in its own queue folder,
//! how to encrypt the way to a domain. A domain with a valid `enforce` policy gets TLS with a trusted
//! certificate of a mail server the policy names; every other answer is "nothing found", and Postfix
//! sends as it did before. A question that cannot be answered in time is one of those. Postfix does
//! not ask here itself: `xpanel-sendmail --mail-tls` stands between, and answers from the kept
//! policies when the agent is away.
//!
//! The policies are what other domains publish, kept for as long as they say. They are no
//! configuration: without the file they are fetched again.

use std::collections::{BTreeMap, HashMap};
use std::os::unix::fs::{PermissionsExt, chown};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use axum::Router;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::Semaphore;
use xpanel_core::Result;
use xpanel_os::mta_sts::{
    AGENT_SOCKET, KEPT, Kept, MAX_BYTES, PATH, Policy, QUEUE, asked_domain, record_id,
};

use crate::executor::LinuxHostExecutor;
use crate::host_call::{self as call, HostCall};
use crate::mail_quality::{Answer, Lookups};
use crate::public_fetch::{self, Fetched};
use crate::routes::AgentAppState;
use crate::state_store::{atomic_write_json, read_json_if_exists};

/// How often the listener is looked after: Postfix may be installed or its folder replaced later.
pub const INTERVAL_SECS: u64 = 60;
/// Postfix gives its question 100 seconds. Mail must not wait for a silent name server.
const PATIENCE: Duration = Duration::from_secs(20);
const FETCH_SECONDS: u32 = 10;
/// A domain is asked again after this time, whatever it said.
const AGAIN: i64 = 3600;
const AGAIN_FAILED: i64 = 300;
const MAX_KEPT: usize = 5000;
const MAX_ASKED: usize = 20_000;
/// Questions that go outside at one time.
const OUTSIDE: usize = 8;

fn listening() -> bool {
    Path::new(QUEUE).join(AGENT_SOCKET).exists()
}

fn kept_file() -> PathBuf {
    Path::new(QUEUE).join(KEPT)
}

/// What the outside says of one domain.
trait Outside {
    /// The TXT records of the policy's name; `None` when no server could tell.
    async fn records(&self, domain: &str) -> Option<Vec<String>>;
    async fn policy(&self, domain: &str) -> Option<Policy>;
}

struct Internet;

impl Outside for Internet {
    async fn records(&self, domain: &str) -> Option<Vec<String>> {
        let executor = LinuxHostExecutor::with_limits(5_000, 64 * 1024);
        let mut dns = Lookups::new(&executor, Duration::from_secs(5));
        match dns.txt(&format!("_mta-sts.{domain}")).await {
            Answer::Records(records) => Some(records),
            _ => None,
        }
    }

    async fn policy(&self, domain: &str) -> Option<Policy> {
        let url = format!("https://mta-sts.{domain}{PATH}").parse().ok()?;
        match public_fetch::get(&url, MAX_BYTES, FETCH_SECONDS).await {
            Ok(Fetched::Body(body)) => Policy::parse(std::str::from_utf8(&body).ok()?),
            _ => None,
        }
    }
}

#[derive(Default)]
struct Policies {
    kept: BTreeMap<String, Kept>,
    /// When a domain may be asked again.
    due: HashMap<String, i64>,
}

impl Policies {
    fn read(file: &Path) -> Self {
        let kept = read_json_if_exists(file).ok().flatten().unwrap_or_default();
        Self {
            kept,
            due: HashMap::new(),
        }
    }

    fn valid(&self, domain: &str, now: i64) -> Option<&Kept> {
        self.kept.get(domain).filter(|k| now < k.ends())
    }

    fn keep(&mut self, domain: &str, kept: Kept, now: i64) {
        self.kept.retain(|_, k| now < k.ends());
        if self.kept.len() >= MAX_KEPT
            && let Some(oldest) = self.kept.iter().min_by_key(|(_, k)| k.fetched_at)
        {
            let oldest = oldest.0.clone();
            self.kept.remove(&oldest);
        }
        self.kept.insert(domain.to_owned(), kept);
    }

    fn asked(&mut self, domain: &str, now: i64, wait: i64) {
        if self.due.len() >= MAX_ASKED {
            self.due.retain(|_, due| *due > now);
            if self.due.len() >= MAX_ASKED {
                self.due.clear();
            }
        }
        self.due.insert(domain.to_owned(), now + wait);
    }
}

fn policies() -> &'static Mutex<Policies> {
    static POLICIES: OnceLock<Mutex<Policies>> = OnceLock::new();
    POLICIES.get_or_init(|| Mutex::new(Policies::read(&kept_file())))
}

/// The policy that holds for `domain`, asked for outside when it is due. RFC 8461 5.1: a valid
/// policy stays in force while the outside is silent or its record is gone.
async fn policy_of(
    policies: &Mutex<Policies>,
    file: &Path,
    outside: &impl Outside,
    domain: &str,
    now: i64,
) -> Option<Policy> {
    let held = {
        let all = policies.lock().unwrap();
        let held = all.valid(domain, now).cloned();
        if all.due.get(domain).is_some_and(|due| now < *due) {
            return held.map(|k| k.policy);
        }
        held
    };
    let records = outside.records(domain).await;
    let id = records.as_deref().and_then(record_id).map(str::to_owned);
    // The same policy is fetched again only in the second half of its time, so it does not run out.
    let fresh = |k: &Kept| {
        Some(&k.id) == id.as_ref() && now - k.fetched_at < i64::from(k.policy.max_age) / 2
    };
    let found = match &id {
        Some(id) if !held.as_ref().is_some_and(fresh) => {
            outside.policy(domain).await.map(|policy| Kept {
                id: id.clone(),
                policy,
                fetched_at: now,
            })
        }
        _ => None,
    };
    // A domain that has a record and shows no policy, or that no server knows of, is asked soon.
    let settled =
        found.is_some() || held.as_ref().is_some_and(fresh) || (records.is_some() && id.is_none());
    let mut all = policies.lock().unwrap();
    all.asked(domain, now, if settled { AGAIN } else { AGAIN_FAILED });
    let Some(found) = found else {
        return held.map(|k| k.policy);
    };
    all.keep(domain, found.clone(), now);
    if let Err(error) = atomic_write_json(file, &all.kept, 0o644) {
        tracing::warn!(error = %error.message, "the MTA-STS policies could not be kept");
    }
    Some(found.policy)
}

pub(crate) fn now_seconds() -> i64 {
    time::OffsetDateTime::now_utc().unix_timestamp()
}

async fn answer(key: &str) -> Option<String> {
    static WAYS: Semaphore = Semaphore::const_new(OUTSIDE);
    let domain = asked_domain(key)?;
    let now = now_seconds();
    let found = tokio::time::timeout(PATIENCE, async {
        let _way = WAYS.acquire().await.ok()?;
        policy_of(policies(), &kept_file(), &Internet, &domain, now).await
    });
    match found.await {
        Ok(policy) => policy?.postfix(),
        // What is still valid holds, whoever is slow.
        Err(_) => {
            let mut all = policies().lock().unwrap();
            all.asked(&domain, now, AGAIN_FAILED);
            all.valid(&domain, now)?.policy.postfix()
        }
    }
}

/// One connection of Postfix: questions `<length>:<map> <key>,` and answers in the same form
/// (socketmap_table(5)).
async fn converse<F: Future<Output = Option<String>>>(
    stream: UnixStream,
    answer: impl Fn(String) -> F,
) -> std::io::Result<()> {
    let refused = || std::io::Error::from(std::io::ErrorKind::InvalidData);
    let (read, mut write) = stream.into_split();
    let mut read = BufReader::new(read);
    loop {
        let mut length = Vec::new();
        if (&mut read).take(6).read_until(b':', &mut length).await? == 0 {
            return Ok(());
        }
        let length = std::str::from_utf8(&length).ok();
        let length = length.and_then(|l| l.strip_suffix(':')?.parse::<usize>().ok());
        let length = length.filter(|l| *l <= 1024).ok_or_else(refused)?;
        let mut asked = vec![0; length + 1];
        read.read_exact(&mut asked).await?;
        if asked.pop() != Some(b',') {
            return Err(refused());
        }
        let asked = String::from_utf8(asked).map_err(|_| refused())?;
        let (_, key) = asked.split_once(' ').ok_or_else(refused)?;
        let said = match answer(key.to_owned()).await {
            Some(policy) => format!("OK {policy}"),
            None => "NOTFOUND ".to_owned(),
        };
        let said = format!("{}:{said},", said.len());
        write.write_all(said.as_bytes()).await?;
    }
}

/// Puts the listener into the queue folder, which only Postfix's own user enters.
fn listen(queue: &Path, group: u32) -> std::io::Result<UnixListener> {
    let path = queue.join(AGENT_SOCKET);
    let folder = path.parent().unwrap_or(queue);
    std::fs::create_dir_all(folder)?;
    chown(folder, Some(0), Some(group))?;
    std::fs::set_permissions(folder, std::fs::Permissions::from_mode(0o750))?;
    match std::fs::remove_file(&path) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e),
        _ => {}
    }
    let listener = UnixListener::bind(&path)?;
    chown(&path, Some(0), Some(group))?;
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o660))?;
    Ok(listener)
}

/// Stands the listener up where Postfix is, and again when its socket is gone.
pub async fn tick() -> Result<String> {
    // Also when a socket of the last run is still there: an update may bring another wording.
    if Path::new(QUEUE).is_dir() {
        crate::selinux::allow_mail_sockets(&LinuxHostExecutor::with_limits(120_000, 64 * 1024))
            .await?;
    }
    static STANDS: Mutex<Option<tokio::task::JoinHandle<()>>> = Mutex::new(None);
    let queue = Path::new(QUEUE);
    let mut stands = STANDS.lock().unwrap();
    let alive = stands.as_ref().is_some_and(|task| !task.is_finished());
    if alive && listening() {
        return Ok("listening".to_owned());
    }
    let Some(group) = nix::unistd::Group::from_name("postfix").ok().flatten() else {
        return Ok("no mail server".to_owned());
    };
    if !queue.is_dir() {
        return Ok("no mail server".to_owned());
    }
    let listener = listen(queue, group.gid.as_raw()).map_err(|e| {
        let said = format!("the socket for Postfix's TLS questions could not be made: {e}");
        xpanel_core::XpanelError::new(xpanel_core::ErrorCode::ServiceUnavailable, said)
    })?;
    if let Some(old) = stands.take() {
        old.abort();
    }
    *stands = Some(tokio::spawn(async move {
        loop {
            match listener.accept().await {
                Ok((stream, _)) => {
                    tokio::spawn(converse(stream, async |key: String| answer(&key).await));
                }
                Err(_) => tokio::time::sleep(Duration::from_secs(1)).await,
            }
        }
    }));
    Ok("listening".to_owned())
}

fn shown(domain: &str, kept: &Kept, now: i64) -> Value {
    let at = |seconds: i64| {
        time::OffsetDateTime::from_unix_timestamp(seconds)
            .map_or(Value::Null, |t| json!(crate::schedulers::iso(t)))
    };
    json!({
        "domain": domain, "mode": kept.policy.mode, "mx": kept.policy.mx,
        "fetchedAt": at(kept.fetched_at), "endsAt": at(kept.ends()), "valid": now < kept.ends(),
    })
}

/// The policies this server holds of other domains, the newest first.
async fn view(_: HostCall) -> Result<Value> {
    let now = now_seconds();
    let all = policies().lock().unwrap();
    let mut rows: Vec<_> = all.kept.iter().filter(|(_, k)| now < k.ends()).collect();
    rows.sort_by_key(|(_, k)| std::cmp::Reverse(k.fetched_at));
    let shown: Vec<Value> = rows
        .iter()
        .take(500)
        .map(|(d, k)| shown(d, k, now))
        .collect();
    Ok(json!({
        "listening": listening(), "total": rows.len(), "policies": shown,
    }))
}

/// Asks the outside about one domain now, for whoever wants to know why mail waits.
async fn check(op: HostCall) -> Result<Value> {
    let Some(domain) = op.body["domain"].as_str().and_then(asked_domain) else {
        return Err(call::invalid("domain", "a domain name is required"));
    };
    let now = now_seconds();
    policies().lock().unwrap().due.remove(&domain);
    let policy = answer(&domain).await;
    let all = policies().lock().unwrap();
    let kept = all.valid(&domain, now);
    Ok(json!({
        "domain": domain, "enforced": policy.is_some(),
        "policy": kept.map(|k| shown(&domain, k, now)),
    }))
}

pub(crate) fn routes() -> Router<Arc<AgentAppState>> {
    Router::new()
        .route("/host/mail/mta-sts", call::get(view))
        .route("/host/mail/mta-sts/check", call::post(check))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use xpanel_os::mta_sts::Mode;

    struct Told {
        records: Option<Vec<String>>,
        policy: Option<Policy>,
        fetched: Cell<u32>,
        asked: Cell<u32>,
    }

    impl Outside for Told {
        async fn records(&self, _: &str) -> Option<Vec<String>> {
            self.asked.set(self.asked.get() + 1);
            self.records.clone()
        }
        async fn policy(&self, _: &str) -> Option<Policy> {
            self.fetched.set(self.fetched.get() + 1);
            self.policy.clone()
        }
    }

    fn told(id: Option<&str>, policy: Option<Policy>) -> Told {
        Told {
            records: Some(
                id.map(|id| format!("v=STSv1; id={id}"))
                    .into_iter()
                    .collect(),
            ),
            policy,
            fetched: Cell::new(0),
            asked: Cell::new(0),
        }
    }

    fn enforced(mx: &str) -> Policy {
        Policy {
            mode: Mode::Enforce,
            mx: vec![mx.to_owned()],
            max_age: 100_000,
        }
    }

    #[tokio::test]
    async fn a_valid_policy_outlives_a_silent_outside_and_ends_with_its_time() {
        let file = std::env::temp_dir().join(format!("mta-sts-{}", uuid::Uuid::new_v4()));
        let all = Mutex::new(Policies::default());
        let ask = async |outside: &Told, now: i64| {
            let policy = policy_of(&all, &file, outside, "other.test", now).await;
            policy.map(|p| p.mx[0].clone())
        };
        let first = told(Some("a"), Some(enforced("mx1.test")));
        assert_eq!(ask(&first, 1000).await.as_deref(), Some("mx1.test"));
        // Known for an hour: nobody is asked.
        assert_eq!(ask(&first, 1010).await.as_deref(), Some("mx1.test"));
        assert_eq!((first.asked.get(), first.fetched.get()), (1, 1));
        // The same id: the record is read, the policy is not fetched again.
        assert_eq!(ask(&first, 5000).await.as_deref(), Some("mx1.test"));
        assert_eq!((first.asked.get(), first.fetched.get()), (2, 1));
        // In the second half of its time it is fetched again.
        ask(&first, 60_000).await;
        assert_eq!(first.fetched.get(), 2);
        // A new id whose policy does not come: the old one holds.
        let broken = told(Some("b"), None);
        assert_eq!(ask(&broken, 70_000).await.as_deref(), Some("mx1.test"));
        let changed = told(Some("b"), Some(enforced("mx2.test")));
        assert_eq!(ask(&changed, 70_010).await.as_deref(), Some("mx1.test"));
        assert_eq!(ask(&changed, 70_400).await.as_deref(), Some("mx2.test"));
        // The file brings it back after a restart; a silent outside changes nothing until its end.
        let again = Mutex::new(Policies::read(&file));
        let silent = Told {
            records: None,
            ..told(None, None)
        };
        for (now, held) in [(80_000, true), (170_399, true), (170_800, false)] {
            let policy = policy_of(&again, &file, &silent, "other.test", now).await;
            assert_eq!(policy.is_some(), held, "{now}");
        }
        std::fs::remove_file(&file).unwrap();
    }

    #[tokio::test]
    async fn postfix_gets_one_answer_for_each_question() {
        let (ours, mut theirs) = UnixStream::pair().unwrap();
        let known =
            async |key: String| (key == "a.test").then(|| "secure match=mx.test".to_owned());
        let talk = tokio::spawn(converse(ours, known));
        theirs
            .write_all(b"14:mta-sts a.test,14:mta-sts b.test,")
            .await
            .unwrap();
        let mut said = vec![0; 39];
        theirs.read_exact(&mut said).await.unwrap();
        assert_eq!(
            said,
            b"23:OK secure match=mx.test,9:NOTFOUND ,"[..].to_vec()
        );
        theirs.write_all(b"99999999:").await.unwrap();
        assert!(talk.await.unwrap().is_err());
    }
}
