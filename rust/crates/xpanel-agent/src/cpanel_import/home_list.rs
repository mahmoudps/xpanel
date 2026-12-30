//! What a sync before the cut-over brings: the source's files against those of the home here, by
//! name, size and time. A date alone does not tell: a file unpacked from an archive, copied with
//! its date or renamed with its folder is older than the last copy and was never sent.
//!
//! tar itself lists both sides, with the options that pack them. It writes the archive to
//! `/dev/null` and reads no file for that, so a list costs the names alone.

use std::collections::HashMap;
use std::ffi::OsStr;
use std::io::{BufRead as _, Cursor};
use std::os::unix::ffi::{OsStrExt as _, OsStringExt as _};
use std::os::unix::fs::MetadataExt as _;

use super::formats::{self, Source, Walk};
use super::*;

/// What has tar list what it would pack, one file a line.
pub(crate) const LIST: [&str; 9] = [
    "--create",
    "--file=/dev/null",
    "--verbose",
    "--verbose",
    "--full-time",
    "--utc",
    "--numeric-owner",
    "--one-file-system",
    "--quoting-style=c",
];

/// The file of a listed account's settings that holds its list.
const LISTING: &[u8] = b"./listing";

/// How many files a check names.
const NAMED: usize = 10;

/// Renames each pair of paths on its input.
const MOVE: [&str; 7] = [
    "/usr/bin/xargs",
    "-0",
    "-n2",
    "/usr/bin/mv",
    "--no-clobber",
    "--no-target-directory",
    "--",
];

/// One entry of a list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Listed {
    kind: Kind,
    /// None for one more name of a file listed before: tar gives it no size.
    size: Option<u64>,
    mtime: u64,
    /// Its name in the archive, and the one the source packs it by.
    name: Vec<u8>,
    origin: Vec<u8>,
    link: Vec<u8>,
}

/// The text of the quoted word `rest` begins with, and what follows it.
fn quoted(rest: &str) -> Option<(Vec<u8>, &str)> {
    let rest = rest.strip_prefix('"')?;
    let mut escaped = false;
    let end = rest.bytes().position(|b| {
        let ends = b == b'"' && !escaped;
        escaped = b == b'\\' && !escaped;
        ends
    })?;
    Some((tar_unquote(&rest[..end]).into_vec(), &rest[end + 1..]))
}

/// Seconds since the epoch. A date tar has no calendar day for is the same 0 at both ends.
fn seconds(date: &str, time: &str) -> u64 {
    let form = time::macros::format_description!("[year]-[month]-[day] [hour]:[minute]:[second]");
    let text = format!("{date} {}", time.split('.').next().unwrap_or_default());
    time::PrimitiveDateTime::parse(&text, form)
        .ok()
        .and_then(|t| t.assume_utc().unix_timestamp().try_into().ok())
        .unwrap_or_default()
}

impl Listed {
    /// One line of a list; None for a device, a pipe or a socket, which no import takes.
    pub(crate) fn parse(line: &str) -> Result<Option<Self>> {
        Self::read(line).ok_or_else(|| {
            xpanel_err(
                ErrorCode::PreconditionFailed,
                format!(
                    "the list of files has a line of another form: {}",
                    clip(line, 200)
                ),
            )
        })
    }

    fn read(line: &str) -> Option<Option<Self>> {
        let at = line.find('"')?;
        let words: Vec<&str> = line[..at].split_ascii_whitespace().collect();
        let [mode, _, size, date, time] = words[..] else {
            return matches!(line.as_bytes()[0], b'b' | b'c').then_some(None);
        };
        let kind = match mode.as_bytes().first()? {
            b'-' | b'h' | b'C' => Kind::File,
            b'd' => Kind::Dir,
            b'l' => Kind::Symlink,
            _ => return Some(None),
        };
        let (names, rest) = quoted(&line[at..])?;
        let link = match rest.strip_prefix(" -> ").or(rest.strip_prefix(" link to ")) {
            Some(target) => quoted(target)?.0,
            None => Vec::new(),
        };
        // `<name in the archive>//<name at the source>`: no name has two slashes of its own.
        let first = |both: &[u8]| both.windows(2).position(|w| w == b"//");
        let (name, origin) = match first(&names) {
            Some(cut) => (&names[..cut], &names[cut + 2..]),
            None => (&names[..], &[][..]),
        };
        let link = match first(&link).filter(|_| mode.starts_with('h')) {
            Some(cut) => link[..cut].to_vec(),
            None => link,
        };
        Some(Some(Self {
            kind,
            size: if mode.starts_with('h') {
                None
            } else {
                Some(size.parse().ok()?)
            },
            mtime: seconds(date, time),
            name: bare(name).to_vec(),
            origin: origin.strip_suffix(b"/").unwrap_or(origin).to_vec(),
            link,
        }))
    }

    /// The name the source packs a device or a pipe by, from the line [`Self::parse`] gives no entry
    /// for: the import takes none, and its report names each.
    pub(crate) fn special(line: &str) -> Option<Vec<u8>> {
        let (names, _) = quoted(&line[line.find('"')?..])?;
        let cut = names.windows(2).position(|w| w == b"//")?;
        Some(names[cut + 2..].to_vec())
    }

    /// Its name in the archive.
    pub(crate) fn name(&self) -> &[u8] {
        &self.name
    }

    /// The name the source packs it by.
    pub(crate) fn origin(&self) -> &[u8] {
        &self.origin
    }

    pub(crate) fn size(&self) -> u64 {
        self.size.unwrap_or_default()
    }

    /// For one more name of a file listed before, the name of that file in the archive.
    pub(crate) fn another_name_of(&self) -> Option<&[u8]> {
        self.size.is_none().then(|| bare(&self.link))
    }

    pub(crate) fn is_dir(&self) -> bool {
        self.kind == Kind::Dir
    }

    /// The entry of an archive on its way.
    pub(crate) fn of(header: &tar::Header, size: u64, name: &[u8], link: &[u8]) -> Option<Self> {
        let kind = match header.entry_type() {
            EntryType::Regular | EntryType::Continuous | EntryType::Link => Kind::File,
            EntryType::Directory => Kind::Dir,
            EntryType::Symlink => Kind::Symlink,
            _ => return None,
        };
        let another = header.entry_type() == EntryType::Link;
        Some(Self {
            kind,
            size: (!another).then_some(size),
            mtime: header.mtime().unwrap_or_default(),
            name: bare(name).to_vec(),
            origin: Vec::new(),
            link: link.to_vec(),
        })
    }

    /// The entry as the readers of an account take it: empty, with `place` as its time.
    fn header(&self, place: u64) -> std::io::Result<Vec<u8>> {
        let mut out = tar::Builder::new(Vec::new());
        let mut h = tar::Header::new_gnu();
        h.set_mode(0o600);
        h.set_mtime(place);
        h.set_size(0);
        let name = Path::new(OsStr::from_bytes(&self.name));
        match self.kind {
            Kind::Symlink => {
                h.set_entry_type(EntryType::Symlink);
                out.append_link(&mut h, name, Path::new(OsStr::from_bytes(&self.link)))?;
            }
            kind => {
                h.set_entry_type(if kind == Kind::Dir {
                    EntryType::Directory
                } else {
                    EntryType::Regular
                });
                out.append_data(&mut h, name, std::io::empty())?;
            }
        }
        Ok(std::mem::take(out.get_mut()))
    }
}

/// `name` without the `./` before it and the `/` after it.
fn bare(name: &[u8]) -> &[u8] {
    let name = name.strip_prefix(b"./").unwrap_or(name);
    name.strip_suffix(b"/").unwrap_or(name)
}

/// A list as the tar the readers of an account take. An entry's time is its place, from 1.
struct Headers<'a> {
    list: &'a [Listed],
    next: usize,
    held: Cursor<Vec<u8>>,
}

impl<'a> Headers<'a> {
    fn new(list: &'a [Listed]) -> Self {
        Self {
            list,
            next: 0,
            held: Cursor::default(),
        }
    }
}

impl Read for Headers<'_> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        loop {
            let n = self.held.read(buf)?;
            let Some(item) = self
                .list
                .get(self.next)
                .filter(|_| n == 0 && !buf.is_empty())
            else {
                return Ok(n);
            };
            self.next += 1;
            self.held = Cursor::new(item.header(self.next as u64)?);
        }
    }
}

/// Where the reader puts the entry at `place` of a list, or, for 0, a file it writes itself.
#[derive(Debug)]
pub(super) struct Placed {
    pub(super) place: u64,
    pub(super) dest: String,
    pub(super) link: Option<String>,
}

/// The folder, without its `new` or `cur`, and the file name of a message of a Maildir.
fn message(path: &str) -> Option<(&str, &str)> {
    let (dir, name) = path
        .rsplit_once('/')
        .filter(|_| path.starts_with("mail/"))?;
    let folder = dir.strip_suffix("/cur").or(dir.strip_suffix("/new"))?;
    Some((folder, name))
}

/// A message's name apart from its flags, and the flags: `:2,` and what follows.
fn flagged(name: &str) -> (&str, &str) {
    name.split_at(name.find(':').unwrap_or(name.len()))
}

/// Files that are not compared: what a restore puts aside for the trash, and what Dovecot keeps for
/// itself in a mailbox and writes anew here. A newer one at the source comes along.
fn kept_apart(path: &str) -> bool {
    let (dir, name) = path.rsplit_once('/').unwrap_or(("", path));
    let dovecot = name.starts_with("dovecot") || name == "maildirsize" || dir.ends_with("/tmp");
    set_aside(path) || (path.starts_with("mail/") && dovecot)
}

/// What a restore puts aside for the trash.
fn set_aside(path: &str) -> bool {
    path.starts_with(".xpanel-import-") || path.starts_with(".source-trash-")
}

/// Files the import writes in this server's form, and this server's own tools after it: a size or
/// a time of their own says nothing of the source.
fn rewritten(path: &str) -> bool {
    let (dir, name) = path.rsplit_once('/').unwrap_or(("", path));
    pair_of(path).is_some()
        || (name == "subscriptions" && (dir == "mail" || dir.starts_with("mail/")))
}

/// The folder of a `.htaccess` or a `.user.ini`. The import writes the second from both.
fn pair_of(path: &str) -> Option<&str> {
    let (dir, name) = path.rsplit_once('/').unwrap_or(("", path));
    matches!(name, ".htaccess" | ".user.ini").then_some(dir)
}

struct Local {
    kind: Kind,
    size: Option<u64>,
    mtime: u64,
    link: String,
    /// Where a message lies, which its key does not say.
    path: Option<String>,
}

/// The sizes of the messages a list named so far, for the other names some of them have: Dovecot
/// copies a message to another folder as a hard link.
#[derive(Default)]
struct Sizes(HashMap<Vec<u8>, u64>);

impl Sizes {
    fn of(&mut self, item: &Listed) -> Option<u64> {
        let dir = item.name.rsplit(|b| *b == b'/').nth(1).unwrap_or_default();
        match item.size {
            Some(size) if matches!(dir, b"cur" | b"new") => {
                self.0.insert(item.name.clone(), size);
                Some(size)
            }
            Some(size) => Some(size),
            None => self.0.get(bare(&item.link)).copied(),
        }
    }
}

/// The home here as the source is compared with it.
pub(crate) struct Home {
    user: String,
    path: String,
    /// The source's clock at the last copy.
    since: u64,
    /// A plain site brings this folder of its home alone.
    below: &'static str,
    /// The mailbox the account's own cPanel inbox moved to. Its messages have other names here.
    inbox: Option<String>,
    here: HashMap<String, Vec<Local>>,
    /// Each file of the source by its key, and how many there are.
    expected: HashMap<String, u64>,
    source: u64,
    /// Files the reader writes here itself.
    made: HashSet<String>,
    /// Messages whose flags changed at the source: from, to.
    renamed: Vec<(String, String)>,
    /// The files here whose place a file of the source takes.
    replacing: Vec<String>,
    /// Those of them written here since the last copy, and the first of their names.
    replaced: u64,
    replaced_names: Vec<String>,
    /// The `.htaccess` and `.user.ini` files written here since the last copy, and of those the
    /// source's take the place of, the account's own text: the panel writes its blocks there too.
    written: HashSet<String>,
    own_text: BTreeMap<String, Option<String>>,
    sizes: Sizes,
    reader: ReadState,
    sink: Sink,
}

/// Has tar list the home as root. It only reads.
async fn list_here(
    executor: &LinuxHostExecutor,
    home: &str,
    each: &mut (dyn FnMut(Listed) + Send),
) -> Result<()> {
    if !Path::new(home).is_dir() {
        return Ok(());
    }
    let mut argv = vec!["/usr/bin/tar".to_owned()];
    argv.extend(LIST.map(str::to_owned));
    argv.extend([format!("--directory={home}"), ".".to_owned()]);
    let mut unread = None;
    let listed = executor
        .run_command_lines_as(&argv, None, &mut |line| match Listed::parse(line) {
            Ok(item) => item.into_iter().for_each(&mut *each),
            Err(e) => unread = unread.take().or(Some(e)),
        })
        .await?;
    // tar exits 1 when a file changed or went while it was listed.
    if listed.code > 1 || listed.code < 0 {
        return Err(command_failed(&listed));
    }
    unread.map_or(Ok(()), Err)
}

impl Home {
    /// Lists the home of `account`, for a sync from `source` that `request` restores.
    pub(crate) async fn read(
        executor: &LinuxHostExecutor,
        store: &crate::state_store::FileDesiredStateStore,
        account: &AccountRecord,
        source: &Value,
        request: &Value,
    ) -> Result<Self> {
        let since = source["changedSince"]
            .as_u64()
            .filter(|s| (1..=4_102_444_800).contains(s))
            .ok_or_else(|| invalid("changedSince is a time in seconds since the epoch"))?;
        let inbox = inbox::Inbox::resolve(store, executor, account, request).await?;
        let cleanup = request["cleanup"].as_array().map_or(&[][..], Vec::as_slice);
        let below = if source["method"] == "site" {
            "public_html/"
        } else {
            ""
        };
        let acc = &account.account;
        let place = (PathBuf::from(&acc.home), acc.uid);
        let mut home = Self::empty(&acc.username, place, since, below, inbox, cleanup)?;
        home.fill(executor).await?;
        Ok(home)
    }

    #[cfg(test)]
    pub(crate) async fn of_folder(path: &Path, since: u64) -> Self {
        let place = (path.to_owned(), nix::unistd::getuid().as_raw());
        let mut home = Self::empty("bob", place, since, "", None, &[]).expect("home");
        home.fill(&LinuxHostExecutor::default())
            .await
            .expect("list");
        home
    }

    async fn fill(&mut self, executor: &LinuxHostExecutor) -> Result<()> {
        let (path, mut sizes) = (self.path.clone(), Sizes::default());
        list_here(executor, &path, &mut |item| self.add(&item, &mut sizes)).await
    }

    fn empty(
        user: &str,
        place: (PathBuf, u32),
        since: u64,
        below: &'static str,
        inbox: Option<inbox::Inbox>,
        cleanup: &[Value],
    ) -> Result<Self> {
        let nowhere = std::fs::OpenOptions::new()
            .write(true)
            .open("/dev/null")
            .map_err(io_err)?;
        let mut sink = Sink::new(nowhere, PathBuf::new());
        sink.placed = Some(Vec::new());
        sink.cleanup = cleanup::Selection::parse(cleanup, true)?;
        // The list has every name: the reader says which files it adds to them itself.
        sink.cleanup.delta = false;
        let path = place.0.to_string_lossy().into_owned();
        sink.home_here = Some(place);
        let folder = inbox.as_ref().map(|i| i.path().to_owned());
        sink.inbox = inbox;
        Ok(Self {
            user: user.to_owned(),
            path,
            since,
            below,
            inbox: folder,
            here: HashMap::new(),
            expected: HashMap::new(),
            source: 0,
            made: HashSet::new(),
            renamed: Vec::new(),
            replacing: Vec::new(),
            replaced: 0,
            replaced_names: Vec::new(),
            written: HashSet::new(),
            own_text: BTreeMap::new(),
            sizes: Sizes::default(),
            reader: ReadState::default(),
            sink,
        })
    }

    /// What a file is known by at both ends: its path, and for a message its folder and what
    /// stays the same when it is read, flagged or taken out of `new`.
    fn key(&self, path: &str, size: Option<u64>, mtime: u64) -> String {
        let moved = |inbox: &String| {
            path.strip_prefix(inbox.as_str())
                .is_some_and(|rest| rest.starts_with('/'))
        };
        match message(path) {
            None => path.to_owned(),
            Some((folder, _)) if self.inbox.as_ref().is_some_and(moved) => {
                format!("{folder}//{} {mtime}", size.unwrap_or_default())
            }
            Some((folder, name)) => format!("{folder}//{}", flagged(name).0),
        }
    }

    fn add(&mut self, item: &Listed, sizes: &mut Sizes) {
        let path = names::text(&item.name);
        if path.is_empty() || path == "." || kept_apart(&path) {
            return;
        }
        let size = sizes.of(item);
        let key = self.key(&path, size, item.mtime);
        if item.mtime > self.since && pair_of(&path).is_some() {
            self.written.insert(path.clone());
        }
        self.here.entry(key).or_default().push(Local {
            kind: item.kind,
            size,
            mtime: item.mtime,
            link: names::text(&item.link),
            path: message(&path).is_some().then_some(path),
        });
    }

    /// Whether the source must send `item`, which has its place here at `dest`.
    fn wants(&mut self, item: &Listed, dest: &str, link: Option<&str>) -> Result<bool> {
        // The folders of what is put aside lie here since the first copy.
        if item.kind == Kind::Dir {
            return Ok(!set_aside(dest));
        }
        let size = self.sizes.of(item);
        if kept_apart(dest) || self.sink.cleanup.item_of(dest).is_some() {
            return Ok(item.mtime > self.since);
        }
        let key = self.key(dest, size, item.mtime);
        let expected = self.expected.entry(key.clone()).or_default();
        *expected += 1;
        let first = *expected == 1;
        self.source += 1;
        let Some(local) = self.here.get_mut(&key).and_then(Vec::pop) else {
            self.replaces(dest);
            return Ok(true);
        };
        if local.kind == Kind::Dir {
            return Err(xpanel_err(
                ErrorCode::Conflict,
                format!(
                    "{} is a folder here and a file or a link at the source; rename the folder here, then sync again",
                    names::shown(dest)
                ),
            ));
        }
        let differs = local.kind != item.kind
            || match item.kind {
                Kind::Symlink => link.unwrap_or_default() != local.link,
                _ if rewritten(dest) => {
                    local.mtime != item.mtime
                        && (local.mtime <= self.since || item.mtime > self.since)
                }
                _ => {
                    local.mtime != item.mtime
                        || size
                            .zip(local.size)
                            .is_some_and(|(there, here)| there != here)
                }
            };
        if differs {
            self.replaces(dest);
        }
        if let (Some(path), Some((folder, name))) = (local.path, message(dest)) {
            let alone = first && self.here.get(&key).is_none_or(Vec::is_empty);
            let (flags, had) = (flagged(name).1, message(&path).map(|(_, n)| flagged(n)));
            if differs && path != dest {
                // The copy that arrives takes the place of this one, not one beside it.
                self.renamed.push((path, dest.to_owned()));
            } else if let Some((base, had)) = had
                && !differs
                && alone
                && had != flags
                && dest == format!("{folder}/cur/{name}")
            {
                let to = format!("{folder}/cur/{base}{flags}");
                self.renamed.push((path, to));
            }
        }
        Ok(differs)
    }

    /// A file the import writes again itself is told from its text once it is here, no message
    /// takes the place of another, and one of a store Dovecot read here is no one's work.
    fn replaces(&mut self, path: &str) {
        if !rewritten(path) && message(path).is_none() && mail_store::mailbox_of(path).is_none() {
            self.replacing.push(path.to_owned());
        }
    }

    /// How many files that the source's would take the place of were written here after `copied`,
    /// and the first names. The system sets the time of a change by this server's clock, where a
    /// file unpacked here has the date it had elsewhere. Asked right before the restore, it knows
    /// what was written during the fetch too.
    pub(super) fn written_here(&mut self, copied: u64) -> (u64, &[String]) {
        for path in std::mem::take(&mut self.replacing) {
            let at = Path::new(&self.path).join(names::on_disk(&path));
            let written = match std::fs::symlink_metadata(at) {
                Ok(file) => u64::try_from(file.ctime()).is_ok_and(|time| time > copied),
                Err(e) => !matches!(
                    e.kind(),
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
                ),
            };
            if written {
                self.name_replaced(&path);
            }
        }
        (self.replaced, &self.replaced_names)
    }

    fn name_replaced(&mut self, path: &str) {
        self.replaced += 1;
        if self.replaced_names.len() < NAMED {
            self.replaced_names.push(names::shown(path));
        }
    }

    /// The account's own text of a `.htaccess` or `.user.ini` here, `None` when it is too large or
    /// no file of the account.
    fn text_here(&self, path: &str) -> Option<String> {
        let (home, uid) = self.sink.home_here.as_ref()?;
        let (file, _) =
            xpanel_lifecycle::safe_path::open_below(home, &names::on_disk(path), *uid).ok()?;
        let mut bytes = Vec::new();
        file.take(formats::HTACCESS_MAX + 1)
            .read_to_end(&mut bytes)
            .ok()
            .filter(|read| *read as u64 <= formats::HTACCESS_MAX)?;
        let text = String::from_utf8_lossy(&bytes);
        Some(crate::htaccess_blocks::Htaccess::parse(&text).own_text())
    }

    /// Keeps what was written here in `path`, whose place the source's file takes.
    fn keep_text(&mut self, path: &str) {
        if self.written.contains(path) {
            let text = self.text_here(path);
            self.own_text.insert(path.to_owned(), text);
        }
    }

    /// Whether an entry of a cPanel account's archive must stay in it. The account's reader says
    /// where it lies here; what the reader leaves out is not asked for.
    pub(crate) fn wants_entry(&mut self, item: &Listed) -> Result<bool> {
        let placed = self.place(std::slice::from_ref(item))?;
        let Some(at) = placed.first() else {
            return Ok(item.kind == Kind::Dir || item.mtime > self.since);
        };
        let wanted = self.wants(item, &at.dest, at.link.as_deref())?;
        if wanted {
            self.keep_text(&at.dest);
        }
        Ok(wanted)
    }

    /// Where cPanel's reader puts the entries of `list`.
    fn place(&mut self, list: &[Listed]) -> Result<Vec<Placed>> {
        let mut headers = Headers::new(list);
        let headers: &mut dyn Read = &mut headers;
        walk(
            &mut tar::Archive::new(headers),
            false,
            &mut self.reader,
            &mut (0, 0),
            Limits::default(),
            Some(&self.user),
            &mut Some(&mut self.sink),
        )?;
        Ok(self.sink.placed.replace(Vec::new()).unwrap_or_default())
    }

    /// The names at the source, each ended by a NUL, of what this home lacks or holds otherwise.
    /// `settings` is the archive of a panel's records, whose reader knows the panel's layout.
    pub(crate) fn choose(&mut self, settings: Option<&Path>, list: &[Listed]) -> Result<Vec<u8>> {
        let placed = match settings {
            None => self.place(list)?,
            Some(settings) => {
                let limits = Limits::default();
                let (panel, docs) = formats::survey(settings, limits)?;
                let source = Source::Listed {
                    settings: formats::unpacked(std::fs::File::open(settings).map_err(io_err)?)?,
                    names: Box::new(Headers::new(list)),
                };
                let w = Walk::new(limits, Some(&mut self.sink));
                formats::read_walk(panel, source, w, &docs, Some(&self.user), &now_iso())?;
                self.sink.placed.replace(Vec::new()).unwrap_or_default()
            }
        };
        let of = |at: &Placed| {
            let index = usize::try_from(at.place).ok()?.checked_sub(1)?;
            Some((index, list.get(index)?))
        };
        // Every folder goes, so that an empty one is here too and each has its mode and date.
        let mut wanted: Vec<bool> = list.iter().map(|item| item.kind == Kind::Dir).collect();
        let mut pairs = HashSet::new();
        for at in &placed {
            let Some((index, item)) = of(at) else {
                self.made.insert(at.dest.clone());
                continue;
            };
            let dest = self.error_page_place(item, &at.dest);
            wanted[index] = self.wants(item, dest, at.link.as_deref())?;
            pairs.extend(pair_of(dest).filter(|_| wanted[index]).map(str::to_owned));
        }
        for at in &placed {
            if let (Some((index, _)), Some(folder)) = (of(at), pair_of(&at.dest)) {
                wanted[index] |= pairs.contains(folder);
                if wanted[index] {
                    self.keep_text(&at.dest);
                }
            }
        }
        let mut names = Vec::new();
        for (item, _) in list.iter().zip(wanted).filter(|(_, wanted)| *wanted) {
            names.extend_from_slice(&item.origin);
            names.push(0);
        }
        Ok(names)
    }

    /// Plesk's own error pages stay in `error_docs` and a site's own move into the site: their
    /// text tells them apart, which a list does not have. The place that is taken here decides.
    fn error_page_place<'a>(&self, item: &'a Listed, dest: &'a str) -> &'a str {
        std::str::from_utf8(&item.name)
            .ok()
            .and_then(|name| name.strip_prefix("home/"))
            .filter(|rel| rel.starts_with("error_docs/") && dest.ends_with(rel))
            .filter(|rel| self.here.contains_key(*rel) && !self.here.contains_key(dest))
            .unwrap_or(dest)
    }

    /// Gives the messages here the flags they have at the source, as the account.
    pub(crate) async fn rename_messages(&mut self, executor: &LinuxHostExecutor) -> Result<()> {
        let pairs = self.renames();
        if pairs.is_empty() {
            return Ok(());
        }
        let moved = executor
            .run_command_input(&owned(&MOVE), Some(&self.user), Some(&pairs))
            .await?;
        if !moved.ok {
            return Err(command_failed(&moved));
        }
        Ok(())
    }

    /// The old and the new path of each message to rename, each ended by a NUL.
    fn renames(&mut self) -> Vec<u8> {
        let mut pairs = Vec::new();
        for (from, to) in std::mem::take(&mut self.renamed) {
            for path in [from, to] {
                pairs.extend_from_slice(self.path.as_bytes());
                pairs.push(b'/');
                pairs.extend_from_slice(names::on_disk(&path).as_os_str().as_bytes());
                pairs.push(0);
            }
        }
        pairs
    }

    /// Compares the names at both ends once the restore is over: what the source has and this home
    /// lacks, and what lies here since the last copy or before and the source no longer has.
    pub(crate) async fn check(self, executor: &LinuxHostExecutor) -> Vec<Value> {
        self.compare(executor).await.unwrap_or_else(|e| {
            vec![json!({ "kind": "files", "state": "unverified", "detail": e.message })]
        })
    }

    async fn compare(mut self, executor: &LinuxHostExecutor) -> Result<Vec<Value>> {
        for (path, text) in std::mem::take(&mut self.own_text) {
            if text.is_none() || self.text_here(&path) != text {
                self.name_replaced(&path);
            }
        }
        let (mut here, mut extra, mut extra_names) = (0, 0u64, Vec::new());
        let mut sizes = Sizes::default();
        // What Dovecot wrote from a store was never at the source under these names.
        let from_stores: HashSet<String> = self
            .expected
            .keys()
            .filter_map(|key| mail_store::mailbox_of(key))
            .collect();
        let path = self.path.clone();
        list_here(executor, &path, &mut |item| {
            let path = names::text(&item.name);
            if item.kind == Kind::Dir || kept_apart(&path) {
                return;
            }
            let size = sizes.of(&item);
            let key = self.key(&path, size, item.mtime);
            if let Some(n) = self.expected.get_mut(&key).filter(|n| **n > 0) {
                *n -= 1;
                here += 1;
            } else if item.mtime <= self.since
                && self.came_from_the_source(&path)
                && !from_stores.iter().any(|mailbox| path.starts_with(mailbox))
            {
                extra += 1;
                if extra_names.len() < NAMED {
                    extra_names.push(names::shown(&path));
                }
            }
        })
        .await?;
        let mut missing: Vec<&str> = self
            .expected
            .iter()
            .filter(|(_, n)| **n > 0)
            // A message has no name a person knows: its folder is named.
            .map(|(key, _)| {
                key.split_once("//")
                    .map_or(key.as_str(), |(folder, _)| folder)
            })
            .collect();
        missing.sort_unstable();
        missing.dedup();
        missing.truncate(NAMED);
        let lost = self.source - here;
        let mut row = json!({
            "kind": "files",
            "state": if lost == 0 { "passed" } else { "failed" },
            "source": self.source,
            "here": here,
        });
        if lost > 0 {
            let names = names::shown(&missing.join(", "));
            row["detail"] = json!(format!(
                "{lost} files of the source are not here: {names}; sync again"
            ));
        }
        let mut rows = vec![row];
        if self.replaced > 0 {
            let (replaced, names) = (self.replaced, self.replaced_names.join(", "));
            rows.push(json!({
                "kind": "files",
                "state": "differs",
                "detail": format!(
                    "{replaced} files changed here since the last copy have the source's content now: {names}"
                ),
            }));
        }
        if extra > 0 {
            let names = extra_names.join(", ");
            rows.push(json!({
                "kind": "files",
                "state": "differs",
                "detail": format!(
                    "{extra} files here are no longer at the source: {names}; nothing was deleted, so remove what should not stay"
                ),
            }));
        }
        Ok(rows)
    }

    /// Whether a file here that the source does not have can be one it had: not a log, a cache or
    /// a file this server makes for the account.
    fn came_from_the_source(&self, path: &str) -> bool {
        let top = path.split('/').next().unwrap_or_default();
        path.starts_with(self.below)
            && !crate::transfer_tasks::NOT_CONTENT.contains(&top)
            && !path.ends_with("/.user.ini")
            && path != ".user.ini"
            && !(path.starts_with("mail/") && path.ends_with("/.dovecot.sieve"))
            && mail_store::mailbox_of(path).is_none()
            && !self.made.contains(path)
    }
}

/// The list a source panel's records carry.
pub(crate) fn listing(settings: &Path) -> Result<Vec<Listed>> {
    let file = std::fs::File::open(settings).map_err(io_err)?;
    let mut archive = tar::Archive::new(formats::unpacked(file)?);
    for entry in archive.entries().map_err(unreadable)? {
        let entry = entry.map_err(unreadable)?;
        if *entry.path_bytes() != *LISTING {
            continue;
        }
        let mut list = Vec::new();
        for line in std::io::BufReader::new(entry).lines() {
            list.extend(Listed::parse(&line.map_err(unreadable)?)?);
        }
        return Ok(list);
    }
    Err(invalid("the source sent no list of its files"))
}

#[cfg(test)]
mod tests {
    use super::super::formats::tests::staged;
    use super::super::{cyberpanel, plesk};
    use super::*;
    use crate::cpanel_fetch::export::{Method, Part, home_command};
    use crate::cpanel_fetch::{Source as Server, panel_stream_script};
    use crate::test_dir::TestDir;

    const OLD: u64 = 1_000_000_000;
    const SINCE: u64 = 1_766_140_000;

    fn put(home: &Path, rel: &str, text: &str, time: u64) {
        let path = home.join(rel);
        std::fs::create_dir_all(path.parent().expect("folder")).expect("folder");
        std::fs::write(&path, text).expect("file");
        let time = std::time::UNIX_EPOCH + std::time::Duration::from_secs(time);
        std::fs::File::open(&path)
            .and_then(|f| f.set_modified(time))
            .expect("time");
    }

    fn output(command: &mut std::process::Command) -> Vec<u8> {
        let ran = command.output().expect("program");
        let said = String::from_utf8_lossy(&ran.stderr);
        assert!(ran.status.success(), "{said}");
        ran.stdout
    }

    /// What `argv` has the source's shell run, without the change of user a test cannot do.
    fn words(argv: &[String]) -> String {
        let at = argv.iter().position(|w| w.starts_with("root@"));
        let words = argv[at.expect("source") + 1..].join(" ");
        words.replace("/usr/sbin/runuser -u bob -- ", "")
    }

    /// What the shell of the source writes for `argv`, with `input` on its standard input.
    fn remote(argv: &[String], input: &[u8]) -> Vec<u8> {
        let given = tempfile(input);
        output(
            std::process::Command::new("sh")
                .args(["-c", &words(argv)])
                .stdin(given),
        )
    }

    fn tempfile(bytes: &[u8]) -> std::fs::File {
        use std::io::{Seek as _, Write as _};
        let dir = TestDir::new("xpanel-names");
        let mut file = std::fs::File::options()
            .read(true)
            .write(true)
            .create_new(true)
            .open(dir.join("names"))
            .expect("file");
        file.write_all(bytes).expect("names");
        file.rewind().expect("start");
        file
    }

    /// The names of all that is listed, as the first copy sends them.
    fn every(listed: &[u8]) -> Vec<u8> {
        let list = lines(listed);
        list.iter()
            .flat_map(|item| [&item.origin[..], b"\0"].concat())
            .collect()
    }

    fn lines(listed: &[u8]) -> Vec<Listed> {
        let text = std::str::from_utf8(listed).expect("tar quotes every name");
        text.lines()
            .filter_map(|line| Listed::parse(line).expect("line"))
            .collect()
    }

    /// The names of files and links, without the folders, which every sync sends.
    fn files(names: &[u8], root: &Path) -> Vec<String> {
        let mut out: Vec<String> = names
            .split(|b| *b == 0)
            .filter(|n| !n.is_empty())
            .map(|n| String::from_utf8(n.to_vec()).expect("name"))
            .filter(|n| {
                !root
                    .join(n)
                    .symlink_metadata()
                    .expect("named file")
                    .is_dir()
            })
            .collect();
        out.sort();
        out
    }

    async fn home(here: &Path, below: &'static str, inbox: Option<inbox::Inbox>) -> Home {
        let place = (here.to_owned(), nix::unistd::getuid().as_raw());
        let mut home = Home::empty("bob", place, SINCE, below, inbox, &[]).expect("home");
        home.fill(&LinuxHostExecutor::default())
            .await
            .expect("list");
        home
    }

    /// As [`Home::rename_messages`], without the change of user.
    fn rename(home: &mut Home) {
        let pairs = home.renames();
        if pairs.is_empty() {
            return;
        }
        use std::io::Write as _;
        let mut child = std::process::Command::new(MOVE[0])
            .args(&MOVE[1..])
            .stdin(std::process::Stdio::piped())
            .spawn()
            .expect("xargs");
        child
            .stdin
            .take()
            .expect("stdin")
            .write_all(&pairs)
            .expect("names");
        assert!(child.wait().expect("xargs").success());
    }

    /// What a site's owner does between the first copy and the cut-over that a date does not show.
    fn work_on(site: &Path, mail: &Path) {
        put(site, "unpacked/index.php", "from an archive", OLD - 9);
        std::fs::rename(site.join("photos"), site.join("gallery")).expect("rename");
        put(site, "swapped.php", "other", OLD - 5);
        put(site, "grown.php", "longer than it was", OLD);
        std::fs::remove_file(site.join("gone.php")).expect("delete");
        std::fs::rename(
            mail.join("cur/1.M1.host:2,"),
            mail.join("cur/1.M1.host:2,RS"),
        )
        .expect("read");
        put(mail, "cur/4.M4.host:2,S", "filed long ago", OLD - 3);
    }

    fn site_of_an_account(site: &Path, mail: &Path) {
        for name in [
            "same.php",
            "swapped.php",
            "grown.php",
            "gone.php",
            "photos/a.jpg",
        ] {
            put(site, name, "first", OLD);
        }
        put(site, "a \"b\" \\n\nص.txt", "odd", OLD);
        std::fs::hard_link(site.join("same.php"), site.join("twin.php")).expect("link");
        std::os::unix::fs::symlink("same.php", site.join("current")).expect("link");
        for name in ["cur/1.M1.host:2,", "cur/2.M2.host:2,S", "new/3.M3.host"] {
            put(mail, name, "message", OLD);
        }
    }

    fn row<'a>(rows: &'a [Value], state: &str) -> Option<&'a Value> {
        rows.iter().find(|r| r["state"] == state)
    }

    #[tokio::test]
    async fn a_sync_brings_every_name_size_and_time_this_home_lacks_whatever_its_date() {
        let server = Server {
            host: "source.example.test".to_owned(),
            port: 22,
        };
        let site = Method::Site {
            uid: 1002,
            domain: "bob.example.test",
            databases: vec![],
        };
        for (method, below) in [(Method::Tar, ""), (site, "public_html/")] {
            let whole = below.is_empty();
            let dir = TestDir::new("xpanel-sync-list");
            let (there, here) = (dir.join("source/bob"), dir.join("bob"));
            let box_of = |home: &Path| home.join("mail/bob.example.test/info");
            std::fs::create_dir_all(&here).expect("home");
            site_of_an_account(&there.join("public_html"), &box_of(&there));
            // Its target begins as the names tar maps do, and is no such name.
            let aside = "public_html/aside";
            std::os::unix::fs::symlink("bobby/public_html", there.join(aside)).expect("link");
            let send = |part, names: &[u8]| {
                let there = there.to_str().expect("path");
                let argv = home_command(&method, &server, Path::new("/x"), there, "bob", part);
                remote(&argv, names)
            };
            let run = |part| send(part, b"");
            let restore = |archive: &[u8]| {
                std::fs::write(dir.join("part"), archive).expect("archive");
                output(
                    std::process::Command::new("tar")
                        .args(["-xz", "--strip-components=2", "-C"])
                        .arg(&here)
                        .arg("-f")
                        .arg(dir.join("part")),
                );
            };
            restore(&send(Part::Named, &every(&run(Part::List))));
            // The owner of a site may not look into the folder the source's shell starts in, and
            // tar would pad what it packs there.
            if !whole {
                let shut = dir.join("shut");
                std::fs::create_dir(&shut).expect("folder");
                let argv = home_command(
                    &method,
                    &server,
                    Path::new("/x"),
                    there.to_str().expect("path"),
                    "bob",
                    Part::Named,
                );
                let packed = output(
                    std::process::Command::new("sh")
                        .current_dir(&shut)
                        .args(["-c", &format!("chmod 600 . && {}", words(&argv))])
                        .stdin(tempfile(&every(&run(Part::List)))),
                );
                std::io::copy(
                    &mut flate2::read::MultiGzDecoder::new(packed.as_slice()),
                    &mut std::io::sink(),
                )
                .expect("nothing after what was packed");
            }
            let target = std::fs::read_link(here.join(aside)).expect("link");
            assert_eq!(target.to_str(), Some("bobby/public_html"));

            // Nothing changed: no file is sent again, and every one is there.
            let mut home_here = home(&here, below, None).await;
            let wanted = home_here
                .choose(None, &lines(&run(Part::List)))
                .expect("names");
            assert_eq!(files(&wanted, &there), [""; 0]);
            let rows = home_here.check(&LinuxHostExecutor::default()).await;
            assert_eq!(
                (rows.len(), &rows[0]["state"]),
                (1, &json!("passed")),
                "{rows:?}"
            );

            work_on(&there.join("public_html"), &box_of(&there));
            // Written here since: not something the source had.
            put(&here, "public_html/cache.html", "made here", SINCE + 5);
            put(&here, "public_html/grown.php", "changed here", SINCE + 5);
            let mut home_here = home(&here, below, None).await;
            let wanted = home_here
                .choose(None, &lines(&run(Part::List)))
                .expect("names");
            let mut expected = [
                "gallery/a.jpg",
                "grown.php",
                "swapped.php",
                "unpacked/index.php",
            ]
            .map(|n| format!("public_html/{n}"))
            .to_vec();
            if whole {
                expected.insert(0, "mail/bob.example.test/info/cur/4.M4.host:2,S".to_owned());
                expected = expected.iter().map(|n| format!("./{n}")).collect();
            }
            assert_eq!(files(&wanted, &there), expected);

            // The copy alone, before the restore: the names at both ends differ, and it says so.
            let mut early = home(&here, below, None).await;
            early.choose(None, &lines(&run(Part::List))).expect("names");
            let rows = early.check(&LinuxHostExecutor::default()).await;
            let missing = row(&rows, "failed").expect("a missing file is never passed");
            let said = missing["detail"].as_str().expect("detail");
            assert!(said.contains("public_html/gallery/a.jpg"), "{said}");
            assert!(missing["here"].as_u64() < missing["source"].as_u64());

            // Everything here was written just now, whatever date it has. A list has the order of its
            // disk.
            let (count, written) = home_here.written_here(0);
            let mut written = written.to_vec();
            written.sort();
            let changed = ["grown.php", "swapped.php"].map(|n| format!("public_html/{n}"));
            assert_eq!((count, written), (2, changed.to_vec()));
            rename(&mut home_here);
            restore(&send(Part::Named, &wanted));
            assert_eq!(
                std::fs::read(here.join("public_html/swapped.php")).expect("file"),
                b"other"
            );
            if whole {
                assert!(box_of(&here).join("cur/1.M1.host:2,RS").is_file());
                assert!(!box_of(&here).join("cur/1.M1.host:2,").exists());
            }
            let rows = home_here.check(&LinuxHostExecutor::default()).await;
            assert!(row(&rows, "failed").is_none(), "{rows:?}");
            assert_eq!(
                row(&rows, "passed").expect("files")["here"],
                rows[0]["source"]
            );
            // What the source deleted or renamed away stays, and is named.
            let told: Vec<&str> = rows
                .iter()
                .filter(|r| r["state"] == "differs")
                .filter_map(|r| r["detail"].as_str())
                .collect();
            let [replaced, extra] = told[..] else {
                panic!("{told:?}")
            };
            // What was changed here and is the source's again is named too.
            assert!(
                replaced.starts_with(
                    "2 files changed here since the last copy have the source's content now: "
                ) && changed.iter().all(|name| replaced.contains(name)),
                "{replaced}"
            );
            assert!(extra.starts_with("2 files here"), "{extra}");
            assert!(
                extra.contains("public_html/gone.php")
                    && extra.contains("public_html/photos/a.jpg")
            );
            assert!(here.join("public_html/gone.php").is_file());
        }
    }

    /// The three panels, each by its own lines of the script, its reader, and the system's tar.
    #[tokio::test]
    async fn a_sync_of_every_panel_brings_what_a_date_does_not_show() {
        let record = |rel: &'static str, text: &'static str| (rel, text.as_bytes().to_vec());
        let hestia = vec![
            record("pam/passwd", "bob:x:1001:1001::/home/bob:/bin/bash\n"),
            record(
                "hestia/user.conf",
                "NAME='Bob'\nPACKAGE='default'\nCONTACT='bob@bob.example'\nSUSPENDED='no'\n",
            ),
            record(
                "web/bob.example/hestia/web.conf",
                "DOMAIN='bob.example' IP='192.0.2.7' ALIAS='' CUSTOM_DOCROOT='' BACKEND='PHP-8_2' SUSPENDED='no'\n",
            ),
            record(
                "mail/bob.example/hestia/mail.conf",
                "DOMAIN='bob.example' DKIM='no' CATCHALL=''\n",
            ),
            record(
                "mail/bob.example/hestia/bob.example.conf",
                "ACCOUNT='info' ALIAS='' FWD='' FWD_ONLY='' MD5='{SHA512-CRYPT}$6$x$y' QUOTA='100' SUSPENDED='no'\n",
            ),
        ];
        let plesk = vec![
            (
                "backup_info_1.xml",
                plesk::tests::described(false).into_bytes(),
            ),
            ("backup_pd_1.tzst", plesk::tests::passwords()),
            record("dump-header", "x"),
        ];
        let cyberpanel = vec![record("meta.xml", cyberpanel::tests::META)];
        for (panel, account, records, site, mail) in [
            (
                "hestia",
                "bob",
                hestia,
                "home/bob/web/bob.example/public_html",
                "home/bob/mail/bob.example/info",
            ),
            (
                "plesk",
                "shop.example",
                plesk,
                "vhosts/shop.example/httpdocs",
                "mailnames/shop.example/info/Maildir",
            ),
            (
                "cyberpanel",
                "shop.example",
                cyberpanel,
                "home/shop.example/public_html",
                "home/vmail/shop.example/info/Maildir",
            ),
        ] {
            let dir = TestDir::new("xpanel-sync-panel");
            let (there, here) = (dir.join("source"), dir.join("bob"));
            std::fs::create_dir_all(&here).expect("home");
            for (rel, bytes) in &records {
                let path = dir.join("records").join(rel);
                std::fs::create_dir_all(path.parent().expect("folder")).expect("folder");
                std::fs::write(path, bytes).expect("record");
            }
            let (site, mail) = (there.join(site), there.join(mail));
            site_of_an_account(&site, &mail);
            let run = |part: &str, name: &str| {
                let work = dir.join(name);
                output(
                    std::process::Command::new("bash")
                        .args(["-c", &step(panel), "stream", panel, account])
                        .arg(&work)
                        .args([
                            part.as_ref(),
                            there.as_os_str(),
                            dir.join("records").as_os_str(),
                        ]),
                )
            };
            // Writes what an archive holds into the home here, and names its files.
            let restore = |archive: &[u8]| {
                let mut names = Vec::new();
                for (path, bytes) in staged(archive).1 {
                    let to = here.join(names::on_disk(path.trim_end_matches('/')));
                    if path.ends_with('/') {
                        std::fs::create_dir_all(&to).expect("folder");
                    } else if path.ends_with("/current") {
                        let _ = std::fs::remove_file(&to);
                        std::os::unix::fs::symlink("same.php", &to).expect("link");
                    } else {
                        put(
                            &here,
                            to.strip_prefix(&here).expect("rel").to_str().expect("name"),
                            std::str::from_utf8(&bytes).expect("text"),
                            OLD,
                        );
                        names.push(path);
                    }
                }
                names
            };
            assert!(restore(&run("whole", "first")).len() > 8, "{panel}");
            work_on(&site, &mail);
            // This server's own file for the mailbox's filters: the source never had it.
            put(&here, "mail/bob.example/info/.dovecot.sieve", "keep;", OLD);
            let settings = dir.join("settings.tgz");
            std::fs::write(&settings, run("list", "work/list")).expect("settings");
            let list = listing(&settings).expect("list");
            let mut home_here = home(&here, "", None).await;
            let wanted = home_here.choose(Some(&settings), &list).expect("names");
            std::fs::write(dir.join("work/names"), wanted).expect("names");
            rename(&mut home_here);
            let sent = restore(&run("named", "work"));
            for name in [
                "/gallery/a.jpg",
                "/grown.php",
                "/swapped.php",
                "/unpacked/index.php",
                "/cur/4.M4.host:2,S",
            ] {
                assert!(
                    sent.iter().any(|n| n.ends_with(name)),
                    "{panel}: {name} of {sent:?}"
                );
            }
            for name in [
                "/same.php",
                "/twin.php",
                "/cur/1.M1.host:2,RS",
                "/cur/2.M2.host:2,S",
                "/new/3.M3.host",
            ] {
                assert!(
                    !sent.iter().any(|n| n.ends_with(name)),
                    "{panel}: {name} of {sent:?}"
                );
            }
            let rows = home_here.check(&LinuxHostExecutor::default()).await;
            assert_eq!(rows[0]["state"], "passed", "{panel}: {rows:?}");
            let extra = row(&rows, "differs").expect("files only here")["detail"].to_string();
            assert!(
                extra.contains("/gone.php") && extra.contains("/photos/a.jpg"),
                "{panel}: {extra}"
            );
            assert!(extra.contains("2 files here"), "{panel}: {extra}");
        }
    }

    #[tokio::test]
    async fn only_the_file_the_import_made_itself_is_not_named_as_gone_from_the_source() {
        use super::super::formats::tests::{Item, gz, tar_of};
        let dir = TestDir::new("xpanel-sync-made");
        let settings = dir.join("settings.tgz");
        let records = gz(&tar_of(&[
            Item::File("./vhost.conf", b"docRoot $VH_ROOT/public_html\n"),
            Item::File(
                "./blog.shop.example.vhost.conf",
                b"docRoot /home/shop.example/public_html/blog\n",
            ),
            Item::File("./meta.xml", cyberpanel::tests::META.as_bytes()),
        ]));
        std::fs::write(&settings, records).expect("settings");
        let made = "# BEGIN xPanel site-rules\nRequire all granted\n# END xPanel site-rules\n";
        for (text, extra) in [
            (made.to_owned(), false),
            (format!("{made}Options -Indexes\n"), true),
        ] {
            let here = dir.join("bob");
            put(&here, "public_html/.htaccess", "Require all denied\n", OLD);
            put(&here, "public_html/blog/.htaccess", &text, OLD);
            let outer = Listed {
                kind: Kind::File,
                size: Some(19),
                mtime: OLD,
                name: b"public_html/public_html/.htaccess".to_vec(),
                origin: b"home/shop.example/public_html/.htaccess".to_vec(),
                link: Vec::new(),
            };
            let mut home = home(&here, "", None).await;
            home.choose(Some(&settings), &[outer]).expect("names");
            let rows = home.check(&LinuxHostExecutor::default()).await;
            assert_eq!(row(&rows, "differs").is_some(), extra, "{rows:?}");
        }
    }

    /// The lines of the stream's script that choose and pack the files of `panel`, for a server
    /// whose disk begins at `$5` and whose panel gives the records of `$6`.
    fn step(panel: &str) -> String {
        let script = panel_stream_script();
        let from = |mark: &str, end: &str| {
            let at = script.find(mark).unwrap_or_else(|| panic!("{mark}"));
            let end = script[at..].find(end).unwrap_or_else(|| panic!("{end}"));
            script[at..at + end].to_owned()
        };
        let members = match panel {
            "hestia" => from("    # The home without HestiaCP's own", "    ;;\n"),
            "plesk" => from("    # What the subscription's system user owns", "    ;;\n"),
            _ => from("    u=$(rx \"$account\")\n", "    ;;\n"),
        };
        let pack =
            from("settings=(.)\n", "\n}\nmain ").replace("--directory=/", "\"--directory=$there\"");
        format!(
            "set -euo pipefail\nexport LC_ALL=C\npanel=$1 account=$2 dir=$3 part=$4 there=$5\nmkdir -p \"$dir\"\nexec 3>&1 4>/dev/null\n{}\
             mkdir \"$s\"\ncp -r \"$6/.\" \"$s/\"\ncd \"$there\"\nid=1 owner=$(id -un) home=home/$account vhosts=vhosts root={}/$account boxes=mailnames\n\
             sql() {{ echo \"$account\"; }}\n: > \"$dir/excluded\"\nprintf '%s\\t/home/vmail/%s\\n' \"$account\" \"$account\" > \"$dir/childmail\"\n{members}{pack}\n",
            from("fail() {", "mkdir \"$s\"\n"),
            if panel == "hestia" { "home" } else { "vhosts" }
        )
    }

    #[tokio::test]
    async fn the_messages_of_the_main_inbox_are_known_by_their_size_and_time() {
        let dir = TestDir::new("xpanel-sync-inbox");
        let box_here = "mail/bobshop.example/bob";
        put(&dir, &format!("{box_here}/cur/one:2,S"), "first", OLD);
        let mut here = home(&dir, "", Some(inbox::Inbox::fixture("bob@bobshop.example"))).await;
        let message = |name: &str, size, mtime| Listed {
            kind: Kind::File,
            size: Some(size),
            mtime,
            name: format!("cpmove-bob/homedir/mail/{name}").into_bytes(),
            origin: name.as_bytes().to_vec(),
            link: Vec::new(),
        };
        let list = [
            message("cur/1.M1.host:2,S", 5, OLD),
            message("cur/2.M2.host:2,S", 5, OLD + 1),
            message("new/3.M3.host", 5, OLD),
        ];
        // The second and the third have no copy here: one has another time, one a copy already
        // counted for the first.
        assert_eq!(
            here.choose(None, &list).expect("names"),
            b"cur/2.M2.host:2,S\0new/3.M3.host\0"
        );
    }

    #[tokio::test]
    async fn mail_read_from_a_store_is_not_named_as_gone_from_the_source() {
        let dir = TestDir::new("xpanel-sync-store");
        let store = ".mail-stores/bob.example/info";
        put(&dir, &format!("{store}/storage/m.1"), "mail", OLD);
        put(&dir, &format!("{store}/dovecot.list.index.log"), "x", OLD);
        let index = "mailboxes/INBOX/dbox-Mails/dovecot.index.log";
        put(&dir, &format!("{store}/{index}"), "read here", SINCE + 5);
        put(&dir, "mail/bob.example/info/cur/1.M1.here:2,S", "mail", OLD);
        put(
            &dir,
            "mail/bob.example/other/cur/2.M2.host:2,S",
            "gone",
            OLD,
        );
        let mut here = home(&dir, "", None).await;
        let of_store = |name: &str, size| Listed {
            kind: Kind::File,
            size: Some(size),
            mtime: OLD,
            name: format!("cpmove-bob/homedir/mail/bob.example/info/{name}").into_bytes(),
            origin: name.as_bytes().to_vec(),
            link: Vec::new(),
        };
        let list = [of_store("storage/m.1", 4), of_store(index, 5)];
        // The index that was used here gets the source's content again, with the store's others.
        let wanted = here.choose(None, &list).expect("names");
        assert_eq!(wanted, format!("{index}\0").as_bytes());
        let rows = here.check(&LinuxHostExecutor::default()).await;
        assert_eq!((rows.len(), &rows[0]["state"]), (2, &json!("passed")));
        let told = rows[1]["detail"].as_str().expect("detail");
        assert!(
            told.starts_with("1 files here are no longer at the source: mail/bob.example/other/"),
            "{told}"
        );
    }

    #[tokio::test]
    async fn a_file_put_here_after_the_copy_counts_with_an_old_date_and_one_of_the_copy_does_not() {
        let dir = TestDir::new("xpanel-sync-written");
        put(&dir, "public_html/unzipped.php", "from an old archive", OLD);
        put(&dir, "public_html/.htaccess", "Require all denied\n", OLD);
        let list = ["unzipped.php", ".htaccess", "only-there.php"].map(|name| Listed {
            kind: Kind::File,
            size: Some(1),
            mtime: SINCE + 5,
            name: format!("cpmove-bob/homedir/public_html/{name}").into_bytes(),
            origin: name.as_bytes().to_vec(),
            link: Vec::new(),
        });
        let now = u64::try_from(std::fs::metadata(&dir).expect("folder").ctime()).expect("time");
        for (copied, names) in [
            (now - 60, &["public_html/unzipped.php".to_owned()][..]),
            (now + 60, &[]),
        ] {
            let mut here = home(&dir, "", None).await;
            here.choose(None, &list).expect("names");
            let written = here.written_here(copied);
            assert_eq!(written, (names.len() as u64, names));
        }
        // Written while the source sent its own.
        let mut here = home(&dir, "", None).await;
        here.choose(None, &list).expect("names");
        put(&dir, "public_html/only-there.php", "made here", OLD);
        assert_eq!(here.written_here(now - 60).0, 2);
    }

    #[tokio::test]
    async fn a_file_of_a_pair_that_was_changed_here_is_named_when_the_source_s_replaces_it() {
        let dir = TestDir::new("xpanel-sync-pairs");
        let block = "# BEGIN xPanel indexes\nOptions -Indexes\n# END xPanel indexes\n";
        let rules = "RewriteEngine On\n";
        let (before, now) = (OLD, SINCE + 5);
        // What lies here, and what the source has: `a` was changed here and comes only with its
        // other half, the panel alone wrote into `b`, and nobody here into `d`.
        for (path, text, time) in [
            ("a/.htaccess", "Require all denied\n".to_owned(), now),
            ("a/.user.ini", "memory_limit = 64M\n".to_owned(), before),
            ("b/.htaccess", format!("{block}{rules}"), now),
            ("c/.user.ini", "memory_limit = 1G\n".to_owned(), now),
            ("d/.htaccess", "Options +Indexes\n".to_owned(), before),
        ] {
            put(&dir, &format!("public_html/{path}"), &text, time);
        }
        let later = now + 5;
        let there = [
            ("a/.htaccess", rules, before),
            ("a/.user.ini", "memory_limit = 128M\n", later),
            ("b/.htaccess", rules, later),
            ("c/.user.ini", "memory_limit = 256M\n", later),
            ("d/.htaccess", rules, later),
        ];
        let list = there.map(|(path, text, mtime)| Listed {
            kind: Kind::File,
            size: Some(text.len() as u64),
            mtime,
            name: format!("cpmove-bob/homedir/public_html/{path}").into_bytes(),
            origin: path.as_bytes().to_vec(),
            link: Vec::new(),
        });
        let mut here = home(&dir, "", None).await;
        let wanted = here.choose(None, &list).expect("names");
        assert_eq!(wanted.iter().filter(|b| **b == 0).count(), there.len());
        for (path, text, time) in there {
            put(&dir, &format!("public_html/{path}"), text, time);
        }
        let rows = here.check(&LinuxHostExecutor::default()).await;
        assert_eq!(
            row(&rows, "differs").expect("changed here")["detail"],
            "2 files changed here since the last copy have the source's content now: public_html/a/.htaccess, public_html/c/.user.ini"
        );
    }

    #[tokio::test]
    async fn a_sync_asks_for_a_leftover_of_the_old_panel_only_when_it_is_new() {
        let dir = TestDir::new("xpanel-sync-leftover");
        let leftovers = [json!({"kind":"file","target":".cpanel"})];
        let place = (dir.to_path_buf(), nix::unistd::getuid().as_raw());
        let mut here = Home::empty("bob", place, SINCE, "", None, &leftovers).expect("home");
        let item = |name: &str, kind, mtime| Listed {
            kind,
            size: Some(1),
            mtime,
            name: format!("cpmove-bob/homedir/{name}").into_bytes(),
            origin: name.as_bytes().to_vec(),
            link: Vec::new(),
        };
        let list = [
            item(".cpanel", Kind::Dir, SINCE + 5),
            item(".cpanel/cache", Kind::File, OLD),
            item(".cpanel/later", Kind::File, SINCE + 5),
            item("public_html", Kind::Dir, OLD),
        ];
        assert_eq!(
            here.choose(None, &list).expect("names"),
            b".cpanel/later\0public_html\0"
        );
    }

    #[tokio::test]
    async fn a_folder_here_where_the_source_has_a_file_stops_the_sync_by_its_name() {
        let dir = TestDir::new("xpanel-sync-folder");
        put(&dir, "public_html/shop/index.php", "x", OLD);
        let mut here = home(&dir, "", None).await;
        let item = Listed {
            kind: Kind::File,
            size: Some(1),
            mtime: OLD,
            name: b"cpmove-bob/homedir/public_html/shop".to_vec(),
            origin: b"bob/public_html/shop".to_vec(),
            link: Vec::new(),
        };
        let refused = here.choose(None, &[item]).expect_err("a folder stays");
        assert!(
            refused
                .message
                .starts_with("public_html/shop is a folder here")
        );
    }

    #[test]
    fn a_line_of_a_list_gives_its_name_byte_for_byte() {
        let line = r#"-rw-r--r-- 0/0               7 2001-09-09 01:46:40.5 "cpmove-bob/homedir/a \"b\"\\n\n\330\265//bob/a \"b\"\\n\n\330\265""#;
        let read = Listed::parse(line).expect("line").expect("file");
        assert_eq!(read.name, "cpmove-bob/homedir/a \"b\"\\n\nص".as_bytes());
        assert_eq!(read.origin, "bob/a \"b\"\\n\nص".as_bytes());
        assert_eq!((read.size, read.mtime), (Some(7), OLD));
        let hard =
            r#"hrw-r--r-- 0/0               0 2001-09-09 01:46:40 "h/b//s/b" link to "h/a//s/a""#;
        let read = Listed::parse(hard).expect("line").expect("file");
        assert_eq!(
            (read.kind, read.size, &read.link[..]),
            (Kind::File, None, &b"h/a"[..])
        );
        let pipe = r#"prw-r--r-- 0/0 0 2001-09-09 01:46:40 "h/p//s/p""#;
        assert_eq!(Listed::parse(pipe).expect("line"), None);
        assert_eq!(Listed::special(pipe).as_deref(), Some(&b"s/p"[..]));
        assert!(Listed::parse("tar: something else").is_err());
    }
}
