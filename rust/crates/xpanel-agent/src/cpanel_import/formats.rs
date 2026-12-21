//! Account backups of every panel this import reads. The archive says what it is: its packing
//! from its first bytes (tar, gzip or zstd) and the panel that made it from the names of its
//! entries. Each panel's reader fills the same `ReadState` as the cPanel reader and ends in the
//! same `assemble`, so the plan, its review, the build and the restore are one path.
//!
//! The safety rules of the cPanel reader hold for every format and for archives nested in it:
//! an absolute name or `..` refuses the archive, nothing is written through a link, symlinks
//! leaving the home, device nodes and hardlinks to content that is not imported are skipped,
//! and the entry and byte limits count nested and decompressed content too.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::io::{BufReader, Read};
use std::path::Path;

use flate2::read::MultiGzDecoder;
use serde_json::{Value, json};
use tar::EntryType;
use xpanel_core::{ErrorCode, Result};
use xpanel_os::validate as v;

use super::{
    HomeEntry, Kind, Limits, PlanDomain, Planned, ReadResult, ReadState, Sink, assemble,
    clean_path, clip, has_control, home_exclusion, invalid, is_hosted_address, note_mail_store,
    read_archive, read_capped, resolve_link, sha512_crypt, stage_dump, store_home, text_of,
    unreadable,
};
use crate::error::xpanel_err;

/// A database user's grants: each database with its privileges.
pub(super) type DbGrants = Vec<(String, Vec<String>)>;

/// The panels whose account backups this import reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Origin {
    Cpanel,
    DirectAdmin,
    Hestia,
    Plesk,
    CyberPanel,
}

/// The most XML documents a Plesk backup may hold; each is one level of the backed-up tree.
const MAX_XML_FILES: usize = 500;

fn packed(head: &[u8]) -> Result<&'static str> {
    if head.starts_with(&[0x1f, 0x8b]) {
        return Ok("gzip");
    }
    // pzstd, which HestiaCP and Plesk pack with, opens with a skippable frame (0x184D2A5?).
    let skippable = matches!(head, [first, 0x2a, 0x4d, 0x18, ..] if first & 0xf0 == 0x50);
    if skippable || head.starts_with(&[0x28, 0xb5, 0x2f, 0xfd]) {
        return Ok("zstd");
    }
    if head.get(257..262) == Some(b"ustar".as_slice()) {
        return Ok("tar");
    }
    if head.starts_with(b"PK\x03\x04") {
        return Err(invalid(
            "a .zip archive is not read; unpack it and pack its files as .tar or .tar.gz",
        ));
    }
    if head.starts_with(b"Salted__") {
        return Err(invalid(
            "the archive is encrypted; decrypt it on the source panel first",
        ));
    }
    Err(invalid(
        "the archive is not a .tar, .tar.gz or .tar.zst file",
    ))
}

/// `r` unpacked by what its first bytes say it is.
pub(super) fn unpacked<'a>(mut r: impl Read + 'a) -> Result<Box<dyn Read + 'a>> {
    let mut head = Vec::with_capacity(512);
    (&mut r)
        .take(512)
        .read_to_end(&mut head)
        .map_err(unreadable)?;
    let kind = packed(&head)?;
    let r = std::io::Cursor::new(head).chain(r);
    Ok(match kind {
        "gzip" => Box::new(MultiGzDecoder::new(BufReader::new(r))),
        // pzstd writes several frames; the decoder reads on across them and past skippable ones.
        "zstd" => Box::new(zstd::stream::read::Decoder::new(r).map_err(unreadable)?),
        _ => Box::new(r),
    })
}

/// The panel an entry's path names, when it names one.
fn panel_of(path: &str) -> Option<Origin> {
    let seg: Vec<&str> = path.split('/').collect();
    let top = seg[0];
    // WHM's own backups name the top folder after the account alone: its `cp` file tells.
    let named = super::detect_top(path).is_ok_and(|(_, _, form)| form != "account");
    if named || matches!(seg.as_slice(), [user, "cp", file] if user == file) {
        return Some(Origin::Cpanel);
    }
    let plesk_xml = |name: &str| name.ends_with(".xml") && name.contains("_info_");
    match top {
        "backup" | "imap" | "non_readable_files" => Some(Origin::DirectAdmin),
        // DirectAdmin keeps site files below domains/<domain>/; Plesk keeps its own files there.
        "domains" => match seg.get(2) {
            Some(name) if name.starts_with("backup_") || plesk_xml(name) => Some(Origin::Plesk),
            Some(&".discovered") => Some(Origin::Plesk),
            Some(_) => Some(Origin::DirectAdmin),
            None => None,
        },
        "hestia" | "vesta" | "pam" | "web" | "dns" | "mail" | "db" | "cron" | "user_dir"
        | ".zstd" => Some(Origin::Hestia),
        "meta.xml" | "public_html" | "vmail" | "vhost.conf" | "apache.conf" => {
            Some(Origin::CyberPanel)
        }
        "clients" | "resellers" | ".discovered" => Some(Origin::Plesk),
        t if seg.len() == 1 && plesk_xml(t) => Some(Origin::Plesk),
        t if seg.len() == 1
            && [".sql", ".sql.gz", ".pem", ".backup.json"]
                .iter()
                .any(|x| t.ends_with(x)) =>
        {
            Some(Origin::CyberPanel)
        }
        _ => None,
    }
}

/// The panel that made the archive at `path`, and the documents a reader needs before the
/// files they describe: CyberPanel's `meta.xml`, Plesk's XML descriptions.
pub(super) fn survey(path: &Path, limits: Limits) -> Result<(Origin, BTreeMap<String, String>)> {
    let f = crate::peer_auth::open_nofollow_readonly(path)?;
    let mut w = Walk::new(limits, None);
    let mut panel = None;
    let mut docs = BTreeMap::new();
    let mut done = false;
    w.tar(unpacked(f)?, &mut |w, e, body| {
        if done {
            return Ok(());
        }
        if panel.is_none() {
            panel = panel_of(&e.path);
        }
        match panel {
            None => {}
            Some(Origin::CyberPanel) => {
                if e.path == "meta.xml" && e.kind == Kind::File {
                    if let Some(t) = w.text(body, super::META_CAP, &e.path)? {
                        docs.insert(e.path.clone(), t);
                    }
                    done = true;
                }
            }
            Some(Origin::Plesk) => {
                // A stream sends the content folders after the descriptions: a site's own XML
                // files are none of them.
                if under(&e.path, "home").is_some() || under(&e.path, "mail").is_some() {
                    done = true;
                } else if e.kind == Kind::File && e.path.ends_with(".xml") {
                    if docs.len() >= MAX_XML_FILES {
                        return Err(invalid(format!(
                            "the archive holds more than {MAX_XML_FILES} XML files"
                        )));
                    }
                    if let Some(t) = w.text(body, super::GRANTS_CAP, &e.path)? {
                        docs.insert(e.path.clone(), t);
                    }
                }
            }
            // The account's name comes after its sites in these archives.
            Some(Origin::Hestia | Origin::DirectAdmin) => {
                if matches!(e.path.as_str(), "pam/passwd" | "backup/user.conf")
                    && e.kind == Kind::File
                {
                    if let Some(t) = w.text(body, super::META_CAP, &e.path)? {
                        docs.insert(e.path.clone(), t);
                    }
                    done = true;
                }
            }
            Some(Origin::Cpanel) => done = true,
        }
        Ok(())
    })?;
    let panel = panel.ok_or_else(|| {
        invalid("the archive is not an account backup of cPanel, DirectAdmin, HestiaCP, Plesk or CyberPanel")
    })?;
    Ok((panel, docs))
}

/// Reads the archive at `path` with the reader of the panel that made it.
pub(super) fn read_path(
    path: &Path,
    target: Option<&str>,
    limits: Limits,
    sink: Option<&mut Sink>,
    now_iso: &str,
) -> Result<ReadResult> {
    if let Some(t) = target {
        v::validate_username(t)?;
    }
    let (panel, docs) = survey(path, limits)?;
    let f = crate::peer_auth::open_nofollow_readonly(path)?;
    let w = Walk::new(limits, sink);
    match panel {
        Origin::Cpanel => read_archive(f, target, limits, w.sink, now_iso),
        Origin::DirectAdmin => super::directadmin::read(unpacked(f)?, w, &docs, target, now_iso),
        Origin::Hestia => super::hestia::read(unpacked(f)?, w, &docs, target, now_iso),
        Origin::Plesk => super::plesk::read(unpacked(f)?, w, &docs, target, now_iso),
        Origin::CyberPanel => super::cyberpanel::read(unpacked(f)?, w, &docs, target, now_iso),
    }
}

/// One tar entry with its checked path.
#[derive(Clone)]
pub(super) struct Entry {
    pub(super) path: String,
    pub(super) kind: Kind,
    pub(super) mode: u32,
    pub(super) mtime: u64,
    pub(super) size: u64,
    /// A symlink's target, or a hardlink's path in the same tar.
    pub(super) link: Option<String>,
}

/// The reason a DKIM record of the old panel's key is of no use: the key does not move.
pub(super) const OLD_DKIM: &str =
    "the old panel's DKIM key does not move; mail here is signed with a new key";

/// The reason a `webmail` name is of no use: webmail is `/webmail` on every site here.
pub(super) const WEBMAIL: &str =
    "webmail is at /webmail on every site here, not on a name of its own";

/// Names, for a home path, the old panel's own item it lies in and why that item is of no use
/// here; the item is listed for removal in the review.
pub(super) type Leftover = fn(&str, &Entry) -> Option<(String, &'static str)>;

/// The read of one archive and the tars nested in it: the state the plan is built from, where
/// a restore writes, the limits, and what was written into the new home.
pub(super) struct Walk<'k> {
    pub(super) s: ReadState,
    pub(super) sink: Option<&'k mut Sink>,
    pub(super) leftover: Leftover,
    limits: Limits,
    entries: u64,
    bytes: u64,
    stored: HashSet<String>,
    links: HashSet<String>,
}

pub(super) type OnEntry<'f, 'k> =
    dyn FnMut(&mut Walk<'k>, &Entry, &mut dyn Read) -> Result<()> + 'f;

impl<'k> Walk<'k> {
    pub(super) fn new(limits: Limits, sink: Option<&'k mut Sink>) -> Self {
        Self {
            s: ReadState::default(),
            sink,
            leftover: |_, _| None,
            limits,
            entries: 0,
            bytes: 0,
            stored: HashSet::new(),
            links: HashSet::new(),
        }
    }

    /// Lists the records of `zones` the old panel made for its own services: `(name below the
    /// zone, record types, reason)`.
    pub(super) fn dns_leftovers(&mut self, zones: &[Value], rules: &[(&str, &[&str], &str)]) {
        for z in zones {
            let zone = z["zone"].as_str().unwrap_or_default();
            for (index, r) in z["records"].as_array().into_iter().flatten().enumerate() {
                let name = r["name"].as_str().unwrap_or_default().to_ascii_lowercase();
                let label = name
                    .strip_suffix(&format!(".{zone}."))
                    .or_else(|| name.strip_suffix(&format!(".{zone}")))
                    .unwrap_or(&name);
                let kind = r["type"].as_str().unwrap_or_default();
                if let Some((_, _, reason)) = rules
                    .iter()
                    .find(|(l, types, _)| *l == label && types.contains(&kind))
                {
                    self.s
                        .clean_record(&format!("{label}.{zone} {kind}"), reason, zone, index);
                }
            }
        }
    }

    /// The plan, with the old panel's leftovers this walk listed.
    pub(super) fn finish(self, planned: Planned, now_iso: &str) -> Result<ReadResult> {
        assemble(self.s, planned, now_iso)
    }

    fn limited(&self) -> xpanel_core::XpanelError {
        xpanel_err(
            ErrorCode::LimitExceeded,
            format!(
                "the archive exceeds the import limits of {} entries or {} bytes",
                self.limits.max_entries, self.limits.max_total_bytes
            ),
        )
    }

    /// Calls `f` for every entry of the tar `src` that this import can represent. The walk ends
    /// at the tar's end marker, as the panels' own restore does: Plesk signs a backup after it.
    pub(super) fn tar(&mut self, src: impl Read, f: &mut OnEntry<'_, 'k>) -> Result<()> {
        let mut archive = tar::Archive::new(src);
        for entry in archive.entries().map_err(unreadable)? {
            let mut entry = entry.map_err(unreadable)?;
            self.entries += 1;
            self.bytes += entry.size();
            if self.entries > self.limits.max_entries || self.bytes > self.limits.max_total_bytes {
                return Err(self.limited());
            }
            let raw = entry.path_bytes().into_owned();
            let kind = match entry.header().entry_type() {
                EntryType::Regular | EntryType::Continuous => Kind::File,
                EntryType::Directory => Kind::Dir,
                EntryType::Symlink => Kind::Symlink,
                EntryType::Link => Kind::Hardlink,
                EntryType::XGlobalHeader => continue,
                other => {
                    let name = String::from_utf8_lossy(&raw).into_owned();
                    let (code, reason) =
                        if matches!(other, EntryType::Char | EntryType::Block | EntryType::Fifo) {
                            ("special-file", "device and FIFO entries are never imported")
                        } else {
                            ("unsupported-type", "this tar entry type is not imported")
                        };
                    self.s.skipped += 1;
                    self.s.warn(code, reason, Some(&clip(&name, 200)));
                    continue;
                }
            };
            // `./` and `.` name the archive's own root.
            if raw
                .split(|b| *b == b'/')
                .all(|seg| seg.is_empty() || seg == b".")
            {
                continue;
            }
            let Some(path) = clean_path(&raw)? else {
                let name = String::from_utf8_lossy(&raw).replace(char::is_control, "?");
                self.s.skipped += 1;
                self.s.warn(
                    "control-chars",
                    "the entry name has control characters or is not UTF-8",
                    Some(&clip(&name, 200)),
                );
                continue;
            };
            let header = entry.header();
            let link = matches!(kind, Kind::Symlink | Kind::Hardlink).then(|| {
                entry
                    .link_name_bytes()
                    .map(|b| String::from_utf8_lossy(&b).into_owned())
                    .unwrap_or_default()
            });
            let e = Entry {
                path,
                kind,
                mode: header.mode().unwrap_or(0o644),
                mtime: header.mtime().unwrap_or(0),
                size: entry.size(),
                link,
            };
            f(self, &e, &mut entry)?;
        }
        Ok(())
    }

    /// Calls `f` for every entry of the archive `body`, packed as tar, gzip or zstd.
    pub(super) fn nested(&mut self, body: &mut dyn Read, f: &mut OnEntry<'_, 'k>) -> Result<()> {
        let r = unpacked(body)?;
        self.tar(r, f)
    }

    /// A small text file, or None (and a notice) when it is larger than `cap`.
    pub(super) fn text(
        &mut self,
        body: &mut dyn Read,
        cap: u64,
        path: &str,
    ) -> Result<Option<String>> {
        text_of(&mut self.s, &mut &mut *body, cap, path)
    }

    /// A PEM file, or None (and a notice) when it is larger than a PEM file can be.
    pub(super) fn pem(&mut self, body: &mut dyn Read, path: &str) -> Result<Option<String>> {
        match read_capped(&mut &mut *body, super::PEM_CAP)? {
            Some(b) => Ok(Some(String::from_utf8_lossy(&b).into_owned())),
            None => {
                self.s.warn(
                    "file-too-large",
                    format!("{path} is too large for a PEM file"),
                    Some(path),
                );
                Ok(None)
            }
        }
    }

    /// Stages the SQL dump of database `db`. `unpacked` marks a body the caller decompressed:
    /// its bytes count against the limits, since no tar header counted them.
    pub(super) fn dump(
        &mut self,
        db: &str,
        path: &str,
        body: &mut dyn Read,
        unpacked: bool,
    ) -> Result<()> {
        if !is_db_name(db) {
            self.s.warn(
                "database-skipped",
                format!("database dump {} has an unsupported name", clip(db, 80)),
                Some(path),
            );
            return Ok(());
        }
        if !unpacked {
            return stage_dump(
                &mut self.s,
                db,
                path,
                &mut &mut *body,
                self.sink.as_deref_mut(),
            );
        }
        let room = self.limits.max_total_bytes.saturating_sub(self.bytes);
        let mut capped = body.take(room + 1);
        stage_dump(&mut self.s, db, path, &mut capped, self.sink.as_deref_mut())?;
        let used = self.s.sql.get(db).map_or(0, |r| r.size);
        if used > room {
            return Err(self.limited());
        }
        self.bytes += used;
        Ok(())
    }

    fn skip(&mut self, rel: &str, path: &str, code: &str, reason: &str) {
        self.s.unstored.insert(rel.to_owned());
        self.s.skipped += 1;
        self.s.warn(code, reason, Some(path));
    }

    /// Puts `e` at `rel` in the new home. `hardlink` maps a hardlink's target (a path in the
    /// same tar) to its place in the new home.
    pub(super) fn home(
        &mut self,
        rel: &str,
        e: &Entry,
        body: &mut dyn Read,
        hardlink: &dyn Fn(&str) -> Option<String>,
    ) -> Result<()> {
        if rel.is_empty() {
            return Ok(());
        }
        if let Some((code, message)) = home_exclusion(rel) {
            self.s.unstored.insert(rel.to_owned());
            self.s.warn_once(code, code, message, Some(&e.path));
            return Ok(());
        }
        let mut prefix = String::new();
        for seg in rel.split('/') {
            if !prefix.is_empty() && self.links.contains(&prefix) {
                return Err(invalid(format!(
                    "archive entry {} is written through a link; nothing was imported",
                    clip(&e.path, 200)
                )));
            }
            if !prefix.is_empty() {
                prefix.push('/');
            }
            prefix.push_str(seg);
        }
        if self.stored.contains(rel) {
            if e.kind != Kind::Dir {
                self.s.warn(
                    "duplicate-entry",
                    "the archive holds this path twice; the first copy is kept",
                    Some(&e.path),
                );
            }
            return Ok(());
        }
        let link = match e.kind {
            Kind::Symlink => {
                let target = e.link.clone().unwrap_or_default();
                let dir = rel.rsplit_once('/').map_or("", |(d, _)| d);
                let inside = !target.is_empty()
                    && !target.starts_with('/')
                    && !has_control(&target)
                    && resolve_link(dir, &target).is_some();
                if !inside {
                    self.skip(
                        rel,
                        &e.path,
                        "symlink-escape",
                        "the symlink points outside the account home",
                    );
                    return Ok(());
                }
                Some(target)
            }
            Kind::Hardlink => {
                let target = e
                    .link
                    .as_deref()
                    .and_then(|l| clean_path(l.as_bytes()).ok().flatten())
                    .and_then(|l| hardlink(&l))
                    .filter(|t| {
                        self.stored.contains(t)
                            && !self.links.contains(t)
                            && !self.s.unstored.contains(t)
                    });
                let Some(target) = target else {
                    self.skip(
                        rel,
                        &e.path,
                        "hardlink-skipped",
                        "hardlink to content that is not imported",
                    );
                    return Ok(());
                };
                Some(target)
            }
            _ => None,
        };
        if let Some((target, reason)) = (self.leftover)(rel, e) {
            self.s.clean("file", &target, reason);
        }
        note_mail_store(&mut self.s, rel);
        self.stored.insert(rel.to_owned());
        if link.is_some() {
            self.links.insert(rel.to_owned());
        }
        let entry = HomeEntry {
            kind: e.kind,
            path: &e.path,
            rel,
            mode: e.mode,
            mtime: e.mtime,
            size: e.size,
            link: None,
        };
        store_home(
            &mut self.s,
            &entry,
            link,
            None,
            &mut &mut *body,
            self.sink.as_deref_mut(),
        )
    }
}

/// A database name a dump file may carry.
pub(super) fn is_db_name(db: &str) -> bool {
    !db.is_empty()
        && db.len() <= 64
        && db
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// `rel` below `prefix/`, or `rel` itself for an empty prefix.
pub(super) fn under<'a>(path: &'a str, prefix: &str) -> Option<&'a str> {
    if prefix.is_empty() {
        return Some(path);
    }
    path.strip_prefix(prefix)
        .and_then(|r| r.strip_prefix('/'))
        .filter(|r| !r.is_empty())
}

/// Joins two relative home paths.
pub(super) fn join(a: &str, b: &str) -> String {
    match (a.is_empty(), b.is_empty()) {
        (true, _) => b.to_owned(),
        (_, true) => a.to_owned(),
        _ => format!("{a}/{b}"),
    }
}

/// A source home path below `home`, as a canonical folder relative to the new home; `Some("")`
/// for the home itself and None when it leaves the home.
pub(super) fn home_rel(path: &str, home: &str) -> Option<String> {
    let rest = path
        .trim_end_matches('/')
        .strip_prefix(home.trim_end_matches('/'))?;
    if !(rest.is_empty() || rest.starts_with('/')) {
        return None;
    }
    let rel = rest.trim_start_matches('/');
    let ok = !has_control(rel)
        && (rel.is_empty()
            || rel
                .split('/')
                .all(|seg| !seg.is_empty() && seg != "." && seg != ".."));
    ok.then(|| rel.to_owned())
}

/// Sets the source and target account names; a source name that is reserved here needs a target.
/// Names the account before its home is walked; `old_home` is its home folder at the source.
pub(super) fn name_account(
    s: &mut ReadState,
    format: &'static str,
    source: &str,
    target: Option<&str>,
    old_home: &str,
) -> Result<()> {
    s.format = format;
    s.source_user = source.to_owned();
    s.target = v::validate_username(target.unwrap_or(source))?;
    s.old_homes = vec![old_home.to_owned()];
    Ok(())
}

/// `text` with each absolute path below a home folder of the source naming `new_home` instead;
/// None when it names none. A folder is matched whole, never as part of a longer name.
pub(super) fn rehome(text: &str, old_homes: &[String], new_home: &str) -> Option<String> {
    let in_name = |c: char| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-');
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    let mut changed = false;
    while let Some(c) = rest.chars().next() {
        let starts_path = out
            .chars()
            .next_back()
            .is_none_or(|p| !in_name(p) && p != '/');
        let tail = old_homes
            .iter()
            .filter(|old| starts_path && old.as_str() != new_home)
            .filter_map(|old| rest.strip_prefix(old.as_str()))
            .find(|tail| tail.chars().next().is_none_or(|n| !in_name(n)));
        match tail {
            Some(tail) => {
                out.push_str(new_home);
                rest = tail;
                changed = true;
            }
            None => {
                out.push(c);
                rest = &rest[c.len_utf8()..];
            }
        }
    }
    changed.then_some(out)
}

/// The plan's account, in the cPanel reader's shape.
pub(super) struct AccountFacts {
    pub(super) contact: Option<String>,
    pub(super) plan: Option<String>,
    pub(super) ip: Option<String>,
    pub(super) disk_quota_mb: Option<Value>,
    pub(super) bandwidth_mb: Option<Value>,
    pub(super) caps: serde_json::Map<String, Value>,
}

pub(super) fn account_json(s: &mut ReadState, primary: &str, f: AccountFacts) -> Value {
    if f.plan.as_deref().is_some_and(|p| !super::is_plan_name(p)) {
        s.warn(
            "plan-name-unusable",
            "the source plan name is not a valid plan name here; choose a plan on apply",
            None,
        );
    }
    let contact = f
        .contact
        .map(|c| c.trim().to_ascii_lowercase())
        .filter(|c| super::is_address(c));
    let ip = f.ip.filter(|ip| v::canonical_ipv4(ip, "IP").is_ok());
    let unlimited_zero = |q: Value| if q == json!(0) { json!("unlimited") } else { q };
    json!({
        "username": s.target,
        "primaryDomain": primary,
        "contactEmail": contact,
        "sourcePlan": f.plan.filter(|p| super::is_plan_name(p)),
        "sourceIps": ip.into_iter().collect::<Vec<_>>(),
        "diskQuotaMb": f.disk_quota_mb.map(unlimited_zero),
        "bandwidthMbMonth": f.bandwidth_mb.map(unlimited_zero),
        "caps": f.caps,
        "passwordResetRequired": true,
    })
}

/// Source limit keys and the plan count each one sets here.
pub(super) fn caps_of(
    values: &BTreeMap<String, String>,
    keys: &[(&str, &str)],
) -> serde_json::Map<String, Value> {
    let mut caps = serde_json::Map::new();
    for (key, cap) in keys {
        if let Some(l) = super::limit_of(values.get(*key).map(String::as_str)) {
            caps.insert((*cap).to_owned(), l);
        }
    }
    caps
}

/// A planned domain; its document root is checked as a folder inside the new home.
pub(super) fn add_domain(
    s: &mut ReadState,
    out: &mut Vec<PlanDomain>,
    name: &str,
    kind: &'static str,
    parent: Option<&str>,
    doc_root: &str,
    php: Option<String>,
) {
    let name = name.trim().to_ascii_lowercase();
    if !super::is_domain(&name) {
        s.warn(
            "domain-skipped",
            format!("invalid domain {}", clip(&name, 100)),
            None,
        );
        return;
    }
    if out.iter().any(|d| d.name == name) {
        return;
    }
    let home = format!("/home/{}", s.target);
    let fallback = if kind == "primary" {
        "public_html".to_owned()
    } else {
        name.clone()
    };
    let doc_root = match v::validate_doc_root(&home, doc_root)
        .ok()
        .and_then(|abs| abs.strip_prefix(&format!("{home}/")).map(str::to_owned))
    {
        Some(d) => d,
        None => {
            s.warn(
                "docroot-outside-home",
                format!(
                    "{name}: document root {} is not usable inside the new home; using {fallback}",
                    clip(doc_root, 200)
                ),
                None,
            );
            fallback
        }
    };
    out.push(PlanDomain {
        name,
        kind,
        parent: parent.map(str::to_owned),
        doc_root,
        server_aliases: Vec::new(),
        php_version: php,
        wildcard: false,
    });
}

/// The domain a subdomain hangs from among the planned primary and addon domains.
pub(super) fn parent_of(domains: &[PlanDomain], name: &str) -> Option<String> {
    domains
        .iter()
        .filter(|d| {
            matches!(d.kind, "primary" | "addon") && name.ends_with(&format!(".{}", d.name))
        })
        .max_by_key(|d| d.name.len())
        .map(|d| d.name.clone())
}

/// One database user with ALL privileges on each of `databases` from `hosts`, keeping a
/// `mysql_native_password` hash when the source stored one.
pub(super) fn db_user(
    s: &mut ReadState,
    source: &str,
    hosts: &[String],
    grants: Vec<(String, Vec<String>)>,
    hash: Option<&str>,
) -> Option<Value> {
    let name = super::map_prefixed(s, source, "database-user", xpanel_core::rules::DB_USER_MAX)?;
    let hash = hash.map(str::trim).filter(|h| {
        h.len() == 41 && h.starts_with('*') && h[1..].bytes().all(|b| b.is_ascii_hexdigit())
    });
    let grants: Vec<Value> = grants
        .into_iter()
        .map(|(database, privs)| {
            let normalized = xpanel_os::db::normalize_privileges(Some(&privs)).unwrap_or_default();
            json!({ "database": database, "privileges": normalized })
        })
        .collect();
    let mut user = json!({ "sourceName": source, "name": name, "hosts": hosts, "grants": grants, "passwordResetRequired": true });
    if let Some(h) = hash {
        user["authPlugin"] = json!("mysql_native_password");
        user["authString"] = json!(h.to_ascii_uppercase());
        user["passwordResetRequired"] = json!(false);
    }
    Some(user)
}

/// Hosts a database user connects from, checked; remote ones are collected for the review.
pub(super) fn db_hosts(
    s: &mut ReadState,
    who: &str,
    raw: &[String],
    remote: &mut BTreeSet<String>,
) -> Vec<String> {
    let mut hosts = Vec::new();
    for h in raw {
        match xpanel_os::db::assert_db_host(h.trim()) {
            Ok(host) => {
                if !super::LOCAL_HOSTS.contains(&host.as_str()) {
                    remote.insert(host.clone());
                }
                if !hosts.contains(&host) {
                    hosts.push(host);
                }
            }
            Err(e) => s.warn(
                "grant-dropped",
                format!(
                    "host {} for {} is not allowed: {}",
                    clip(h, 80),
                    clip(who, 80),
                    clip(&e.message, 200)
                ),
                None,
            ),
        }
    }
    hosts
}

pub(super) fn remote_notice(s: &mut ReadState, remote: &BTreeSet<String>) {
    if !remote.is_empty() {
        let list: Vec<&str> = remote.iter().take(20).map(String::as_str).collect();
        s.warn(
            "remote-mysql-hosts",
            format!("remote MySQL access from {} needs review", list.join(", ")),
            None,
        );
    }
}

/// The notices for every database user, mailbox and FTP login that needs a new password.
pub(super) fn password_notices(s: &mut ReadState, db_users: &[Value], logins: &[&Value]) {
    if db_users.iter().any(|u| u["passwordResetRequired"] == true) {
        s.warn(
            "password-not-kept",
            "database users without a stored mysql_native_password hash need new passwords",
            None,
        );
    }
    if logins.iter().any(|m| m["passwordResetRequired"] == true) {
        s.warn(
            "password-not-kept",
            "mailboxes and FTP accounts without a stored SHA-512 password hash need new passwords",
            None,
        );
    }
}

/// A stored mail or FTP password as Dovecot and Pure-FTPd read it here, when it is SHA-512-crypt;
/// a `{SCHEME}` prefix names the scheme.
pub(super) fn crypt_hash(field: &str) -> Option<String> {
    let f = field.trim();
    let bare = match f.strip_prefix('{') {
        Some(rest) => {
            let (scheme, hash) = rest.split_once('}')?;
            if !matches!(
                scheme.to_ascii_uppercase().as_str(),
                "SHA512-CRYPT" | "CRYPT"
            ) {
                return None;
            }
            hash
        }
        None => f,
    };
    sha512_crypt(bare)
}

/// A TXT value a panel keeps as one string longer than a DNS string may be (a 2048-bit DKIM
/// key), as the strings of 255 bytes it is published in.
fn long_txt(content: &str) -> Option<String> {
    let c = content.trim();
    let inner = c
        .strip_prefix('"')
        .and_then(|rest| rest.strip_suffix('"'))
        .unwrap_or(c);
    if inner.len() <= xpanel_os::dns::TXT_CHUNK_MAX {
        return None;
    }
    let mut value = String::with_capacity(inner.len());
    let mut chars = inner.chars();
    while let Some(ch) = chars.next() {
        match ch {
            '\\' => value.push(chars.next()?),
            // A bare quote ends a string: the value is already several strings.
            '"' => return None,
            _ => value.push(ch),
        }
    }
    xpanel_os::dns::quote_txt(&value).ok()
}

/// A zone from structured records, each checked as the zone editor checks it.
pub(super) fn zone_from_records(
    s: &mut ReadState,
    zone: &str,
    records: Vec<xpanel_os::types::RecordInput>,
) -> Value {
    let mut ok = Vec::new();
    for mut r in records.into_iter().take(5000) {
        if r.record_type.eq_ignore_ascii_case("TXT") {
            if let Some(split) = long_txt(&r.content) {
                r.content = split;
            }
        }
        match xpanel_os::dns::validate_record(&r) {
            Ok(rec) => ok.push(rec),
            Err(e) => s.warn(
                "dns-record-skipped",
                format!(
                    "{zone}: {} {} {}: {}",
                    clip(&r.name, 100),
                    clip(&r.record_type, 10),
                    clip(&r.content, 100),
                    clip(&e.message, 200)
                ),
                None,
            ),
        }
    }
    super::zone_json(zone, &ok)
}

/// Forwarders of one domain in the plan's shape; destinations are checked addresses only.
pub(super) fn forwarders_json(
    s: &mut ReadState,
    domain: &str,
    list: Vec<(String, Vec<String>)>,
    default: Value,
) -> Value {
    let max = xpanel_os::mail_routing::MAX_FORWARD_TARGETS;
    let mut out: Vec<(String, Vec<String>)> = Vec::new();
    for (local, to) in list {
        let local = local.trim().to_ascii_lowercase();
        if !super::is_local_part(&local) {
            s.warn(
                "forwarder-skipped",
                format!(
                    "invalid forwarder source {}",
                    clip(&format!("{local}@{domain}"), 100)
                ),
                None,
            );
            continue;
        }
        let mut dests: Vec<String> = Vec::new();
        for t in to {
            let t = t.trim().to_ascii_lowercase();
            if t.is_empty() {
                continue;
            }
            if !super::is_address(&t) {
                s.warn(
                    "forwarder-skipped",
                    format!("{local}@{domain} -> {} is not imported", clip(&t, 100)),
                    None,
                );
                continue;
            }
            if !dests.contains(&t) {
                dests.push(t);
            }
        }
        match out.iter_mut().find(|(l, _)| *l == local) {
            Some((_, existing)) => {
                for t in dests {
                    if !existing.contains(&t) {
                        existing.push(t);
                    }
                }
            }
            None if !dests.is_empty() => out.push((local, dests)),
            None => {}
        }
    }
    for (local, to) in &mut out {
        if to.len() > max {
            s.warn(
                "forwarder-truncated",
                format!("{local}@{domain} keeps its first {max} destinations"),
                None,
            );
            to.truncate(max);
        }
    }
    let forwarders: Vec<Value> = out
        .into_iter()
        .map(|(local, to)| json!({ "local": local, "to": to }))
        .collect();
    json!({ "domain": domain, "forwarders": forwarders, "defaultAddress": default })
}

/// A mailbox address of this account's domains, or a notice and None.
pub(super) fn mailbox_address(
    s: &mut ReadState,
    own: &BTreeSet<String>,
    address: &str,
) -> Option<(String, String)> {
    let address = address.trim().to_ascii_lowercase();
    let (local, domain) = address.split_once('@')?;
    if !own.contains(domain) {
        s.warn(
            "mailbox-skipped",
            format!(
                "mail domain {} is not a domain of this account",
                clip(domain, 100)
            ),
            None,
        );
        return None;
    }
    if !is_hosted_address(&address) {
        s.warn(
            "mailbox-skipped",
            format!("invalid mailbox {}", clip(&address, 100)),
            None,
        );
        return None;
    }
    Some((local.to_owned(), domain.to_owned()))
}

/// `KEY='value' KEY2='value'` (HestiaCP's records) or `key=value` per line (DirectAdmin's).
pub(super) fn quoted_pairs(line: &str) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    let mut rest = line.trim();
    while let Some(eq) = rest.find("='") {
        let key = rest[..eq].trim();
        let after = &rest[eq + 2..];
        let Some(end) = after.find('\'') else {
            break;
        };
        if !key.is_empty() && key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
            out.insert(key.to_owned(), after[..end].to_owned());
        }
        rest = after[end + 1..].trim_start();
    }
    out
}

pub(super) fn key_values(text: &str) -> BTreeMap<String, String> {
    text.lines()
        .filter_map(|l| l.split_once('='))
        .map(|(k, v)| (k.trim().to_owned(), v.trim().to_owned()))
        .filter(|(k, _)| !k.is_empty())
        .collect()
}

/// A PHP version from a source label (`PHP-8_3`, `PHP 8.2`, `plesk-php82-fpm`).
pub(super) fn php_of(raw: &str) -> Option<String> {
    static RE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let c = super::re(&RE, r"(?i)php[ _-]?(\d)[._]?(\d)(?:$|[^0-9])").captures(raw.trim())?;
    Some(format!("{}.{}", &c[1], &c[2]))
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use flate2::write::GzEncoder;

    #[derive(Clone, Copy)]
    pub(crate) enum Item<'a> {
        File(&'a str, &'a [u8]),
        Dir(&'a str),
        Symlink(&'a str, &'a str),
        Hardlink(&'a str, &'a str),
    }

    pub(crate) fn tar_of(items: &[Item<'_>]) -> Vec<u8> {
        let mut b = tar::Builder::new(Vec::new());
        for item in items {
            let mut h = tar::Header::new_gnu();
            h.set_mode(0o644);
            h.set_size(0);
            match item {
                Item::File(p, data) => {
                    h.set_size(data.len() as u64);
                    b.append_data(&mut h, p, *data).unwrap();
                }
                Item::Dir(p) => {
                    h.set_entry_type(EntryType::Directory);
                    b.append_data(&mut h, p, std::io::empty()).unwrap();
                }
                Item::Symlink(p, t) | Item::Hardlink(p, t) => {
                    h.set_entry_type(if matches!(item, Item::Symlink(..)) {
                        EntryType::Symlink
                    } else {
                        EntryType::Link
                    });
                    b.append_link(&mut h, p, t).unwrap();
                }
            }
        }
        b.into_inner().unwrap()
    }

    pub(crate) fn gz(data: &[u8]) -> Vec<u8> {
        let mut e = GzEncoder::new(Vec::new(), flate2::Compression::fast());
        std::io::Write::write_all(&mut e, data).unwrap();
        e.finish().unwrap()
    }

    pub(crate) fn zst(data: &[u8]) -> Vec<u8> {
        zstd::encode_all(data, 3).unwrap()
    }

    pub(crate) const NOW: &str = "2026-12-16T00:00:00.000Z";

    /// The plan of an archive written to a temporary file, read the way inspect reads it.
    pub(crate) fn plan_of(archive: &[u8]) -> Result<ReadResult> {
        let dir = std::env::temp_dir().join(format!("xp-import-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir(&dir).unwrap();
        let path = dir.join("a.tar");
        std::fs::write(&path, archive).unwrap();
        let out = read_path(&path, None, Limits::default(), None, NOW);
        std::fs::remove_dir_all(&dir).unwrap();
        out
    }

    #[test]
    fn an_old_home_path_is_renamed_whole_and_a_whm_backup_is_told_by_its_cp_file() {
        let old = ["/home/bob".to_owned(), "/home2/bob".to_owned()];
        assert_eq!(
            rehome(
                "AuthUserFile \"/home/bob/.htpasswds/x/passwd\"\nphp_value a /home2/bob\n",
                &old,
                "/home/bobby"
            )
            .as_deref(),
            Some("AuthUserFile \"/home/bobby/.htpasswds/x/passwd\"\nphp_value a /home/bobby\n")
        );
        // A longer name, a path that only ends like the home, and the same home stay.
        assert_eq!(
            rehome(
                "/home/bobby/a /data/home/bob/a /home/bob2/a\n",
                &old,
                "/home/bobby"
            ),
            None
        );
        assert_eq!(rehome("/home/bob/a", &old, "/home/bob"), None);

        assert_eq!(panel_of("bob/cp/bob"), Some(Origin::Cpanel));
        assert_eq!(panel_of("bob/cp/fred"), None);
        assert_eq!(panel_of("bob"), None);
        assert_eq!(panel_of("cpmove-bob"), Some(Origin::Cpanel));
    }

    /// The plan of `archive` and the files its import puts in the new home.
    pub(crate) fn staged(archive: &[u8]) -> (ReadResult, BTreeMap<String, Vec<u8>>) {
        staged_as(archive, false)
    }

    /// As [`staged`], for the archive of a sync: only what changed on the source.
    pub(crate) fn staged_sync(archive: &[u8]) -> (ReadResult, BTreeMap<String, Vec<u8>>) {
        staged_as(archive, true)
    }

    fn staged_as(archive: &[u8], delta: bool) -> (ReadResult, BTreeMap<String, Vec<u8>>) {
        use nix::sys::memfd::{MFdFlags, memfd_create};
        use std::io::Seek;
        let dir = std::env::temp_dir().join(format!("xp-import-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(dir.join("sql")).unwrap();
        let path = dir.join("a.tar");
        std::fs::write(&path, archive).unwrap();
        let mut file =
            std::fs::File::from(memfd_create("import-test", MFdFlags::MFD_CLOEXEC).unwrap());
        let mut sink = super::super::Sink::new(file.try_clone().unwrap(), dir.join("sql"));
        sink.cleanup = super::super::cleanup::Selection::parse(&[], delta).unwrap();
        let read = read_path(&path, None, Limits::default(), Some(&mut sink), NOW);
        std::fs::remove_dir_all(&dir).unwrap();
        let read = read.unwrap();
        sink.finish().unwrap();
        file.rewind().unwrap();
        let mut home = BTreeMap::new();
        let mut tar = tar::Archive::new(flate2::read::GzDecoder::new(file));
        for entry in tar.entries().unwrap() {
            let mut entry = entry.unwrap();
            let name = entry.path().unwrap().to_string_lossy().into_owned();
            let mut bytes = vec![];
            entry.read_to_end(&mut bytes).unwrap();
            home.insert(name, bytes);
        }
        (read, home)
    }

    pub(crate) fn codes(plan: &Value) -> Vec<String> {
        plan["warnings"]
            .as_array()
            .unwrap()
            .iter()
            .map(|w| w["code"].as_str().unwrap().to_owned())
            .collect()
    }

    #[test]
    fn the_panel_is_read_from_the_entry_names() {
        assert_eq!(panel_of("cpmove-bob/cp/bob"), Some(Origin::Cpanel));
        assert_eq!(panel_of("backup/user.conf"), Some(Origin::DirectAdmin));
        assert_eq!(
            panel_of("domains/a.example/public_html/x"),
            Some(Origin::DirectAdmin)
        );
        assert_eq!(
            panel_of("domains/a.example/backup_user-data_2612190000.tzst"),
            Some(Origin::Plesk)
        );
        assert_eq!(panel_of("domains/a.example"), None);
        assert_eq!(panel_of("hestia/user.conf"), Some(Origin::Hestia));
        assert_eq!(panel_of("meta.xml"), Some(Origin::CyberPanel));
        assert_eq!(panel_of("shop_wp.sql"), Some(Origin::CyberPanel));
        assert_eq!(panel_of("backup_info_2612190000.xml"), Some(Origin::Plesk));
        assert_eq!(panel_of("clients/c1/x"), Some(Origin::Plesk));
        assert_eq!(panel_of("random/file"), None);
    }

    #[test]
    fn packing_is_read_from_the_first_bytes() {
        let t = tar_of(&[Item::File("a", b"1")]);
        for packed in [t.clone(), gz(&t), zst(&t)] {
            let mut out = Vec::new();
            unpacked(packed.as_slice())
                .unwrap()
                .read_to_end(&mut out)
                .unwrap();
            assert_eq!(out, t);
        }
        // pzstd: a skippable frame, then the data in frames of its own.
        let mut pzstd = vec![0x50, 0x2a, 0x4d, 0x18, 4, 0, 0, 0, 9, 9, 9, 9];
        pzstd.extend(zst(&t[..512]));
        pzstd.extend(zst(&t[512..]));
        let mut out = Vec::new();
        unpacked(pzstd.as_slice())
            .unwrap()
            .read_to_end(&mut out)
            .unwrap();
        assert_eq!(out, t);
        assert!(unpacked(b"PK\x03\x04rest".as_slice()).is_err());
        assert!(unpacked(b"Salted__xxxxxxxx".as_slice()).is_err());
        assert!(unpacked(b"plain text".as_slice()).is_err());
        assert!(plan_of(&tar_of(&[Item::File("notes/readme", b"x")])).is_err());
    }

    #[test]
    fn the_home_refuses_writes_through_links_and_skips_escapes() {
        let mut w = Walk::new(Limits::default(), None);
        let e = |path: &str, kind: Kind, link: Option<&str>| Entry {
            path: path.to_owned(),
            kind,
            mode: 0o644,
            mtime: 0,
            size: 0,
            link: link.map(str::to_owned),
        };
        let none = |_: &str| None;
        let same = |p: &str| Some(p.to_owned());
        w.home(
            "www",
            &e("www", Kind::Symlink, Some("public_html")),
            &mut std::io::empty(),
            &none,
        )
        .unwrap();
        w.home(
            "out",
            &e("out", Kind::Symlink, Some("../../etc")),
            &mut std::io::empty(),
            &none,
        )
        .unwrap();
        w.home(
            "abs",
            &e("abs", Kind::Symlink, Some("/etc/passwd")),
            &mut std::io::empty(),
            &none,
        )
        .unwrap();
        assert!(
            w.home(
                "www/x",
                &e("www/x", Kind::File, None),
                &mut std::io::empty(),
                &none
            )
            .is_err()
        );
        w.home("f", &e("f", Kind::File, None), &mut std::io::empty(), &none)
            .unwrap();
        w.home("f", &e("f", Kind::File, None), &mut std::io::empty(), &none)
            .unwrap();
        w.home(
            "g",
            &e("g", Kind::Hardlink, Some("f")),
            &mut std::io::empty(),
            &same,
        )
        .unwrap();
        w.home(
            "h",
            &e("h", Kind::Hardlink, Some("missing")),
            &mut std::io::empty(),
            &same,
        )
        .unwrap();
        w.home(
            ".my.cnf",
            &e(".my.cnf", Kind::File, None),
            &mut std::io::empty(),
            &none,
        )
        .unwrap();
        let codes: Vec<&str> =
            w.s.warnings
                .iter()
                .map(|x| x["code"].as_str().unwrap())
                .collect();
        assert_eq!(
            codes,
            [
                "symlink-escape",
                "symlink-escape",
                "duplicate-entry",
                "hardlink-skipped",
                "credentials-file-skipped"
            ]
        );
        assert_eq!((w.s.files, w.s.symlinks), (2, 1));
    }

    #[test]
    fn nested_and_compressed_content_counts_against_the_limits() {
        let inner = tar_of(&[
            Item::File("a", b"1"),
            Item::File("b", b"2"),
            Item::File("c", b"3"),
        ]);
        let limits = Limits {
            max_entries: 3,
            max_total_bytes: 1 << 20,
        };
        let mut w = Walk::new(limits, None);
        let outer = tar_of(&[Item::File("x.tar.gz", &gz(&inner))]);
        let r = w.tar(outer.as_slice(), &mut |w, _e, body| {
            w.nested(body, &mut |_, _, _| Ok(()))
        });
        assert_eq!(r.unwrap_err().code, ErrorCode::LimitExceeded);
        let limits = Limits {
            max_entries: 10,
            max_total_bytes: 100,
        };
        let mut w = Walk::new(limits, None);
        let big = zst(&vec![b'x'; 1000]);
        let r = w.dump(
            "db",
            "db.sql.zst",
            &mut unpacked(big.as_slice()).unwrap(),
            true,
        );
        assert_eq!(r.unwrap_err().code, ErrorCode::LimitExceeded);
    }

    #[test]
    fn the_walk_ends_at_the_end_marker_and_a_long_txt_value_is_split() {
        // Plesk appends its signature after the tar's end marker.
        let mut signed = tar_of(&[Item::File("a", b"1"), Item::File("b", b"2")]);
        signed.extend(b"<backup-sign><block name=\"a\" size=\"1\">QUJD</block></backup-sign>\n");
        let mut names = Vec::new();
        Walk::new(Limits::default(), None)
            .tar(signed.as_slice(), &mut |_, e, _| {
                names.push(e.path.clone());
                Ok(())
            })
            .unwrap();
        assert_eq!(names, ["a", "b"]);

        let key = format!("v=DKIM1; k=rsa; p={}", "A".repeat(400));
        let record = |content: String| xpanel_os::types::RecordInput {
            zone: "a.example".into(),
            name: "google._domainkey".into(),
            record_type: "TXT".into(),
            ttl: 3600,
            content,
            priority: None,
        };
        let mut s = ReadState::default();
        let zone = zone_from_records(
            &mut s,
            "a.example",
            vec![
                record(format!("\"{}\"", key.replace(';', "\\;"))),
                record(key.clone()),
                record("\"short\" \"strings\"".into()),
            ],
        );
        assert!(s.warnings.is_empty(), "{:?}", s.warnings);
        let records = zone["records"].as_array().unwrap();
        assert_eq!(records.len(), 3);
        assert_eq!(long_txt(&key).unwrap().matches('"').count(), 4);
        assert_eq!(records[0]["content"], key);
        assert_eq!(records[1]["content"], key);
        assert_eq!(records[2]["content"], "shortstrings");
    }

    #[test]
    fn small_parsers_read_source_layouts() {
        let p = quoted_pairs("DOMAIN='a.example' ALIAS='www.a.example' FTP_USER='' BAD KEY='x'");
        assert_eq!(p["DOMAIN"], "a.example");
        assert_eq!(p["FTP_USER"], "");
        assert_eq!(php_of("PHP-8_3").as_deref(), Some("8.3"));
        assert_eq!(php_of("PHP 8.2").as_deref(), Some("8.2"));
        assert_eq!(php_of("plesk-php82-fpm").as_deref(), Some("8.2"));
        assert_eq!(php_of("default"), None);
        let h = format!("$6$salt${}", "a".repeat(86));
        assert!(crypt_hash(&format!("{{SHA512-CRYPT}}{h}")).is_some());
        assert!(crypt_hash(&h).is_some());
        assert!(crypt_hash("{BLF-CRYPT}$2y$05$abc").is_none());
        assert!(crypt_hash("$1$abc$def").is_none());
        assert_eq!(
            home_rel("/home/u/web/a/public_html/", "/home/u").as_deref(),
            Some("web/a/public_html")
        );
        assert_eq!(home_rel("/home/u", "/home/u").as_deref(), Some(""));
        assert_eq!(home_rel("/home/u2/x", "/home/u"), None);
        assert_eq!(home_rel("/home/u/../x", "/home/u"), None);
    }
}
