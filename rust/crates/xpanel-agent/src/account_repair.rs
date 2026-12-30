//! Account Repair (home ownership) and Repair Mailbox Permissions (`~/mail` ownership and modes)
//! over saved account homes, run as host jobs. Ownership runs as root through
//! `find -execdir chown -h`, so a path component swapped for a symlink is never followed, and only
//! directories and single-link files are touched, so a hard link to a root file is left alone.
//! What containers wrote as one of the account's sub-ids is the account's own and keeps its owner.
//! Mail modes run as the account, which cannot change anything it could not already change.

use serde_json::{Value, json};
use xpanel_core::{ErrorCode, Result, StoredMessage};

use crate::account_runtime::subordinate_ids;
use crate::error::xpanel_err;
use crate::executor::LinuxHostExecutor;
use crate::host_jobs::{JobPlan, JobStep};
use crate::ports::{AccountRecord, is_account_home, is_valid_username};

/// One account repair job holds one step per account.
pub const MAX_REPAIR_ACCOUNTS: usize = 32;
/// Three mail steps per account; further accounts are paged into more jobs.
const MAIL_ACCOUNTS_PER_JOB: usize = 10;
const STEP_TIMEOUT_SECS: u64 = 1800;
const FIND: &str = "/usr/bin/find";
const CHOWN: &str = "/usr/bin/chown";
const CHMOD: &str = "/usr/bin/chmod";

/// The saved identity a repair works on; homes are checked against the account name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepairTarget {
    pub username: String,
    pub uid: String,
    pub gid: String,
    pub home: String,
    /// The first and last sub-ids of the account, for users and for groups.
    pub sub_uids: Vec<(u64, u64)>,
    pub sub_gids: Vec<(u64, u64)>,
}

impl RepairTarget {
    pub fn of(acc: &AccountRecord) -> Result<Self> {
        let a = &acc.account;
        let id = |v: u32| {
            (1000..=60000)
                .contains(&v)
                .then(|| v.to_string())
                .ok_or_else(|| {
                    xpanel_err(
                        ErrorCode::PreconditionFailed,
                        "the account ids are outside the account range",
                    )
                })
        };
        if !is_account_home(&a.home, &a.username) {
            return Err(xpanel_err(
                ErrorCode::PreconditionFailed,
                "the account home is not a canonical account home",
            ));
        }
        Ok(Self {
            username: a.username.clone(),
            uid: id(a.uid)?,
            gid: id(a.gid)?,
            home: a.home.clone(),
            sub_uids: sub_ids("/etc/subuid", &a.username, a.uid),
            sub_gids: sub_ids("/etc/subgid", &a.username, a.uid),
        })
    }

    fn mail(&self) -> String {
        format!("{}/mail", self.home)
    }
}

fn sub_ids(file: &str, user: &str, uid: u32) -> Vec<(u64, u64)> {
    let text = std::fs::read_to_string(file).unwrap_or_default();
    subordinate_ids(&text, user, uid)
        .filter(|(first, count)| *first > 0 && *count > 0)
        .map(|(first, count)| (first, first + count - 1))
        .collect()
}

/// `find` words for an owner (`-uid`) or group (`-gid`) that is neither the account nor one of its
/// sub-ids.
fn foreign(test: &str, id: &str, sub_ids: &[(u64, u64)]) -> Vec<String> {
    let mut words = vec!["!".to_owned(), test.to_owned(), id.to_owned()];
    for (first, last) in sub_ids {
        // `+n` is more than n and `-n` is less than n.
        let (over, under) = (format!("+{}", first - 1), format!("-{}", last + 1));
        words.extend(["!", "(", test, &over, test, &under, ")"].map(str::to_owned));
    }
    words
}

/// Paths under `root` not owned by the account. The probe mount point is skipped: systemd
/// owns it, and a chown of it would not survive the next unit start.
pub(crate) fn owner_match(root: &str, t: &RepairTarget) -> Vec<String> {
    let probe = xpanel_os::web::account_probe_target(&t.home);
    let mut words: Vec<String> = [
        root, "-xdev", "-path", &probe, "-prune", "-o", "!", "-type", "l", "(", "-type", "d", "-o",
        "-links", "1", ")", "(",
    ]
    .map(str::to_owned)
    .into();
    words.extend(foreign("-uid", &t.uid, &t.sub_uids));
    words.push("-o".to_owned());
    words.extend(foreign("-gid", &t.gid, &t.sub_gids));
    words.push(")".to_owned());
    words
}

/// `find -print` names each path it repairs, so the job log is the report.
pub fn owner_repair_argv(root: &str, t: &RepairTarget) -> Vec<String> {
    let mut argv = vec![FIND.to_owned()];
    argv.extend(owner_match(root, t));
    argv.extend(
        [
            "-print",
            "-execdir",
            CHOWN,
            "-h",
            &format!("{}:{}", t.uid, t.gid),
            "{}",
            "+",
        ]
        .map(str::to_owned),
    );
    argv
}

/// The same match with no effect: the first printed path is the evidence of a problem.
pub fn owner_check_argv(root: &str, t: &RepairTarget) -> Vec<String> {
    let mut argv = vec![FIND.to_owned()];
    argv.extend(owner_match(root, t));
    argv.extend(["-print", "-quit"].map(str::to_owned));
    argv
}

/// Mode repair of `~/mail` directories (`d`) or files (`f`), run as the account.
pub fn mail_mode_argv(t: &RepairTarget, kind: char) -> Vec<String> {
    let (modes, wanted) = if kind == 'd' {
        ("u+rwx,g-w,o-rwx", "-u=rwx")
    } else {
        ("u+rw,g-w,o-rwx", "-u=rw")
    };
    let mail = t.mail();
    [
        FIND,
        &mail,
        "-xdev",
        "-type",
        &kind.to_string(),
        "(",
        "-perm",
        "/g=w,o=rwx",
        "-o",
        "!",
        "-perm",
        wanted,
        ")",
        "-print",
        "-exec",
        CHMOD,
        modes,
        "{}",
        "+",
    ]
    .iter()
    .map(|s| (*s).to_owned())
    .collect()
}

/// Account names from `{ "accounts": [..] }`: 1 to `max`, distinct, valid.
pub fn account_names(body: &Value, max: usize) -> Result<Vec<String>> {
    let names: Vec<String> = body
        .get("accounts")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();
    let count = body
        .get("accounts")
        .and_then(Value::as_array)
        .map_or(0, Vec::len);
    let distinct: std::collections::BTreeSet<&String> = names.iter().collect();
    if names.is_empty()
        || names.len() != count
        || names.len() > max
        || distinct.len() != names.len()
        || !names.iter().all(|n| is_valid_username(n))
    {
        return Err(xpanel_err(
            ErrorCode::Validation,
            format!("choose 1 to {max} accounts"),
        ));
    }
    Ok(names)
}

/// The fixes a repair run applies: `ownership` (a host job) and `rerender` (a reconcile).
pub fn repair_fixes(body: &Value) -> Result<(bool, bool)> {
    let fixes = body.get("fixes").and_then(Value::as_array);
    let named = |f: &str| fixes.into_iter().flatten().any(|v| v == f);
    let known = fixes
        .is_some_and(|a| !a.is_empty() && a.iter().all(|v| v == "ownership" || v == "rerender"));
    if !known {
        return Err(xpanel_err(
            ErrorCode::Validation,
            "fixes must name ownership, rerender or both",
        ));
    }
    Ok((named("ownership"), named("rerender")))
}

/// Read-only ownership review: `ok`, `problem` with the first wrong path, or `unavailable`.
pub async fn ownership_preview(executor: &LinuxHostExecutor, targets: &[RepairTarget]) -> Value {
    let mut rows = Vec::with_capacity(targets.len());
    for t in targets {
        let res = executor
            .run_command(&owner_check_argv(&t.home, t))
            .await
            .ok();
        let sample = res
            .as_ref()
            .and_then(|r| r.stdout.lines().next())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let ownership = match (&res, &sample) {
            (Some(r), _) if !r.ok => "unavailable",
            (None, _) => "unavailable",
            (_, Some(_)) => "problem",
            _ => "ok",
        };
        rows.push(json!({ "username": t.username, "ownership": ownership, "sample": sample }));
    }
    json!({ "accounts": rows })
}

/// Re-runs every check after the last step; any printed path keeps the job failed.
fn verify_checks(
    executor: std::sync::Arc<LinuxHostExecutor>,
    checks: Vec<(String, Vec<String>)>,
) -> crate::host_jobs::Verify {
    Box::new(move || {
        Box::pin(async move {
            let mut results = Vec::with_capacity(checks.len());
            for (account, argv) in &checks {
                let ok = executor
                    .run_command(argv)
                    .await
                    .is_ok_and(|r| r.ok && r.stdout.trim().is_empty());
                results.push(json!({ "account": account, "ok": ok }));
            }
            if results.iter().all(|r| r["ok"] == true) {
                Ok(json!({ "checked": results.len(), "results": results }))
            } else {
                Err("ownership is still wrong after the repair".to_owned())
            }
        })
    })
}

pub fn ownership_plan(
    executor: std::sync::Arc<LinuxHostExecutor>,
    targets: &[RepairTarget],
) -> JobPlan {
    let names: Vec<&str> = targets.iter().map(|t| t.username.as_str()).collect();
    JobPlan {
        kind: "accounts.repair.ownership".to_owned(),
        summary: StoredMessage::new(
            "{count, plural, one {Restore file ownership for # account} other {Restore file ownership for # accounts}}",
            json!({ "count": targets.len() }),
        ),
        account_id: None,
        detail: json!({ "accounts": names }),
        steps: targets
            .iter()
            .enumerate()
            .map(|(i, t)| {
                JobStep::new(
                    &format!("owner-{}", i + 1),
                    StoredMessage::new(
                        "Restore file ownership for {user}",
                        json!({ "user": t.username }),
                    ),
                    owner_repair_argv(&t.home, t),
                    STEP_TIMEOUT_SECS,
                )
            })
            .collect(),
        on_failure: vec![],
        verify: Some(verify_checks(
            executor,
            targets
                .iter()
                .map(|t| (t.username.clone(), owner_check_argv(&t.home, t)))
                .collect(),
        )),
    }
}

/// Mail permission jobs, ten accounts each: ownership as root, then directory and file modes
/// as the account.
pub fn mail_plans(
    executor: &std::sync::Arc<LinuxHostExecutor>,
    targets: &[RepairTarget],
) -> Vec<JobPlan> {
    let total = targets.len();
    targets
        .chunks(MAIL_ACCOUNTS_PER_JOB)
        .enumerate()
        .map(|(n, chunk)| {
            let start = n * MAIL_ACCOUNTS_PER_JOB;
            let names: Vec<&str> = chunk.iter().map(|t| t.username.as_str()).collect();
            let steps = chunk
                .iter()
                .enumerate()
                .flat_map(|(i, t)| {
                    let mail = t.mail();
                    [
                        JobStep::new(
                            &format!("owner-{}", i + 1),
                            StoredMessage::new(
                                "Restore mail ownership for {user}",
                                json!({ "user": t.username }),
                            ),
                            owner_repair_argv(&mail, t),
                            STEP_TIMEOUT_SECS,
                        ),
                        JobStep::new(
                            &format!("directories-{}", i + 1),
                            StoredMessage::new(
                                "Repair mail directory modes for {user}",
                                json!({ "user": t.username }),
                            ),
                            mail_mode_argv(t, 'd'),
                            STEP_TIMEOUT_SECS,
                        )
                        .as_user(&t.username),
                        JobStep::new(
                            &format!("files-{}", i + 1),
                            StoredMessage::new(
                                "Repair mail file modes for {user}",
                                json!({ "user": t.username }),
                            ),
                            mail_mode_argv(t, 'f'),
                            STEP_TIMEOUT_SECS,
                        )
                        .as_user(&t.username),
                    ]
                })
                .collect();
            JobPlan {
                kind: "mail.maintenance.repair-permissions".to_owned(),
                summary: StoredMessage::new(
                    "Repair mail permissions for accounts {first} to {last} of {total}",
                    json!({ "first": start + 1, "last": start + chunk.len(), "total": total }),
                ),
                account_id: None,
                detail: json!({ "accounts": names }),
                steps,
                on_failure: vec![],
                verify: Some(verify_checks(
                    executor.clone(),
                    chunk
                        .iter()
                        .map(|t| (t.username.clone(), owner_check_argv(&t.mail(), t)))
                        .collect(),
                )),
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn target() -> RepairTarget {
        RepairTarget::of(&crate::staging::tests::account()).unwrap()
    }

    #[test]
    fn ownership_repair_never_follows_links_and_names_each_path() {
        let t = target();
        assert_eq!(
            owner_repair_argv(&t.home, &t),
            [
                "/usr/bin/find",
                "/home/alice",
                "-xdev",
                "-path",
                "/home/alice/.xpanel-probe",
                "-prune",
                "-o",
                "!",
                "-type",
                "l",
                "(",
                "-type",
                "d",
                "-o",
                "-links",
                "1",
                ")",
                "(",
                "!",
                "-uid",
                "1001",
                "-o",
                "!",
                "-gid",
                "1001",
                ")",
                "-print",
                "-execdir",
                "/usr/bin/chown",
                "-h",
                "1001:1001",
                "{}",
                "+",
            ]
        );
        let check = owner_check_argv(&t.mail(), &t);
        assert_eq!(check[1], "/home/alice/mail");
        assert_eq!(&check[check.len() - 2..], ["-print", "-quit"]);
    }

    #[test]
    fn files_of_the_accounts_containers_keep_their_owner() {
        use std::os::unix::fs::MetadataExt as _;
        let dir = crate::test_dir::TestDir::new("xpanel-owner-repair");
        std::fs::write(dir.join("ibdata1"), "x").unwrap();
        let me = std::fs::metadata(&dir).unwrap();
        let (uid, gid) = (u64::from(me.uid()), u64::from(me.gid()));
        let found = |sub_uids: Vec<(u64, u64)>| {
            let t = RepairTarget {
                uid: "59999".to_owned(),
                gid: "59999".to_owned(),
                sub_uids,
                sub_gids: vec![(gid, gid)],
                ..target()
            };
            let argv = owner_check_argv(dir.to_str().unwrap(), &t);
            let out = std::process::Command::new(&argv[0])
                .args(&argv[1..])
                .output()
                .unwrap();
            assert!(out.status.success(), "{out:?}");
            !out.stdout.is_empty()
        };
        assert!(!found(vec![(uid, uid)]));
        assert!(!found(vec![(1, 2), (uid - 1, uid + 1)]));
        assert!(found(vec![(uid + 1, uid + 65536)]));
        assert!(found(vec![]));
    }

    #[test]
    fn mail_modes_run_as_the_account() {
        let exec = std::sync::Arc::new(LinuxHostExecutor::default());
        let plans = mail_plans(&exec, &[target()]);
        assert_eq!(plans.len(), 1);
        let steps = &plans[0].steps;
        assert_eq!(steps.len(), 3);
        assert_eq!(steps[0].run_as, None);
        assert_eq!(steps[1].run_as.as_deref(), Some("alice"));
        assert_eq!(
            steps[2].argv,
            [
                "/usr/bin/find",
                "/home/alice/mail",
                "-xdev",
                "-type",
                "f",
                "(",
                "-perm",
                "/g=w,o=rwx",
                "-o",
                "!",
                "-perm",
                "-u=rw",
                ")",
                "-print",
                "-exec",
                "/usr/bin/chmod",
                "u+rw,g-w,o-rwx",
                "{}",
                "+",
            ]
        );
        let many: Vec<RepairTarget> = (0..23).map(|_| target()).collect();
        assert_eq!(mail_plans(&exec, &many).len(), 3);
    }

    #[test]
    fn repair_requests_are_bounded_and_explicit() {
        assert_eq!(
            account_names(&json!({ "accounts": ["alice", "bob"] }), 32).unwrap(),
            ["alice", "bob"]
        );
        for bad in [
            json!({}),
            json!({ "accounts": [] }),
            json!({ "accounts": ["alice", "alice"] }),
            json!({ "accounts": ["Root!"] }),
            json!({ "accounts": [1] }),
        ] {
            assert!(account_names(&bad, 32).is_err(), "{bad}");
        }
        assert_eq!(
            repair_fixes(&json!({ "fixes": ["ownership"] })).unwrap(),
            (true, false)
        );
        assert_eq!(
            repair_fixes(&json!({ "fixes": ["ownership", "rerender"] })).unwrap(),
            (true, true)
        );
        assert!(repair_fixes(&json!({ "fixes": [] })).is_err());
        assert!(repair_fixes(&json!({ "fixes": ["chmod"] })).is_err());
        assert!(repair_fixes(&json!({})).is_err());
    }

    #[test]
    fn foreign_homes_and_system_ids_are_refused() {
        let mut acc = crate::staging::tests::account();
        acc.account.home = "/root".to_owned();
        assert!(RepairTarget::of(&acc).is_err());
        let mut acc = crate::staging::tests::account();
        acc.account.uid = 0;
        assert!(RepairTarget::of(&acc).is_err());
    }
}
