//! The Maildirs of an in-place account (docs/planning/IN-PLACE-RESTRUCTURE.md G1, F4, F5, G23):
//! each one renamed into `~/mail/<domain>/<local>` on its own filesystem (the inner `Maildir` of a
//! mail root outside the home; the folders of cPanel's default inbox one by one), its folders
//! named in UTF-8 renamed to their IMAP modified UTF-7 names with `subscriptions` rewritten, the
//! Dovecot indexes, `maildirsize` and `dovecot-quota` moved to the run's quarantine (Dovecot builds
//! them again), `dovecot-uidlist`, `dovecot-uidvalidity*` and `dovecot-keywords` kept so mail
//! clients keep their cached message ids and labels, and everything given to the account,
//! folders 0700.
//!
//! The Maildir renames are decided with the account's other changes. Folder names and Dovecot
//! files are read at the cutover, with mail stopped: the plan was read while the old server
//! still served.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use xpanel_core::{ErrorCode, Result};
use xpanel_lifecycle::inplace::model::Panel;
use xpanel_lifecycle::inplace::system::quarantine_target;
use xpanel_lifecycle::safe_path;

use super::{
    Action, Content, Ctx, MaildirPlan, Meta, Move, Notes, broken, make_parents, plain_absolute,
    rename_once, rename_pair, restore, rewrite, unreadable, write_private,
};
use crate::cpanel_import::{modified_utf7, modified_utf7_text, subscribed_on_disk};
use crate::error::xpanel_err;

/// The folder of Dovecot's search plugin at the top of a Maildir.
const SEARCH_INDEX: &str = "xapian-indexes";

/// The entry at the top of a Maildir that names its running filter script. xPanel writes a file of
/// its own there where it holds filters of the mailbox.
const FILTER: &str = ".dovecot.sieve";

/// A `subscriptions` file larger than this stays as it is.
const SUBSCRIPTIONS_CAP: u64 = 1024 * 1024;

/// What the cutover moved in one Maildir, written before it moves anything.
#[derive(Debug, Serialize, Deserialize)]
struct Record {
    moves: Vec<Move>,
    /// The Maildir's `subscriptions`, rewritten with its old bytes saved.
    subscriptions: Option<PathBuf>,
}

/// Where a mailbox lies (named as after the home is renamed) and where it goes.
pub(crate) fn pair(ctx: &Ctx<'_>, mailbox: &MaildirPlan) -> Result<(PathBuf, PathBuf)> {
    let parts = xpanel_os::validate::normalize_hosted_email(&mailbox.address, "address")?;
    for part in [&parts.local, &parts.domain] {
        if part.is_empty() || part.contains('/') || part == "." || part == ".." {
            return Err(xpanel_err(
                ErrorCode::Validation,
                "a mailbox address cannot name a folder of its own",
            ));
        }
    }
    plain_absolute(&mailbox.path)?;
    Ok((
        ctx.rebase(&mailbox.path),
        ctx.home()
            .join("mail")
            .join(&parts.domain)
            .join(&parts.local),
    ))
}

/// The Dovecot files the server builds again; they go to the quarantine.
fn rebuilt_by_dovecot(name: &str) -> bool {
    name.starts_with("dovecot.index")
        || name.starts_with("dovecot.list.index")
        || matches!(name, "maildirsize" | "dovecot-quota")
}

/// What of cPanel's default inbox (`~/mail/{cur,new,tmp,.Sent,...}`) belongs to its mailbox:
/// everything but the domain folders of the other mailboxes and the links beside them.
fn inbox_part(name: &str, m: &Meta) -> bool {
    let folder = matches!(name, "cur" | "new" | "tmp") || (name.starts_with('.') && name.len() > 1);
    let file = matches!(
        name,
        "subscriptions" | "dovecot-uidlist" | "dovecot-keywords"
    ) || name.starts_with("dovecot-uidvalidity")
        || rebuilt_by_dovecot(name);
    (m.is_dir() && folder) || (m.is_file() && file)
}

/// The entries of a folder whose names are valid UTF-8, each with its metadata, in name order.
/// The others are named once and stay where they are.
fn entries(ctx: &Ctx<'_>, dir: &Path, notes: &mut Notes) -> Result<Vec<(String, Meta)>> {
    let mut out = Vec::new();
    for name in safe_path::names(&ctx.full(dir)).map_err(|e| unreadable(dir, &e))? {
        let Ok(name) = name.into_string() else {
            notes.warn(
                "mail-folder-name-unreadable",
                "a name in this Maildir is not UTF-8; it keeps its name and Dovecot may not list it",
                Some(dir.display().to_string()),
            );
            continue;
        };
        let path = dir.join(&name);
        let m = ctx.stat(&path).map_err(|e| unreadable(&path, &e))?;
        out.push((name, m));
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(out)
}

/// The account's mail changes: the folders above each Maildir, its rename, its restructure at the
/// cutover, cPanel's mailbox links set aside, and the owners and modes of it all.
pub(crate) fn decide(ctx: &Ctx<'_>, notes: &mut Notes) -> Result<Vec<Action>> {
    let mail = ctx.home().join("mail");
    let (mut dirs, mut renames, mut restructures) = (Vec::new(), Vec::new(), Vec::new());
    let mut made = BTreeSet::new();
    let (mut trees, mut singles) = (Vec::new(), BTreeSet::new());
    for (n, mailbox) in ctx.adopt.maildirs.iter().enumerate() {
        let (source, target) = pair(ctx, mailbox)?;
        let now = ctx.now(&source);
        if !ctx.stat(&now).is_ok_and(|m| m.is_dir()) {
            notes.warn(
                "mailbox-missing",
                "this mailbox's folder was not found; nothing of it was moved",
                Some(mailbox.address.clone()),
            );
            continue;
        }
        let inbox = source != target && target.starts_with(&source);
        if source != target && !inbox {
            rename_pair(ctx, &now, &ctx.now(&target), &target)?;
        }
        let domain = target.parent().unwrap_or(&mail).to_path_buf();
        let mut above = vec![mail.clone(), domain.clone()];
        if inbox {
            above.push(target.clone());
        }
        for dir in above {
            if !ctx.exists(&ctx.now(&dir)) && made.insert(dir.clone()) {
                dirs.push(Action::MakeDir { path: dir });
            }
        }
        if source != target && !inbox {
            renames.push(Action::Rename {
                from: source.clone(),
                to: target.clone(),
            });
        }
        restructures.push(Action::Mailbox {
            address: mailbox.address.clone(),
            maildir: target.clone(),
            inbox: inbox.then_some(source),
            record: ctx.job.snapshot.join("mail").join(format!("{n}.json")),
        });
        singles.insert(mail.clone());
        singles.insert(domain);
        trees.push(target);
    }
    let mut out = dirs;
    out.extend(renames);
    out.extend(restructures);
    // cPanel's links `~/mail/.<local>@<domain>` name its Maildirs by their old paths.
    let mail_now = ctx.now(&mail);
    if ctx.job.panel == Panel::Cpanel && ctx.stat(&mail_now).is_ok_and(|m| m.is_dir()) {
        let mut moves = Vec::new();
        for (name, m) in entries(ctx, &mail_now, notes)? {
            if m.is_link() && name.starts_with('.') && name.contains('@') {
                moves.push(Move {
                    to: quarantine(ctx, &mail_now.join(&name))?,
                    from: mail.join(&name),
                });
            }
        }
        if !moves.is_empty() {
            out.push(Action::Moves { moves });
        }
    }
    if !trees.is_empty() {
        out.push(Action::Give {
            list: ctx.job.snapshot.join("owners-mail.list"),
            trees,
            entries: singles.into_iter().collect(),
            modes: true,
        });
    }
    Ok(out)
}

/// Where the run's quarantine keeps `path`, on its own filesystem.
fn quarantine(ctx: &Ctx<'_>, path: &Path) -> Result<PathBuf> {
    quarantine_target(ctx.host(), &ctx.job.run, path)
        .map_err(|e| xpanel_err(ErrorCode::PreconditionFailed, e.to_string()))
}

/// Restructures one Maildir at the cutover: moves the inbox's parts into it, renames its UTF-8
/// folders, sets its Dovecot indexes aside and rewrites `subscriptions`. A resumed run takes the
/// recorded moves again.
pub(crate) fn restructure(
    ctx: &Ctx<'_>,
    maildir: &Path,
    inbox: Option<&Path>,
    record: &Path,
    notes: &mut Notes,
) -> Result<()> {
    let record = match fs::read(ctx.full(record)) {
        Ok(bytes) => serde_json::from_slice(&bytes).map_err(|_| broken(record))?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let decided = moves(ctx, maildir, inbox, notes)?;
            let bytes = serde_json::to_vec_pretty(&decided).map_err(|_| broken(record))?;
            write_private(ctx.ops, record, &bytes)?;
            decided
        }
        Err(e) => return Err(unreadable(record, &e)),
    };
    for m in &record.moves {
        if !ctx.exists(&m.from) && !ctx.exists(&m.to) {
            continue;
        }
        make_parents(ctx, &m.to)?;
        if m.from.ends_with(FILTER) {
            filter_aside(ctx, m)?;
        } else {
            rename_once(ctx, &m.from, &m.to)?;
        }
    }
    if let Some(path) = &record.subscriptions {
        rewrite(ctx, path, &ctx.saved(path), &Content::Subscriptions)?;
    }
    Ok(())
}

/// Sets the running filter aside and leaves its like in its place, which runs until xPanel writes
/// its own there.
fn filter_aside(ctx: &Ctx<'_>, m: &Move) -> Result<()> {
    if !ctx.exists(&m.to) {
        rename_once(ctx, &m.from, &m.to)?;
    }
    if ctx.exists(&m.from) {
        return Ok(());
    }
    let Ok(script) = fs::read_link(ctx.full(&m.to)) else {
        return super::create(ctx, &m.from, &m.to, 0o600);
    };
    let (_dir, link) = ctx.entry(&m.from).map_err(|e| unreadable(&m.from, &e))?;
    std::os::unix::fs::symlink(script, link).map_err(|e| super::unchangeable(&m.from, &e))
}

/// Puts a restructured Maildir back as its record shows it, newest move first, once the indexes
/// Dovecot built in it since are set aside. A `dovecot-uidlist` made since stays: mail programs
/// hold the message ids it gave.
pub(crate) fn put_back(ctx: &Ctx<'_>, maildir: &Path, record: &Path) -> Result<()> {
    let record: Record = match fs::read(ctx.full(record)) {
        Ok(bytes) => serde_json::from_slice(&bytes).map_err(|_| broken(record))?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(unreadable(record, &e)),
    };
    if ctx.exists(maildir) {
        set_indexes_aside(ctx, maildir)?;
    }
    if let Some(path) = &record.subscriptions {
        restore(ctx, path, &ctx.saved(path))?;
    }
    for m in record.moves.iter().rev() {
        if ctx.exists(&m.to) {
            super::put_back(ctx, &m.to, &m.from)?;
        }
    }
    Ok(())
}

/// Sets aside every index of a Maildir and its folders, with the search index at its top.
fn set_indexes_aside(ctx: &Ctx<'_>, maildir: &Path) -> Result<()> {
    let mut unnamed = Notes::default();
    let mut found = Vec::new();
    for (name, m) in entries(ctx, maildir, &mut unnamed)? {
        let path = maildir.join(&name);
        if (m.is_file() && rebuilt_by_dovecot(&name)) || (m.is_dir() && name == SEARCH_INDEX) {
            found.push(path);
        } else if m.is_dir() && name.starts_with('.') {
            let files = entries(ctx, &path, &mut unnamed)?.into_iter();
            found.extend(
                files
                    .filter(|(n, m)| m.is_file() && rebuilt_by_dovecot(n))
                    .map(|(n, _)| path.join(n)),
            );
        }
    }
    for path in found {
        super::aside(ctx, &path)?;
    }
    Ok(())
}

/// The moves of one Maildir as it lies now, in the order they are made.
fn moves(ctx: &Ctx<'_>, maildir: &Path, inbox: Option<&Path>, notes: &mut Notes) -> Result<Record> {
    let mut moves = Vec::new();
    let read_at = inbox.unwrap_or(maildir);
    let top = entries(ctx, read_at, notes)?;
    if let Some(source) = inbox {
        for (name, m) in &top {
            if inbox_part(name, m) {
                moves.push(Move {
                    from: source.join(name),
                    to: maildir.join(name),
                });
            }
        }
    }
    // Each folder: where it is read now, and where it lies once renamed.
    let mut folders = vec![(read_at.to_path_buf(), maildir.to_path_buf())];
    let names: BTreeSet<&str> = top.iter().map(|(n, _)| n.as_str()).collect();
    for (name, m) in &top {
        let Some(folder) = name
            .strip_prefix('.')
            .filter(|f| !f.is_empty() && *f != ".")
        else {
            continue;
        };
        if !m.is_dir() {
            continue;
        }
        let mut last = name.clone();
        if modified_utf7_text(folder).is_none() {
            let renamed = format!(".{}", modified_utf7(folder));
            if names.contains(renamed.as_str()) {
                notes.warn(
                    "mail-folder-exists",
                    "a folder of this name in modified UTF-7 already exists; the UTF-8 one keeps its name",
                    Some(maildir.join(name).display().to_string()),
                );
            } else {
                moves.push(Move {
                    from: maildir.join(name),
                    to: maildir.join(&renamed),
                });
                last = renamed;
            }
        }
        folders.push((read_at.join(name), maildir.join(last)));
    }
    for (read, at) in &folders {
        let files = if read == read_at {
            top.clone()
        } else {
            entries(ctx, read, notes)?
        };
        for (name, m) in files {
            let filter = read == read_at && name == FILTER && !m.is_dir();
            if filter || (m.is_file() && rebuilt_by_dovecot(&name)) {
                moves.push(Move {
                    from: at.join(&name),
                    to: quarantine(ctx, &read.join(&name))?,
                });
            }
        }
    }
    let now = read_at.join("subscriptions");
    let mut subscriptions = None;
    if let Ok(m) = ctx.stat(&now)
        && m.is_file()
        && m.size <= SUBSCRIPTIONS_CAP
    {
        let bytes = safe_path::read(&ctx.full(&now), SUBSCRIPTIONS_CAP)
            .map_err(|e| unreadable(&now, &e))?;
        if let Ok(text) = std::str::from_utf8(&bytes)
            && subscribed_on_disk(text) != text
        {
            subscriptions = Some(maildir.join("subscriptions"));
        }
    }
    Ok(Record {
        moves,
        subscriptions,
    })
}
