//! Files as they arrive. The kernel tells of every file that was written and closed on the disks
//! of the websites; those of a website are read soon after, by the same confined helper and the
//! same rules as every night. The kernel only tells: no program ever waits for this, and root
//! never reads what is in a file.
//!
//! What this cannot see, the nightly check does: a file while the watch was off or had too much
//! to do, and one that was given its name long after it was written.

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::os::fd::{AsRawFd, BorrowedFd};
use std::os::unix::fs::MetadataExt;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use nix::errno::Errno;
use nix::fcntl::AT_FDCWD;
use nix::sys::fanotify::{EventFFlags, Fanotify, FanotifyEvent, InitFlags, MarkFlags, MaskFlags};
use nix::sys::stat::{SFlag, fstat};
use serde::Serialize;
use time::OffsetDateTime;
use tokio::io::unix::AsyncFd;
use tokio::sync::{Notify, watch};
use xpanel_core::Result;
use xpanel_core::file_kinds::{is_picture, is_program, is_setting};
use xpanel_core::protocol::AccountFileRequest;

use super::scan::{self, Plugins};
use super::{
    PLACE, Record, WRITES, accounts, clean, helper, iso, policy, roots_of, snapshot, turn,
};
use crate::ports::AccountRecord;
use crate::routes::AgentAppState;

/// A program that receives a file often writes it under another name first.
const SETTLE: Duration = Duration::from_secs(2);
/// An account whose website writes programs all the time, as a cache does, is read this often.
const AGAIN: Duration = Duration::from_secs(10);
/// The accounts and disks are looked up again after this long.
const KNOWN_FOR: Duration = Duration::from_secs(60);
const DISKS_AGAIN: Duration = Duration::from_secs(600);
/// Written files that wait for their last name, each with a descriptor.
const MOST_HELD: usize = 512;
/// Files that wait to be read.
const MOST_WAITING: usize = 20_000;
/// Those of one account, so that a busy one leaves room for the others.
const MOST_WAITING_EACH: usize = 5_000;
/// Files one call of the helper reads.
const MOST_READ: usize = 500;

/// What the page shows; it comes from the kernel's answer, not from the setting.
#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Watch {
    /// `off`, `watching` or `unavailable`.
    state: &'static str,
    /// Why it is not available: `kernel` or `refused`.
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<&'static str>,
    since: Option<String>,
    /// Files read since then.
    files: u64,
    /// When more arrived than could be read; the nightly check reads those.
    missed_at: Option<String>,
}

static WATCH: Mutex<Option<Watch>> = Mutex::new(None);
/// The setting changed.
static CHANGED: Notify = Notify::const_new();

pub(super) fn watch() -> Watch {
    let watch = WATCH.lock().unwrap_or_else(|e| e.into_inner());
    watch.clone().unwrap_or(Watch {
        state: "off",
        ..Default::default()
    })
}

fn say(change: impl FnOnce(&mut Watch)) {
    let mut watch = WATCH.lock().unwrap_or_else(|e| e.into_inner());
    change(watch.get_or_insert_default());
}

pub(super) fn changed() {
    CHANGED.notify_one();
}

/// Puts a file among those that wait to be read; false when there is no room for it.
fn queue<P: Ord>(waiting: &mut BTreeMap<u32, BTreeSet<P>>, user: u32, place: P) -> bool {
    let all = waiting.values().map(BTreeSet::len).sum::<usize>();
    let own = waiting.get(&user).map_or(0, BTreeSet::len);
    if all >= MOST_WAITING || own >= MOST_WAITING_EACH {
        return false;
    }
    waiting.entry(user).or_default().insert(place);
    true
}

fn missed() {
    say(|w| w.missed_at = Some(iso(OffsetDateTime::now_utc())));
}

/// The accounts by the user their files belong to, with the folders of their websites.
#[derive(Default)]
struct Known {
    by_user: HashMap<u32, (AccountRecord, Vec<String>)>,
    at: Option<Instant>,
}

impl Known {
    fn read(&mut self, state: &AgentAppState) -> Result<()> {
        if self.at.is_some_and(|at| at.elapsed() < KNOWN_FOR) {
            return Ok(());
        }
        let snapshot = snapshot(state)?;
        self.by_user = accounts(&snapshot)
            .into_iter()
            .map(|acc| {
                let roots = roots_of(&snapshot, &acc);
                (acc.account.uid, (acc, roots))
            })
            .collect();
        self.at = Some(Instant::now());
        Ok(())
    }

    /// The website's folder and the file in it, for a file worth reading.
    fn place(&self, uid: u32, path: &str) -> Option<(String, String)> {
        let (acc, roots) = self.by_user.get(&uid)?;
        let inside = path.strip_prefix(acc.account.home.trim_end_matches('/'))?;
        let inside = inside.strip_prefix('/')?;
        let within = |root: &&String| {
            inside
                .strip_prefix(root.as_str())
                .is_some_and(|rest| rest.starts_with('/'))
        };
        let root = roots.iter().find(within)?;
        let file = &inside[root.len() + 1..];
        (is_program(file) || is_setting(file) || is_picture(file))
            .then(|| (root.clone(), file.to_owned()))
    }
}

/// The user of a written file that is a regular one and not empty.
fn owner(fd: BorrowedFd<'_>) -> Option<u32> {
    let stat = fstat(fd).ok()?;
    let regular = SFlag::from_bits_truncate(stat.st_mode) & SFlag::S_IFMT == SFlag::S_IFREG;
    (regular && stat.st_size > 0).then_some(stat.st_uid)
}

/// The name a written file has now; none once it was deleted.
fn name(fd: BorrowedFd<'_>) -> Option<String> {
    let path = std::fs::read_link(format!("/proc/self/fd/{}", fd.as_raw_fd())).ok()?;
    let path = path.into_os_string().into_string().ok()?;
    (!path.ends_with(" (deleted)")).then_some(path)
}

struct Arrivals {
    group: AsyncFd<Fanotify>,
    /// The disks that are watched, by their number.
    disks: BTreeSet<u64>,
    known: Known,
    held: VecDeque<(Instant, u32, FanotifyEvent)>,
    /// Files to read, by the user of their account.
    waiting: BTreeMap<u32, BTreeSet<(String, String)>>,
    read_at: HashMap<u32, Instant>,
}

impl Arrivals {
    fn begin(state: &AgentAppState) -> std::result::Result<Self, &'static str> {
        let flags = InitFlags::FAN_CLASS_NOTIF | InitFlags::FAN_CLOEXEC | InitFlags::FAN_NONBLOCK;
        let files = EventFFlags::O_RDONLY | EventFFlags::O_LARGEFILE | EventFFlags::O_CLOEXEC;
        let why = |e: Errno| match e {
            Errno::EPERM | Errno::EACCES => "refused",
            _ => "kernel",
        };
        let group = Fanotify::init(flags, files).map_err(why)?;
        let mut arrivals = Self {
            // SAFETY: `Fanotify` owns its one descriptor and closes it only as it is dropped.
            group: unsafe { AsyncFd::register(group) }.map_err(|_| "kernel")?,
            disks: BTreeSet::new(),
            known: Known::default(),
            held: VecDeque::new(),
            waiting: BTreeMap::new(),
            read_at: HashMap::new(),
        };
        if let Err(e) = arrivals.known.read(state) {
            tracing::warn!(error = %e.message, "the websites to watch were not read");
        }
        arrivals.watch_disks().map_err(why)?;
        Ok(arrivals)
    }

    /// Watches the disk of every home. A whole disk or nothing: a program in a unit with folders
    /// of its own writes past the watch of a single mount.
    fn watch_disks(&mut self) -> nix::Result<()> {
        for (acc, _) in self.known.by_user.values() {
            let home = acc.account.home.as_str();
            let Ok(about) = std::fs::metadata(home) else {
                continue;
            };
            if self.disks.contains(&about.dev()) {
                continue;
            }
            self.group.get_ref().mark(
                MarkFlags::FAN_MARK_ADD | MarkFlags::FAN_MARK_FILESYSTEM,
                MaskFlags::FAN_CLOSE_WRITE,
                AT_FDCWD,
                Some(home),
            )?;
            self.disks.insert(about.dev());
        }
        Ok(())
    }

    /// Takes everything the kernel has to tell.
    fn take(&mut self) {
        loop {
            let events = match self.group.get_ref().read_events() {
                Ok(events) if !events.is_empty() => events,
                Err(Errno::EINTR) => continue,
                _ => return,
            };
            for event in events {
                let Some(user) = event.fd().map(owner) else {
                    // The queue of the kernel ran over.
                    missed();
                    continue;
                };
                let Some(user) = user.filter(|u| self.known.by_user.contains_key(u)) else {
                    continue;
                };
                if self.held.len() < MOST_HELD {
                    self.held.push_back((Instant::now(), user, event));
                } else {
                    // Without a descriptor the name of now has to do.
                    self.wait(user, &event);
                }
            }
        }
    }

    fn wait(&mut self, user: u32, event: &FanotifyEvent) {
        let Some(place) = event
            .fd()
            .and_then(name)
            .and_then(|path| self.known.place(user, &path))
        else {
            return;
        };
        if !queue(&mut self.waiting, user, place) {
            missed();
        }
    }

    fn settle(&mut self) {
        while self
            .held
            .front()
            .is_some_and(|(at, _, _)| at.elapsed() >= SETTLE)
        {
            if let Some((_, user, event)) = self.held.pop_front() {
                self.wait(user, &event);
            }
        }
    }

    /// Reads what waits, one account after another.
    async fn read(&mut self, state: &Arc<AgentAppState>, shutdown: &watch::Receiver<bool>) {
        self.read_at.retain(|_, at| at.elapsed() < AGAIN);
        let due: Vec<u32> = self
            .waiting
            .keys()
            .filter(|user| !self.read_at.contains_key(user))
            .copied()
            .collect();
        for user in due {
            // A cleaning or an update writes the same records; it does not take long.
            if PLACE.now().is_some_and(|work| work.kind != "check") {
                return;
            }
            if *shutdown.borrow()
                || state.fenced.load(Ordering::SeqCst)
                || state.lifecycle.is_fenced()
            {
                return;
            }
            // For each account anew: an upgrade waits for whoever holds it.
            let Ok(_writer) = crate::try_enter_writer_async(&state.admission).await else {
                return;
            };
            let Some(files) = self.waiting.remove(&user) else {
                continue;
            };
            let Some((acc, _)) = self.known.by_user.get(&user) else {
                continue;
            };
            self.read_at.insert(user, Instant::now());
            let count = files.len() as u64;
            match look(state, acc, files).await {
                Ok(()) => say(|w| w.files += count),
                Err(e) => {
                    tracing::warn!(account = %acc.account.username, error = %e.message, "new files not checked");
                    missed();
                }
            }
            // What arrived meanwhile leaves the kernel's queue before it runs over.
            self.take();
        }
    }
}

/// Reads the new files of one account and writes down what they hold.
async fn look(
    state: &Arc<AgentAppState>,
    acc: &AccountRecord,
    files: BTreeSet<(String, String)>,
) -> Result<()> {
    let now = iso(OffsetDateTime::now_utc());
    let mut by_root: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (root, file) in files {
        by_root.entry(root).or_default().push(file);
    }
    let mut certain = false;
    for (root, files) in by_root {
        let mut plugins = Plugins::new(state, acc);
        let mut found = Vec::new();
        for some in files.chunks(MOST_READ) {
            let mut left = some.to_vec();
            while !left.is_empty() {
                let request = AccountFileRequest::ScanFiles {
                    path: root.clone(),
                    files: left.clone(),
                };
                let answer = helper(state, acc, request).await?;
                found.extend(plugins.of(&root, &answer, &now).await);
                let read = answer["read"].as_u64().unwrap_or(0) as usize;
                left.drain(..read.clamp(1, left.len()));
            }
        }
        let _one = WRITES.lock().await;
        let mut record = Record::read(&acc.account.id)?;
        certain |= scan::arrived(&mut record, &root, &files, found);
        record.write(&acc.account.id)?;
    }
    if certain
        && policy(state)?.clean
        && let Ok(turn) = turn("clean", 1)
    {
        turn.at(&acc.account.username, 0);
        clean::certain(state, &turn, acc).await;
    }
    Ok(())
}

/// Watches while the setting is on, and says so on the page.
pub(crate) fn spawn(
    state: Arc<AgentAppState>,
    mut shutdown: watch::Receiver<bool>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        while !*shutdown.borrow() {
            if policy(&state).is_ok_and(|p| p.arrival) {
                follow(&state, &mut shutdown).await;
                continue;
            }
            *WATCH.lock().unwrap_or_else(|e| e.into_inner()) = None;
            tokio::select! {
                () = CHANGED.notified() => {}
                _ = shutdown.changed() => {}
            }
        }
    })
}

async fn follow(state: &Arc<AgentAppState>, shutdown: &mut watch::Receiver<bool>) {
    let mut arrivals = match Arrivals::begin(state) {
        Ok(arrivals) => arrivals,
        Err(reason) => {
            tracing::warn!(reason, "new files are not watched on this server");
            say(|w| {
                *w = Watch {
                    state: "unavailable",
                    reason: Some(reason),
                    ..Default::default()
                };
            });
            tokio::select! {
                () = CHANGED.notified() => {}
                _ = shutdown.changed() => {}
            }
            return;
        }
    };
    say(|w| {
        *w = Watch {
            state: "watching",
            since: Some(iso(OffsetDateTime::now_utc())),
            ..Default::default()
        };
    });
    let mut disks_at = Instant::now();
    loop {
        let busy = !arrivals.held.is_empty() || !arrivals.waiting.is_empty();
        tokio::select! {
            ready = arrivals.group.readable() => match ready {
                Ok(mut ready) => ready.clear_ready(),
                Err(_) => return,
            },
            () = tokio::time::sleep(Duration::from_secs(1)), if busy => {}
            () = tokio::time::sleep(DISKS_AGAIN) => {}
            () = CHANGED.notified() => return,
            _ = shutdown.changed() => return,
        }
        // Once a second at most: the kernel joins what happens to one file meanwhile.
        tokio::time::sleep(Duration::from_secs(1)).await;
        if let Err(e) = arrivals.known.read(state) {
            tracing::warn!(error = %e.message, "the websites to watch were not read");
        }
        if disks_at.elapsed() >= DISKS_AGAIN {
            disks_at = Instant::now();
            if arrivals.watch_disks().is_err() {
                // It begins again, and says so when a disk cannot be watched.
                return;
            }
        }
        arrivals.take();
        arrivals.settle();
        arrivals.read(state, shutdown).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::account_software::tests::account;

    #[test]
    fn a_busy_account_leaves_room_for_the_others() {
        let mut waiting = BTreeMap::new();
        assert!((0..MOST_WAITING_EACH).all(|n| queue(&mut waiting, 1, n)));
        assert!(!queue(&mut waiting, 1, MOST_WAITING_EACH));
        assert!(queue(&mut waiting, 2, 0));
    }

    #[test]
    fn only_what_can_harm_a_website_is_read() {
        let mut known = Known::default();
        let mut acc = account();
        acc.account.uid = 1201;
        acc.account.home = "/home/sami".to_owned();
        let roots = vec!["public_html".to_owned(), "shop".to_owned()];
        known.by_user.insert(1201, (acc, roots));
        let place = |path: &str| known.place(1201, path);
        let read = |root: &str, file: &str| Some((root.to_owned(), file.to_owned()));
        assert_eq!(
            place("/home/sami/public_html/a/b.php"),
            read("public_html", "a/b.php")
        );
        assert_eq!(
            place("/home/sami/shop/.htaccess"),
            read("shop", ".htaccess")
        );
        for other in [
            "/home/sami/public_html/a.css",
            "/home/sami/public_html_old/a.php",
            "/home/sami/mail/a.php",
            "/home/samira/public_html/a.php",
            "/tmp/a.php",
        ] {
            assert_eq!(place(other), None, "{other}");
        }
        assert_eq!(known.place(1202, "/home/sami/shop/a.php"), None);
    }

    #[test]
    fn a_written_file_is_known_by_its_last_name() {
        use std::os::fd::AsFd;
        let folder = std::env::temp_dir().join(format!("xp-arrival-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&folder).unwrap();
        let (part, whole) = (folder.join("a.part"), folder.join("a.php"));
        std::fs::write(&part, "x").unwrap();
        let file = std::fs::File::open(&part).unwrap();
        assert!(owner(file.as_fd()).is_some());
        std::fs::rename(&part, &whole).unwrap();
        assert_eq!(name(file.as_fd()).as_deref(), whole.to_str());
        std::fs::remove_file(&whole).unwrap();
        assert_eq!(name(file.as_fd()), None);
        std::fs::remove_dir_all(&folder).unwrap();
    }
}
