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
use std::os::unix::fs::MetadataExt as _;
use std::path::Path;
use std::sync::LazyLock;

use flate2::read::MultiGzDecoder;
use serde_json::{Value, json};
use tar::EntryType;
use xpanel_core::rules::USERNAME_MAX;
use xpanel_core::{ErrorCode, Result};
use xpanel_lifecycle::inplace::model::{Feature, Limit};
/// A stored mail, FTP or account password hash in the form this server keeps it.
pub(super) use xpanel_os::service_password::kept as crypt_hash;
pub(super) use xpanel_os::service_password::kept_for_mail as mail_hash;
use xpanel_os::validate as v;

use super::{
    HomeEntry, Kind, Limits, Notice, PlanDomain, Planned, ReadResult, ReadState, Sink, UserIniFile,
    assemble, clean_path, clip, has_control, home_exclusion, invalid, is_hosted_address, names,
    note_mail_store, php_directives, read_archive, read_capped, resolve_link, stage_dump,
    store_home, text_of, unreadable,
};
use crate::error::xpanel_err;

/// A database user's grants: each database with its privileges.
pub(super) type DbGrants = Vec<(String, Vec<String>)>;

/// The hosts other than this server that the source granted database users from, each with
/// those users' source names.
pub(super) type RemoteHosts = BTreeMap<String, BTreeSet<String>>;

/// MariaDB's host pattern for any host, which this server never grants.
pub(super) const ANY_HOST: &str = "%";

/// The panels whose account backups this import reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Origin {
    Cpanel,
    DirectAdmin,
    Hestia,
    Plesk,
    CyberPanel,
    AaPanel,
    /// A server with no panel.
    Generic,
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
        // Plesk's stream has the grants of the database server here, in any order; a CyberPanel
        // backup has its dumps here, and a `meta.xml` that tells it.
        "addresses" | "grants.sql" if seg.len() == 1 => None,
        "aapanel.json" => Some(Origin::AaPanel),
        "generic.json" => Some(Origin::Generic),
        "hestia" | "vesta" | "pam" | "web" | "dns" | "mail" | "db" | "cron" | "user_dir"
        | ".zstd" => Some(Origin::Hestia),
        "meta.xml" | "public_html" | "vmail" | "vhost.conf" | "apache.conf" => {
            Some(Origin::CyberPanel)
        }
        "clients" | "resellers" | ".discovered" => Some(Origin::Plesk),
        t if seg.len() == 1 && plesk_xml(t) => Some(Origin::Plesk),
        t if seg.len() == 1
            && [".sql", ".sql.gz", ".pem", ".backup.json", ".vhost.conf"]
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
    survey_tar(unpacked(f)?, limits)
}

/// [`survey`] of an unpacked tar.
pub(super) fn survey_tar(
    src: impl Read,
    limits: Limits,
) -> Result<(Origin, BTreeMap<String, String>)> {
    let mut w = Walk::new(limits, None);
    let mut panel = None;
    let mut docs = BTreeMap::new();
    // HestiaCP's stream and Plesk's both have this file, and it can come before one that names
    // the panel.
    let mut addresses = None;
    let mut done = false;
    w.tar(src, &mut |w, e, body| {
        if done {
            return Ok(());
        }
        if panel.is_none() {
            panel = panel_of(&e.path);
        }
        match panel {
            None if e.path == "addresses" && e.kind == Kind::File => {
                addresses = w.text(body, super::META_CAP, &e.path)?;
            }
            None => {}
            Some(Origin::CyberPanel) => {
                // Each site's `vhost.conf` lies beside the description, in any order.
                let wanted = e.path == "meta.xml"
                    || (e.path.ends_with("vhost.conf") && !e.path.contains('/'));
                if wanted
                    && e.kind == Kind::File
                    && let Some(t) = w.text(body, super::META_CAP, &e.path)?
                {
                    docs.insert(e.path.clone(), t);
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
            // The account's name comes after its sites in these archives, and what is said of a
            // site can come after its files. A stream sends the home last.
            Some(Origin::Hestia) => {
                let site = matches!(
                    e.path.split('/').collect::<Vec<_>>().as_slice(),
                    ["web", _, "hestia" | "vesta", "web.conf"] | ["web", _, "conf", _]
                );
                if under(&e.path, "home").is_some() {
                    done = true;
                } else if e.kind == Kind::File
                    && (site
                        || matches!(
                            e.path.as_str(),
                            "pam/passwd" | "addresses" | "hestia/error-pages" | "hestia/ftp-system"
                        ))
                    && let Some(t) = w.text(body, super::META_CAP, &e.path)?
                {
                    docs.insert(e.path.clone(), t);
                }
            }
            // What says where its sites lie, which holds before their files are read.
            Some(Origin::DirectAdmin) => {
                if e.kind == Kind::File
                    && super::directadmin::read_first(&e.path)
                    && let Some(t) = w.text(body, super::GRANTS_CAP, &e.path)?
                {
                    docs.insert(e.path.clone(), t);
                }
            }
            Some(Origin::AaPanel | Origin::Generic) => {
                let description = matches!(e.path.as_str(), "aapanel.json" | "generic.json");
                if description && e.kind == Kind::File {
                    if let Some(t) = w.text(body, super::GRANTS_CAP, &e.path)? {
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
    if panel == Origin::Hestia
        && let Some(text) = addresses
    {
        docs.insert("addresses".to_owned(), text);
    }
    Ok((panel, docs))
}

/// Tells the job that reads an archive how much of its file is read.
struct Counted {
    file: std::fs::File,
    done: u64,
    size: Option<u64>,
}

impl Read for Counted {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = self.file.read(buf)?;
        self.done += n as u64;
        crate::job_progress::bytes(self.done, self.size);
        Ok(n)
    }
}

/// Reads the archive at `path` with the reader of the panel that made it.
pub(super) fn read_path(
    path: &Path,
    target: Option<&str>,
    limits: Limits,
    mut sink: Option<&mut Sink>,
    now_iso: &str,
) -> Result<ReadResult> {
    if let Some(t) = target {
        v::validate_username(t)?;
    }
    let (panel, docs) = survey(path, limits)?;
    let file = crate::peer_auth::open_nofollow_readonly(path)?;
    let f = Counted {
        size: file.metadata().ok().map(|m| m.len()),
        file,
        done: 0,
    };
    if panel == Origin::Cpanel {
        return read_archive(f, target, limits, sink, now_iso);
    }
    let w = Walk::new(limits, sink.as_deref_mut());
    let read = read_walk(
        panel,
        Source::Archive(unpacked(f)?),
        w,
        &docs,
        target,
        now_iso,
    )?;
    if let Some(sink) = sink {
        sink.store_user_ini(&read.user_ini)?;
    }
    Ok(read)
}

/// Reads `src` with the reader of `panel`, one of those that read through a [`Walk`].
pub(super) fn read_walk(
    panel: Origin,
    src: Source<'_>,
    w: Walk<'_>,
    docs: &BTreeMap<String, String>,
    target: Option<&str>,
    now_iso: &str,
) -> Result<ReadResult> {
    match panel {
        Origin::DirectAdmin => super::directadmin::read(src, w, docs, target, now_iso),
        Origin::Hestia => super::hestia::read(src, w, docs, target, now_iso),
        Origin::Plesk => super::plesk::read(src, w, docs, target, now_iso),
        Origin::CyberPanel => super::cyberpanel::read(src, w, docs, target, now_iso),
        Origin::AaPanel => super::aapanel::read(src, w, docs, target, now_iso),
        Origin::Generic => super::generic::read(src, w, docs, target, now_iso),
        Origin::Cpanel => Err(invalid("a cPanel account is not read through a walk")),
    }
}

/// What a reader walks: an archive, the account where it lies on this server, or an account's
/// records and the names of its files without their content.
pub(super) enum Source<'a> {
    Archive(Box<dyn Read + 'a>),
    Live(&'a super::live::Tree),
    Listed {
        settings: Box<dyn Read + 'a>,
        names: Box<dyn Read + 'a>,
    },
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

/// A file a reader writes into the new home.
fn made_file(path: String, text: &str, mode: u32) -> Entry {
    Entry {
        path,
        kind: Kind::File,
        mode,
        mtime: 0,
        size: text.len() as u64,
        link: None,
    }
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

/// The most of an `.htaccess` that is read to add this server's own blocks to it.
pub(super) const HTACCESS_MAX: u64 = 64 * 1024;

/// The `.htaccess` of a folder the reader may add blocks to, kept back until the walk has ended.
#[derive(Default)]
enum Held {
    /// The source has shown none.
    #[default]
    Absent,
    Text(Entry, String),
    /// A sync does not bring it: the file that lies in the home here, and its text to be.
    Here(UserIniFile, String),
    /// A link, or no text of a size to edit: it passed as it is.
    Closed,
}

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
    /// By its path in the new home.
    held: BTreeMap<String, Held>,
}

pub(super) type OnEntry<'f, 'k> =
    dyn FnMut(&mut Walk<'k>, &Entry, &mut dyn Read) -> Result<()> + 'f;

impl<'k> Walk<'k> {
    pub(super) fn new(limits: Limits, mut sink: Option<&'k mut Sink>) -> Self {
        Self {
            s: ReadState {
                site_php: sink
                    .as_mut()
                    .map(|sink| std::mem::take(&mut sink.site_php))
                    .unwrap_or_default(),
                ..ReadState::default()
            },
            sink,
            leftover: |_, _| None,
            limits,
            entries: 0,
            bytes: 0,
            stored: HashSet::new(),
            links: HashSet::new(),
            held: BTreeMap::new(),
        }
    }

    /// Lists the records of `zones` the old panel made for its own services: `(name below the
    /// zone, record types, reason)`.
    pub(super) fn dns_leftovers<'z>(
        &mut self,
        zones: impl IntoIterator<Item = &'z Value>,
        rules: &[(&str, &[&str], &str)],
    ) {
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

    /// Takes what each site set for PHP at the source, by its name. An account converted where it
    /// lies has no restore, which takes these values from the account's state: its read says what
    /// goes to a site's own folder.
    pub(super) fn own_php<'i>(
        &mut self,
        domains: &[PlanDomain],
        ini: impl Fn(&str) -> Option<&'i BTreeMap<String, String>>,
    ) {
        if self.s.recorder.is_some() {
            self.s.site_php = php_directives::of_planned_sites(domains, &self.s.server_php, ini);
        }
    }

    /// The plan, with the old panel's leftovers this walk listed.
    pub(super) fn finish(mut self, mut planned: Planned, now_iso: &str) -> Result<ReadResult> {
        self.source_addresses(&mut planned);
        let empty: Vec<&str> = planned
            .domains
            .iter()
            .filter(|d| d.kind != "alias" && d.redirect.is_none() && !d.without_site)
            .filter(|d| !self.holds_any(&d.doc_root))
            // The files of an application lie in its own folder, not in its domain's.
            .filter(|_| self.s.old_home_place != "application")
            .map(|d| d.name.as_str())
            .collect();
        if !empty.is_empty() {
            let names = clip(&empty.join(", "), 400);
            self.s.warn(
                "files-not-in-backup",
                format!("the source sent no folder for these sites, so they open empty; check their folders on the old server: {names}"),
                None,
            );
        }
        assemble(self.s, planned, now_iso)
    }

    /// The zones name the source by the address its visitors use. Where the panel's records give
    /// none but a private one, or none at all, that is the address its main domain answers at.
    fn source_addresses(&mut self, planned: &mut Planned) {
        let public = |ip: &str| {
            ip.parse::<std::net::Ipv4Addr>()
                .is_ok_and(|ip| !ip.is_private() && !ip.is_loopback() && !ip.is_link_local())
        };
        let known = planned.account["sourceIps"].as_array();
        if known.is_some_and(|ips| ips.iter().filter_map(Value::as_str).any(public)) {
            return;
        }
        let primary = planned.account["primaryDomain"]
            .as_str()
            .unwrap_or_default();
        let found: Vec<Value> = planned
            .zones
            .iter()
            .filter(|z| z["zone"] == primary)
            .flat_map(|z| z["records"].as_array().into_iter().flatten())
            .filter(|r| r["type"] == "A")
            .filter(|r| {
                let name = r["name"].as_str().unwrap_or_default();
                name == "@" || name.trim_end_matches('.') == primary
            })
            .map(|r| r["content"].clone())
            .filter(|ip| ip.as_str().is_some_and(public))
            .collect();
        if found.is_empty() {
            if !planned.zones.is_empty() {
                self.s.warn(
                    "source-address-unknown",
                    "the old panel's records do not tell its server's public address, so the DNS records keep the addresses they had; check them before the domains point here",
                    None,
                );
            }
            return;
        }
        if let Some(ips) = planned.account["sourceIps"].as_array_mut() {
            ips.extend(found);
        }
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
        let mut archive = tar::Archive::new(super::tar_links::LinkSizes::new(src));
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
                continue;
            };
            if kind == Kind::File {
                crate::job_progress::item(Some(&path));
            }
            let header = entry.header();
            let link = matches!(kind, Kind::Symlink | Kind::Hardlink).then(|| {
                entry
                    .link_name_bytes()
                    .map(|b| super::names::text(&b))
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

    /// Calls `f` for every entry of `src`: an archive's, or the live tree's (its records, then
    /// its files where they lie, then its databases as the running server lists them).
    pub(super) fn walk(&mut self, src: Source<'_>, f: &mut OnEntry<'_, 'k>) -> Result<()> {
        let tree = match src {
            Source::Archive(r) => return self.tar(r, f),
            Source::Live(tree) => tree,
            Source::Listed { settings, names } => {
                self.tar(settings, f)?;
                return self.tar(names, f);
            }
        };
        self.tar(std::io::Cursor::new(&tree.settings), f)?;
        let limits = self.limits;
        tree.walk(limits, &mut |e, body| match body {
            Some(body) => {
                super::live::visit(&mut self.s, e);
                f(self, &e.entry, body)
            }
            None => {
                super::live::refuse(&mut self.s, e);
                Ok(())
            }
        })?;
        super::live::name_refused(&mut self.s);
        tree.lend_databases(&mut self.s);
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

    /// One file of the folder Dovecot keeps a mailbox's Sieve scripts in.
    pub(super) fn sieve(&mut self, mailbox: String, e: &Entry, body: &mut dyn Read) -> Result<()> {
        let text = match e.kind {
            Kind::File if e.path.ends_with(".sieve") => {
                self.text(body, super::filters::FILE_CAP, &e.path)?
            }
            _ => None,
        };
        self.s.filter_files.add_sieve(mailbox, e, text);
        Ok(())
    }

    /// A PEM file, or None (and a notice) when it is larger than a PEM file can be.
    pub(super) fn pem(&mut self, body: &mut dyn Read, path: &str) -> Result<Option<String>> {
        match read_capped(&mut &mut *body, super::PEM_CAP)? {
            Some(b) => {
                self.s.holds(b.len())?;
                Ok(Some(String::from_utf8_lossy(&b).into_owned()))
            }
            None => {
                self.s.warn(
                    "ssl-file-too-large",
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
        self.s.recorded(|r| r.skip(path, code));
        self.s.warn(code, reason, Some(path));
    }

    /// Whether the walk met `rel` of the new home. A sync meets only what changed.
    pub(super) fn holds(&self, rel: &str) -> bool {
        self.stored.contains(rel) || self.sink.as_ref().is_some_and(|s| s.cleanup.delta)
    }

    /// Whether the walk met `folder` of the new home or anything in it.
    pub(super) fn holds_any(&self, folder: &str) -> bool {
        let below = format!("{folder}/");
        self.holds(folder) || self.stored.iter().any(|p| p.starts_with(&below))
    }

    /// What the walk met below `folder` of the new home, relative to it.
    pub(super) fn below<'w>(&'w self, folder: &'w str) -> impl Iterator<Item = &'w str> {
        self.stored.iter().filter_map(move |p| under(p, folder))
    }

    /// Each mailbox folder of the new home, `mail/<domain>/<local>`, the walk met a message in.
    pub(super) fn with_messages(&self) -> BTreeSet<String> {
        let folder = |path: &String| {
            let (at, _) = path.strip_prefix("mail/")?.rsplit_once('/')?;
            let at = at
                .strip_suffix("/cur")
                .or_else(|| at.strip_suffix("/new"))?;
            let mut parts = at.splitn(3, '/');
            Some(format!("mail/{}/{}", parts.next()?, parts.next()?))
        };
        self.stored.iter().filter_map(folder).collect()
    }

    /// Keeps the `.htaccess` of `folder` back, for [`Walk::edit_htaccess`].
    pub(super) fn hold_htaccess(&mut self, folder: &str) {
        self.held.entry(join(folder, ".htaccess")).or_default();
    }

    /// Takes the `.htaccess` of `folder`, which the reader held, from the home here where a sync
    /// does not bring it. A list of names has no text to edit: there a file with nothing but this
    /// server's own blocks counts as one the import makes.
    pub(super) fn htaccess_from_home(&mut self, folder: &str) {
        let path = join(folder, ".htaccess");
        let Some(sink) = self.sink.as_deref_mut() else {
            return;
        };
        let list = sink.placed.is_some();
        let known = sink.home_here.as_ref();
        let Some((home, uid)) = known.filter(|_| list || sink.cleanup.delta) else {
            return;
        };
        if !matches!(self.held.get(&path), Some(Held::Absent)) {
            return;
        }
        let file = |mode: u32, mtime: i64, text: &str| UserIniFile {
            rel: path.clone(),
            mode: mode & 0o777,
            mtime: mtime.try_into().unwrap_or_default(),
            body: text.as_bytes().to_vec(),
            made: false,
        };
        let here = xpanel_lifecycle::safe_path::open_below(home, &names::on_disk(&path), *uid);
        let held = match here {
            Ok((opened, meta)) => {
                let mut text = String::new();
                let read = opened.take(HTACCESS_MAX + 1).read_to_string(&mut text);
                match read.is_ok_and(|n| n as u64 <= HTACCESS_MAX) {
                    true => Held::Here(file(meta.mode(), meta.mtime(), &text), text),
                    false => Held::Closed,
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                Held::Here(file(0o644, 0, ""), String::new())
            }
            Err(_) => Held::Closed,
        };
        let Some(placed) = sink.placed.as_mut() else {
            self.held.insert(path, held);
            return;
        };
        let own = |t: &str| crate::htaccess_blocks::Htaccess::parse(t).own_text();
        if matches!(&held, Held::Here(_, text) if own(text).trim().is_empty()) {
            placed.push(super::home_list::Placed {
                place: 0,
                dest: path,
                link: None,
            });
        }
    }

    /// The `.htaccess` of `folder`, where the reader held it and the source has one, or the home
    /// here after [`Walk::htaccess_from_home`].
    pub(super) fn htaccess(&self, folder: &str) -> Option<&str> {
        match self.held.get(&join(folder, ".htaccess"))? {
            Held::Text(_, text) | Held::Here(_, text) => Some(text),
            _ => None,
        }
    }

    /// Rewrites the `.htaccess` of `folder`, which the reader held, or makes it where the source
    /// has none. False when what lies there cannot be edited, or lies behind a link.
    pub(super) fn edit_htaccess(
        &mut self,
        folder: &str,
        edit: impl FnOnce(&str) -> String,
    ) -> bool {
        let path = join(folder, ".htaccess");
        let linked = path
            .match_indices('/')
            .any(|(at, _)| self.links.contains(&path[..at]));
        if linked || self.stored.contains(&path) {
            return false;
        }
        let delta = self.sink.as_ref().is_some_and(|s| s.cleanup.delta);
        match self.held.entry(path.clone()).or_default() {
            Held::Closed => false,
            // A sync holds only what changed: the import made the edit of a file that is not in
            // it, and a new file would replace that one.
            Held::Absent if delta => true,
            held @ Held::Absent => {
                *held = Held::Text(made_file(path, "", 0o644), edit(""));
                true
            }
            Held::Text(_, text) | Held::Here(_, text) => {
                *text = edit(text);
                true
            }
        }
    }

    /// Writes each `.htaccess` that was kept back, and one of the home here where it has another
    /// text now.
    pub(super) fn release_htaccess(&mut self) -> Result<()> {
        for (path, held) in std::mem::take(&mut self.held) {
            match held {
                Held::Text(e, text) => {
                    let e = Entry {
                        size: text.len() as u64,
                        ..e
                    };
                    self.home(&path, &e, &mut text.as_bytes(), &|_| None)?;
                }
                Held::Here(mut file, text) if file.body != text.as_bytes() => {
                    file.body = text.into_bytes();
                    if let Some(sink) = self.sink.as_deref_mut() {
                        sink.store_user_ini(&[file])?;
                    }
                }
                _ => {}
            }
        }
        Ok(())
    }

    /// Adds the Error Pages block that shows each of a site's own pages for its status to the
    /// `.htaccess` of `root`, but for the codes that file answers itself. The pages lie in
    /// `folder` of the root.
    pub(super) fn error_pages(&mut self, root: &str, folder: &str, mut pages: Vec<(u16, String)>) {
        use crate::web_directives::{Model, render};
        if pages.is_empty() {
            return;
        }
        let done = self.edit_htaccess(root, |text| {
            let own: Vec<u16> = text
                .lines()
                .filter_map(|line| {
                    let mut words = line.split_whitespace();
                    let named = words
                        .next()
                        .is_some_and(|d| d.eq_ignore_ascii_case("ErrorDocument"));
                    words.next().filter(|_| named)?.parse().ok()
                })
                .collect();
            pages.retain(|(code, _)| !own.contains(code));
            pages.sort();
            pages.dedup();
            crate::htaccess_blocks::Htaccess::parse(text)
                .with_block("error-pages", &render(&Model::ErrorPages(pages)))
        });
        if !done {
            self.s.warn(
                "error-page-not-set",
                format!(
                    "the site's own error pages are in {}, but {} could not be edited to show them; set them in Error Pages",
                    join(root, folder),
                    join(root, ".htaccess")
                ),
                None,
            );
        }
    }

    /// Protects `folder` of the new home with Directory Privacy, as the source protected it:
    /// for `users`, each with the password hash `hash` finds. A folder that cannot be protected
    /// here is named in the review with its `site`, and so are users whose password does not move.
    pub(super) fn protect(
        &mut self,
        site: &str,
        folder: &str,
        title: &str,
        users: &[String],
        hash: impl Fn(&str) -> Option<String>,
    ) -> Result<()> {
        use crate::directory_privacy as privacy;
        let title: String = title
            .chars()
            .filter(|c| !c.is_control() && *c != '"' && *c != '\\')
            .take(128)
            .collect();
        let title = match title.trim() {
            "" => "Protected",
            t => t,
        };
        let within = |at: &&String| *at == folder || under(at, folder).is_some();
        let kept_here = self.sink.as_ref().is_some_and(|s| s.cleanup.delta);
        // A sync does not show the files that stayed the same: one may hold a `Satisfy`.
        let satisfy_all = kept_here
            || (self.s.satisfy.iter()).any(|at| within(&at) || under(folder, at).is_some());
        let block = privacy::render_block(&self.s.new_home(), folder, title, satisfy_all);
        let mut open: BTreeSet<&String> = self.s.late_access.iter().filter(within).collect();
        open.extend(self.s.closed_htaccess.iter().filter(within));
        if kept_here && self.htaccess(folder).is_none() {
            open.extend(self.s.satisfy.iter().filter(within));
        }
        let open: Vec<String> = open.into_iter().cloned().collect();
        let done = privacy::assert_folder(folder).is_ok()
            && self.edit_htaccess(folder, |text| {
                crate::htaccess_blocks::Htaccess::parse(text).with_block(privacy::BLOCK, &block)
            });
        if !done {
            let what = if folder.is_empty() {
                "the home"
            } else {
                folder
            };
            let notice = super::web_config::open_notice(what, site);
            self.s.warn("protected-directory-open", notice, None);
            return Ok(());
        }
        self.s.password_folders.insert(folder.to_owned());
        if !open.is_empty() {
            let notice = super::web_config::open_notice(&clip(&open.join(", "), 1000), site);
            self.s.warn("protected-directory-open", notice, None);
        }
        let kept: Vec<(String, String)> = users
            .iter()
            .filter(|user| privacy::is_htpasswd_username(user))
            .filter_map(|user| Some((user.clone(), hash(user)?)))
            .filter(|(_, hash)| privacy::is_htpasswd_hash(hash))
            .collect();
        if kept.len() < users.len() {
            self.s.warn(
                "protected-directory-users",
                format!("{folder} of {site} is protected here; {} of its {} users need a new password in Directory Privacy", users.len() - kept.len(), users.len()),
                None,
            );
        }
        let text = privacy::render_passwd(&kept);
        let e = made_file(privacy::passwd_path(folder), &text, 0o640);
        self.home(&e.path, &e, &mut text.as_bytes(), &|_| None)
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
            self.s.recorded(|r| r.excluded(&e.path, code));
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
        if self.stored.contains(rel) || matches!(self.held.get(rel), Some(Held::Text(..))) {
            if e.kind != Kind::Dir {
                self.s.warn(
                    "duplicate-entry",
                    "the archive holds this path twice; the first copy is kept",
                    Some(&e.path),
                );
            }
            return Ok(());
        }
        if matches!(self.held.get(rel), Some(Held::Absent)) {
            self.held.insert(rel.to_owned(), Held::Closed);
            if e.kind == Kind::File {
                let mut head = Vec::new();
                (&mut *body)
                    .take(HTACCESS_MAX + 1)
                    .read_to_end(&mut head)
                    .map_err(unreadable)?;
                match String::from_utf8(head) {
                    Ok(text) if text.len() as u64 <= HTACCESS_MAX => {
                        let folder = rel.rsplit_once('/').map_or("", |(folder, _)| folder);
                        self.s.note_access(folder, &text);
                        self.held
                            .insert(rel.to_owned(), Held::Text(e.clone(), text));
                        return Ok(());
                    }
                    other => {
                        let head = other.map_or_else(|e| e.into_bytes(), String::into_bytes);
                        let mut body = std::io::Cursor::new(head).chain(body);
                        return self.home(rel, e, &mut body, hardlink);
                    }
                }
            }
        }
        let link = match e.kind {
            Kind::Symlink => {
                let dir = rel.rsplit_once('/').map_or("", |(d, _)| d);
                let raw = e.link.clone().unwrap_or_default();
                let target = super::link_into_home(&raw, &self.s, dir).unwrap_or(raw);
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
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
        && !db.starts_with(['-', '.'])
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

/// The account's name here: the one asked for, else the source's own. A source name this server
/// gives no account (capitals, punctuation, more than 16 characters, a reserved word) becomes
/// the nearest name it does give, the same on every read, and the review names both. Whether
/// that name is free is checked where the account is made.
pub(super) fn target_name(s: &mut ReadState, source: &str, target: Option<&str>) -> Result<String> {
    if let Some(target) = target {
        return v::validate_username(target);
    }
    let refused = match v::validate_username(source) {
        Ok(name) => return Ok(name),
        Err(e) => e,
    };
    let mut name: String = source
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .map(|c| c.to_ascii_lowercase())
        .take(USERNAME_MAX)
        .collect();
    // A leading letter takes the name out of the digits and the reserved words.
    for _ in 0..4 {
        if name.is_empty() {
            break;
        }
        if let Ok(name) = v::validate_username(&name) {
            s.warn(
                "account-renamed",
                format!(
                    "the source account {} is named {name} here; its own name is not one this server gives an account",
                    clip(source, 100)
                ),
                None,
            );
            return Ok(name);
        }
        name.insert(0, 'u');
        name.truncate(USERNAME_MAX);
    }
    Err(refused)
}

/// Names the account before its home is walked; `old_home` is its home folder at the source, as
/// its records tell it. The in-place read has already found it on the server itself.
pub(super) fn name_account(
    s: &mut ReadState,
    format: &'static str,
    source: &str,
    target: Option<&str>,
    old_home: &str,
) -> Result<()> {
    s.format = format;
    s.source_user = source.to_owned();
    s.target = target_name(s, source, target)?;
    if s.old_homes.is_empty() {
        s.old_homes = vec![old_home.to_owned()];
    }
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
        let starts_path = match out.chars().next_back() {
            // `file:///home/bob`, and never the host of `https://home/bob`.
            Some('/') => out.ends_with("//"),
            before => before.is_none_or(|p| !in_name(p)),
        };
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

/// A file of the home under the path the home has here.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Rehomed {
    /// It does not name the old home, or is not a text.
    Same,
    New(Vec<u8>),
    /// It names the old home beside a value whose length cannot be told: a new path would make the
    /// value unreadable.
    Unsure,
}

/// [`rehome`] for the bytes of a file, whatever its character set.
pub(crate) fn rehome_file(bytes: &[u8], old_homes: &[String], new_home: &str) -> Rehomed {
    // Asked first: a home holds far more pictures than texts, and this ends early on them.
    if bytes.contains(&0) {
        return Rehomed::Same;
    }
    let text = String::from_utf8_lossy(bytes);
    let mut old = old_homes.iter().filter(|old| *old != new_home);
    if !old.any(|old| text.contains(old.as_str())) {
        return Rehomed::Same;
    }
    // One character a byte.
    let old: Vec<String> = old_homes.iter().map(|h| wide(h.as_bytes())).collect();
    let new = wide(new_home.as_bytes());
    if rehome(&wide(bytes), &old, &new).is_none() {
        return Rehomed::Same;
    }
    rehome_values(bytes, &old, &new, 0).map_or(Rehomed::Unsure, Rehomed::New)
}

fn wide(bytes: &[u8]) -> String {
    bytes.iter().copied().map(char::from).collect()
}

/// `bytes` with [`rehome`] applied beside and inside the strings PHP's `serialize` wrote, each of
/// which begins with its length in bytes; None where such a length cannot be told.
fn rehome_values(bytes: &[u8], old: &[String], new: &str, depth: usize) -> Option<Vec<u8>> {
    /// How deep serialized values may lie in each other.
    const DEPTH: usize = 16;
    // `S` and `C` count in other ways, and a backslash is of a text around the value.
    static VALUE: LazyLock<regex::bytes::Regex> = LazyLock::new(|| {
        regex::bytes::Regex::new(r#"(?-u)([sSC]):([0-9]+):(\\*)""#).expect("static pattern")
    });
    let plain = |part: &[u8]| match rehome(&wide(part), old, new) {
        Some(text) => text.chars().map(|c| c as u8).collect(),
        None => part.to_vec(),
    };
    let mut out = Vec::with_capacity(bytes.len());
    let (mut rest, mut from) = (bytes, 0);
    while let Some(found) = VALUE.captures(&rest[from..]) {
        let start = from + found.get(0)?.start();
        let value = &rest[from + found.get(0)?.end()..];
        let parts = std::str::from_utf8(&found[2])
            .ok()
            .and_then(|n| n.parse().ok())
            .filter(|_| found[1] == *b"s" && found[3].is_empty())
            .and_then(|n: usize| value.split_at_checked(n))
            .filter(|(_, after)| after.starts_with(b"\";"));
        let Some((value, after)) = parts else {
            // The end of a word, such as `css:12:"`.
            if start > 0 && rest[start - 1].is_ascii_alphanumeric() {
                from = start + 1;
                continue;
            }
            return None;
        };
        if depth == DEPTH {
            return None;
        }
        let value = rehome_values(value, old, new, depth + 1)?;
        out.extend(plain(&rest[..start]));
        out.extend(format!("s:{}:\"", value.len()).bytes());
        out.extend(value);
        (rest, from) = (after, 0);
    }
    out.extend(plain(rest));
    Some(out)
}

/// The plan's account, in the cPanel reader's shape.
pub(super) struct AccountFacts {
    pub(super) contact: Option<String>,
    pub(super) plan: Option<String>,
    /// The source server's addresses, as its panel records them.
    pub(super) ips: Vec<String>,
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
    let mut ips: Vec<String> = Vec::new();
    for ip in f.ips.iter().map(|ip| ip.trim()) {
        if v::canonical_ipv4(ip, "IP").is_ok() && !ips.iter().any(|x| x == ip) {
            ips.push(ip.to_owned());
        }
    }
    // The reader left the account's stored password hash here when the source kept one.
    let kept = s.account_shadow.as_deref().and_then(crypt_hash);
    let unlimited_zero = |q: Value| if q == json!(0) { json!("unlimited") } else { q };
    json!({
        "username": s.target,
        "primaryDomain": primary,
        "contactEmail": contact,
        "sourcePlan": f.plan.filter(|p| super::is_plan_name(p)),
        "sourceIps": ips,
        "diskQuotaMb": f.disk_quota_mb.map(unlimited_zero),
        "bandwidthMbMonth": f.bandwidth_mb.map(unlimited_zero),
        "caps": f.caps,
        "passwordResetRequired": kept.is_none(),
        "authString": kept,
    })
}

/// The plan's account for a source that sets no limits: it has none here either.
pub(super) fn unlimited_account(s: &mut ReadState, primary: &str, ips: Vec<String>) -> Value {
    s.warn(
        "no-limits",
        Notice::with(
            "the source sets this account no limits, and it has none here: not for disk space, traffic, memory, CPU time or processes; this command gives it some, with your own numbers in it:",
            &[format!(
                "xwhmapi account set-limits {} 'resources:={{\"diskMb\":10240,\"memoryMb\":2048}}'",
                s.target
            )],
            400,
        ),
        None,
    );
    let unlimited = |names: &[&str]| -> serde_json::Map<String, Value> {
        let all = names.iter().map(|n| ((*n).to_owned(), json!("unlimited")));
        all.collect()
    };
    let caps = [
        "addonDomains",
        "aliasDomains",
        "subdomains",
        "mailboxes",
        "forwarders",
        "mailingLists",
        "ftpAccounts",
        "databases",
        "phpWorkers",
    ];
    let facts = AccountFacts {
        contact: None,
        plan: None,
        ips,
        disk_quota_mb: Some(json!("unlimited")),
        bandwidth_mb: Some(json!("unlimited")),
        caps: unlimited(&caps),
    };
    let mut account = account_json(s, primary, facts);
    account["resources"] = json!(unlimited(&["memoryMb", "maxProcesses", "cpuPercent"]));
    account
}

/// What the old panel let the account use, in the words of systemd it stores (`150%`, `2G`, `400`),
/// as this account's `resources`. A value below the least this panel takes becomes that; one that
/// is empty or no such number is left out.
pub(super) fn slice_limits(cpu: Option<&str>, memory: Option<&str>, tasks: Option<&str>) -> Value {
    let number = |raw: &str| raw.parse::<f64>().ok().filter(|n| *n > 0.0 && *n <= 1e15);
    let cpu = cpu.and_then(|v| number(v.trim().strip_suffix('%')?));
    let memory = memory.map(str::trim).and_then(|v| {
        let unit = v.chars().last().map(|c| c.to_ascii_uppercase());
        let power = unit.and_then(|c| "KMGT".find(c));
        let digits = if power.is_some() {
            &v[..v.len() - 1]
        } else {
            v
        };
        Some(number(digits)? * 1024f64.powi(power.map_or(0, |at| at as i32 + 1)))
    });
    let mut out = serde_json::Map::new();
    let mut put = |key: &str, value: Option<f64>, least: f64, most: f64| {
        if let Some(value) = value {
            out.insert(
                key.to_owned(),
                json!(value.ceil().clamp(least, most) as u64),
            );
        }
    };
    put("cpuPercent", cpu, 1.0, 409_600.0);
    put(
        "memoryMb",
        memory.map(|bytes| bytes / 1_048_576.0),
        64.0,
        1e9,
    );
    put(
        "maxProcesses",
        tasks.and_then(|v| number(v.trim())),
        10.0,
        4_194_304.0,
    );
    Value::Object(out)
}

/// Notes each limit of `values` that `keys` names, in the panel's words and with the plan limit
/// it sets here (None where nothing here holds it), for the mapping report.
pub(super) fn note_limits(
    s: &mut ReadState,
    values: &BTreeMap<String, String>,
    keys: &[(&str, Option<&str>)],
) {
    for (key, here) in keys {
        if let Some(value) = values.get(*key).map(|v| v.trim()).filter(|v| !v.is_empty()) {
            s.source_limits.push(Limit {
                source_name: (*key).to_owned(),
                source_value: clip(value, 100),
                xpanel_name: here.map(str::to_owned),
            });
        }
    }
}

/// Notes each feature of `values` that `keys` names, switched on where `on` says so.
pub(super) fn note_features(
    s: &mut ReadState,
    values: &BTreeMap<String, String>,
    keys: &[(&str, Option<&str>)],
    on: fn(&str) -> bool,
) {
    for (key, here) in keys {
        debug_assert!(here.is_none_or(xpanel_core::catalog::is_account_feature));
        if let Some(value) = values.get(*key) {
            s.source_features.push(Feature {
                source_name: (*key).to_owned(),
                enabled: on(value.trim()),
                xpanel_name: here.map(str::to_owned),
            });
        }
    }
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

/// A document root of the source as a folder of the new home, or None when it cannot be one.
fn inside_home(s: &ReadState, doc_root: &str) -> Option<String> {
    let home = format!("/home/{}", s.target);
    let abs = v::validate_doc_root(&home, doc_root.trim_end_matches('/')).ok()?;
    abs.strip_prefix(&format!("{home}/")).map(str::to_owned)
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
    let fallback = if kind == "primary" {
        "public_html".to_owned()
    } else {
        name.clone()
    };
    let doc_root = match inside_home(s, doc_root) {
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
        wildcard_doc_root: None,
        redirect: None,
        suspended: false,
        force_https: false,
        without_site: false,
        doc_root_slash: false,
    });
}

/// Makes `parent` answer every name below it, as the source's wildcard did, from the folder and
/// with the PHP version the source gave the wildcard, where it gave it its own.
pub(super) fn add_wildcard(
    s: &mut ReadState,
    out: &mut [PlanDomain],
    parent: &str,
    doc_root: Option<&str>,
    php: Option<String>,
) {
    let Some(d) = out.iter_mut().find(|d| d.name == parent) else {
        s.warn(
            "domain-skipped",
            format!(
                "wildcard {} has no parent domain",
                clip(&format!("*.{parent}"), 100)
            ),
            None,
        );
        return;
    };
    let root = doc_root.and_then(|r| inside_home(s, r));
    super::answer_wildcard(s, d, doc_root, root, php);
}

/// A wildcard among the names of `site`: each name below `base` shows that site, also where `base`
/// itself is another site of the account.
pub(super) fn add_wildcard_name(s: &mut ReadState, out: &mut [PlanDomain], base: &str, site: &str) {
    let alias = |d: &PlanDomain| d.kind == "alias" && d.parent.as_deref() == Some(site);
    let same = base == site || out.iter().any(|d| d.name == base && alias(d));
    let other = out.iter().find(|d| !same && d.name == site);
    let (root, php) = other
        .map(|d| (d.doc_root.clone(), d.php_version.clone()))
        .unzip();
    add_wildcard(s, out, base, root.as_deref(), php.flatten());
}

/// Makes `domain` answer with the redirect it had at the source; `keep_path` when the source
/// added the request's path to the target, and a target `//host/path` where it kept the visitor's
/// http or https too. A target or a status the state cannot hold stays out and is named; so is a
/// path the target cannot take after it.
pub(super) fn set_redirect(
    s: &mut ReadState,
    out: &mut [PlanDomain],
    domain: &str,
    to: &str,
    code: &str,
    keep_path: bool,
) {
    let to = to.trim();
    let code = match code.trim() {
        "" | "301" => 301,
        "302" => 302,
        _ => 0,
    };
    // The state takes a path after a target without a query, a fragment, `%` or `$`.
    let keep_path = keep_path && !to.contains(['?', '#', '%', '$']);
    let redirect = xpanel_os::DomainRedirect {
        to: to.to_owned(),
        code,
        keep_path,
    };
    let usable = v::assert_site_redirect(&redirect).is_ok() && !to.contains(['\'', ';']);
    match out.iter_mut().find(|d| d.name == domain) {
        Some(d) if usable => {
            d.redirect = Some((to.to_owned(), code, keep_path));
            if !keep_path {
                s.warn(
                    "redirect-path-not-kept",
                    format!(
                        "{domain} sends every request to {to} here; the path of a request is not added to it"
                    ),
                    None,
                );
            }
        }
        _ => s.warn(
            "redirect-not-imported",
            format!(
                "the redirect of {} to {} is not imported; set it again",
                clip(domain, 100),
                clip(to, 200)
            ),
            None,
        ),
    }
}

/// One autoresponder as a source panel holds it.
pub(super) struct Responder<'a> {
    pub(super) address: &'a str,
    pub(super) enabled: bool,
    pub(super) subject: &'a str,
    pub(super) body: &'a str,
    pub(super) html: bool,
    /// When it starts and stops answering, in seconds of the Unix epoch.
    pub(super) start: Option<i64>,
    pub(super) end: Option<i64>,
    /// The hours between two replies to one sender.
    pub(super) interval_hours: Option<i64>,
}

/// A whole-second UTC time as the plan and the mail routing write it.
fn utc_time(seconds: i64) -> Option<String> {
    let t = time::OffsetDateTime::from_unix_timestamp(seconds).ok()?;
    (0..=9999).contains(&t.year()).then(|| {
        format!(
            "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.000Z",
            t.year(),
            u8::from(t.month()),
            t.day(),
            t.hour(),
            t.minute(),
            t.second()
        )
    })
}

/// Adds a source autoresponder to the plan in the fields a saved one has here. One this server
/// would refuse (an address of another account, no message, a message over 64 KiB) stays out
/// and the review names its address.
pub(super) fn add_responder(s: &mut ReadState, own: &BTreeSet<String>, r: Responder<'_>) {
    let address = r.address.trim().to_ascii_lowercase();
    let line = |text: &str| -> String {
        let clean: String = text
            .chars()
            .map(|c| {
                if c.is_control() || matches!(c, '\u{2028}' | '\u{2029}') {
                    ' '
                } else {
                    c
                }
            })
            .collect();
        clean.trim().chars().take(256).collect()
    };
    let subject = line(r.subject);
    let body: String = r
        .body
        .chars()
        .filter(|c| !c.is_control() || matches!(c, '\t' | '\n' | '\r'))
        .collect();
    let reason = if !is_hosted_address(&address)
        || !address
            .split_once('@')
            .is_some_and(|(_, d)| own.contains(d))
    {
        Some("its address is not on a domain of this account")
    } else if body.len() > 64 * 1024 {
        Some("its message is longer than 64 KiB")
    } else if s
        .autoresponders
        .iter()
        .any(|a| a["address"] == address.as_str())
    {
        Some("the address has another one")
    } else if r.enabled && (subject.is_empty() || body.trim().is_empty()) {
        Some("it has no subject or no message")
    } else {
        None
    };
    if let Some(reason) = reason {
        s.warn(
            "autoresponder-not-imported",
            format!(
                "the autoresponder of {} is not imported: {reason}; set it again",
                clip(&address, 100)
            ),
            None,
        );
        return;
    }
    let end = r.end.filter(|e| r.start.is_none_or(|start| *e > start));
    let (text, html) = if r.html {
        ("", body.as_str())
    } else {
        (body.as_str(), "")
    };
    s.autoresponders.push(json!({
        "address": address,
        "enabled": r.enabled,
        "subject": subject,
        "body": text,
        "htmlBody": html,
        "startDate": r.start.and_then(utc_time),
        "endDate": end.and_then(utc_time),
        "replyIntervalHours": r.interval_hours.unwrap_or(24).clamp(1, 8760),
    }));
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
    let grants: Vec<Value> = grants
        .into_iter()
        .map(|(database, privs)| {
            let normalized = xpanel_os::db::normalize_privileges(Some(&privs)).unwrap_or_default();
            json!({ "database": database, "privileges": normalized })
        })
        .collect();
    let mut user = json!({ "sourceName": source, "name": name, "hosts": hosts, "grants": grants, "passwordResetRequired": true });
    give_hash(&mut user, hash);
    Some(user)
}

/// Gives a database user of the plan its password at the source, where `hash` is one this server's
/// MariaDB takes.
pub(super) fn give_hash(user: &mut Value, hash: Option<&str>) {
    let hash = hash.map(str::trim).filter(|h| {
        h.len() == 41 && h.starts_with('*') && h[1..].bytes().all(|b| b.is_ascii_hexdigit())
    });
    if let Some(h) = hash {
        user["authPlugin"] = json!("mysql_native_password");
        user["authString"] = json!(h.to_ascii_uppercase());
        user["passwordResetRequired"] = json!(false);
    }
}

/// Hosts a database user connects from, checked; each host but this server is collected with
/// the user for the review. Any host (`%`) takes this server in, so it keeps `localhost`.
pub(super) fn db_hosts(
    s: &mut ReadState,
    who: &str,
    raw: &[String],
    remote: &mut RemoteHosts,
) -> Vec<String> {
    let mut hosts = Vec::new();
    for h in raw.iter().map(|h| h.trim()) {
        let checked = if h == ANY_HOST {
            Ok("localhost".to_owned())
        } else {
            xpanel_os::db::assert_db_host(h)
        };
        match checked {
            Ok(host) => {
                if h == ANY_HOST || !super::LOCAL_HOSTS.contains(&host.as_str()) {
                    let key = if h == ANY_HOST { h } else { &host };
                    remote
                        .entry(key.to_owned())
                        .or_default()
                        .insert(who.to_owned());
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

/// Answers the hosts of `remote` that go on the account's Remote database access list, and names
/// what comes and what does not. The list opens an address to every database user of the account,
/// so it takes only one that the source gave to each of `users`, the planned ones.
pub(super) fn remote_notice(
    s: &mut ReadState,
    remote: &RemoteHosts,
    users: &[Value],
) -> Vec<String> {
    let every = |held: &BTreeSet<String>| {
        let mut names = users.iter().map(|u| u["sourceName"].as_str());
        !users.is_empty() && names.all(|n| n.is_some_and(|n| held.contains(n)))
    };
    let (given, left): (Vec<_>, Vec<_>) = remote
        .iter()
        .partition(|(host, held)| *host != ANY_HOST && every(held));
    let given: Vec<String> = given.into_iter().map(|(host, _)| host.clone()).collect();
    if !given.is_empty() {
        let list = clip(&given.join(", "), 1000);
        s.warn(
            "remote-mysql-hosts-imported",
            format!("every database user of this account could sign in from these addresses at the source, and Remote database access lets all of them in from there: {list}"),
            None,
        );
    }
    if !left.is_empty() {
        let named: Vec<String> = left
            .iter()
            .map(|(host, held)| {
                let held: Vec<&str> = held.iter().map(String::as_str).collect();
                format!("{host} ({})", held.join(", "))
            })
            .collect();
        let list = clip(&named.join("; "), 1000);
        let message = if remote.contains_key(ANY_HOST) {
            format!(
                "remote MySQL access is not imported: {list}; this server refuses any host (%), and an address under Remote database access lets in every database user of the account, so add one only when all of them may sign in from it"
            )
        } else {
            format!(
                "remote MySQL access is not imported: {list}; an address under Remote database access lets in every database user of the account, so add one only when all of them may sign in from it"
            )
        };
        s.warn("remote-mysql-hosts", message, None);
    }
    given
}

/// Whose stored password a reader is keeping.
#[derive(Clone, Copy)]
pub(super) enum Login {
    Account,
    Mailbox,
    Ftp,
}

/// A stored password hash in the form this server keeps it. A hash it does not check (scrypt,
/// MD5-crypt but for a mailbox, bcrypt or yescrypt at a cost over its limit) is named in the
/// review once: that login needs a new password.
pub(super) fn kept_hash(s: &mut ReadState, login: Login, field: &str) -> Option<String> {
    let field = field.trim();
    let kept = match login {
        Login::Mailbox => mail_hash(field),
        Login::Account | Login::Ftp => crypt_hash(field),
    };
    if kept.is_none() && !field.is_empty() {
        let scheme = xpanel_os::service_password::scheme_name(field);
        let message = match login {
            Login::Account => format!(
                "the account password hash ({scheme}) is not one this server checks; a reset is required"
            ),
            Login::Mailbox => format!(
                "mailboxes whose password hash ({scheme}) is not one this server checks need new passwords"
            ),
            Login::Ftp => format!(
                "FTP accounts whose password hash ({scheme}) is not one this server checks need new passwords"
            ),
        };
        let code = match login {
            Login::Account => "password-not-kept",
            Login::Mailbox => "mailbox-password-not-kept",
            Login::Ftp => "ftp-password-not-kept",
        };
        s.warn_once(
            &format!("scheme:{}:{scheme}", login as u8),
            code,
            message,
            None,
        );
    }
    kept
}

/// Leaves out the yescrypt hashes of mailboxes and FTP logins on a server whose mail and FTP
/// services cannot check them: those logins need new passwords.
pub(super) fn without_yescrypt(read: &mut ReadResult) {
    for (list, code, who) in [
        ("mailboxes", "mailbox-password-not-kept", "mailboxes"),
        ("ftpAccounts", "ftp-password-not-kept", "FTP accounts"),
    ] {
        let logins = read.plan[list].as_array_mut().into_iter().flatten();
        let mut lost: Vec<String> = Vec::new();
        for login in logins.filter_map(Value::as_object_mut) {
            let hash = login.get("authString").and_then(Value::as_str);
            let yescrypt = hash.is_some_and(|hash| hash.contains("$y$"));
            if yescrypt {
                login.remove("authString");
                login.insert("passwordResetRequired".to_owned(), json!(true));
                let name = login.get("address").or_else(|| login.get("login"));
                lost.extend(name.and_then(Value::as_str).map(str::to_owned));
            }
        }
        if !lost.is_empty() {
            read.note(
                "review",
                code,
                format!("{who} whose password hash (yescrypt) is not one this server checks need new passwords"),
            );
        }
        for line in name_logins(code, &lost) {
            read.note("review", code, line);
        }
    }
}

/// Names each of these logins, which need a new password here or should get one, in as many lines
/// as they take: a name left out is a person who learns it at the sign-in. Each comes with the
/// commands that ask for the new passwords one after the other.
fn name_logins(code: &str, names: &[impl AsRef<str>]) -> Vec<Notice> {
    let (head, command) = match code {
        "mailbox-password-not-kept" => (
            "these mailboxes arrive without a password this server can check; set a new one for each",
            "xwhmapi mailbox set-password",
        ),
        "mailbox-password-weak" => (
            "the passwords of these mailboxes still work here, but the source stored them in an old, weak form (MD5-crypt); a new password is stored in a strong one",
            "xwhmapi mailbox set-password",
        ),
        "ftp-password-not-kept" => (
            "these FTP accounts arrive without a password this server can check; set a new one for each",
            "xwhmapi ftp-login set-password",
        ),
        _ => (
            "these database users arrive without a password this server can check; set a new one for each",
            "xwhmapi database-user set-password",
        ),
    };
    let mut groups: Vec<Vec<&str>> = Vec::new();
    let mut held = 0;
    for name in names.iter().map(AsRef::as_ref) {
        held += name.len() + 2;
        match groups.last_mut() {
            Some(group) if held < 900 => group.push(name),
            _ => {
                held = name.len();
                groups.push(vec![name]);
            }
        }
    }
    let said = groups.into_iter().map(|group| {
        let words: Vec<String> = group
            .iter()
            .map(|n| crate::cpanel_fetch::shell_word(n))
            .collect();
        let commands = [
            format!("for login in {}; do", words.join(" ")),
            "  read -rsp \"New password for $login: \" password && echo".to_owned(),
            format!("  printf %s \"$password\" | {command} \"$login\" password=@-"),
            "done; unset password".to_owned(),
        ];
        Notice::with(format!("{head}: {}", group.join(", ")), &commands, 4000)
    });
    said.collect()
}

/// The notices that name every database user, mailbox and FTP login that needs a new password, and
/// every mailbox that keeps one in a weak form.
pub(super) fn password_notices(
    s: &mut ReadState,
    db_users: &[Value],
    mailboxes: &[Value],
    ftp_accounts: &[Value],
) {
    for (logins, key, code) in [
        (db_users, "name", "database-password-not-kept"),
        (mailboxes, "address", "mailbox-password-not-kept"),
        (ftp_accounts, "login", "ftp-password-not-kept"),
    ] {
        let new = logins.iter().filter(|l| l["passwordResetRequired"] == true);
        let names: Vec<&str> = new.filter_map(|l| l[key].as_str()).collect();
        for line in name_logins(code, &names) {
            s.warn(code, line, None);
        }
    }
    let weak: Vec<&str> = mailboxes
        .iter()
        .filter(|m| {
            let hash = m["authString"].as_str();
            hash.is_some_and(xpanel_os::service_password::mail_only)
        })
        .filter_map(|m| m["address"].as_str())
        .collect();
    for line in name_logins("mailbox-password-weak", &weak) {
        s.warn("mailbox-password-weak", line, None);
    }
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

/// A zone from structured records.
pub(super) fn zone_from_records(
    s: &mut ReadState,
    zone: &str,
    mut records: Vec<xpanel_os::types::RecordInput>,
) -> Value {
    for r in &mut records {
        if r.record_type.eq_ignore_ascii_case("TXT")
            && let Some(split) = long_txt(&r.content)
        {
            r.content = split;
        }
    }
    super::zone_json(s, zone, &records)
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

/// No mailbox is suspended on its own here: without its password nobody signs in.
pub(super) fn mailbox_suspended(s: &mut ReadState, address: &str) {
    s.warn(
        "mailbox-suspended",
        format!(
            "the mailbox {} is suspended at the source; it arrives without its password, so nobody signs in until one is set, and it receives mail",
            clip(address, 100)
        ),
        None,
    );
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
    let c =
        super::re(&RE, r"(?i)php(?:-cgi)?[ _-]?(\d)[._]?(\d)(?:$|[^0-9])").captures(raw.trim())?;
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

    /// pkgacct writes a hard link with its file's size and no data after the header; the `tar`
    /// crate takes the size for data and loses its place in the archive.
    #[test]
    fn limits_of_a_systemd_slice_become_those_of_the_account() {
        let of = |cpu, memory, tasks| slice_limits(Some(cpu), Some(memory), Some(tasks));
        assert_eq!(
            of("12.5%", "1.5g", "4915"),
            json!({ "cpuPercent": 13, "memoryMb": 1536, "maxProcesses": 4915 })
        );
        // Less than this panel takes becomes its least; plain bytes are bytes.
        assert_eq!(
            of("20000000%", "1048576", "5"),
            json!({ "cpuPercent": 409_600, "memoryMb": 64, "maxProcesses": 10 })
        );
        for none in [
            "",
            " ",
            "0",
            "0%",
            "infinity",
            "unlimited",
            "-5M",
            "nan",
            "٥",
        ] {
            assert_eq!(of(none, none, none), json!({}), "{none}");
        }
        assert_eq!(slice_limits(None, None, None), json!({}));
    }

    #[test]
    fn the_first_walk_reads_a_hard_link_that_carries_a_size_and_no_data() {
        let mut archive = tar_of(&[Item::File("./web/bob.example/a.txt", b"fifteen bytes.\n")]);
        // Without the two blocks that end a tar: the link and the rest follow.
        archive.truncate(archive.len() - 1024);
        let mut link = tar::Header::new_gnu();
        link.set_path("./web/bob.example/b.txt").unwrap();
        link.set_entry_type(EntryType::Link);
        link.set_mode(0o644);
        link.set_size(15);
        link.set_link_name("./web/bob.example/a.txt").unwrap();
        link.set_cksum();
        archive.extend_from_slice(link.as_bytes());
        archive.extend(tar_of(&[
            Item::File("./pam/passwd", b"bob:x:1001:1001::/home/bob:/bin/bash\n"),
            Item::File("./hestia/user.conf", b"PACKAGE='default'\n"),
            Item::File(
                "./web/bob.example/hestia/web.conf",
                b"DOMAIN='bob.example' ALIAS='' SUSPENDED='no'\n",
            ),
        ]));
        let read = plan_of(&archive).unwrap();
        assert_eq!(read.plan["format"], "hestia");
        assert_eq!(read.plan["domains"][0]["name"], "bob.example");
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
        assert_eq!(
            rehome("file:///home/bob/a https://home/bob/", &old, "/home/bobby").as_deref(),
            Some("file:///home/bobby/a https://home/bob/")
        );

        assert_eq!(panel_of("bob/cp/bob"), Some(Origin::Cpanel));
        assert_eq!(panel_of("bob/cp/fred"), None);
        assert_eq!(panel_of("bob"), None);
        assert_eq!(panel_of("cpmove-bob"), Some(Origin::Cpanel));
        // The file of a child domain can be the first of a CyberPanel archive.
        let child = panel_of("blog.shop.example.vhost.conf");
        assert_eq!(child, Some(Origin::CyberPanel));
    }

    #[test]
    fn a_serialized_value_that_names_the_old_home_keeps_a_right_length() {
        let old = ["/home2/bob".to_owned()];
        let new = |text: &str| rehome_file(text.as_bytes(), &old, "/home/bobby");
        let becomes = |text: String, want: String| {
            assert_eq!(new(&text), Rehomed::New(want.into_bytes()), "{text}");
        };
        let s = |value: &str| format!("s:{}:\"{value}\";", value.len());
        // The value begins with the path; the one before it has nothing to change.
        becomes(
            "a:1:{s:3:\"dir\";s:16:\"/home2/bob/cache\";}".to_owned(),
            "a:1:{s:3:\"dir\";s:17:\"/home/bobby/cache\";}".to_owned(),
        );
        // The path in the middle, two values in one file, and a path outside of any value.
        becomes(
            format!(
                "/home2/bob|{}{}",
                s("in /home2/bob, or"),
                s("/home2/bob:/home2/bob/b")
            ),
            format!(
                "/home/bobby|{}{}",
                s("in /home/bobby, or"),
                s("/home/bobby:/home/bobby/b")
            ),
        );
        // The length counts bytes, also in a value with a quote or in another character set.
        becomes(s("/home2/bob/قهوة\";"), s("/home/bobby/قهوة\";"));
        assert_eq!(
            rehome_file(
                b"s:15:\"/home2/bob/\xe3\xca\xcc\xd1\";",
                &old,
                "/home/bobby"
            ),
            Rehomed::New(b"s:16:\"/home/bobby/\xe3\xca\xcc\xd1\";".to_vec())
        );
        // A value inside a value.
        becomes(s(&s("/home2/bob/x")), s(&s("/home/bobby/x")));
        // Text that only looks like one.
        becomes(
            "css:1:\"/home2/bob\"".to_owned(),
            "css:1:\"/home/bobby\"".to_owned(),
        );
        // Lengths that cannot be told: another count, a dump's escapes, PHP's other forms.
        for text in [
            "s:99:\"/home2/bob\";",
            "('s:10:\\\"/home2/bob\\\";')",
            "C:11:\"ArrayObject\":20:{s:10:\"/home2/bob\";}",
        ] {
            assert_eq!(new(text), Rehomed::Unsure, "{text}");
        }
        let mut deep = s("/home2/bob");
        for _ in 0..40 {
            deep = s(&deep);
        }
        assert_eq!(new(&deep), Rehomed::Unsure);
        // Nothing to change, and no text.
        for text in ["s:99:\"/home2/bobby\";", "\0/home2/bob"] {
            assert_eq!(new(text), Rehomed::Same, "{text}");
        }
    }

    /// The plan of `archive` and the files its import puts in the new home.
    pub(crate) fn staged(archive: &[u8]) -> (ReadResult, BTreeMap<String, Vec<u8>>) {
        staged_as(archive, &[], false, None)
    }

    /// As [`staged`], for the archive of a sync: only what changed on the source.
    pub(crate) fn staged_sync(archive: &[u8]) -> (ReadResult, BTreeMap<String, Vec<u8>>) {
        staged_as(archive, &[], true, None)
    }

    /// As [`staged`], with the leftovers the review selected and the trash item of an earlier run.
    pub(crate) fn staged_as(
        archive: &[u8],
        cleanup: &[Value],
        delta: bool,
        trash: Option<&str>,
    ) -> (ReadResult, BTreeMap<String, Vec<u8>>) {
        staged_with(archive, |sink| {
            sink.cleanup = super::super::cleanup::Selection::parse(cleanup, delta).unwrap();
            sink.trash = trash.map(super::super::cleanup::trash_item);
        })
    }

    /// As [`staged_sync`], onto the account's `home` here.
    pub(crate) fn staged_onto(home: &Path, archive: &[u8]) -> BTreeMap<String, Vec<u8>> {
        let set = |sink: &mut super::super::Sink| {
            sink.cleanup.delta = true;
            sink.home_here = Some((home.to_owned(), nix::unistd::getuid().as_raw()));
        };
        staged_with(archive, set).1
    }

    fn staged_with(
        archive: &[u8],
        set: impl FnOnce(&mut super::super::Sink),
    ) -> (ReadResult, BTreeMap<String, Vec<u8>>) {
        use nix::sys::memfd::{MFdFlags, memfd_create};
        use std::io::Seek;
        let dir = std::env::temp_dir().join(format!("xp-import-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(dir.join("sql")).unwrap();
        let path = dir.join("a.tar");
        std::fs::write(&path, archive).unwrap();
        let mut file =
            std::fs::File::from(memfd_create("import-test", MFdFlags::MFD_CLOEXEC).unwrap());
        let mut sink = super::super::Sink::new(file.try_clone().unwrap(), dir.join("sql"));
        set(&mut sink);
        let read = read_path(&path, None, Limits::default(), Some(&mut sink), NOW);
        std::fs::remove_dir_all(&dir).unwrap();
        let mut read = read.unwrap();
        super::super::applications::settle(&mut read, &Value::Null);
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

    /// The source packs the settings of a stream in the order its disk gives, and behind them the
    /// content, which begins at one of `content`. Whichever of the settings comes first, and with
    /// all of them turned round, `stream` reads the same.
    pub(crate) fn reads_in_any_order(stream: &[u8], content: &[&str]) {
        let read = |archive: &[u8]| {
            let (read, files) = staged(archive);
            let mut plan = read.plan;
            for (part, list) in plan.as_object_mut().unwrap() {
                let Some(list) = list.as_array_mut() else {
                    continue;
                };
                // The first of several entries gives a notice its path.
                for notice in list.iter_mut().filter(|_| part == "warnings") {
                    notice.as_object_mut().unwrap().remove("path");
                }
                list.sort_by_key(|x| x.to_string());
            }
            (plan, files)
        };
        let mut tar = tar::Archive::new(unpacked(stream).unwrap());
        // A cPanel account's archive has the home as a tar of its own behind the settings.
        tar.set_ignore_zeros(true);
        let (mut settings, mut rest) = (vec![], vec![]);
        for entry in tar.entries().unwrap() {
            let mut entry = entry.unwrap();
            let path = entry.path().unwrap().into_owned();
            let link = entry.link_name().unwrap().map(|to| to.into_owned());
            let mut body = vec![];
            entry.read_to_end(&mut body).unwrap();
            let name = path.strip_prefix(".").unwrap_or(&path);
            let last = !rest.is_empty() || content.iter().any(|top| name.starts_with(top));
            let part = if last { &mut rest } else { &mut settings };
            part.push((entry.header().clone(), path, link, body));
        }
        assert!(settings.len() > 1 && !rest.is_empty());
        settings.reverse();
        let whole = read(stream);
        for _ in 0..settings.len() {
            let mut b = tar::Builder::new(Vec::new());
            for (header, path, link, body) in settings.iter().chain(&rest) {
                let mut header = header.clone();
                match link {
                    Some(to) => b.append_link(&mut header, path, to),
                    None => b.append_data(&mut header, path, body.as_slice()),
                }
                .unwrap();
            }
            let first = settings[0].1.display().to_string();
            assert_eq!(read(&gz(&b.into_inner().unwrap())), whole, "{first} first");
            settings.rotate_left(1);
        }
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
        assert_eq!(panel_of("grants.sql"), None);
        assert_eq!(
            panel_of("blog.bob.example.vhost.conf"),
            Some(Origin::CyberPanel)
        );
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
        // An absolute link into the source home reaches the same file here.
        w.s.old_homes = vec!["/var/www/vhosts/a.test".to_owned()];
        w.home(
            "site/in",
            &e(
                "site/in",
                Kind::Symlink,
                Some("/var/www/vhosts/a.test/site/f"),
            ),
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
        assert_eq!((w.s.files, w.s.symlinks), (2, 2));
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
        assert_eq!(
            crypt_hash(&format!("{{BLF-CRYPT}}$2y$05${}", "b".repeat(53))),
            Some(format!("{{BLF-CRYPT}}$2y$05${}", "b".repeat(53)))
        );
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

    fn messages(s: &ReadState) -> Vec<(String, String)> {
        s.warnings
            .iter()
            .map(|w| {
                (
                    w["code"].as_str().unwrap().to_owned(),
                    w["message"].as_str().unwrap().to_owned(),
                )
            })
            .collect()
    }

    #[test]
    fn a_source_name_nobody_gets_here_becomes_the_nearest_name_and_the_review_says_so() {
        let named = |source: &str, target: Option<&str>| {
            let mut s = ReadState::default();
            let name = target_name(&mut s, source, target);
            (name.map_err(|e| e.message), messages(&s))
        };
        // A name this server gives is kept, with nothing to say.
        assert_eq!(named("bob", None), (Ok("bob".to_owned()), vec![]));
        // Capitals, punctuation and length; the same name on every read.
        let (name, notes) = named("hEdge-Long_Login-0123456789-Zz", None);
        assert_eq!(name.as_deref(), Ok("hedgelonglogin01"));
        assert_eq!(notes.len(), 1);
        assert_eq!(notes[0].0, "account-renamed");
        assert!(
            notes[0].1.contains("hEdge-Long_Login-0123456789-Zz")
                && notes[0].1.contains("hedgelonglogin01"),
            "{notes:?}"
        );
        assert_eq!(named("hEdge-Long_Login-0123456789-Zz", None).0, name);
        // A leading digit and a reserved word take a letter in front.
        assert_eq!(named("9lives", None).0.as_deref(), Ok("u9lives"));
        assert_eq!(named("root", None).0.as_deref(), Ok("uroot"));
        assert_eq!(
            named("0123456789abcdefXYZ", None).0.as_deref(),
            Ok("u0123456789abcde")
        );
        // The name asked for is the name, or the refusal.
        assert_eq!(
            named("Bad Name", Some("bobby")),
            (Ok("bobby".to_owned()), vec![])
        );
        assert!(named("bob", Some("Bad Name")).0.is_err());
        // Nothing to make a name of: the source name's own refusal.
        assert!(named("---", None).0.unwrap_err().contains("username"));
    }

    fn domain(name: &str) -> PlanDomain {
        PlanDomain {
            name: name.to_owned(),
            kind: "addon",
            parent: None,
            doc_root: name.to_owned(),
            server_aliases: vec![],
            php_version: None,
            wildcard: false,
            wildcard_doc_root: None,
            redirect: None,
            suspended: false,
            force_https: false,
            without_site: false,
            doc_root_slash: false,
        }
    }

    #[test]
    fn a_redirect_is_kept_only_in_the_form_a_domain_holds_here() {
        let mut s = ReadState::default();
        let mut out = vec![domain("a.test"), domain("b.test"), domain("c.test")];
        set_redirect(
            &mut s,
            &mut out,
            "a.test",
            " https://x.test/landing ",
            "",
            false,
        );
        set_redirect(&mut s, &mut out, "b.test", "http://x.test", "302", true);
        assert_eq!(
            out[0].redirect,
            Some(("https://x.test/landing".to_owned(), 301, false))
        );
        assert_eq!(
            out[1].redirect,
            Some(("http://x.test".to_owned(), 302, true))
        );
        assert_eq!(
            out[1].to_json()["redirect"],
            json!({ "to": "http://x.test", "code": 302, "keepPath": true })
        );
        assert!(out[2].to_json()["redirect"].is_null());
        // A status, a scheme and characters the state refuses; a domain that is not in the plan.
        for (to, code) in [
            ("https://x.test", "307"),
            ("ftp://x.test", "301"),
            ("https://x.test/a'b", "301"),
            ("https://x.test/a;b", "301"),
            ("https://x.test/a b", "301"),
        ] {
            set_redirect(&mut s, &mut out, "c.test", to, code, false);
            assert_eq!(out[2].redirect, None, "{to} {code}");
        }
        // A query leaves no place for the path: kept without it, and named.
        set_redirect(
            &mut s,
            &mut out,
            "c.test",
            "https://x.test/?a=1",
            "301",
            true,
        );
        assert_eq!(
            out[2].redirect,
            Some(("https://x.test/?a=1".to_owned(), 301, false))
        );
        set_redirect(
            &mut s,
            &mut out,
            "gone.test",
            "https://x.test",
            "301",
            false,
        );
        let codes: Vec<String> = messages(&s).into_iter().map(|(c, _)| c).collect();
        assert_eq!(
            codes
                .iter()
                .filter(|c| *c == "redirect-path-not-kept")
                .count(),
            2
        );
        assert_eq!(
            codes
                .iter()
                .filter(|c| *c == "redirect-not-imported")
                .count(),
            6
        );
    }

    #[test]
    fn a_wildcard_is_its_parent_answering_every_name_below_it() {
        let mut s = ReadState {
            target: "alice".to_owned(),
            ..ReadState::default()
        };
        let mut out = vec![domain("a.test")];
        add_wildcard(&mut s, &mut out, "a.test", None, None);
        assert!(out[0].wildcard);
        assert!(s.warnings.is_empty());
        // The site's own folder is no folder of the wildcard's.
        add_wildcard(&mut s, &mut out, "a.test", Some("a.test/"), None);
        assert_eq!(out[0].wildcard_doc_root, None);
        out[0].php_version = Some("8.3".to_owned());
        let php = Some("7.4".to_owned());
        add_wildcard(&mut s, &mut out, "a.test", Some("wild.a.test"), php);
        assert_eq!(out[0].wildcard_doc_root.as_deref(), Some("wild.a.test"));
        assert_eq!(out[0].to_json()["wildcardDocRoot"], "wild.a.test");
        add_wildcard(&mut s, &mut out, "a.test", Some("/srv/wild"), None);
        assert_eq!(out[0].wildcard_doc_root, None);
        add_wildcard(&mut s, &mut out, "b.test", None, None);
        assert_eq!(
            messages(&s),
            [
                (
                    "wildcard-php-version".to_owned(),
                    "*.a.test ran PHP 7.4 at the source; here it runs the PHP version of a.test, 8.3"
                        .to_owned()
                ),
                (
                    "wildcard-docroot".to_owned(),
                    "*.a.test: document root /srv/wild is not usable inside the new home; it serves a.test"
                        .to_owned()
                ),
                (
                    "domain-skipped".to_owned(),
                    "wildcard *.b.test has no parent domain".to_owned()
                ),
            ]
        );
    }

    #[test]
    fn a_wildcard_name_of_a_site_shows_that_site_and_not_its_parent() {
        let mut s = ReadState {
            target: "alice".to_owned(),
            ..ReadState::default()
        };
        let mut out = vec![domain("a.test"), domain("any.a.test"), domain("b.test")];
        out[1].doc_root = "wild".to_owned();
        out[2].kind = "alias";
        out[2].parent = Some("any.a.test".to_owned());
        out[2].doc_root = "wild".to_owned();
        out[1].php_version = Some("8.3".to_owned());
        out[0].php_version = Some("8.3".to_owned());
        for base in ["a.test", "any.a.test", "b.test"] {
            add_wildcard_name(&mut s, &mut out, base, "any.a.test");
        }
        let made: Vec<_> = out
            .iter()
            .map(|d| (d.wildcard, d.wildcard_doc_root.as_deref()))
            .collect();
        assert_eq!(made, [(true, Some("wild")), (true, None), (true, None)]);
        // The alias has no version of its own to compare.
        assert!(s.warnings.is_empty(), "{:?}", s.warnings);
        out[1].php_version = Some("7.4".to_owned());
        add_wildcard_name(&mut s, &mut out, "a.test", "any.a.test");
        assert_eq!(messages(&s)[0].0, "wildcard-php-version");
    }

    #[test]
    fn an_autoresponder_enters_the_plan_in_the_fields_a_saved_one_has() {
        let own: BTreeSet<String> = ["a.test".to_owned()].into();
        let reply = |address: &'static str| Responder {
            address,
            enabled: true,
            subject: " Away\tfor now ",
            body: "Back\r\nsoon\u{7}",
            html: false,
            start: Some(1_800_000_000),
            end: Some(1_800_086_400),
            interval_hours: Some(0),
        };
        let mut s = ReadState::default();
        add_responder(&mut s, &own, reply("Info@A.test"));
        assert_eq!(
            s.autoresponders,
            [json!({
                "address": "info@a.test", "enabled": true, "subject": "Away for now",
                "body": "Back\r\nsoon", "htmlBody": "",
                "startDate": "2027-01-15T08:00:00.000Z", "endDate": "2027-01-16T08:00:00.000Z",
                "replyIntervalHours": 1,
            })]
        );
        // HTML goes to its own field; an end at or before the start is no end; no interval is a day.
        add_responder(
            &mut s,
            &own,
            Responder {
                html: true,
                end: Some(1_800_000_000),
                interval_hours: None,
                ..reply("sales@a.test")
            },
        );
        let html = &s.autoresponders[1];
        assert_eq!(
            (
                &html["body"],
                &html["htmlBody"],
                &html["endDate"],
                &html["replyIntervalHours"]
            ),
            (&json!(""), &json!("Back\r\nsoon"), &Value::Null, &json!(24))
        );
        // Refused: twice the same address, another account's domain, no message, too long.
        add_responder(&mut s, &own, reply("info@a.test"));
        add_responder(&mut s, &own, reply("info@b.test"));
        add_responder(
            &mut s,
            &own,
            Responder {
                body: " \n",
                ..reply("x@a.test")
            },
        );
        let long = "x".repeat(64 * 1024 + 1);
        add_responder(
            &mut s,
            &own,
            Responder {
                body: &long,
                ..reply("y@a.test")
            },
        );
        // Switched off, it may lack a message.
        add_responder(
            &mut s,
            &own,
            Responder {
                enabled: false,
                subject: "",
                ..reply("off@a.test")
            },
        );
        assert_eq!(s.autoresponders.len(), 3);
        let refused: Vec<String> = messages(&s).into_iter().map(|(_, m)| m).collect();
        assert_eq!(refused.len(), 4, "{refused:?}");
        for (i, reason) in [
            "the address has another one",
            "its address is not on a domain of this account",
            "it has no subject or no message",
            "its message is longer than 64 KiB",
        ]
        .iter()
        .enumerate()
        {
            assert!(refused[i].contains(reason), "{reason} in {}", refused[i]);
        }
    }

    #[test]
    fn wildcard_owners_and_the_wider_record_types_reach_the_zone_as_records() {
        let mut s = ReadState::default();
        let record = |name: &str, record_type: &str, content: &str| xpanel_os::types::RecordInput {
            zone: "a.test".to_owned(),
            name: name.to_owned(),
            record_type: record_type.to_owned(),
            ttl: 3600,
            content: content.to_owned(),
            priority: None,
        };
        let zone = zone_from_records(
            &mut s,
            "a.test",
            vec![
                record("@", "A", "192.0.2.7"),
                record("*", "A", "192.0.2.7"),
                record("*.shop", "A", "192.0.2.8"),
                record(
                    "_443._tcp",
                    "TLSA",
                    "3 1 1 0C72AC70B745AC19998811B131D662C9AC69DBDBE7CB23E5B514B56664C5D3D6",
                ),
                record(
                    "@",
                    "SSHFP",
                    "4 2 123456789ABCDEF67890123456789ABCDEF67890123456789ABCDEF123456789",
                ),
            ],
        );
        assert_eq!(messages(&s), [], "nothing is left out");
        let names: Vec<&str> = zone["records"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r["name"].as_str().unwrap())
            .collect();
        assert!(
            names.contains(&"*") && names.contains(&"*.shop"),
            "{names:?}"
        );
        assert_eq!(names.len(), 5, "{zone}");
    }

    #[test]
    fn each_login_that_needs_a_new_password_is_named_in_the_review() {
        let boxes: Vec<Value> = (0..200)
            .map(|n| json!({ "address": format!("person{n}@bob.example"), "passwordResetRequired": n != 7 }))
            .chain((0..100).map(|n| {
                let hash = "{MD5-CRYPT}$1$abcdefgh$0123456789012345678901";
                json!({ "address": format!("old{n}@bob.example"), "passwordResetRequired": false, "authString": hash })
            }))
            .collect();
        let mut s = ReadState::default();
        password_notices(
            &mut s,
            &[
                json!({ "name": "bob_old", "passwordResetRequired": true }),
                json!({ "name": "bob_wp", "passwordResetRequired": false }),
            ],
            &boxes,
            &[json!({ "login": "ftp@bob.example", "passwordResetRequired": true })],
        );
        let notes = messages(&s);
        let names = |line: &str| line.rsplit_once(": ").unwrap().1.to_owned();
        let of = |code: &str| -> Vec<String> {
            let own = notes.iter().filter(|(c, _)| c == code);
            own.map(|(_, m)| names(m)).collect()
        };
        assert_eq!(of("database-password-not-kept"), ["bob_old"]);
        assert_eq!(of("ftp-password-not-kept"), ["ftp@bob.example"]);
        // The names of an account with many mailboxes take several lines, and none is left out.
        let lines = of("mailbox-password-not-kept");
        assert!(lines.len() > 1 && lines.iter().all(|l| l.len() <= 1000));
        let named: Vec<&str> = lines.iter().flat_map(|l| l.split(", ")).collect();
        assert_eq!(named.len(), 199);
        assert!(!named.contains(&"person7@bob.example"));
        assert!(named.contains(&"person199@bob.example"));
        // Those that keep a password in a weak form are named apart, without the hash.
        let weak = of("mailbox-password-weak").join(", ");
        assert_eq!(weak.split(", ").count(), 100);
        assert!(weak.starts_with("old0@bob.example, old1@"));
        assert!(!notes.iter().any(|(_, m)| m.contains("$1$")));
        let arabic = xpanel_core::i18n::translator(xpanel_core::i18n::Locale::Ar);
        for (notice, (_, message)) in s.warnings.iter().zip(&notes) {
            let named = names(message);
            assert!(arabic.translation(message).unwrap().contains(&named));
            // The commands ask for the password of each of the names, and hold none.
            let commands = notice["snippet"].as_str().unwrap();
            let logins: Vec<String> = named.split(", ").map(|n| format!("'{n}'")).collect();
            let first = format!("for login in {}; do\n", logins.join(" "));
            assert!(commands.starts_with(&first), "{commands}");
            assert!(commands.ends_with(" password=@-\ndone; unset password"));
        }
    }

    #[test]
    fn a_stored_hash_is_kept_or_its_scheme_named_once() {
        let mut s = ReadState::default();
        let sha = format!("$6$salt${}", "a".repeat(86));
        assert_eq!(
            kept_hash(&mut s, Login::Mailbox, &sha),
            Some(format!("{{SHA512-CRYPT}}{sha}"))
        );
        let yes = "$y$j9T$abcdefgh$0123456789012345678901234567890123456789012";
        assert_eq!(
            kept_hash(&mut s, Login::Account, yes),
            Some(format!("{{CRYPT}}{yes}"))
        );
        // 1 GiB of memory per check: more than a sign-in spends.
        let slow = yes.replace("$j9T$", "$jFT$");
        for login in [Login::Ftp, Login::Ftp, Login::Mailbox, Login::Account] {
            assert_eq!(kept_hash(&mut s, login, &slow), None);
        }
        assert_eq!(kept_hash(&mut s, Login::Ftp, " "), None);
        // An MD5-crypt hash still opens the mailbox, and nothing else.
        let old = "$1$abcdefgh$0123456789012345678901";
        assert_eq!(
            kept_hash(&mut s, Login::Mailbox, old),
            Some(format!("{{MD5-CRYPT}}{old}"))
        );
        let mut md5 = ReadState::default();
        for login in [Login::Ftp, Login::Account] {
            assert_eq!(kept_hash(&mut md5, login, old), None);
        }
        assert!(
            messages(&md5)
                .iter()
                .all(|(_, m)| m.contains("(MD5-crypt)"))
        );
        let notes = messages(&s);
        assert_eq!(notes.len(), 3, "{notes:?}");
        assert!(notes.iter().all(|(_, m)| m.contains("yescrypt")));

        // On a server whose crypt(3) lacks it, no mailbox and no FTP login keeps such a hash.
        let login = |hash: &str| json!({ "login": "x", "authString": hash, "passwordResetRequired": false });
        let mut read = ReadResult {
            plan: json!({
                "mailboxes": [
                    login("{BLF-CRYPT}$2y$05$abc"),
                    { "login": "y", "passwordResetRequired": true },
                ],
                "ftpAccounts": [login("{CRYPT}$y$j9T$a$b"), login("{CRYPT}$6$a$b")],
                "warnings": [],
            }),
            unmapped: Vec::new(),
            certificates: Vec::new(),
            dkim: BTreeMap::new(),
            user_ini: Vec::new(),
        };
        without_yescrypt(&mut read);
        let reset = |list: &str, n: usize| read.plan[list][n]["passwordResetRequired"].clone();
        assert_eq!(reset("mailboxes", 0), false);
        assert_eq!(
            (reset("ftpAccounts", 0), reset("ftpAccounts", 1)),
            (true.into(), false.into())
        );
        assert!(read.plan["ftpAccounts"][0]["authString"].is_null());
        let said = read.plan["warnings"].to_string();
        assert!(
            said.contains("FTP accounts whose password hash (yescrypt)"),
            "{said}"
        );
        assert!(said.contains("set a new one for each: x"), "{said}");
        assert!(!said.contains("mailboxes"), "{said}");
        let codes: Vec<&str> = notes.iter().map(|(code, _)| code.as_str()).collect();
        assert_eq!(
            codes,
            [
                "ftp-password-not-kept",
                "mailbox-password-not-kept",
                "password-not-kept"
            ]
        );
    }
}
