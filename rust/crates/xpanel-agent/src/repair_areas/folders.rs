//! Customers' files with a wrong owner, and files everybody on the server may write. One walk of
//! each home finds both. What a file was before is kept, so that it can be put back.

use std::collections::BTreeMap;
use std::fs::File;
use std::io::{BufRead, BufReader, BufWriter, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use nix::fcntl::{AT_FDCWD, AtFlags, OFlag, OpenHow, ResolveFlag, openat2};
use nix::unistd::{Gid, Uid, fchownat};
use serde::{Deserialize, Serialize};
use serde_json::json;
use xpanel_core::Result;

use super::{Found, Need, Outcome, Step, Undo, failed, kept, make_kept, patient};
use crate::account_repair::{RepairTarget, owner_check_argv, owner_match, owner_repair_argv};
use crate::executor::{CommandResult, LinuxHostExecutor};
use crate::ports::AccountRecord;
use crate::routes::AgentAppState;

/// The rest of the accounts waits for the next look after this long.
const BUDGET: Duration = Duration::from_secs(60 * 60);
/// A repair of more files than this is not written down one by one, and cannot be taken back.
const LISTED: usize = 200_000;
const SHOWN: usize = 5;
const LIST: &str = "files.jsonl";

const OWNER: &str = "files-owner";
const OPEN: &str = "files-open";

/// The `find` words of files and folders of the account that everybody may write; a folder with
/// the sticky bit is meant to be so.
fn open_match(t: &RepairTarget) -> Vec<String> {
    let words = [
        "(", "-type", "f", "-o", "-type", "d", ")", "-uid", &t.uid, "-perm", "-0002", "!", "-perm",
        "-1000",
    ];
    words.map(str::to_owned).into()
}

/// One walk that prints both kinds, a file that is both only as the first.
fn walk_argv(t: &RepairTarget) -> Vec<String> {
    let line = |mark: &str| format!("{mark} %U %G %m %D %i %p\\n");
    let mut argv = vec!["/usr/bin/find".to_owned()];
    argv.extend(owner_match(&t.home, t));
    argv.extend(["-printf".to_owned(), line("owner"), "-o".to_owned()]);
    argv.extend(open_match(t));
    argv.extend(["-printf".to_owned(), line("open")]);
    argv
}

/// A file as it was before the repair, and the moment the repair changed it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Was {
    path: String,
    uid: u32,
    gid: u32,
    mode: u32,
    dev: u64,
    ino: u64,
    changed: (i64, i64),
}

/// One line of the walk: whether it is of files everybody may write, and the file.
fn read_line(line: &str) -> Option<(&'static str, Was)> {
    let mut fields = line.splitn(7, ' ');
    let kind = match fields.next()? {
        "owner" => OWNER,
        "open" => OPEN,
        _ => return None,
    };
    let mut next = || fields.next();
    let was = Was {
        uid: next()?.parse().ok()?,
        gid: next()?.parse().ok()?,
        mode: u32::from_str_radix(next()?, 8).ok()?,
        dev: next()?.parse().ok()?,
        ino: next()?.parse().ok()?,
        path: next()?.to_owned(),
        changed: (0, 0),
    };
    Some((kind, was))
}

/// Walks one home. The names are as `find` prints them; a name with a line break is left out of
/// the list, never out of the repair.
async fn walk(
    exec: &LinuxHostExecutor,
    t: &RepairTarget,
    each: &mut (dyn FnMut(&'static str, Was) + Send),
) -> Result<CommandResult> {
    let mut line = |line: &str| {
        if let Some((kind, was)) = read_line(line) {
            each(kind, was);
        }
    };
    exec.run_command_lines_as(&walk_argv(t), None, &mut line)
        .await
}

/// The answer of a walk that came to its end. `find` says 1 when a file went away meanwhile or
/// cannot be read; that is an end too.
fn ended(done: CommandResult) -> Result<CommandResult> {
    match done.code {
        0 | 1 => Ok(done),
        _ => Err(failed("files_left", done.stderr.trim())),
    }
}

/// The accounts, beginning after the one the last look ended with.
fn in_turn(state: &AgentAppState, after: &str) -> Result<Vec<AccountRecord>> {
    let mut all = crate::site_cleaner::snapshot(state)?.accounts;
    all.sort_by(|a, b| a.account.username.cmp(&b.account.username));
    let first = all.partition_point(|a| a.account.username.as_str() <= after);
    let many = all.len();
    all.rotate_left(first % many.max(1));
    Ok(all)
}

pub(super) async fn look(state: &AgentAppState, before: &Found) -> Result<Found> {
    let all = in_turn(state, before.facts["after"].as_str().unwrap_or_default())?;
    let (exec, start) = (patient(state), Instant::now());
    let mut steps: Vec<Step> = Vec::new();
    let (mut seen, mut after, mut unread) = (Vec::new(), None, 0);
    for acc in &all {
        let name = &acc.account.username;
        if start.elapsed() > BUDGET {
            break;
        }
        after = Some(name.clone());
        seen.push(name.clone());
        let Ok(target) = RepairTarget::of(acc) else {
            unread += 1;
            continue;
        };
        let mut found: BTreeMap<&str, (u64, Vec<String>)> = BTreeMap::new();
        let home = format!("{}/", target.home);
        let mut each = |kind, was: Was| {
            let (count, names) = found.entry(kind).or_default();
            *count += 1;
            if names.len() < SHOWN {
                let inside = was.path.strip_prefix(&home).unwrap_or(&was.path);
                names.push(inside.to_owned());
            }
        };
        if !walk(&exec, &target, &mut each).await?.ok {
            unread += 1;
        }
        steps.extend(found.into_iter().map(|(kind, (count, names))| Step {
            count: Some(count),
            names,
            undo: count <= LISTED as u64,
            ..Step::new(kind, name, Need::Soon)
        }));
    }
    let whole = seen.len() == all.len();
    // What an earlier look found in the accounts this one did not reach.
    let known = |s: &&Step| all.iter().any(|a| a.account.username == s.what);
    let earlier = before.steps.iter().filter(|s| !seen.contains(&s.what));
    steps.extend(earlier.filter(known).cloned());
    let facts = json!({
        "accounts": all.len(), "checked": seen.len(), "unread": unread,
        "after": after.filter(|_| !whole),
    });
    Ok(Found::new(steps, facts))
}

pub(super) async fn act(state: &Arc<AgentAppState>, step: &Step, id: &str) -> Result<Outcome> {
    let snapshot = crate::site_cleaner::snapshot(state)?;
    let acc = snapshot
        .accounts
        .iter()
        .find(|a| a.account.username == step.what)
        .ok_or_else(|| failed("gone", &step.what))?;
    let target = RepairTarget::of(acc)?;
    let exec = &patient(state);
    let (mut list, mut count) = (Vec::new(), 0u64);
    let mut each = |kind, was: Was| {
        if kind == step.kind {
            count += 1;
            if list.len() <= LISTED {
                list.push(was);
            }
        }
    };
    ended(walk(exec, &target, &mut each).await?)?;
    if count == 0 {
        return Ok(Outcome {
            count: Some(0),
            ..Outcome::default()
        });
    }
    let undo = list.len() <= LISTED;
    if undo {
        write_list(&make_kept(id)?, &list)?;
    }
    let still = if step.kind == OWNER {
        let argv = owner_repair_argv(&target.home, &target);
        let changed = exec.run_command_lines_as(&argv, None, &mut |_| {}).await?;
        let check = owner_check_argv(&target.home, &target);
        ended(changed)?;
        ended(exec.run_command(&check).await?)?
    } else {
        // As the account: a link put in the place of a file then reaches only its own files.
        let mut argv = vec!["/usr/bin/find".to_owned(), target.home.clone()];
        argv.push("-xdev".to_owned());
        argv.extend(open_match(&target));
        let change = ["-execdir", "/usr/bin/chmod", "o-w", "--", "{}", "+"];
        argv.extend(change.map(str::to_owned));
        ended(exec.run_command_as(&argv, Some(&target.username)).await?)?;
        argv.truncate(argv.len() - change.len());
        argv.extend(["-print", "-quit"].map(str::to_owned));
        ended(exec.run_command_as(&argv, Some(&target.username)).await?)?
    };
    if undo {
        for was in &mut list {
            was.changed = now_of(was);
        }
        write_list(&kept(id), &list)?;
    }
    if !still.stdout.trim().is_empty() {
        return Err(failed("files_left", still.stdout.trim()));
    }
    Ok(Outcome {
        count: Some(count),
        undo: undo.then_some(Undo::Files),
        ..Outcome::default()
    })
}

/// When the file last changed, as long as its name still leads to it.
fn now_of(was: &Was) -> (i64, i64) {
    match std::fs::symlink_metadata(xpanel_core::file_names::on_disk(&was.path)) {
        Ok(m) if (m.dev(), m.ino()) == (was.dev, was.ino) => (m.ctime(), m.ctime_nsec()),
        _ => (0, 0),
    }
}

fn write_list(folder: &Path, list: &[Was]) -> Result<()> {
    let write = || -> std::io::Result<()> {
        let mut to = BufWriter::new(File::create(folder.join(LIST))?);
        for was in list {
            serde_json::to_writer(&mut to, was)?;
            to.write_all(b"\n")?;
        }
        to.into_inner()?.sync_all()
    };
    write().map_err(|e| failed("keep_failed", &e.to_string()))
}

/// Gives a file back the owner and mode it had, unless anything changed it since the repair. The
/// way to it may not lead over a link, and the file is held open, so that it is the same one.
fn give_back(was: &Was) -> std::io::Result<bool> {
    let how = OpenHow::new()
        .flags(OFlag::O_PATH | OFlag::O_NOFOLLOW | OFlag::O_CLOEXEC)
        .resolve(ResolveFlag::RESOLVE_NO_SYMLINKS);
    let file = File::from(openat2(
        AT_FDCWD,
        &xpanel_core::file_names::on_disk(&was.path),
        how,
    )?);
    let now = file.metadata()?;
    let same = (now.dev(), now.ino()) == (was.dev, was.ino)
        && (now.ctime(), now.ctime_nsec()) == was.changed
        && (now.is_dir() || (now.is_file() && now.nlink() == 1));
    if !same {
        return Ok(false);
    }
    if (now.uid(), now.gid()) != (was.uid, was.gid) {
        let (uid, gid) = (Uid::from_raw(was.uid), Gid::from_raw(was.gid));
        fchownat(&file, "", Some(uid), Some(gid), AtFlags::AT_EMPTY_PATH)?;
    }
    if now.mode() & 0o7777 != was.mode & 0o1777 {
        use std::os::unix::fs::PermissionsExt;
        // Never the bits that let a program run as somebody else.
        let mode = std::fs::Permissions::from_mode(was.mode & 0o1777);
        std::fs::set_permissions(format!("/proc/self/fd/{}", file.as_raw_fd()), mode)?;
    }
    Ok(true)
}

pub(super) async fn put_back(folder: &Path) -> Result<()> {
    let list = folder.join(LIST);
    let work = move || -> std::io::Result<(u64, u64)> {
        let (mut back, mut left) = (0, 0);
        for line in BufReader::new(File::open(list)?).lines() {
            let was: Was = serde_json::from_str(&line?)?;
            match give_back(&was) {
                Ok(true) => back += 1,
                _ => left += 1,
            }
        }
        Ok((back, left))
    };
    let done = tokio::task::spawn_blocking(work).await;
    match done.map_err(std::io::Error::other).and_then(|r| r) {
        Ok((0, _)) => Err(failed("files_changed", "every file changed since")),
        Ok((back, left)) => {
            tracing::info!(back, left, "owners and modes put back");
            Ok(())
        }
        Err(e) => Err(failed("undo_failed", &e.to_string())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_line_of_the_walk_names_a_file_with_spaces() {
        let (kind, was) = read_line("open 1001 1001 666 2049 77 /home/a/www/my file.php").unwrap();
        assert_eq!((kind, was.path.as_str()), (OPEN, "/home/a/www/my file.php"));
        assert_eq!((was.uid, was.mode, was.ino), (1001, 0o666, 77));
        assert!(read_line("rest of a name with a line break").is_none());
        assert!(read_line("owner 0 0 644 2049").is_none());
    }

    #[test]
    fn a_file_gets_its_mode_back_only_while_nothing_changed_it() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let dir = std::env::temp_dir().join(format!("xpanel-modes-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&dir).unwrap();
        let dir = dir.canonicalize().unwrap();
        let path = dir.join("a.php");
        std::fs::write(&path, "x").unwrap();
        let set = |mode| {
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).unwrap();
        };
        let mode = || std::fs::metadata(&path).unwrap().mode() & 0o7777;
        set(0o644);
        let meta = std::fs::metadata(&path).unwrap();
        let mut was = Was {
            path: path.display().to_string(),
            uid: meta.uid(),
            gid: meta.gid(),
            mode: 0o4666,
            dev: meta.dev(),
            ino: meta.ino(),
            changed: (0, 0),
        };
        assert!(!give_back(&was).unwrap(), "changed since the repair");
        was.changed = now_of(&was);
        assert!(give_back(&was).unwrap());
        assert_eq!(mode(), 0o666, "without the bit that runs it as its owner");
        // The same file over a link is refused.
        let link = dir.join("link");
        symlink(&dir, &link).unwrap();
        was.changed = now_of(&was);
        was.path = link.join("a.php").display().to_string();
        assert!(give_back(&was).is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
