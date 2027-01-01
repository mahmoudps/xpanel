//! Rearrange an Account: moves a home directory to another home root of this server
//! (docs/decisions/2026-11-07-accounts-and-site-edge.md). The account is suspended, so its mail
//! waits, while a host job moves the files. What is on disk settles the move: the destination name
//! exists only after a rename of the whole home or of a copy that compared equal.

use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::sync::Arc;

use serde_json::{Value, json};
use xpanel_core::{ErrorCode, Result, StoredMessage};
use xpanel_state::StoredAccount;

use crate::autossl::open_store;
use crate::directory_privacy::{ConfinedFiles, move_home_paths};
use crate::error::{xpanel_err, xpanel_err_detail};
use crate::host_jobs::{JobPlan, JobStep};
use crate::ports::{AccountRecord, BoxFuture, LiveEventScope, is_account_home};
use crate::routes::AgentAppState;

const JOB_KIND: &str = "account.rearrange";
const STEP_TIMEOUT_SECS: u64 = 3600;

fn refuse(code: ErrorCode, message: &str, reason: &str) -> xpanel_core::XpanelError {
    xpanel_err_detail(
        code,
        message,
        &[("reason", json!(reason)), ("stateChanged", json!(false))],
    )
}

fn device(path: &str) -> Option<u64> {
    std::fs::symlink_metadata(path).ok().map(|m| m.dev())
}

fn free_kb(path: &str) -> Option<u64> {
    let fs = nix::sys::statvfs::statvfs(path).ok()?;
    Some(fs.blocks_available() * fs.fragment_size() / 1024)
}

/// `/home` and every `/homeN` that is a directory only root can change.
fn home_roots() -> Vec<String> {
    let mut roots: Vec<String> = std::fs::read_dir("/")
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| {
            e.metadata()
                .is_ok_and(|m| m.is_dir() && m.uid() == 0 && m.mode() & 0o022 == 0)
        })
        .filter_map(|e| e.path().to_str().map(str::to_owned))
        .filter(|root| is_account_home(&format!("{root}/a"), "a"))
        .collect();
    roots.sort();
    roots
}

/// What the host shows about one requested move.
struct Facts {
    /// The job of an earlier move has not ended: it still removes the home it copied from.
    running: bool,
    root_known: bool,
    from_device: Option<u64>,
    root_device: Option<u64>,
    occupied: bool,
    /// Used and free kilobytes; read only when the files change filesystem.
    space: Option<(u64, u64)>,
}

#[derive(Debug, PartialEq)]
struct Target {
    from: String,
    to: String,
    staging: String,
    same_filesystem: bool,
}

/// Everything the host must prove before the account stops. A refusal changes nothing.
fn target(username: &str, from: &str, root: &str, facts: &Facts) -> Result<Target> {
    let precondition =
        |message, reason| Err(refuse(ErrorCode::PreconditionFailed, message, reason));
    let to = format!("{root}/{username}");
    if facts.running {
        return Err(refuse(
            ErrorCode::Conflict,
            "the move is still running",
            "move_running",
        ));
    }
    if !facts.root_known || !is_account_home(&to, username) {
        return Err(refuse(
            ErrorCode::Validation,
            "the destination is not a home root of this server",
            "invalid_home_root",
        ));
    }
    if !is_account_home(from, username) {
        return precondition(
            "the account home is not a canonical account home",
            "account_busy",
        );
    }
    if to == from {
        return precondition("the account already lives here", "home_unchanged");
    }
    let (Some(from_device), Some(root_device)) = (facts.from_device, facts.root_device) else {
        return precondition("the account home could not be read", "home_missing");
    };
    if facts.occupied {
        return precondition("the destination already holds this username", "home_exists");
    }
    let same_filesystem = from_device == root_device;
    if !same_filesystem {
        match facts.space {
            None => {
                return precondition(
                    "the free space of the destination could not be measured",
                    "home_space",
                );
            }
            // Room for the copy and for what a filesystem needs to stay usable.
            Some((used, free)) if free < used + used.div_ceil(10) => {
                return precondition(
                    "the destination does not have enough free space",
                    "home_space",
                );
            }
            Some(_) => {}
        }
    }
    Ok(Target {
        from: from.to_owned(),
        staging: staging(&to, username),
        to,
        same_filesystem,
    })
}

fn staging(to: &str, username: &str) -> String {
    let root = to.strip_suffix(&format!("/{username}")).unwrap_or(to);
    format!("{root}/.xpanel-move-{username}")
}

/// Compares two trees file by file, `$1` with `$2`, and prints the names that differ, never a text:
/// the account reads the job's log. A pipe or a socket holds nothing to compare, and `diff` counts
/// even an equal one as a difference.
const COMPARE: &str = r#"found=$(LC_ALL=C /usr/bin/diff -rq --no-dereference -- "$1" "$2"); code=$?
[ "$code" -le 1 ] || exit "$code"
printf '%s\n' "$found" | /usr/bin/grep -vE '^$|^File .* is a (fifo while file .* is a fifo|socket while file .* is a socket)$'
[ $? -eq 1 ]"#;

/// One filesystem is a rename; another is a copy that must compare equal before it takes the name.
fn steps(target: &Target, username: &str, selinux: bool) -> Vec<JobStep> {
    let step = |id: &str, title: &'static str, argv: &[&str]| {
        let argv = argv.iter().map(|a| (*a).to_owned()).collect();
        let title = StoredMessage::new(title, json!({}));
        JobStep::new(id, title, argv, STEP_TIMEOUT_SECS)
    };
    let (from, to, copy) = (&*target.from, &*target.to, &*target.staging);
    let mut steps = vec![
        // Nothing may change names under the copy, and usermod refuses a user with running
        // processes. `kill -1` as the account reaches all of them at once, so none can start
        // another in between; one at a time would leave the children.
        step(
            "stop",
            "Stop the account's processes",
            &["/usr/bin/kill", "-KILL", "--", "-1"],
        )
        .as_user(username)
        .with_ok_codes(&[0, 1]),
    ];
    let root = to.strip_suffix(&format!("/{username}")).unwrap_or(to);
    if selinux && root != "/home" {
        // A new root takes the /home file contexts; a rule that already exists is not a failure.
        let argv = ["/usr/sbin/semanage", "fcontext", "-a", "-e", "/home", root];
        steps.push(step("context-rule", "Label the home root", &argv).with_ok_codes(&[0, 1]));
    }
    if target.same_filesystem {
        let argv = ["/usr/bin/mv", "-T", "--", from, to];
        steps.push(step("move", "Rename the home directory", &argv));
    } else {
        let argv = ["/usr/bin/cp", "-a", "--", from, copy];
        steps.push(step("copy", "Copy the home directory", &argv));
        let argv = ["/bin/sh", "-c", COMPARE, "compare", from, copy];
        steps.push(step("compare", "Compare every file", &argv));
        let argv = ["/usr/bin/mv", "-T", "--", copy, to];
        steps.push(step("publish", "Give the copy its name", &argv));
    }
    if selinux {
        // As the account, as every relabel of a tenant-writable tree. The probe mount point is
        // root's: the account cannot relabel it, and one refusal fails the whole walk.
        let probe = xpanel_os::web::account_probe_target(to);
        let argv = ["/usr/sbin/restorecon", "-R", "-e", &probe, "--", to];
        steps.push(step("context", "Label the home directory", &argv).as_user(username));
    }
    steps
}

async fn apply(state: &AgentAppState, account: &StoredAccount, actor: &str) -> Result<()> {
    let scope = LiveEventScope {
        account_id: Some(account.id.clone()),
        reseller_id: account.owner_id.clone(),
    };
    state
        .reconciler
        .reconcile_async(false, actor, scope)
        .await?;
    Ok(())
}

fn account_by_username(state: &AgentAppState, username: &str) -> Result<StoredAccount> {
    open_store(state)
        .get_account(username)?
        .ok_or_else(|| xpanel_err(ErrorCode::NotFound, "account not found"))
}

/// Ends a move by what is on disk: a published destination becomes the home, anything less goes
/// back. `None` when the account is not moving.
async fn settle(state: &AgentAppState, username: &str, actor: &str) -> Result<Option<bool>> {
    let account = account_by_username(state, username)?;
    // A change of the user name ends by its own journal.
    let Some(home_move) = (account.home_move.as_ref()).filter(|m| m.username.is_none()) else {
        return Ok(None);
    };
    let arrived = Path::new(&home_move.to).is_dir();
    if !arrived {
        let copy = staging(&home_move.to, username);
        state.executor.remove_path(&copy).await?;
    }
    let from = account.home.clone();
    let account = open_store(state).end_home_move(&account.id, arrived)?;
    apply(state, &account, actor).await?;
    if arrived {
        let record = state
            .store
            .get_account_by_username(username)?
            .ok_or_else(|| xpanel_err(ErrorCode::NotFound, "account not found"))?;
        let privacy = rewrite_paths(state, &record, &from).await;
        // The new home serves; the copy it came from goes.
        state.executor.remove_path(&from).await?;
        privacy?;
    }
    Ok(Some(arrived))
}

async fn rewrite_paths(state: &AgentAppState, account: &AccountRecord, from: &str) -> Result<()> {
    let Some(runner) = state.file_runner.as_ref() else {
        return Ok(());
    };
    let files = ConfinedFiles {
        runner,
        executor: &state.executor,
        account,
        disk_quota_mb: xpanel_core::Limit::Unlimited,
    };
    move_home_paths(&files, from, &account.account.home).await
}

async fn is_running(state: &AgentAppState, account_id: &str) -> Result<bool> {
    for status in ["queued", "running"] {
        let jobs = state
            .db
            .list_durable_jobs(Some(JOB_KIND), Some(status), 100)
            .await?;
        if jobs
            .iter()
            .any(|j| j.account_id.as_deref() == Some(account_id))
        {
            return Ok(true);
        }
    }
    Ok(false)
}

/// `GET /host/accounts/{username}/rearrange`.
pub async fn view(state: &AgentAppState, username: &str) -> Result<Value> {
    let account = account_by_username(state, username)?;
    let roots: Vec<Value> = home_roots()
        .into_iter()
        .map(|root| {
            json!({
                "availableKb": free_kb(&root),
                "current": account.home == format!("{root}/{username}"),
                "path": root,
            })
        })
        .collect();
    Ok(json!({
        "home": account.home,
        "movingTo": account.home_move.as_ref().filter(|m| m.username.is_none()).map(|m| &m.to),
        "running": is_running(state, &account.id).await?,
        "roots": roots,
    }))
}

/// `POST /host/accounts/{username}/rearrange`: suspends the account and queues the move.
pub async fn start(
    state: &Arc<AgentAppState>,
    username: &str,
    body: &Value,
    actor: &str,
) -> Result<Value> {
    let root = match body.as_object() {
        Some(o) if o.len() == 1 => o.get("root").and_then(Value::as_str),
        _ => None,
    }
    .ok_or_else(|| xpanel_err(ErrorCode::Validation, "root is required"))?;
    let account = account_by_username(state, username)?;
    let to = format!("{root}/{username}");
    let root_known = home_roots().iter().any(|r| r == root);
    let (from_device, root_device) = (
        device(&account.home),
        root_known.then(|| device(root)).flatten(),
    );
    let space = if from_device == root_device || !root_known {
        None
    } else {
        let argv = ["/usr/bin/du", "-skx", "--", &account.home].map(str::to_owned);
        let used = state.executor.for_account_data().run_command(&argv).await?;
        used.stdout
            .split_whitespace()
            .next()
            .filter(|_| used.ok)
            .and_then(|kb| kb.parse().ok())
            .zip(free_kb(root))
    };
    let target = target(
        username,
        &account.home,
        root,
        &Facts {
            running: is_running(state, &account.id).await?,
            root_known,
            from_device,
            root_device,
            occupied: device(&to).is_some() || device(&staging(&to, username)).is_some(),
            space,
        },
    )?;
    let selinux = Path::new("/sys/fs/selinux/enforce").exists();
    let moving = open_store(state).begin_home_move(&account.id, &target.to)?;
    let queued = match apply(state, &moving, actor).await {
        Ok(()) => submit(state, &moving, &target, selinux, actor).await,
        Err(e) => Err(e),
    };
    match queued {
        Ok(job) => Ok(json!({
            "job": { "id": job },
            "home": target.to,
            "sameFilesystem": target.same_filesystem,
        })),
        Err(error) => {
            settle(state, username, actor).await?;
            Err(error)
        }
    }
}

async fn submit(
    state: &Arc<AgentAppState>,
    account: &StoredAccount,
    target: &Target,
    selinux: bool,
    actor: &str,
) -> Result<String> {
    let ended = |state: &Arc<AgentAppState>| -> BoxFuture<'static, Result<Option<bool>>> {
        let (state, username, actor) = (state.clone(), account.username.clone(), actor.to_owned());
        Box::pin(async move { settle(&state, &username, &actor).await })
    };
    let (finish, clean_up) = (ended(state), ended(state));
    let home = target.to.clone();
    let username = account.username.clone();
    let plan = JobPlan {
        kind: JOB_KIND.to_owned(),
        summary: StoredMessage::new(
            "Move {account} to {home}",
            json!({ "account": account.username, "home": target.to }),
        ),
        account_id: Some(account.id.clone()),
        detail: json!({
            "from": target.from,
            "to": target.to,
            "sameFilesystem": target.same_filesystem,
        }),
        steps: steps(target, &account.username, selinux),
        on_failure: Vec::new(),
        verify: Some(Box::new(move || {
            Box::pin(async move {
                match finish.await {
                    Ok(Some(true)) => Ok(json!({ "home": home })),
                    Ok(_) => Err("the home directory did not arrive".to_owned()),
                    Err(e) => Err(e.message),
                }
            })
        })),
    };
    let after = Box::pin(async move {
        if let Err(e) = clean_up.await {
            tracing::error!(account = %username, error = %e.message, "an interrupted home move could not be settled");
        }
    });
    Ok(state.jobs.submit_then(plan, actor, Some(after)).await?.id)
}

/// `DELETE /host/accounts/{username}/rearrange`: settles a move whose job died with the agent.
pub async fn recover(state: &AgentAppState, username: &str, actor: &str) -> Result<Value> {
    let account = account_by_username(state, username)?;
    if is_running(state, &account.id).await? {
        return Err(refuse(
            ErrorCode::Conflict,
            "the move is still running",
            "move_running",
        ));
    }
    let arrived = settle(state, username, actor).await?.ok_or_else(|| {
        refuse(
            ErrorCode::PreconditionFailed,
            "the account is not moving",
            "not_moving",
        )
    })?;
    Ok(json!({ "outcome": if arrived { "finished" } else { "cancelled" } }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn facts() -> Facts {
        Facts {
            running: false,
            root_known: true,
            from_device: Some(1),
            root_device: Some(2),
            occupied: false,
            space: Some((1000, 2000)),
        }
    }

    fn reason(facts: Facts, from: &str, root: &str) -> Value {
        target("alice", from, root, &facts).unwrap_err().detail["reason"].clone()
    }

    #[test]
    fn a_move_is_refused_before_the_account_stops() {
        let home = "/home/alice";
        let unknown = Facts {
            root_known: false,
            ..facts()
        };
        assert_eq!(reason(unknown, home, "/home2"), "invalid_home_root");
        // An earlier move still clears the home it left: its folder is not a reason to give.
        let finishing = Facts {
            running: true,
            occupied: true,
            ..facts()
        };
        assert_eq!(reason(finishing, home, "/home2"), "move_running");
        assert_eq!(reason(facts(), home, "/srv"), "invalid_home_root");
        assert_eq!(reason(facts(), "/srv/alice", "/home2"), "account_busy");
        assert_eq!(reason(facts(), home, "/home"), "home_unchanged");
        let missing = Facts {
            from_device: None,
            ..facts()
        };
        assert_eq!(reason(missing, home, "/home2"), "home_missing");
        let occupied = Facts {
            occupied: true,
            ..facts()
        };
        assert_eq!(reason(occupied, home, "/home2"), "home_exists");
        for space in [None, Some((1000, 1099))] {
            let full = Facts { space, ..facts() };
            assert_eq!(reason(full, home, "/home2"), "home_space");
        }
    }

    #[test]
    fn a_copy_with_pipes_and_sockets_compares_equal_and_a_changed_one_does_not() {
        let dir = crate::test_dir::TestDir::new("xpanel-move-compare");
        let (from, copy) = (dir.join("alice"), dir.join(".xpanel-move-alice"));
        std::fs::create_dir(&from).unwrap();
        std::fs::write(from.join("a"), "secret text").unwrap();
        nix::unistd::mkfifo(&from.join("p"), nix::sys::stat::Mode::S_IRWXU).unwrap();
        let _socket = std::os::unix::net::UnixListener::bind(from.join("s")).unwrap();
        let copied = std::process::Command::new("/usr/bin/cp")
            .args(["-a", "--"])
            .args([&from, &copy])
            .status()
            .unwrap();
        assert!(copied.success());
        let target = Target {
            from: from.to_string_lossy().into_owned(),
            to: dir.join("moved").to_string_lossy().into_owned(),
            staging: copy.to_string_lossy().into_owned(),
            same_filesystem: false,
        };
        let step = steps(&target, "alice", false).remove(2);
        let compare = || {
            std::process::Command::new(&step.argv[0])
                .args(&step.argv[1..])
                .output()
                .unwrap()
        };
        let equal = compare();
        assert!(equal.status.success() && equal.stdout.is_empty());
        std::fs::write(copy.join("a"), "secret taxt").unwrap();
        std::fs::remove_file(copy.join("p")).unwrap();
        let differs = compare();
        assert!(!differs.status.success());
        let named = String::from_utf8(differs.stdout).unwrap();
        assert_eq!(named.lines().count(), 2, "{named}");
        assert!(!named.contains("secret"), "no text of a file in the log");
    }

    #[test]
    fn a_move_first_ends_every_process_of_the_account_at_once() {
        let target = target("alice", "/home/alice", "/home2", &facts()).unwrap();
        let steps = steps(&target, "alice", false);
        assert_eq!(steps[0].argv, ["/usr/bin/kill", "-KILL", "--", "-1"]);
        assert_eq!(steps[0].run_as.as_deref(), Some("alice"));
    }

    #[test]
    fn a_copy_takes_the_name_only_after_it_compared_equal() {
        let moved = |facts: Facts| target("alice", "/home/alice", "/home2", &facts).unwrap();
        let ids = |target: &Target, selinux| -> Vec<String> {
            steps(target, "alice", selinux)
                .into_iter()
                .map(|s| s.id)
                .collect()
        };
        let copy = moved(facts());
        assert_eq!(copy.staging, "/home2/.xpanel-move-alice");
        assert_eq!(ids(&copy, false), ["stop", "copy", "compare", "publish"]);
        let rename = moved(Facts {
            root_device: Some(1),
            space: None,
            ..facts()
        });
        assert_eq!(
            ids(&rename, true),
            ["stop", "context-rule", "move", "context"]
        );
        let relabel = steps(&copy, "alice", true).pop().unwrap();
        assert_eq!(
            relabel.argv,
            [
                "/usr/sbin/restorecon",
                "-R",
                "-e",
                "/home2/alice/.xpanel-probe",
                "--",
                "/home2/alice"
            ]
        );
        for step in steps(&copy, "alice", true) {
            crate::executor::LinuxHostExecutor::validate_argv(&step.argv).unwrap();
        }
    }
}
