//! What an account archive holds beyond the home files: database dumps staged by root under
//! `.xpanel-backup-data/`, and the partial restores that read them back. Component restore loads
//! selected databases; file restore extracts selected home files as the account user, either in
//! place or under `xpanel-restored/<archive>/`.

use std::collections::{BTreeMap, BTreeSet};
use std::os::unix::ffi::{OsStrExt as _, OsStringExt as _};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use xpanel_core::{ErrorCode, Limit, Result, XpanelError, file_names};

use crate::backups::{
    ArchiveLink, MAX_BACKUP_BYTES, MAX_LOCAL_COPY_BYTES, archive_link,
    assert_backup_account_target, bounded_writer, file_sha256, is_valid_account_backup_name,
    local_unavailable, tar_compression_flag,
};
use crate::container_data;
use crate::crypto_util::{Sha256, hex_encode, sha256_hex};
use crate::error::{xpanel_err, xpanel_err_detail};
use crate::executor::{HostAction, LinuxHostExecutor, MAX_FILE_LISTING_BYTES};
use crate::job_progress;
use crate::peer_auth::open_nofollow_readonly;
use crate::ports::{AccountRecord, DatabaseRecord, DnsZoneRecord, ServiceUserRecord};
use crate::recovery::{self, Loaded};

/// Root-owned parent of the per-run dump folders; 0711 so an account reaches only its own.
/// It sits outside `/var/lib/xpanel` (2770 xpanel:xpanel), which accounts cannot traverse, so the
/// archive step running as the account can read its staged dumps.
pub const BACKUP_STAGING_DIR: &str = "/var/lib/xpanel-backup-staging";
/// Archive members under this name (no leading `./`) come from the staged dumps, never from the
/// home: the home part of an archive excludes `./.xpanel-backup-data`.
pub const BACKUP_DATA_DIR: &str = ".xpanel-backup-data";
const DUMP_TIMEOUT: Duration = crate::executor::ACCOUNT_DATA_TIMEOUT;
const MAX_LISTED_FILES: usize = 10_000;
const MAX_RESTORE_PATHS: usize = 500;
const MAX_RESTORE_PATH_BYTES: usize = 4096;
const MAX_LISTED_MAILBOXES: usize = 200;
/// The largest archived zone file read back (the zone editor's import limit).
const MAX_ZONE_BYTES: u64 = 512 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArchiveMember {
    pub path: String,
    pub bytes: u64,
    /// A file with content of its own: also a further name of one, whose content is under `link`.
    pub regular: bool,
    /// For a further name of a file, the member that holds its content.
    pub link: Option<String>,
}

/// Reads `tar --list --verbose --numeric-owner` output: mode, owner, size, date, time, name.
pub fn parse_verbose_listing(listing: &str) -> Vec<ArchiveMember> {
    let unquote = |name: &str| file_names::text(crate::cpanel_import::tar_unquote(name).as_bytes());
    let mut out = Vec::new();
    // Where `out` has a further name of a file, with that name as listed.
    let mut links = Vec::new();
    for line in listing.lines() {
        let mut rest = line;
        let mut fields = Vec::with_capacity(5);
        for _ in 0..5 {
            rest = rest.trim_start();
            let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
            fields.push(&rest[..end]);
            rest = &rest[end..];
        }
        let name = rest.trim_start();
        if fields.len() < 5 || name.is_empty() {
            continue;
        }
        if fields[0].starts_with('h') {
            links.push((out.len(), name));
        }
        out.push(ArchiveMember {
            path: unquote(name),
            bytes: fields[2].parse().unwrap_or(0),
            regular: fields[0].starts_with('-'),
            link: None,
        });
    }
    if links.is_empty() {
        return out;
    }
    let sizes: std::collections::HashMap<String, u64> = out
        .iter()
        .filter(|m| m.regular)
        .map(|m| (m.path.clone(), m.bytes))
        .collect();
    for (at, listed) in links {
        // `<name> link to <file>`: a name may hold those words itself, so the file decides.
        let found = listed.match_indices(LINK_TO).find_map(|(i, _)| {
            let target = unquote(&listed[i + LINK_TO.len()..]);
            Some((unquote(&listed[..i]), *sizes.get(&target)?, target))
        });
        if let Some((path, bytes, target)) = found {
            out[at] = ArchiveMember {
                path,
                bytes,
                regular: true,
                link: Some(target),
            };
        }
    }
    out
}

/// What tar's listing puts between a further name of a file and the member with its content.
const LINK_TO: &str = " link to ";

/// The dump member for one database: `.xpanel-backup-data/databases/<engine>/<name>.sql`.
pub(crate) fn dump_member(engine: &str, name: &str) -> String {
    format!("{BACKUP_DATA_DIR}/databases/{engine}/{name}.sql")
}

pub(crate) fn dump_engine(record_engine: &str) -> Option<&'static str> {
    match record_engine {
        "" | "mariadb" | "mysql" => Some("mariadb"),
        "postgres" | "postgresql" => Some("postgresql"),
        _ => None,
    }
}

pub(crate) fn valid_db_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && !name.starts_with(['-', '.'])
        && !name.contains("..")
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
}

async fn exec(executor: &LinuxHostExecutor, argv: Vec<String>, user: Option<&str>) -> Result<()> {
    executor
        .for_account_data()
        .run_action(&HostAction::Exec {
            argv,
            run_as_user: user.map(str::to_owned),
        })
        .await
        .map(|_| ())
}

fn args(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| (*s).to_owned()).collect()
}

/// `mariadb-dump` with the admin defaults file (`base`), writing the dump file itself, or to its
/// standard output without one.
pub(crate) fn mariadb_dump_argv(
    mut base: Vec<String>,
    name: &str,
    file: Option<&str>,
) -> Vec<String> {
    base.extend(xpanel_os::db::DUMP_OPTIONS.map(str::to_owned));
    base.extend(file.map(|f| format!("--result-file={f}")));
    base.extend(["--".to_owned(), name.to_owned()]);
    base
}

/// `pg_dump` run as `postgres`. That is a system user, not an account, so it is named in the argv
/// rather than through the account run-as path, which accepts account names only.
pub(crate) fn postgres_dump_argv(name: &str) -> Vec<String> {
    args(&[
        "/usr/sbin/runuser",
        "-u",
        "postgres",
        "--",
        "/usr/bin/pg_dump",
        "--no-owner",
        "--no-acl",
        "--",
        name,
    ])
}

/// `dd`, which root runs to write what a dump prints to a root-owned file.
pub(crate) fn root_writer_argv(file: &str) -> Vec<String> {
    args(&["/usr/bin/dd", &format!("of={file}"), "status=none"])
}

/// The archive member of a saved zone: its saved records as JSON. Never the rendered zone
/// file, which also holds the SOA and the records the compiler generates (DKIM, CalDAV and
/// CardDAV), so a restore would turn them into saved records.
fn zone_member_json(zone: &DnsZoneRecord) -> Result<String> {
    serde_json::to_string_pretty(&zone.records).map_err(|e| {
        xpanel_err(
            ErrorCode::Validation,
            format!("zone {} could not be serialized: {e}", zone.name),
        )
    })
}

/// Archive member with the addresses the account had, beside its saved zones.
const ADDRESSES_MEMBER: &str = ".xpanel-backup-data/addresses.json";

#[derive(Default, serde::Serialize, serde::Deserialize)]
struct ArchivedAddresses {
    ipv4: String,
    ipv6: Option<String>,
}

/// Archived records on the addresses the account has now, not on those it had: a zone put back
/// after a move to another address or server does not lead there again.
fn records_here(
    records: &[xpanel_state::DnsRecord],
    then: &ArchivedAddresses,
    now: &xpanel_core::Account,
) -> Vec<xpanel_state::DnsRecord> {
    let left = |r: &xpanel_state::DnsRecord| {
        now.ipv6.is_none()
            && r.r#type == xpanel_state::DnsRecordType::Aaaa
            && then.ipv6.as_ref() == Some(&r.content)
    };
    let here = |ip: &str| match &now.ipv6 {
        _ if ip == then.ipv4 => now.ipv4.clone(),
        Some(ipv6) if then.ipv6.as_deref() == Some(ip) => ipv6.clone(),
        _ => ip.to_owned(),
    };
    (records.iter().filter(|r| !left(r)))
        .map(|r| xpanel_state::account_moves::record_moved(r, here))
        .collect()
}

/// The text of one regular archive member.
async fn member_text(
    executor: &LinuxHostExecutor,
    path: &Path,
    file: &str,
    member: String,
) -> Result<Option<String>> {
    let res = executor
        .run_command(&[
            "/usr/bin/tar".to_owned(),
            "--extract".to_owned(),
            "--to-stdout".to_owned(),
            tar_compression_flag(file).to_owned(),
            format!("--file={}", path.display()),
            "--".to_owned(),
            member,
        ])
        .await?;
    Ok(res.ok.then_some(res.stdout))
}

/// The saved records of an archived zone member, each through the validation a saved zone
/// passes, so a tampered archive cannot hand the API anything a zone save would refuse.
fn archived_zone_records(zone: &str, text: &str) -> Result<Vec<xpanel_state::DnsRecord>> {
    let invalid = || {
        xpanel_err(
            ErrorCode::Validation,
            format!("the archived zone {zone} is not a saved zone"),
        )
    };
    let records: Vec<xpanel_state::DnsRecord> =
        serde_json::from_str(text).map_err(|_| invalid())?;
    records
        .iter()
        .map(|r| xpanel_state::validate::validate_dns_record(zone, r).map_err(|_| invalid()))
        .collect()
}

fn stage_allowance(
    zone_files: &[(&str, String)],
    zones: usize,
    databases: usize,
    deadline: Instant,
) -> Result<u64> {
    if Instant::now() >= deadline || databases > 64 || zones > 512 || zone_files.len() != zones {
        return Err(local_unavailable());
    }
    zone_files
        .iter()
        .try_fold(MAX_LOCAL_COPY_BYTES, |remaining, (_, content)| {
            remaining
                .checked_sub(content.len() as u64)
                .ok_or_else(local_unavailable)
        })
}

/// Dumps the account's live databases and writes its saved zones into a fresh root-owned
/// folder the account can read (root:account 0750, files 0640). `None` when there is neither.
pub async fn stage_database_dumps(
    executor: &LinuxHostExecutor,
    account: &AccountRecord,
    databases: &[DatabaseRecord],
    zones: &[DnsZoneRecord],
    local_deadline: Option<Instant>,
) -> Result<Option<PathBuf>> {
    let acc = &account.account;
    if local_deadline.is_some()
        && (zones.len() > 512
            || databases.iter().any(|d| {
                d.account_id == acc.id && d.trashed_at.is_none() && dump_engine(&d.engine).is_none()
            }))
    {
        return Err(local_unavailable());
    }
    let zone_files: Vec<(&str, String)> = zones
        .iter()
        .filter(|z| xpanel_core::validation::validate_domain_name(&z.name).is_ok())
        .map(|z| Ok((z.name.as_str(), zone_member_json(z)?)))
        .collect::<Result<_>>()?;
    let owned: Vec<(&'static str, &str)> = databases
        .iter()
        .filter(|d| d.account_id == acc.id && d.trashed_at.is_none())
        .filter_map(|d| dump_engine(&d.engine).map(|e| (e, d.name.as_str())))
        .collect();
    // A local copy reserves one shared staging allowance per account, not
    // an independent maximum for every database.
    let mut remaining = match local_deadline {
        Some(deadline) => stage_allowance(&zone_files, zones.len(), owned.len(), deadline)?,
        None => MAX_BACKUP_BYTES,
    };
    if owned.is_empty() && zone_files.is_empty() {
        return Ok(None);
    }
    if let Some((_, bad)) = owned.iter().find(|(_, n)| !valid_db_name(n)) {
        return Err(xpanel_err(
            ErrorCode::Validation,
            format!("database name {bad} cannot be dumped"),
        ));
    }
    let stage = PathBuf::from(BACKUP_STAGING_DIR).join(format!(
        "{}-{}",
        acc.username,
        uuid::Uuid::new_v4().simple()
    ));
    executor
        .run_action(&HostAction::EnsureDir {
            path: BACKUP_STAGING_DIR.to_owned(),
            mode: 0o711,
            owner: "root".to_owned(),
            group: "root".to_owned(),
        })
        .await?;
    let data = stage.join(BACKUP_DATA_DIR);
    for dir in [
        stage.clone(),
        data.clone(),
        data.join("databases"),
        data.join("databases/mariadb"),
        data.join("databases/postgresql"),
        data.join("dns"),
    ] {
        executor
            .run_action(&HostAction::EnsureDir {
                path: dir.to_string_lossy().into_owned(),
                mode: 0o750,
                owner: "root".to_owned(),
                group: acc.username.clone(),
            })
            .await?;
    }
    let dumped: Result<()> = async {
        if !zone_files.is_empty() {
            let addresses = json!(ArchivedAddresses {
                ipv4: acc.ipv4.clone(),
                ipv6: acc.ipv6.clone(),
            });
            executor
                .run_action(&HostAction::WriteFile {
                    path: stage.join(ADDRESSES_MEMBER).to_string_lossy().into_owned(),
                    content: addresses.to_string(),
                    mode: 0o640,
                    owner: "root".to_owned(),
                    group: acc.username.clone(),
                })
                .await?;
        }
        for (zone, content) in &zone_files {
            if local_deadline.is_some_and(|end| Instant::now() >= end) {
                return Err(local_unavailable());
            }
            executor
                .run_action(&HostAction::WriteFile {
                    path: data
                        .join("dns")
                        .join(format!("{zone}.json"))
                        .to_string_lossy()
                        .into_owned(),
                    content: content.clone(),
                    mode: 0o640,
                    owner: "root".to_owned(),
                    group: acc.username.clone(),
                })
                .await?;
        }
        if !owned.is_empty() {
            job_progress::phase("databases");
        }
        for (engine, name) in &owned {
            let file = stage.join(dump_member(engine, name));
            let file_s = file.to_string_lossy().into_owned();
            let writer = |argv: Vec<String>| match local_deadline {
                Some(deadline) => bounded_writer(argv, remaining, deadline, executor.timeout),
                None => Ok(argv),
            };
            // The dump's size so far is the bytes of this phase; a dump has no known total.
            if *engine == "mariadb" {
                let dump = crate::mariadb_ops::dump_args()?;
                job_progress::watch_size(
                    &file,
                    None,
                    exec(
                        executor,
                        writer(mariadb_dump_argv(dump, name, Some(&file_s)))?,
                        None,
                    ),
                )
                .await?;
            } else {
                let (reader, sink) = (postgres_dump_argv(name), root_writer_argv(&file_s));
                let timeout = local_deadline.map_or(DUMP_TIMEOUT, |end| {
                    end.saturating_duration_since(Instant::now())
                        .min(executor.timeout)
                });
                let sink = writer(sink)?;
                job_progress::watch_size(
                    &file,
                    None,
                    executor.run_pipeline(&reader, None, &sink, None, timeout),
                )
                .await?;
            }
            if let Some(deadline) = local_deadline {
                let meta = std::fs::symlink_metadata(&file).map_err(|_| local_unavailable())?;
                if Instant::now() >= deadline || !meta.is_file() || meta.len() == 0 {
                    return Err(local_unavailable());
                }
                remaining = remaining
                    .checked_sub(meta.len())
                    .ok_or_else(local_unavailable)?;
            }
            exec(
                executor,
                vec![
                    "/bin/chown".to_owned(),
                    format!("root:{}", acc.username),
                    "--".to_owned(),
                    file_s.clone(),
                ],
                None,
            )
            .await?;
            exec(
                executor,
                vec![
                    "/bin/chmod".to_owned(),
                    "0640".to_owned(),
                    "--".to_owned(),
                    file_s,
                ],
                None,
            )
            .await?;
        }
        Ok(())
    }
    .await;
    if let Err(e) = dumped {
        remove_stage(executor, &stage).await;
        return Err(e);
    }
    Ok(Some(stage))
}

pub async fn remove_stage(executor: &LinuxHostExecutor, stage: &Path) {
    let _ = executor
        .run_action(&HostAction::RemovePath {
            path: stage.to_string_lossy().into_owned(),
        })
        .await;
}

/// The archive's path after the name and size checks every restore makes.
fn archive_path(root: &Path, account: &AccountRecord, file: &str) -> Result<PathBuf> {
    assert_backup_account_target(account)?;
    let user = &account.account.username;
    if !is_valid_account_backup_name(user, file) {
        return Err(xpanel_err(
            ErrorCode::Validation,
            "backup file name is invalid",
        ));
    }
    let path = root.join(user).join(file);
    let meta = open_nofollow_readonly(&path)
        .map_err(|_| {
            xpanel_err(
                ErrorCode::NotFound,
                format!("the backup archive {file} is not on this server"),
            )
        })?
        .metadata()
        .map_err(|_| xpanel_err(ErrorCode::NotFound, "backup archive not found"))?;
    if !meta.is_file() || meta.len() == 0 || meta.len() > MAX_BACKUP_BYTES {
        return Err(xpanel_err(
            ErrorCode::PreconditionFailed,
            "backup archive invalid or exceeds 1 TiB",
        ));
    }
    Ok(path)
}

/// Every member of the archive, refused when any name is absolute or climbs with `..`.
pub(crate) async fn list_members(
    executor: &LinuxHostExecutor,
    path: &Path,
    file: &str,
) -> Result<Vec<ArchiveMember>> {
    let res = executor
        .for_file_listing()
        .run_command(&[
            "/usr/bin/tar".to_owned(),
            "--list".to_owned(),
            "--verbose".to_owned(),
            "--numeric-owner".to_owned(),
            tar_compression_flag(file).to_owned(),
            format!("--file={}", path.display()),
        ])
        .await?;
    if !res.ok {
        return Err(xpanel_err(
            ErrorCode::PreconditionFailed,
            "the backup archive could not be read",
        ));
    }
    let members = parse_verbose_listing(&res.stdout);
    assert_members_inside(&members)?;
    Ok(members)
}

/// What a restore reads for one archive. A differential holds only what changed since its full;
/// its listing names the unchanged files (`N` in GNU tar's directory records), and those are
/// read from the full, under the name their folder had there when it was renamed since. Files the
/// full has but the differential does not name were deleted before the differential was made, so
/// they are not part of it.
pub(crate) struct Chain {
    pub path: PathBuf,
    /// The archive's own members, then the unchanged files of its full.
    pub members: Vec<ArchiveMember>,
    pub full: Option<ChainFull>,
}

impl Chain {
    /// The further names of files, each with the member that holds the content.
    fn links(&self) -> BTreeMap<&str, &str> {
        self.members
            .iter()
            .filter_map(|m| Some((m.path.as_str(), m.link.as_deref()?)))
            .collect()
    }
}

pub(crate) struct ChainFull {
    pub path: PathBuf,
    /// The files read from the full: their path in the differential's home, then in the full.
    pub members: BTreeMap<String, String>,
}

/// Why an archive cannot be restored, by the name the list of archives gives the same problem.
fn unrestorable(problem: &str, message: impl Into<String>) -> XpanelError {
    xpanel_err_detail(
        ErrorCode::PreconditionFailed,
        message,
        &[("reason", json!(problem))],
    )
}

/// The archive with, for a differential, the unchanged files of its full.
pub(crate) async fn open_chain(
    executor: &LinuxHostExecutor,
    root: &Path,
    account: &AccountRecord,
    file: &str,
) -> Result<Chain> {
    let path = archive_path(root, account, file)?;
    let Some(ArchiveLink::Differential { base }) = archive_link(&account.account.username, file)
    else {
        let members = list_members(executor, &path, file)
            .await
            .map_err(|e| match e.code {
                ErrorCode::PreconditionFailed => unrestorable("archive_damaged", e.message),
                _ => e,
            })?;
        return Ok(Chain {
            path,
            members,
            full: None,
        });
    };
    let full_path = archive_path(root, account, &base).map_err(|_| {
        unrestorable(
            "full_missing",
            format!(
                "the full archive {base} this differential restores over is not on this server"
            ),
        )
    })?;
    let records = read_dumpdirs(executor, &path, file).await?;
    let unchanged = records.unchanged;
    let mut members = parse_verbose_listing(&records.members);
    assert_members_inside(&members)?;
    let mut taken = BTreeMap::new();
    let held = list_members(executor, &full_path, &base)
        .await
        .map_err(|e| match e.code {
            ErrorCode::PreconditionFailed => unrestorable(
                "full_damaged",
                format!(
                    "the full archive {base} this differential restores over is damaged or cannot be read"
                ),
            ),
            _ => e,
        })?;
    for mut held in held {
        // An unchanged name may still have no member here: tar's records also name sockets and
        // the files left out of the archive.
        let found = names_listed(&held).find_map(|name| unchanged.get_key_value(name));
        if let Some((name, path)) = found {
            taken.insert(path.clone(), name.clone());
            held.path.clone_from(path);
            members.push(held);
        }
    }
    Ok(Chain {
        path,
        members,
        full: Some(ChainFull {
            path: full_path,
            members: taken,
        }),
    })
}

/// The names a listed member may have, the longest first: tar lists a link with what it leads to,
/// as `<name> -> <target>` or `<name> link to <name>`, and a name may hold those words itself.
fn names_listed(member: &ArchiveMember) -> impl Iterator<Item = &str> {
    let path = member.path.as_str();
    let mut ends: Vec<usize> = vec![path.len()];
    if !member.regular {
        let links = [" -> ", " link to "];
        ends.extend(
            links
                .iter()
                .flat_map(|to| path.match_indices(to))
                .map(|(at, _)| at),
        );
        ends.sort_unstable_by(|a, b| b.cmp(a));
    }
    ends.into_iter().map(|end| &path[..end])
}

/// What the listing of an incremental archive says.
pub(crate) struct Dumpdirs {
    /// The member lines.
    members: String,
    /// The unchanged files: their path in the full, then their path now.
    unchanged: BTreeMap<String, String>,
    /// Where the full holds what was removed and then gave its name to a renamed folder. GNU tar
    /// does not rename over a folder that is not empty.
    pub(crate) replaced: Vec<String>,
}

pub(crate) async fn read_dumpdirs(
    executor: &LinuxHostExecutor,
    path: &Path,
    file: &str,
) -> Result<Dumpdirs> {
    let res = executor
        .for_file_listing()
        .for_file_names()
        .run_command(&[
            "/usr/bin/tar".to_owned(),
            "--list".to_owned(),
            "--incremental".to_owned(),
            "--verbose".to_owned(),
            "--verbose".to_owned(),
            "--numeric-owner".to_owned(),
            tar_compression_flag(file).to_owned(),
            format!("--file={}", path.display()),
        ])
        .await?;
    if !res.ok {
        return Err(unrestorable(
            "archive_damaged",
            "the backup archive could not be read",
        ));
    }
    split_dumpdirs(&res.stdout)
}

/// Stands for the temporary folder GNU tar's rename records leave unnamed. No path holds it.
const RENAME_TEMPORARY: &str = "\0";

/// Splits `tar --list --incremental -vv` output into the member lines and the files its
/// directory records name as unchanged: their path in the full, then their path now. A record
/// follows its directory's line, one `<N|Y|D> <name>` per entry, and ends with an empty line.
/// The first record also holds the folders renamed since the full, as `R <old path>` and
/// `T <new path>` pairs in the order they were renamed; an empty path is the temporary folder
/// (`X <its parent>`) of folders that swapped names.
///
/// tar prints these names as they are, so one with a line break takes more than one line: a line
/// without a flag goes on with the name before it, and only an empty line that a member's line
/// or the end follows closes the record.
fn split_dumpdirs(listing: &str) -> Result<Dumpdirs> {
    let mut members = String::new();
    // Each directory with its unchanged entries.
    let mut unchanged: Vec<(String, Vec<String>)> = Vec::new();
    let mut renames: Vec<(String, String)> = Vec::new();
    let mut lines = listing
        .strip_suffix('\n')
        .unwrap_or(listing)
        .split('\n')
        .peekable();
    while let Some(line) = lines.next() {
        members.push_str(line);
        members.push('\n');
        let dir = parse_verbose_listing(line)
            .pop()
            .filter(|m| line.starts_with('d') && m.path.ends_with('/'));
        let Some(dir) = dir else { continue };
        if !lines
            .peek()
            .is_some_and(|next| next.is_empty() || record_entry(next).is_some())
        {
            continue;
        }
        let mut record: Vec<(char, String)> = Vec::new();
        while let Some(line) = lines.next() {
            if line.is_empty() && lines.peek().is_none_or(|next| is_member_line(next)) {
                break;
            }
            match (record_entry(line), record.last_mut()) {
                (Some((flag, name)), _) => record.push((flag, name.to_owned())),
                (None, Some((_, name))) => {
                    name.push('\n');
                    name.push_str(line);
                }
                (None, None) => {}
            }
        }
        let mut renamed_from = None;
        let mut names = Vec::new();
        for (flag, name) in record {
            let name = file_names::name(&name);
            if matches!(flag, 'R' | 'T' | 'X') {
                if !is_inside(&name) {
                    return Err(outside_home());
                }
                let path = if name.is_empty() {
                    RENAME_TEMPORARY.to_owned()
                } else {
                    name
                };
                match flag {
                    'R' => renamed_from = Some(path),
                    'T' => renames.extend(renamed_from.take().map(|from| (from, path))),
                    _ => {}
                }
                continue;
            }
            if name.is_empty() || name == "." || name == ".." || name.contains('/') {
                return Err(outside_home());
            }
            if flag == 'N' {
                names.push(name);
            }
        }
        unchanged.push((dir.path, names));
    }
    let renames: Vec<(&str, &str)> = renames
        .iter()
        .map(|(from, to)| (from.as_str(), to.as_str()))
        .collect();
    let mut files = BTreeMap::new();
    for (dir, names) in unchanged {
        let held = path_before(&renames, dir.trim_end_matches('/'));
        files.extend(
            names
                .into_iter()
                .map(|name| (format!("{held}/{name}"), format!("{dir}{name}"))),
        );
    }
    Ok(Dumpdirs {
        members,
        unchanged: files,
        replaced: replaced_by_renames(&renames),
    })
}

/// One line of a directory's record: its flag and the name.
fn record_entry(line: &str) -> Option<(char, &str)> {
    let (flag, name) = line.split_at_checked(2)?;
    let flag = flag.strip_suffix(' ')?.chars().next()?;
    matches!(flag, 'N' | 'Y' | 'D' | 'R' | 'T' | 'X').then_some((flag, name))
}

/// Whether a line begins with the type and permissions of a member.
fn is_member_line(line: &str) -> bool {
    line.as_bytes()
        .get(1..11)
        .is_some_and(|b| b[9] == b' ' && b[..9].iter().all(|c| b"-rwxsStT".contains(c)))
}

/// The paths before all renames that a renamed folder takes over, without those that hold a
/// renamed folder themselves: tar moves that one away.
fn replaced_by_renames(renames: &[(&str, &str)]) -> Vec<String> {
    let before = |i: usize, path| path_before(&renames[..i], path);
    let moved: Vec<String> = (0..renames.len())
        .map(|i| before(i, renames[i].0))
        .collect();
    (0..renames.len())
        .filter(|i| renames[*i].1 != RENAME_TEMPORARY)
        .map(|i| before(i, renames[i].1))
        .filter(|place| {
            let inside = format!("{place}/");
            !moved.iter().any(|m| m == place || m.starts_with(&inside))
        })
        .collect()
}

/// Where the folder `dir` was before the renames, undone from the last to the first.
fn path_before(renames: &[(&str, &str)], dir: &str) -> String {
    let mut path = dir.to_owned();
    for (from, to) in renames.iter().rev() {
        if let Some(rest) = path
            .strip_prefix(to)
            .filter(|rest| rest.is_empty() || rest.starts_with('/'))
        {
            path = format!("{from}{rest}");
        }
    }
    path
}

fn outside_home() -> XpanelError {
    xpanel_err(
        ErrorCode::Validation,
        "the archive contains a path outside the account home",
    )
}

/// Whether an archived name stays in the folder it is extracted to.
fn is_inside(name: &str) -> bool {
    !name.starts_with('/') && name.split('/').all(|seg| seg != "..")
}

/// Refuses the whole archive when any member name is absolute or climbs with `..`.
fn assert_members_inside(members: &[ArchiveMember]) -> Result<()> {
    for m in members {
        let name = m.path.split(" -> ").next().unwrap_or("");
        if !is_inside(name) {
            return Err(outside_home());
        }
    }
    Ok(())
}

/// Home files in the archive, as paths relative to the home (`public_html/index.php`).
fn home_files(members: &[ArchiveMember]) -> Vec<(String, u64)> {
    members
        .iter()
        .filter(|m| m.regular)
        .filter_map(|m| m.path.strip_prefix("./").map(|p| (p.to_owned(), m.bytes)))
        .filter(|(p, _)| !p.is_empty() && p.split('/').next() != Some(BACKUP_DATA_DIR))
        .collect()
}

pub(crate) fn archived_databases(members: &[ArchiveMember]) -> Vec<(String, String, u64)> {
    let prefix = format!("{BACKUP_DATA_DIR}/databases/");
    members
        .iter()
        .filter(|m| m.regular)
        .filter_map(|m| {
            let rest = m.path.strip_prefix(&prefix)?;
            let (engine, file) = rest.split_once('/')?;
            let name = file.strip_suffix(".sql")?;
            (matches!(engine, "mariadb" | "postgresql") && valid_db_name(name))
                .then(|| (engine.to_owned(), name.to_owned(), m.bytes))
        })
        .collect()
}

/// Saved zones written into the archive's data folder, as `{ name, bytes }`.
fn archived_zones(members: &[ArchiveMember]) -> Vec<Value> {
    let prefix = format!("{BACKUP_DATA_DIR}/dns/");
    members
        .iter()
        .filter(|m| m.regular)
        .filter_map(|m| {
            Some((
                m.path.strip_prefix(&prefix)?.strip_suffix(".json")?,
                m.bytes,
            ))
        })
        .filter(|(z, _)| !z.is_empty() && !z.contains('/'))
        .map(|(name, bytes)| json!({ "name": name, "bytes": bytes }))
        .collect()
}

/// Archived saved zones. The API saves a chosen one's records over the account's current zone
/// of that name, so the reconciler renders and serves them.
fn dns_component(members: &[ArchiveMember], current: &[String]) -> Value {
    let zones: Vec<Value> = archived_zones(members)
        .into_iter()
        .map(|mut z| {
            let here = current.iter().any(|c| z["name"] == json!(c));
            z["current"] = json!(if here { "exists" } else { "missing" });
            z
        })
        .collect();
    json!({
        "state": if zones.is_empty() { "not-in-archive" } else { "available" },
        "reason": null,
        "zones": zones,
    })
}

/// `local@domain` of an archived message: `mail/<domain>/<local>/[.<folder>/](cur|new)/<file>`.
pub(crate) fn archived_mailbox(path: &str) -> Option<String> {
    let seg: Vec<&str> = path.split('/').collect();
    let (domain, local, rest) = match seg.as_slice() {
        ["mail", d, l, rest @ ..] => (*d, *l, rest),
        _ => return None,
    };
    let message = match rest {
        [box_dir, file] => matches!(*box_dir, "cur" | "new") && !file.is_empty(),
        [folder, box_dir, file] => {
            folder.len() > 1
                && folder.starts_with('.')
                && matches!(*box_dir, "cur" | "new")
                && !file.is_empty()
        }
        _ => false,
    };
    (message
        && xpanel_core::validation::validate_domain_name(domain).is_ok()
        && xpanel_core::validation::validate_email_local_part(local).is_ok())
    .then(|| format!("{local}@{domain}").to_ascii_lowercase())
}

fn current_mailboxes(users: &[ServiceUserRecord], account_id: &str) -> Vec<String> {
    users
        .iter()
        .filter(|u| u.account_id == account_id && u.services.email)
        .map(|u| u.login.to_ascii_lowercase())
        .collect()
}

fn mail_component(members: &[ArchiveMember], current: &[String]) -> Value {
    let mut boxes = BTreeMap::<String, (u64, u64)>::new();
    for (path, bytes) in home_files(members) {
        if let Some(address) = archived_mailbox(&path) {
            let b = boxes.entry(address).or_default();
            b.0 += 1;
            b.1 += bytes;
        }
    }
    let truncated = boxes.len() > MAX_LISTED_MAILBOXES;
    let mailboxes: Vec<Value> = boxes
        .into_iter()
        .take(MAX_LISTED_MAILBOXES)
        .map(|(address, (messages, bytes))| {
            let here = current.contains(&address);
            json!({
                "address": address,
                "messages": messages,
                "bytes": bytes,
                "current": if here { "exists" } else { "missing" },
            })
        })
        .collect();
    json!({
        "state": if mailboxes.is_empty() { "not-in-archive" } else { "available" },
        "truncated": truncated,
        "mailboxes": mailboxes,
    })
}

/// The home as the account sees it, for a restore review: each present path with whether it is
/// a regular file and its size, and the bytes left under the plan quota (`None`: unlimited).
#[derive(Debug, Default)]
struct HomeNow {
    present: BTreeMap<String, (bool, u64)>,
    remaining: Option<i64>,
}

fn fits(planned_bytes: u64, remaining: Option<i64>) -> bool {
    remaining.is_none_or(|left| i64::try_from(planned_bytes).unwrap_or(i64::MAX) <= left)
}

/// Bytes left under a bounded quota; a home that cannot be measured has none left.
async fn remaining_quota(
    executor: &LinuxHostExecutor,
    account: &AccountRecord,
    disk_limit: Limit,
) -> Option<i64> {
    match disk_limit {
        Limit::Unlimited => None,
        Limit::Bounded(_) => Some(
            crate::website_backups::remaining(executor, account, disk_limit)
                .await
                .unwrap_or(0),
        ),
    }
}

/// `find` with `expression` on each home path it reads on stdin, run as the account, never
/// following a final symlink: a folder the account controls never makes root look elsewhere. It
/// prints the bytes of a name; the `stat` of Ubuntu 26.04 (uutils) prints U+FFFD for what is not
/// UTF-8.
fn find_argv(expression: &str) -> Vec<String> {
    let script = format!(r#"exec /usr/bin/find "$@" -maxdepth 0 {expression}"#);
    ["/usr/bin/xargs", "-0", "-r", "/bin/sh", "-c", &script, "sh"]
        .map(str::to_owned)
        .to_vec()
}

fn stat_argv() -> Vec<String> {
    find_argv(r"-printf '%y\t%s\t%p\0'")
}

/// `type\tsize\t<home>/<path>\0` records, keyed by the path relative to the home.
fn parse_stat_listing(home: &str, out: &str) -> BTreeMap<String, (bool, u64)> {
    out.split_terminator('\0')
        .filter_map(|record| {
            let mut parts = record.splitn(3, '\t');
            let regular = parts.next()? == "f";
            let bytes = parts.next()?.parse().ok()?;
            let path = parts.next()?.strip_prefix(home)?.strip_prefix('/')?;
            Some((file_names::name(path), (regular, bytes)))
        })
        .collect()
}

/// `paths` below the home as `xargs -0` reads them, with the bytes of the disk.
fn null_ended(home: &str, paths: impl IntoIterator<Item = impl AsRef<str>>) -> Vec<u8> {
    let mut out = Vec::new();
    for path in paths {
        out.extend(format!("{home}/").into_bytes());
        out.extend(
            file_names::on_disk(path.as_ref())
                .into_os_string()
                .into_vec(),
        );
        out.push(0);
    }
    out
}

/// Which of `paths` (relative to the home) exist for the account; a path missing or hidden from
/// the account is absent.
async fn stat_as_account(
    account: &AccountRecord,
    paths: &[String],
) -> Result<BTreeMap<String, (bool, u64)>> {
    let lister = LinuxHostExecutor::default().for_file_listing();
    let run = container_data::as_account(account, stat_argv(), lister.timeout)?;
    stat_as(&account.account.home, run, paths).await
}

async fn stat_as(
    home: &str,
    (argv, user): (Vec<String>, Option<&str>),
    paths: &[String],
) -> Result<BTreeMap<String, (bool, u64)>> {
    if paths.is_empty() {
        return Ok(Default::default());
    }
    let input = null_ended(home, paths);
    let lister = LinuxHostExecutor::default()
        .for_file_listing()
        .for_file_names();
    let res = lister.run_command_input(&argv, user, Some(&input)).await?;
    // xargs answers 123 when find missed a path; anything else means the check did not run.
    if !(res.ok || res.code == 123) || res.stdout.len() >= *MAX_FILE_LISTING_BYTES {
        return Err(xpanel_err(
            ErrorCode::PreconditionFailed,
            "the home could not be checked as the account",
        ));
    }
    Ok(parse_stat_listing(home, &res.stdout))
}

/// The bytes a merge of the archive `file` adds: what each of its files holds more than the one in
/// its place.
pub(crate) async fn merged_bytes(
    executor: &LinuxHostExecutor,
    archive: &Path,
    file: &str,
    home: &str,
    user: Option<&str>,
) -> Result<u64> {
    let members = list_members(executor, archive, file).await?;
    let files = || {
        members
            .iter()
            .filter(|m| m.regular && m.link.is_none())
            .map(|m| (m.path.trim_start_matches("./"), m.bytes))
    };
    let paths: Vec<String> = files().map(|(path, _)| path.to_owned()).collect();
    let there = stat_as(home, (stat_argv(), user), &paths).await?;
    Ok(files()
        .map(|(path, bytes)| bytes.saturating_sub(there.get(path).map_or(0, |(_, b)| *b)))
        .sum())
}

fn destinations(plan: &FilePlan) -> Vec<String> {
    plan.rows
        .iter()
        .filter(|r| r.refusal.is_none())
        .map(|r| r.destination.clone())
        .collect()
}

struct MailPlan {
    rows: Vec<(String, u64)>,
    messages: usize,
    present: usize,
    remaining: usize,
    planned_bytes: u64,
    fits: bool,
    revision: String,
}

/// Every archived message of the chosen mailboxes that is not in the home now, in batches of
/// at most 500. Each mailbox must exist now, so mail never lands without a login.
fn plan_mail(
    account: &AccountRecord,
    file: &str,
    archive_meta: &std::fs::Metadata,
    members: &[ArchiveMember],
    mailboxes: &[String],
    current: &[String],
    now: &HomeNow,
) -> Result<MailPlan> {
    use std::os::unix::fs::MetadataExt as _;
    let mut chosen: Vec<String> = mailboxes.iter().map(|m| m.to_ascii_lowercase()).collect();
    chosen.sort();
    chosen.dedup();
    if chosen.is_empty() || chosen.len() > MAX_LISTED_MAILBOXES {
        return Err(xpanel_err(
            ErrorCode::Validation,
            format!("choose 1 to {MAX_LISTED_MAILBOXES} mailboxes"),
        ));
    }
    let missing: Vec<&String> = chosen.iter().filter(|m| !current.contains(m)).collect();
    if !missing.is_empty() {
        return Err(xpanel_err_detail(
            ErrorCode::PreconditionFailed,
            "a selected mailbox does not exist now; create it again before restoring its mail",
            &[("stateChanged", json!(false)), ("missing", json!(missing))],
        ));
    }
    let all: Vec<(String, u64)> = home_files(members)
        .into_iter()
        .filter(|(p, _)| archived_mailbox(p).is_some_and(|a| chosen.contains(&a)))
        .collect();
    if chosen.iter().any(|m| {
        !all.iter()
            .any(|(p, _)| archived_mailbox(p).as_ref() == Some(m))
    }) {
        return Err(xpanel_err(
            ErrorCode::Validation,
            "a selected mailbox has no messages in this backup",
        ));
    }
    let open: Vec<(String, u64)> = all
        .iter()
        .filter(|(p, _)| !now.present.contains_key(p))
        .cloned()
        .collect();
    let rows: Vec<(String, u64)> = open.iter().take(MAX_RESTORE_PATHS).cloned().collect();
    let planned_bytes: u64 = rows.iter().map(|(_, b)| b).sum();
    let fits = fits(planned_bytes, now.remaining);
    let revision = sha256_hex(
        json!({
            "accountId": account.account.id,
            "uid": account.account.uid,
            "file": file,
            "size": archive_meta.len(),
            "mtime": archive_meta.mtime(),
            "mailboxes": chosen,
            "rows": rows,
        })
        .to_string()
        .as_bytes(),
    );
    Ok(MailPlan {
        messages: all.len(),
        present: all.len() - open.len(),
        remaining: open.len() - rows.len(),
        rows,
        planned_bytes,
        fits,
        revision,
    })
}

fn body_str<'a>(body: &'a Value, key: &str) -> Result<&'a str> {
    body.get(key)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| xpanel_err(ErrorCode::Validation, format!("{key} is required")))
}

fn body_list(body: &Value, key: &str) -> Result<Vec<String>> {
    match body.get(key) {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(Value::Array(items)) => items
            .iter()
            .map(|v| {
                v.as_str()
                    .map(str::to_owned)
                    .ok_or_else(|| xpanel_err(ErrorCode::Validation, format!("{key} must be text")))
            })
            .collect(),
        Some(_) => Err(xpanel_err(
            ErrorCode::Validation,
            format!("{key} must be a list"),
        )),
    }
}

// --- Component restore --------------------------------------------------------------------------

/// What the account has now, against which an archive's parts are restored.
pub struct ComponentContext<'a> {
    pub databases: &'a [DatabaseRecord],
    pub users: &'a [ServiceUserRecord],
    /// Names of the account's saved zones.
    pub zones: &'a [String],
    pub disk_limit: Limit,
    /// The present name of each database that had another one, by its engine and that name.
    pub former: &'a BTreeMap<(String, String), String>,
}

/// The dumps of an archive under the names the databases have now: engine, name, name in the
/// archive and bytes. A name the archive holds itself is never given to another dump.
fn present_databases(
    members: &[ArchiveMember],
    former: &BTreeMap<(String, String), String>,
) -> Vec<(String, String, String, u64)> {
    let archived = archived_databases(members);
    archived
        .iter()
        .map(|(engine, name, bytes)| {
            let now = former
                .get(&(engine.clone(), name.clone()))
                .filter(|now| !archived.iter().any(|(e, n, _)| e == engine && n == *now))
                .unwrap_or(name);
            (engine.clone(), now.clone(), name.clone(), *bytes)
        })
        .collect()
}

async fn expect_archive(body: &Value, path: &Path) -> Result<()> {
    if file_sha256(path).await? != body_str(body, "expectedArchiveSha256")? {
        return Err(xpanel_err(
            ErrorCode::Conflict,
            "the archive changed since it was inspected; inspect it again",
        ));
    }
    Ok(())
}

pub async fn components(
    executor: &LinuxHostExecutor,
    root: &Path,
    account: &AccountRecord,
    now: &ComponentContext<'_>,
    action: &str,
    body: &Value,
) -> Result<Value> {
    let databases = now.databases;
    let mailboxes_now = current_mailboxes(now.users, &account.account.id);
    let file = body_str(body, "file")?;
    let path = archive_path(root, account, file)?;
    match action {
        "inventory" => {
            let members = open_chain(executor, root, account, file).await?.members;
            let files = home_files(&members);
            let dbs: Vec<Value> = present_databases(&members, now.former)
                .into_iter()
                .map(|(engine, name, _, bytes)| {
                    let present = databases.iter().any(|d| {
                        d.account_id == account.account.id
                            && d.trashed_at.is_none()
                            && d.name == name
                            && dump_engine(&d.engine) == Some(engine.as_str())
                    });
                    json!({
                        "name": name,
                        "engine": engine,
                        "bytes": bytes,
                        "current": if present { "present" } else { "absent" },
                    })
                })
                .collect();
            let bytes = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
            Ok(json!({
                "archive": {
                    "file": file,
                    "sha256": file_sha256(&path).await?,
                    "bytes": bytes,
                    "integrity": "unverified",
                },
                "components": {
                    "files": { "state": "read", "files": files.len(), "bytes": files.iter().map(|(_, b)| b).sum::<u64>() },
                    "mail": mail_component(&members, &mailboxes_now),
                    "databases": { "state": "read", "databases": dbs },
                    "dns": dns_component(&members, now.zones),
                },
            }))
        }
        "parts" => {
            expect_archive(body, &path).await?;
            // Zones are saved state: the API reads them with `zones` and saves their records.
            if !body_list(body, "zones")?.is_empty() {
                return Err(xpanel_err(
                    ErrorCode::Validation,
                    "zones are restored through the zone records of the saved state",
                ));
            }
            let wanted = body_list(body, "databases")?;
            if wanted.is_empty() {
                return Err(xpanel_err(
                    ErrorCode::Validation,
                    "choose at least one database",
                ));
            }
            let members = list_members(executor, &path, file).await?;
            let archived = present_databases(&members, now.former);
            let owned = crate::website_backups::own_databases(databases, account);
            let (mut chosen, mut members_of) = (Vec::new(), Vec::new());
            for name in &wanted {
                let Some((engine, _, dump, _)) = archived.iter().find(|(_, n, ..)| n == name)
                else {
                    return Err(xpanel_err(
                        ErrorCode::NotFound,
                        format!("the archive holds no dump of {name}"),
                    ));
                };
                let database = (name.clone(), engine.clone());
                if !owned.contains(&database) {
                    return Err(xpanel_err(ErrorCode::NotFound, "database not found"));
                }
                chosen.push(database);
                members_of.push(dump_member(engine, dump));
            }
            // Loading replaces a database table by table: each one is copied before any changes.
            let _slot = crate::website_backups::hold(&account.account.username)?;
            job_progress::phase("recovery");
            let long = executor.for_account_data();
            let (kept, copy) = recovery::make(&long, root, account, None, &chosen).await?;
            let (mut restored, mut failed, mut broken) = (Vec::new(), Vec::new(), Vec::new());
            job_progress::phase("databases");
            for (index, (name, engine)) in chosen.iter().enumerate() {
                // A stop is taken between databases.
                if job_progress::cancel_requested() {
                    break;
                }
                job_progress::units(index as u64, Some(wanted.len() as u64), "databases");
                job_progress::item(Some(name));
                let reader = [
                    "/usr/bin/tar".to_owned(),
                    "--extract".to_owned(),
                    "--to-stdout".to_owned(),
                    tar_compression_flag(file).to_owned(),
                    format!("--file={}", path.display()),
                    "--".to_owned(),
                    members_of[index].clone(),
                ];
                let before = crate::website_backups::cat_argv(&recovery::dump_file(&kept, name));
                let new = recovery::load(executor, account, databases, name, engine, &reader);
                let old = recovery::replace(executor, account, databases, name, engine, &before);
                match recovery::load_or_put_back(new, old).await {
                    Loaded::New => restored.push(name.clone()),
                    Loaded::PutBack => failed.push(name.clone()),
                    Loaded::Broken => {
                        failed.push(name.clone());
                        broken.push(name.clone());
                    }
                }
            }
            job_progress::units(
                restored.len() as u64,
                Some(wanted.len() as u64),
                "databases",
            );
            job_progress::item(None);
            let id = copy.id.clone();
            if broken.is_empty() {
                recovery::discard(&kept);
            } else {
                recovery::keep_only(&kept, copy, false, &broken);
            }
            if let Some(why) = recovery::databases_failed(&restored, &failed, &broken, Some(&id)) {
                job_progress::fail_with(why);
            }
            let skipped: Vec<&String> = wanted.iter().filter(|n| !restored.contains(n)).collect();
            Ok(
                json!({ "file": file, "restored": { "databases": restored }, "failed": { "databases": failed }, "skipped": { "databases": skipped } }),
            )
        }
        "zones" => {
            expect_archive(body, &path).await?;
            let wanted = body_list(body, "zones")?;
            if wanted.is_empty() || wanted.len() > MAX_LISTED_MAILBOXES {
                return Err(xpanel_err(
                    ErrorCode::Validation,
                    "choose the zones to restore",
                ));
            }
            let members = list_members(executor, &path, file).await?;
            let has_addresses = (members.iter())
                .any(|m| m.regular && m.path == ADDRESSES_MEMBER && m.bytes <= MAX_ZONE_BYTES);
            let then: ArchivedAddresses = if has_addresses {
                let text = member_text(executor, &path, file, ADDRESSES_MEMBER.to_owned()).await?;
                text.and_then(|t| serde_json::from_str(&t).ok())
                    .unwrap_or_default()
            } else {
                ArchivedAddresses::default()
            };
            let mut out = Vec::new();
            for zone in &wanted {
                let member = format!("{BACKUP_DATA_DIR}/dns/{zone}.json");
                let found = members.iter().find(|m| m.regular && m.path == member);
                let Some(m) =
                    found.filter(|_| xpanel_core::validation::validate_domain_name(zone).is_ok())
                else {
                    return Err(xpanel_err(
                        ErrorCode::NotFound,
                        format!("the archive holds no zone {zone}"),
                    ));
                };
                if m.bytes > MAX_ZONE_BYTES {
                    return Err(xpanel_err(
                        ErrorCode::LimitExceeded,
                        format!("the archived zone {zone} is larger than 512 KiB"),
                    ));
                }
                let Some(text) = member_text(executor, &path, file, member).await? else {
                    return Err(xpanel_err(
                        ErrorCode::PreconditionFailed,
                        format!("the archived zone {zone} could not be read"),
                    ));
                };
                let records = archived_zone_records(zone, &text)?;
                let records = records_here(&records, &then, &account.account);
                out.push(json!({ "name": zone, "records": records }));
            }
            Ok(json!({ "file": file, "zones": out }))
        }
        "preview" | "restore" => {
            let chain = open_chain(executor, root, account, file).await?;
            let members = &chain.members;
            let meta = std::fs::metadata(&path)
                .map_err(|_| xpanel_err(ErrorCode::NotFound, "backup archive not found"))?;
            let boxes = body_list(body, "mailboxes")?;
            let wanted: Vec<String> = boxes.iter().map(|b| b.to_ascii_lowercase()).collect();
            let messages: Vec<String> = home_files(members)
                .into_iter()
                .filter(|(p, _)| archived_mailbox(p).is_some_and(|a| wanted.contains(&a)))
                .map(|(p, _)| p)
                .collect();
            let home_now = HomeNow {
                present: stat_as_account(account, &messages).await?,
                remaining: remaining_quota(executor, account, now.disk_limit).await,
            };
            let plan = plan_mail(
                account,
                file,
                &meta,
                members,
                &boxes,
                &mailboxes_now,
                &home_now,
            )?;
            let quota = json!({ "limitMb": now.disk_limit, "remainingBytes": home_now.remaining, "plannedBytes": plan.planned_bytes, "fits": plan.fits });
            let archive = json!({ "file": file, "bytes": meta.len() });
            if action == "preview" {
                return Ok(json!({
                    "archive": archive,
                    "mailboxes": body_list(body, "mailboxes")?,
                    "rows": plan.rows.iter().map(|(p, b)| json!({ "path": p, "bytes": b })).collect::<Vec<_>>(),
                    "counts": {
                        "messages": plan.messages,
                        "present": plan.present,
                        "batch": plan.rows.len(),
                        "remaining": plan.remaining,
                        "refused": 0,
                    },
                    "quota": quota,
                    "writer": "available",
                    "limits": { "maxFiles": MAX_RESTORE_PATHS },
                    "revision": plan.revision,
                }));
            }
            if body.get("expectedRevision").and_then(Value::as_str) != Some(&plan.revision) {
                return Err(xpanel_err(
                    ErrorCode::Conflict,
                    "the backup archive, mailboxes or messages changed; review the restore again",
                ));
            }
            if !plan.fits {
                return Err(xpanel_err_detail(
                    ErrorCode::LimitExceeded,
                    "the selected messages exceed the account plan disk quota",
                    &[("stateChanged", json!(false)), ("quota", quota)],
                ));
            }
            if plan.rows.is_empty() {
                return Err(xpanel_err(
                    ErrorCode::PreconditionFailed,
                    "every selected message is already present",
                ));
            }
            let wanted: Vec<String> = plan.rows.iter().map(|(p, _)| format!("./{p}")).collect();
            // As the account (the mailboxes' owner), never replacing a message that is there.
            if let Err(e) = extract_chain(
                executor,
                account,
                &chain,
                file,
                Destination::InPlace,
                &wanted,
            )
            .await
            {
                return Err(xpanel_err_detail(
                    e.code,
                    format!(
                        "{}; messages may be partly restored, review them",
                        e.message
                    ),
                    &[
                        ("stateChanged", json!(true)),
                        ("verificationRequired", json!(true)),
                    ],
                ));
            }
            let written: Vec<String> = plan.rows.iter().map(|(p, _)| p.clone()).collect();
            // Unreadable afterwards means every message needs a look, not that nothing happened.
            let after = stat_as_account(account, &written).await.unwrap_or_default();
            let results: Vec<Value> = plan
                .rows
                .iter()
                .map(|(p, bytes)| {
                    let ok = after.get(p) == Some(&(true, *bytes));
                    json!({
                        "path": p,
                        "bytes": bytes,
                        "result": if ok { "restored" } else { "failed" },
                        "reason": (!ok).then_some("readback-mismatch"),
                        "verificationRequired": !ok,
                    })
                })
                .collect();
            let restored = results.iter().filter(|r| r["result"] == "restored").count();
            let failed = results.len() - restored;
            Ok(json!({
                "archive": archive,
                "mailboxes": body_list(body, "mailboxes")?,
                "results": results,
                "counts": { "restored": restored, "skipped-exists": 0, "failed": failed, "not-attempted": 0 },
                "complete": plan.remaining == 0,
                "remaining": plan.remaining,
                "verificationRequired": failed > 0,
                "revision": plan.revision,
            }))
        }
        _ => Err(xpanel_err(
            ErrorCode::NotFound,
            "backup component operation not found",
        )),
    }
}

// --- File restore -------------------------------------------------------------------------------

/// Where chosen files go: a new folder of the home, in place keeping what exists, or in place
/// replacing it (cPanel File and Directory Restoration).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Destination {
    NewFolder,
    InPlace,
    Replace,
}

impl Destination {
    fn as_str(self) -> &'static str {
        match self {
            Self::NewFolder => "new-folder",
            Self::InPlace => "in-place",
            Self::Replace => "replace",
        }
    }
}

fn destination(body: &Value) -> Result<Destination> {
    match body.get("destination").and_then(Value::as_str) {
        Some("new-folder") => Ok(Destination::NewFolder),
        Some("in-place") => Ok(Destination::InPlace),
        Some("replace") => Ok(Destination::Replace),
        _ => Err(xpanel_err(
            ErrorCode::Validation,
            "the destination must be new-folder, in-place or replace",
        )),
    }
}

/// The folder a new-folder restore goes to, relative to the home.
fn copy_dir(file: &str) -> String {
    let stem = file
        .strip_suffix(".tar.gz")
        .or_else(|| file.strip_suffix(".tar.zst"))
        .or_else(|| file.strip_suffix(".tar"))
        .unwrap_or(file);
    format!("xpanel-restored/{stem}")
}

/// `2026-12-16T02:00:00Z` from an archive named `xpanel-backup-<user>-20261216T020000Z[...]`.
pub fn archive_created_at(file: &str) -> Option<String> {
    let s = file
        .match_indices('-')
        .filter_map(|(i, _)| file.get(i + 1..i + 17))
        .find(|s| is_archive_stamp(s))?;
    Some(format!(
        "{}-{}-{}T{}:{}:{}Z",
        &s[0..4],
        &s[4..6],
        &s[6..8],
        &s[9..11],
        &s[11..13],
        &s[13..15]
    ))
}

pub(crate) fn is_archive_stamp(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 16
        && b[8] == b'T'
        && b[15] == b'Z'
        && b[..8].iter().chain(&b[9..15]).all(u8::is_ascii_digit)
}

/// A selected path: relative to the home, without empty, `.` or `..` segments or control bytes.
fn restore_path(p: &str) -> Result<&str> {
    if p.is_empty()
        || p.len() > MAX_RESTORE_PATH_BYTES
        || p.starts_with('/')
        || p.contains('\\')
        || p.chars().any(char::is_control)
        || p.split('/')
            .any(|seg| seg.is_empty() || seg == "." || seg == "..")
    {
        return Err(xpanel_err(
            ErrorCode::Validation,
            "selected paths must be relative to the account home without traversal",
        ));
    }
    Ok(p)
}

/// Mail and its settings are kept unless restored into a new folder; full restore brings them back.
fn mail_path(p: &str) -> bool {
    ["mail", "etc"]
        .iter()
        .any(|d| p == *d || p.starts_with(&format!("{d}/")))
}

struct PlanRow {
    path: String,
    destination: String,
    bytes: u64,
    refusal: Option<&'static str>,
    exists: &'static str,
}

struct FilePlan {
    dest: Destination,
    revision: String,
    rows: Vec<PlanRow>,
    planned_bytes: u64,
    fits: bool,
}

/// Expands chosen folders to their archived files and reviews each against the home.
fn plan_files(
    file: &str,
    archive_meta: &std::fs::Metadata,
    members: &[ArchiveMember],
    paths: &[String],
    dest: Destination,
    now: &HomeNow,
) -> Result<FilePlan> {
    use std::os::unix::fs::MetadataExt as _;
    if paths.is_empty() || paths.len() > MAX_RESTORE_PATHS {
        return Err(xpanel_err(
            ErrorCode::Validation,
            format!("select 1 to {MAX_RESTORE_PATHS} files or folders"),
        ));
    }
    let files = home_files(members);
    let mut chosen = BTreeMap::new();
    for p in paths {
        let p = restore_path(p)?;
        let under = format!("{p}/");
        let before = chosen.len();
        for (f, bytes) in files
            .iter()
            .filter(|(f, _)| f == p || f.starts_with(&under))
        {
            chosen.insert(f.clone(), *bytes);
        }
        if chosen.len() == before && !files.iter().any(|(f, _)| f == p || f.starts_with(&under)) {
            return Err(xpanel_err(
                ErrorCode::Validation,
                "a selected path is not in the backup archive",
            ));
        }
        if chosen.len() > MAX_RESTORE_PATHS {
            return Err(xpanel_err(
                ErrorCode::LimitExceeded,
                format!(
                    "one restore is limited to {MAX_RESTORE_PATHS} files; select fewer folders"
                ),
            ));
        }
    }
    let rows: Vec<PlanRow> = chosen
        .into_iter()
        .map(|(path, bytes)| {
            let destination = match dest {
                Destination::NewFolder => format!("{}/{path}", copy_dir(file)),
                _ => path.clone(),
            };
            let refusal = if dest == Destination::NewFolder {
                None
            } else if mail_path(&path) {
                Some("mail-preserved")
            } else if path == ".trash" || path.starts_with(".trash/") {
                Some("reserved")
            } else {
                None
            };
            let exists = match refusal {
                Some(_) => "unchecked",
                None if now.present.contains_key(&destination) => "yes",
                None => "no",
            };
            PlanRow {
                path,
                destination,
                bytes,
                refusal,
                exists,
            }
        })
        .collect();
    let planned_bytes: u64 = rows
        .iter()
        .filter(|r| r.refusal.is_none())
        .map(|r| r.bytes)
        .sum();
    let fits = fits(planned_bytes, now.remaining);
    let revision = sha256_hex(
        json!({
            "file": file,
            "size": archive_meta.len(),
            "mtime": archive_meta.mtime(),
            "destination": dest.as_str(),
            "rows": rows.iter().map(|r| json!([r.path, r.destination, r.bytes, r.refusal, r.exists])).collect::<Vec<_>>(),
        })
        .to_string()
        .as_bytes(),
    );
    Ok(FilePlan {
        dest,
        revision,
        rows,
        planned_bytes,
        fits,
    })
}

fn destination_view(file: &str, dest: Destination) -> Value {
    json!({
        "mode": dest.as_str(),
        "folder": (dest == Destination::NewFolder).then(|| copy_dir(file)),
    })
}

/// Restore results from the plan and the home after extraction: a kept existing file is
/// `skipped-exists`; anything not read back at its archived size needs verification.
fn restore_results(
    after: &BTreeMap<String, (bool, u64)>,
    plan: &FilePlan,
) -> (Vec<Value>, Value, bool) {
    let mut counts = BTreeMap::from([
        ("restored", 0u64),
        ("skipped-exists", 0),
        ("failed", 0),
        ("not-attempted", 0),
    ]);
    let mut verification = false;
    let results = plan
        .rows
        .iter()
        .map(|r| {
            let (result, reason, verify) = if let Some(refusal) = r.refusal {
                ("failed", Some(refusal), false)
            } else if r.exists == "yes" && plan.dest != Destination::Replace {
                ("skipped-exists", None, false)
            } else {
                match after.get(&r.destination) {
                    Some(&(true, bytes)) if bytes == r.bytes => ("restored", None, false),
                    _ => ("failed", Some("readback-mismatch"), true),
                }
            };
            *counts.entry(result).or_default() += 1;
            verification |= verify;
            json!({
                "path": r.path,
                "destination": r.destination,
                "bytes": r.bytes,
                "result": result,
                "reason": reason,
                "verificationRequired": verify,
            })
        })
        .collect();
    (results, json!(counts), verification)
}

/// Browse, preview and restore of chosen home files from one account archive. `disk_limit` is the
/// account's effective plan disk quota; a restore that would not fit is refused.
pub async fn files(
    executor: &LinuxHostExecutor,
    root: &Path,
    account: &AccountRecord,
    disk_limit: Limit,
    action: &str,
    body: &Value,
) -> Result<Value> {
    if !matches!(action, "browse" | "preview" | "restore") {
        return Err(xpanel_err(
            ErrorCode::NotFound,
            "backup file operation not found",
        ));
    }
    let file = body_str(body, "file")?;
    let path = archive_path(root, account, file)?;
    if action == "browse" {
        let members = match open_chain(executor, root, account, file).await {
            Ok(c) => c.members,
            Err(e)
                if matches!(
                    e.code,
                    ErrorCode::Validation | ErrorCode::PreconditionFailed
                ) =>
            {
                let reason = match e.detail.get("reason") {
                    Some(problem) => problem.clone(),
                    None => json!("archive_unsafe"),
                };
                let base = match archive_link(&account.account.username, file) {
                    Some(ArchiveLink::Differential { base }) => Some(base),
                    _ => None,
                };
                return Ok(json!({
                    "archive": { "file": file, "integrity": "rejected", "reason": reason, "base": base, "bytes": null, "sha256": null },
                    "folder": copy_dir(file),
                    "entries": [],
                }));
            }
            Err(e) => return Err(e),
        };
        let entries: Vec<Value> = home_files(&members)
            .into_iter()
            .take(MAX_LISTED_FILES)
            .map(|(p, bytes)| json!({ "path": p, "bytes": bytes }))
            .collect();
        let bytes = std::fs::metadata(&path).map(|m| m.len()).ok();
        return Ok(json!({
            "archive": { "file": file, "integrity": "verified", "reason": null, "bytes": bytes, "sha256": file_sha256(&path).await? },
            "folder": copy_dir(file),
            "entries": entries,
        }));
    }
    let dest = destination(body)?;
    let chain = open_chain(executor, root, account, file).await?;
    let members = &chain.members;
    let meta = std::fs::metadata(&path)
        .map_err(|_| xpanel_err(ErrorCode::NotFound, "backup archive not found"))?;
    let paths = body_list(body, "paths")?;
    // A first pass expands the selection; the second reviews it against the home as the
    // account sees it.
    let expanded = plan_files(file, &meta, members, &paths, dest, &HomeNow::default())?;
    let home_now = HomeNow {
        present: stat_as_account(account, &destinations(&expanded)).await?,
        remaining: remaining_quota(executor, account, disk_limit).await,
    };
    let plan = plan_files(file, &meta, members, &paths, dest, &home_now)?;
    let archive = json!({ "file": file, "bytes": meta.len() });
    let quota = json!({ "limitMb": disk_limit, "remainingBytes": home_now.remaining, "plannedBytes": plan.planned_bytes, "fits": plan.fits });
    if action == "preview" {
        let count = |f: &dyn Fn(&PlanRow) -> bool| plan.rows.iter().filter(|r| f(r)).count();
        let rows: Vec<Value> = plan
            .rows
            .iter()
            .map(|r| {
                json!({
                    "path": r.path,
                    "destination": r.destination,
                    "bytes": r.bytes,
                    "action": if r.refusal.is_some() { "refuse" } else { "restore" },
                    "reason": r.refusal,
                    "exists": r.exists,
                })
            })
            .collect();
        return Ok(json!({
            "archive": archive,
            "destination": destination_view(file, dest),
            "rows": rows,
            "counts": {
                "restore": count(&|r| r.refusal.is_none() && r.exists != "yes"),
                "present": count(&|r| r.refusal.is_none() && r.exists == "yes"),
                "refused": count(&|r| r.refusal.is_some()),
            },
            "quota": quota,
            "writer": "available",
            "revision": plan.revision,
        }));
    }
    if body.get("expectedRevision").and_then(Value::as_str) != Some(plan.revision.as_str()) {
        return Err(xpanel_err(
            ErrorCode::Conflict,
            "the backup archive or selection changed; review it again",
        ));
    }
    if !plan.fits {
        return Err(xpanel_err_detail(
            ErrorCode::LimitExceeded,
            "the selected files exceed the account plan disk quota",
            &[("quota", quota)],
        ));
    }
    let members: Vec<String> = plan
        .rows
        .iter()
        .filter(|r| r.refusal.is_none())
        .map(|r| format!("./{}", r.path))
        .collect();
    if members.is_empty() {
        return Err(xpanel_err(
            ErrorCode::PreconditionFailed,
            "no selected file can be restored",
        ));
    }
    let work = extract_chain(executor, account, &chain, file, dest, &members);
    let over_containers =
        dest != Destination::NewFolder && members.iter().any(|m| container_data::holds(m));
    let extracted = if over_containers {
        container_data::while_stopped(executor, account, work).await
    } else {
        work.await
    };
    if let Err(e) = extracted {
        return Err(xpanel_err_detail(
            e.code,
            format!("{}; files may be partly restored, review them", e.message),
            &[
                ("stateChanged", json!(true)),
                ("verificationRequired", json!(true)),
            ],
        ));
    }
    let after = stat_as_account(account, &destinations(&plan))
        .await
        .unwrap_or_default();
    let (results, counts, verification) = restore_results(&after, &plan);
    Ok(json!({
        "archive": archive,
        "destination": destination_view(file, dest),
        "results": results,
        "counts": counts,
        "complete": true,
        "verificationRequired": verification,
        "revision": plan.revision,
    }))
}

/// `tar` extracting only the members named in the NUL-separated `list` (already checked against
/// the archive listing) into `target`; `keep_existing` leaves a file that is already there
/// untouched. A named folder gets its archived permissions and brings nothing in it. The first
/// name of a `moved` pair is written as the second; a pair of folders, both with a last `/`, moves
/// the files directly in the first.
fn extract_argv(
    staged: &str,
    target: &str,
    file: &str,
    keep_existing: bool,
    list: &str,
    moved: &[(String, String)],
) -> Vec<String> {
    let mut argv = vec![
        "/usr/bin/tar".to_owned(),
        "--extract".to_owned(),
        tar_compression_flag(file).to_owned(),
        format!("--file={staged}"),
        format!("--directory={target}"),
        "--no-same-owner".to_owned(),
        "--preserve-permissions".to_owned(),
        // A folder closed to its owner may have more to come after a member that moved out of it.
        "--delay-directory-restore".to_owned(),
    ];
    if keep_existing {
        argv.push("--skip-old-files".to_owned());
    }
    // tar runs every expression over every name, so a name first loses its `./` for a number
    // and gets its new folder after: folders that swapped names are not renamed twice.
    for (i, (from, _)) in moved.iter().enumerate() {
        let name = sed_quote(from, ".*[]^$\\,");
        argv.push(if from.ends_with('/') {
            format!("--transform=s,^{name}\\([^/]*\\)$,{i}:\\1,S")
        } else {
            format!("--transform=s,^{name}$,{i}:,S")
        });
    }
    for (i, (_, to)) in moved.iter().enumerate() {
        argv.push(format!("--transform=s,^{i}:,{},S", sed_quote(to, "&\\,")));
    }
    argv.extend([
        "--no-recursion".to_owned(),
        "--null".to_owned(),
        "--verbatim-files-from".to_owned(),
        format!("--files-from={list}"),
    ]);
    argv
}

/// The command that reads the arguments of `argv` from `file`, and what that file holds. A new name
/// may have bytes that are not text, and systemd, which starts the work of an account with
/// containers, takes text alone.
fn from_file(argv: &[String], file: &str) -> (Vec<String>, String) {
    let (program, args) = (&argv[0], &argv[1..]);
    let count = args.len().to_string();
    let command = [
        "/usr/bin/xargs",
        "--null",
        // One start with all of them or none.
        "--exit",
        "--max-args",
        &count,
        "--max-chars=2000000",
        "--arg-file",
        file,
        program,
    ];
    (
        command.map(str::to_owned).to_vec(),
        args.iter().map(|a| format!("{a}\0")).collect(),
    )
}

fn sed_quote(text: &str, special: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if special.contains(c) {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// Names one run of tar changes; more take another run over the archive.
const MAX_MOVED: usize = 500;

/// What one run of tar extracts: the names it changes (see [`extract_argv`]), then the names in
/// the archive.
type TarRun = (Vec<(String, String)>, Vec<String>);

/// Splits files (path now, path in the archive) into runs of tar. A further name of a file is
/// written with the content of the member `links` gives it, never as a link to a file that is in
/// the home already. A run writes a member once, so each more name takes one more run; where the
/// archive `replace`s what is there, tar itself links names it writes together: those that keep
/// their folder, and those whose folder took one new name.
fn tar_runs<'a>(
    files: impl Iterator<Item = (&'a String, &'a String)>,
    links: &BTreeMap<&str, &str>,
    replace: bool,
) -> Vec<TarRun> {
    let folder = |path: &str| {
        let dir = path.rsplit_once('/').map_or("", |(dir, _)| dir);
        format!("{dir}/")
    };
    let (linked, files): (Vec<_>, Vec<_>) =
        files.partition(|(now, _)| links.contains_key(now.as_str()));
    let written_here: BTreeMap<&str, &str> = files
        .iter()
        .filter(|_| replace)
        .map(|(now, held)| (held.as_str(), now.as_str()))
        .collect();
    let mut same = Vec::new();
    let mut moved = BTreeMap::<(String, String), Vec<String>>::new();
    let mut rounds: Vec<TarRun> = Vec::new();
    let mut written = BTreeMap::<&str, usize>::new();
    for (now, held) in linked {
        let content = links[now.as_str()];
        match written_here.get(content) {
            Some(to) if now == held && *to == content => {
                same.push(held.clone());
                continue;
            }
            Some(to)
                if held != content
                    && folder(held) == folder(content)
                    && folder(now) == folder(to) =>
            {
                let folders = (folder(held), folder(now));
                moved.entry(folders).or_default().push(held.clone());
                continue;
            }
            _ => {}
        }
        let round = written.entry(content).or_default();
        if rounds.len() == *round {
            rounds.push(Default::default());
        }
        rounds[*round].0.push((content.to_owned(), now.clone()));
        rounds[*round].1.push(content.to_owned());
        *round += 1;
    }
    for (now, held) in files {
        if now == held {
            same.push(held.clone());
        } else {
            moved
                .entry((folder(held), folder(now)))
                .or_default()
                .push(held.clone());
        }
    }
    let mut runs: Vec<TarRun> = Vec::new();
    for (i, (folders, names)) in moved.into_iter().enumerate() {
        if i % MAX_MOVED == 0 {
            runs.push((Vec::new(), std::mem::take(&mut same)));
        }
        if let Some(run) = runs.last_mut() {
            run.0.push(folders);
            run.1.extend(names);
        }
    }
    if !same.is_empty() {
        runs.push((Vec::new(), same));
    }
    for (names, members) in rounds {
        runs.extend(
            names
                .chunks(MAX_MOVED)
                .zip(members.chunks(MAX_MOVED))
                .map(|(names, members)| (names.to_vec(), members.to_vec())),
        );
    }
    runs
}

/// The folders above `files` that `archived` holds, all as `./` names.
fn parent_folders<'a>(
    archived: &[ArchiveMember],
    files: impl Iterator<Item = &'a String>,
) -> BTreeSet<String> {
    let held: BTreeSet<&str> = archived
        .iter()
        .filter_map(|m| m.path.strip_suffix('/'))
        .collect();
    let mut folders = BTreeSet::new();
    for file in files {
        let mut path = file.as_str();
        while let Some((folder, _)) = path.rsplit_once('/') {
            if folder == "." || folders.contains(folder) {
                break;
            }
            if held.contains(folder) {
                folders.insert(folder.to_owned());
            }
            path = folder;
        }
    }
    folders
}

/// What takes its archived permissions once the files are in it.
#[derive(Default)]
struct Folders {
    /// Not there yet. tar must be given their names: a folder it makes only on the way to a file
    /// gets the umask of the account, not its archived permissions.
    missing: Vec<String>,
    /// Read-only ones, open to their owner now: tar could not write a file into them.
    opened: Vec<String>,
}

/// The folders above `files` that need [`Folders`]' care, the read-only ones opened. A
/// differential names every folder of the home, also those whose files are in its full.
async fn prepare_folders<'a>(
    account: &AccountRecord,
    chain: &Chain,
    file: &str,
    dest: Destination,
    files: impl Iterator<Item = &'a String>,
) -> Result<Folders> {
    let folders: Vec<(String, String)> = parent_folders(&chain.members, files)
        .into_iter()
        .map(|folder| {
            let path = folder.trim_start_matches("./");
            let to = match dest {
                Destination::NewFolder => format!("{}/{path}", copy_dir(file)),
                Destination::InPlace | Destination::Replace => path.to_owned(),
            };
            (folder, to)
        })
        .collect();
    let to: Vec<String> = folders.iter().map(|(_, to)| to.clone()).collect();
    let present = stat_as_account(account, &to).await?;
    // What containers wrote belongs to their users; the namespace writes there anyway.
    let there = |to: &&String| present.contains_key(*to) && !container_data::holds(to);
    let there: Vec<&String> = to.iter().filter(there).collect();
    let home = &account.account.home;
    let lister = LinuxHostExecutor::default()
        .for_file_listing()
        .for_file_names();
    let (argv, user) = container_data::as_account(account, open_folders_argv(), lister.timeout)?;
    let opened = open_folders(&lister, home, (&argv, user), &there).await?;
    let mut out = Folders::default();
    for (folder, to) in folders {
        if !present.contains_key(&to) {
            out.missing.push(folder);
        } else if opened.contains(&to) {
            out.opened.push(folder);
        }
    }
    Ok(out)
}

/// Opens each read-only folder it reads on stdin to its owner, and prints those it opened. An
/// empty one is printed too: a change of the settings made it, so its permissions are not the
/// account's and the archive's go over them.
fn open_folders_argv() -> Vec<String> {
    find_argv(r"-type d \( ! -perm -0300 -exec /bin/chmod u+rwx {} \; -print0 -o -empty -print0 \)")
}

/// A folder that stays closed is left to tar, which names it when a file cannot be written.
async fn open_folders(
    executor: &LinuxHostExecutor,
    home: &str,
    (argv, user): (&[String], Option<&str>),
    folders: &[&String],
) -> Result<BTreeSet<String>> {
    if folders.is_empty() {
        return Ok(BTreeSet::new());
    }
    let input = null_ended(home, folders);
    let res = executor.run_command_input(argv, user, Some(&input)).await?;
    let opened = res.stdout.split_terminator('\0');
    Ok(opened
        .filter_map(|p| p.strip_prefix(home)?.strip_prefix('/'))
        .map(file_names::name)
        .collect())
}

/// Extracts `members` of a chain, each from the archive that holds it: the full's unchanged
/// files first, then the archive's own. The folders that had to be made come from the archive
/// itself; after files of the full they come last, so a read-only one takes its files first.
async fn extract_chain(
    executor: &LinuxHostExecutor,
    account: &AccountRecord,
    chain: &Chain,
    file: &str,
    dest: Destination,
    members: &[String],
) -> Result<()> {
    let (from_full, own): (Vec<String>, Vec<String>) = members.iter().cloned().partition(|m| {
        chain
            .full
            .as_ref()
            .is_some_and(|f| f.members.contains_key(m))
    });
    let Folders {
        missing: mut folders,
        opened,
    } = prepare_folders(account, chain, file, dest, members.iter()).await?;
    let links = chain.links();
    let keep = dest != Destination::Replace;
    let mut runs = tar_runs(own.iter().map(|m| (m, m)), &links, !keep);
    let last = match runs.as_mut_slice() {
        [(_, names)] if from_full.is_empty() && opened.is_empty() => {
            names.splice(0..0, folders);
            None
        }
        _ => {
            folders.extend(opened);
            Some((Vec::new(), folders))
        }
    };
    let put: Result<()> = async {
        if let Some(full) = &chain.full {
            let files = from_full
                .iter()
                .filter_map(|m| full.members.get_key_value(m));
            extract_from_full(executor, account, full, file, dest, files, &links).await?;
        }
        for run in &runs {
            extract_as_account(executor, account, &chain.path, file, dest, keep, run).await?;
        }
        Ok(())
    }
    .await;
    // Also after a failure: no folder stays open that was closed before.
    let closed = match last {
        Some(run) => {
            extract_as_account(executor, account, &chain.path, file, dest, false, &run).await
        }
        None => Ok(()),
    };
    put.and(closed)
}

/// Extracts `files` (path now, path in the full) of a differential from its full.
async fn extract_from_full<'a>(
    executor: &LinuxHostExecutor,
    account: &AccountRecord,
    full: &ChainFull,
    file: &str,
    dest: Destination,
    files: impl Iterator<Item = (&'a String, &'a String)>,
    links: &BTreeMap<&str, &str>,
) -> Result<()> {
    let keep = dest != Destination::Replace;
    for run in tar_runs(files, links, !keep) {
        extract_as_account(executor, account, &full.path, file, dest, keep, &run).await?;
    }
    Ok(())
}

/// Extracts the chosen members as the account user, so nothing is written where the account
/// itself could not write. Root reads the archive into the account's tar.
async fn extract_as_account(
    executor: &LinuxHostExecutor,
    account: &AccountRecord,
    archive: &Path,
    file: &str,
    dest: Destination,
    keep_existing: bool,
    (moved, members): &TarRun,
) -> Result<()> {
    // Data of containers put back where it was takes its owners back; a copy is the account's.
    let (containers, files): (Vec<String>, Vec<String>) = members
        .iter()
        .cloned()
        .partition(|m| dest != Destination::NewFolder && container_data::holds(m));
    let flag = tar_compression_flag(file);
    let owners = !containers.is_empty()
        && container_data::keeps_owners(executor, account, archive, flag).await?;
    for (members, owners) in [(files, false), (containers, owners)] {
        let how = (keep_existing, owners);
        extract_members(executor, account, archive, file, dest, how, moved, &members).await?;
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn extract_members(
    executor: &LinuxHostExecutor,
    account: &AccountRecord,
    archive: &Path,
    file: &str,
    dest: Destination,
    (keep_existing, owners): (bool, bool),
    moved: &[(String, String)],
    members: &[String],
) -> Result<()> {
    if members.is_empty() {
        return Ok(());
    }
    let acc = &account.account;
    let user = acc.username.as_str();
    let target = match dest {
        Destination::NewFolder => format!("{}/{}", acc.home, copy_dir(file)),
        Destination::InPlace | Destination::Replace => acc.home.clone(),
    };
    let stage_dir = PathBuf::from(crate::backups::RESTORE_STAGING_DIR).join(user);
    let list = stage_dir
        .join(format!("{}.list", uuid::Uuid::new_v4().simple()))
        .to_string_lossy()
        .into_owned();
    let args = format!("{list}.args");
    executor
        .run_action(&HostAction::EnsureDir {
            path: crate::backups::RESTORE_STAGING_DIR.to_owned(),
            mode: 0o711,
            owner: "root".to_owned(),
            group: "root".to_owned(),
        })
        .await?;
    executor
        .run_action(&HostAction::EnsureDir {
            path: stage_dir.to_string_lossy().into_owned(),
            mode: 0o710,
            owner: "root".to_owned(),
            group: user.to_owned(),
        })
        .await?;
    let res: Result<()> = async {
        if dest == Destination::NewFolder {
            exec(
                executor,
                // Each listed directory gets 0750 like the home; `-p` alone would use the
                // runner's umask for `xpanel-restored`.
                vec![
                    "/usr/bin/mkdir".to_owned(),
                    "-p".to_owned(),
                    "-m".to_owned(),
                    "0750".to_owned(),
                    "--".to_owned(),
                    format!("{}/xpanel-restored", acc.home),
                    target.clone(),
                ],
                Some(user),
            )
            .await?;
        }
        let mut argv = extract_argv("-", &target, file, keep_existing, &list, moved);
        if owners {
            argv.retain(|a| a != "--no-same-owner");
            argv.splice(2..2, ["--same-owner", "--numeric-owner"].map(str::to_owned));
        }
        let mut read = vec![(&list, members.iter().map(|m| format!("{m}\0")).collect())];
        if !moved.is_empty() {
            let (command, given) = from_file(&argv, &args);
            argv = command;
            read.push((&args, given));
        }
        // Root-owned and readable by the account.
        for (path, content) in read {
            executor
                .for_file_names()
                .run_action(&HostAction::WriteFile {
                    path: path.clone(),
                    content,
                    mode: 0o640,
                    owner: "root".to_owned(),
                    group: user.to_owned(),
                })
                .await?;
        }
        let executor = executor.for_account_data();
        let (argv, user) = container_data::as_account(account, argv, executor.timeout)?;
        let reader = crate::backups::archive_reader(archive);
        executor
            .run_pipeline(&reader, None, &argv, user, executor.timeout)
            .await
    }
    .await;
    for path in [list, args] {
        let _ = executor.run_action(&HostAction::RemovePath { path }).await;
    }
    res
}

// --- Full home restore ---------------------------------------------------------------------------

/// One entry of the home as the account sees it: `find -printf '%y\t%s\t%T@\t%P\0'`.
#[derive(Debug, Clone, PartialEq, Eq)]
struct HomeEntry {
    kind: char,
    bytes: u64,
    /// The Unix second of its last change.
    changed: i64,
    path: String,
}

/// Whether the file `path` is as it was restored at the Unix second `at`, or shows that the site
/// changed it since: tar gives a restored file the time it has in the archive.
fn reads_back(path: &str, bytes: Option<u64>, now: Option<&HomeEntry>, at: i64) -> bool {
    match now {
        Some(e) => e.kind == 'f' && (Some(e.bytes) == bytes || e.changed >= at),
        // PHP keeps its sessions there and deletes the old ones.
        None => path.starts_with("tmp/"),
    }
}

fn parse_home_listing(out: &str) -> Result<Vec<HomeEntry>> {
    let invalid = || {
        xpanel_err(
            ErrorCode::PreconditionFailed,
            "the home listing could not be read completely",
        )
    };
    if !out.is_empty() && !out.ends_with('\0') {
        return Err(invalid());
    }
    let mut entries = Vec::new();
    for record in out.split_terminator('\0') {
        let mut parts = record.splitn(4, '\t');
        let (Some(kind), Some(bytes), Some(changed), Some(path)) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            return Err(invalid());
        };
        entries.push(HomeEntry {
            kind: kind.chars().next().ok_or_else(invalid)?,
            bytes: bytes.parse().map_err(|_| invalid())?,
            changed: changed
                .split('.')
                .next()
                .and_then(|seconds| seconds.parse().ok())
                .ok_or_else(invalid)?,
            path: file_names::name(path),
        });
    }
    entries.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(entries)
}

/// Mail, its settings, in-progress backup archives and what Podman builds again are left out: a
/// home restore keeps them.
pub(crate) fn read_home_argv(home: &str) -> Vec<String> {
    let kept = [
        format!("{home}/mail"),
        format!("{home}/etc"),
        format!("{home}/.xpanel-backup-*"),
        xpanel_os::web::account_probe_target(home),
    ];
    let mut argv = ["/usr/bin/find", home, "-mindepth", "1", "("]
        .map(str::to_owned)
        .to_vec();
    for path in kept.into_iter().chain(container_data::rebuilt(home)) {
        argv.extend(["-path".to_owned(), path, "-o".to_owned()]);
    }
    argv.pop();
    argv.extend([")", "-prune", "-o", "-printf", "%y\\t%s\\t%T@\\t%P\\0"].map(str::to_owned));
    argv
}

/// The home read as the account, so a planted symlink never makes root list elsewhere.
async fn read_home(
    executor: &LinuxHostExecutor,
    account: &AccountRecord,
) -> Result<Vec<HomeEntry>> {
    let argv = read_home_argv(&account.account.home);
    let executor = executor.for_file_listing().for_file_names();
    let (argv, user) = container_data::as_account(account, argv, executor.timeout)?;
    let res = executor.run_command_as(&argv, user).await?;
    if !res.ok {
        return Err(xpanel_err(
            ErrorCode::PreconditionFailed,
            "the account home could not be read for the restore review",
        ));
    }
    if res.stdout.len() >= executor.max_output_bytes {
        return Err(xpanel_err(
            ErrorCode::LimitExceeded,
            "the home holds too many entries for a bounded restore review",
        ));
    }
    parse_home_listing(&res.stdout)
}

/// The entry at `path` in a listing of the home, which is sorted by path.
fn entry_at<'a>(home: &'a [HomeEntry], path: &str) -> Option<&'a HomeEntry> {
    let at = home.binary_search_by(|e| e.path.as_str().cmp(path)).ok()?;
    home.get(at)
}

/// What the restore of a whole home does with one file.
#[derive(Debug)]
pub struct HomeRow {
    pub path: String,
    pub state: &'static str,
    pub archive_bytes: Option<u64>,
    pub current_bytes: Option<u64>,
}

/// The review of a whole home. It names every file of accounts that have millions, so a row is as
/// small as it can be, and only the rows a page shows become JSON.
#[derive(Debug)]
pub struct HomeReview {
    file: String,
    bytes: u64,
    revision: String,
    counts: BTreeMap<&'static str, u64>,
    pub rows: Vec<HomeRow>,
}

impl HomeReview {
    pub(crate) fn revision(&self) -> &str {
        &self.revision
    }

    /// How many files of the home the archive holds.
    pub(crate) fn archived(&self) -> u64 {
        let held = self.rows.iter().filter(|row| row.archive_bytes.is_some());
        held.count() as u64
    }

    /// The files the restore writes.
    pub(crate) fn written(&self) -> impl Iterator<Item = &HomeRow> {
        self.rows
            .iter()
            .filter(|row| matches!(row.state, "add" | "replace"))
    }

    /// How many files of the archive the home does not have.
    pub(crate) fn absent(&self) -> u64 {
        self.counts["add"]
    }

    /// The review as a page shows it: the first files, with counts that cover all of them.
    fn page(&self) -> Value {
        let row = |row: &HomeRow| {
            json!({
                "path": row.path,
                "state": row.state,
                "archiveBytes": row.archive_bytes,
                "currentBytes": row.current_bytes,
            })
        };
        let shown = self.rows.iter().take(MAX_LISTED_FILES);
        json!({
            "file": self.file,
            "bytes": self.bytes,
            "revision": self.revision,
            "scope": "home",
            "mailPreserved": true,
            "rows": shown.map(row).collect::<Vec<_>>(),
            "counts": self.counts,
            "truncated": self.rows.len() > MAX_LISTED_FILES,
        })
    }
}

/// Compares the archive's home files with the home. A file in both is `replace` (the archive copy
/// is written over it); contents are not compared, so nothing is reported as unchanged.
fn home_difference(
    file: &str,
    archive_meta: (u64, i64),
    archived: Vec<(String, u64)>,
    current: &[HomeEntry],
) -> Result<HomeReview> {
    // The home is not part of it: a site that is open writes sessions and caches all the time, and
    // the recovery archive keeps what the restore writes over.
    let mut revision = Sha256::new();
    revision.update(format!("{file}\0{}\0{}\0", archive_meta.0, archive_meta.1).as_bytes());
    for (path, bytes) in &archived {
        revision.update(format!("{path}\0{bytes}\0").as_bytes());
    }
    let stored: BTreeMap<String, u64> = archived.into_iter().collect();
    let mut counts = BTreeMap::from([
        ("add", 0u64),
        ("replace", 0),
        ("keep", 0),
        ("preserve-mail", 0),
    ]);
    let state_of = |path: &str, usual: &'static str| {
        if mail_path(path) {
            "preserve-mail"
        } else {
            usual
        }
    };
    let mut rows: Vec<HomeRow> = current
        .iter()
        .filter(|e| e.kind != 'd' && !stored.contains_key(&e.path))
        .map(|e| HomeRow {
            path: e.path.clone(),
            state: state_of(&e.path, "keep"),
            archive_bytes: None,
            current_bytes: Some(e.bytes),
        })
        .collect();
    rows.reserve_exact(stored.len());
    for (path, bytes) in stored {
        let present = entry_at(current, &path);
        if !mail_path(&path) {
            let mut parents = path.match_indices('/').map(|(end, _)| &path[..end]);
            if parents.any(|dir| entry_at(current, dir).is_some_and(|e| e.kind != 'd')) {
                return Err(xpanel_err(
                    ErrorCode::PreconditionFailed,
                    "a restore target parent is not a normal directory",
                ));
            }
            if present.is_some_and(|e| e.kind != 'f') {
                return Err(xpanel_err(
                    ErrorCode::PreconditionFailed,
                    "a restore target cannot be replaced safely",
                ));
            }
        }
        rows.push(HomeRow {
            state: state_of(&path, if present.is_none() { "add" } else { "replace" }),
            archive_bytes: Some(bytes),
            current_bytes: present.map(|e| e.bytes),
            path,
        });
    }
    rows.sort_unstable_by(|a, b| a.path.cmp(&b.path));
    for row in &rows {
        *counts.entry(row.state).or_default() += 1;
    }
    Ok(HomeReview {
        file: file.to_owned(),
        bytes: archive_meta.0,
        revision: hex_encode(&revision.finalize()),
        counts,
        rows,
    })
}

/// The reviewed difference between one account archive and the home, with its revision.
pub async fn home_preview(
    executor: &LinuxHostExecutor,
    root: &Path,
    account: &AccountRecord,
    file: &str,
) -> Result<HomeReview> {
    use std::os::unix::fs::MetadataExt as _;
    let chain = open_chain(executor, root, account, file).await?;
    let meta = std::fs::metadata(&chain.path)
        .map_err(|_| xpanel_err(ErrorCode::NotFound, "backup archive not found"))?;
    let archived = home_files(&chain.members);
    // The list of a large archive is not kept beside that of the home.
    drop(chain);
    let current = read_home(executor, account).await?;
    home_difference(file, (meta.len(), meta.mtime()), archived, &current)
}

pub async fn home_preview_page(
    executor: &LinuxHostExecutor,
    root: &Path,
    account: &AccountRecord,
    file: &str,
) -> Result<Value> {
    Ok(home_preview(executor, root, account, file).await?.page())
}

fn is_revision(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// Refuses a restore whose files need more room than the plan or the disk of the home has left.
/// The files it replaces give theirs back.
async fn assert_home_room(
    executor: &LinuxHostExecutor,
    account: &AccountRecord,
    disk_limit: Limit,
    review: &HomeReview,
    detail: &[(&str, Value)],
) -> Result<()> {
    let grows = |row: &HomeRow| {
        let there = row.current_bytes.unwrap_or(0);
        row.archive_bytes.unwrap_or(0).saturating_sub(there)
    };
    let need: u64 = review.written().map(grows).sum();
    let left = remaining_quota(executor, account, disk_limit).await;
    let free = crate::website_backups::free_bytes(Path::new(&account.account.home));
    home_room(need, left, free)
        .map_err(|message| xpanel_err_detail(ErrorCode::LimitExceeded, message, detail))
}

/// A disk keeps a tenth of what is written free beside it; one that cannot be measured is not
/// asked about.
fn home_room(
    need: u64,
    left: Option<i64>,
    free: Option<u64>,
) -> std::result::Result<(), &'static str> {
    if !fits(need, left) {
        return Err("the restored files exceed the account plan disk quota; nothing was changed");
    }
    if free.is_some_and(|free| need > 0 && free < need + need.div_ceil(10)) {
        return Err("the disk of the home has no room for the restored files; nothing was changed");
    }
    Ok(())
}

/// Why a restore is refused whose archive has nothing the home lacks.
pub(crate) const NOTHING_TO_RESTORE: &str = "nothing_to_restore";

/// Restores the home files of one archive after the owner reviewed them: the reviewed revision
/// is required, a separate recovery archive of the current home is kept first, mail is never touched, and every restored file is read back at its archived size.
pub async fn restore_home(
    executor: &LinuxHostExecutor,
    root: &Path,
    account: &AccountRecord,
    disk_limit: Limit,
    file: &str,
    expected_revision: &str,
) -> Result<Value> {
    let unchanged = [("stateChanged", json!(false))];
    if !is_revision(expected_revision) {
        return Err(xpanel_err_detail(
            ErrorCode::Validation,
            "the reviewed backup revision is required",
            &unchanged,
        ));
    }
    let reviewed = home_preview(executor, root, account, file).await?;
    if reviewed.revision != expected_revision {
        return Err(xpanel_err_detail(
            ErrorCode::Conflict,
            "the archive changed after the review",
            &unchanged,
        ));
    }
    if reviewed.written().next().is_none() {
        return Err(xpanel_err_detail(
            ErrorCode::PreconditionFailed,
            "the home already has every file of this archive; there is nothing to restore",
            &[
                ("stateChanged", json!(false)),
                ("reason", json!(NOTHING_TO_RESTORE)),
            ],
        ));
    }
    assert_home_room(executor, account, disk_limit, &reviewed, &unchanged).await?;
    drop(reviewed);
    job_progress::phase("recovery");
    let recovery = match crate::backups::create_account_backup(
        executor,
        root,
        account,
        true,
        &[],
        &crate::backups::ArchiveContent::default(),
    )
    .await
    {
        Ok(recovery) => recovery,
        // Stopped as asked while the recovery archive was made: the home is as it was.
        Err(e) if crate::backups::is_stopped(&e) => {
            return Ok(
                json!({ "file": file, "recovery": null, "scope": "home", "home": "unchanged" }),
            );
        }
        Err(e) => return Err(e),
    };
    let kept = [
        ("stateChanged", json!(false)),
        ("recoveryFile", json!(recovery.file)),
    ];
    if recovery.file == file {
        return Err(xpanel_err_detail(
            ErrorCode::PreconditionFailed,
            "a separate recovery archive is required; try again in a second",
            &kept,
        ));
    }
    let current = home_preview(executor, root, account, file).await?;
    if current.revision != expected_revision {
        return Err(xpanel_err_detail(
            ErrorCode::Conflict,
            "the archive changed while the recovery archive was prepared",
            &kept,
        ));
    }
    // The recovery archive may have taken the room.
    assert_home_room(executor, account, disk_limit, &current, &kept).await?;
    let inspect = [
        ("stateChanged", json!(true)),
        ("verificationRequired", json!(true)),
        ("recoveryFile", json!(recovery.file)),
    ];
    // The last safe stop: from here the archive is extracted over the home in one run.
    if job_progress::cancel_requested() {
        return Ok(
            json!({ "file": file, "recovery": recovery, "scope": "home", "home": "unchanged" }),
        );
    }
    job_progress::phase("files");
    let started = time::OffsetDateTime::now_utc().unix_timestamp();
    let restored = container_data::while_stopped(executor, account, async {
        let chain = open_chain(executor, root, account, file).await?;
        let dest = Destination::Replace;
        // Mail, its settings and the dumps are not part of the home.
        let of_home = |path: &str| {
            path.strip_prefix("./").is_some_and(|path| {
                !mail_path(path) && path.split('/').next() != Some(BACKUP_DATA_DIR)
            })
        };
        let entries = chain.members.iter().map(|m| &m.path);
        let entries = entries.filter(|path| of_home(path));
        let folders = prepare_folders(account, &chain, file, dest, entries).await?;
        let mut again = folders.opened;
        if chain.full.is_some() {
            again.extend(folders.missing);
        }
        let put: Result<()> = async {
            // A differential's unchanged files come from its full.
            if let Some(full) = &chain.full {
                let unchanged = full.members.iter().filter(|(now, _)| of_home(now));
                let links = chain.links();
                extract_from_full(executor, account, full, file, dest, unchanged, &links).await?;
            }
            crate::backups::restore_account_backup(executor, root, account, file).await?;
            Ok(())
        }
        .await;
        // The archive's own run leaves a folder that is there as it is. Also after a failure: no
        // folder stays open that was closed before.
        let run = (Vec::new(), again);
        let closed =
            extract_as_account(executor, account, &chain.path, file, dest, false, &run).await;
        put.and(closed)?;
        Ok(read_home(executor, account).await.ok())
    })
    .await;
    let after = match restored {
        Ok(home) => home,
        Err(e) => {
            tracing::warn!(account = %account.account.username, error = %e.message, "home restore stopped");
            return Err(xpanel_err_detail(
                ErrorCode::PreconditionFailed,
                format!(
                    "{}; the home may be partly restored, its recovery archive is kept",
                    e.message
                ),
                &inspect,
            ));
        }
    };
    job_progress::phase("verify");
    let read_back = after.as_ref().is_some_and(|home| {
        current.written().all(|row| {
            let now = entry_at(home, &row.path);
            reads_back(&row.path, row.archive_bytes, now, started)
        })
    });
    if !read_back {
        return Err(xpanel_err_detail(
            ErrorCode::PreconditionFailed,
            "restored files did not read back at their archived sizes; the recovery archive is retained",
            &inspect,
        ));
    }
    Ok(json!({
        "file": file,
        "recovery": recovery,
        "scope": "home",
        "mailPreserved": true,
        "readback": "sizes-matched",
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    #[test]
    fn local_copy_shares_the_staging_limit_across_zones_and_dumps() {
        let files = [
            ("one.example", "[]".to_owned()),
            ("two.example", "[{}]".to_owned()),
        ];
        let end = Instant::now() + Duration::from_secs(30);
        assert_eq!(
            stage_allowance(&files, 2, 64, end).unwrap(),
            MAX_LOCAL_COPY_BYTES - 6
        );
        assert!(stage_allowance(&files, 2, 65, end).is_err());
        assert!(stage_allowance(&files, 3, 1, end).is_err());
        assert!(stage_allowance(&files, 2, 1, Instant::now()).is_err());
    }

    const LISTING: &str = "\
drwxr-x--- 20003/20003       0 2026-12-16 02:00 ./
-rw-r--r-- 20003/20003     120 2026-12-16 02:00 ./public_html/index.php
-rw-r--r-- 20003/20003      12 2026-12-16 02:00 ./public_html/my file.txt
lrwxrwxrwx 20003/20003       0 2026-12-16 02:00 ./link -> /etc/passwd
-rw-r----- 0/20003        4096 2026-12-16 02:00 .xpanel-backup-data/databases/mariadb/alice_wp.sql
-rw-r----- 0/20003        2048 2026-12-16 02:00 .xpanel-backup-data/databases/postgresql/alice_pg.sql
";

    #[test]
    fn verbose_listing_keeps_names_with_spaces_and_sizes() {
        let members = parse_verbose_listing(LISTING);
        assert_eq!(members.len(), 6);
        assert_eq!(
            members[2],
            ArchiveMember {
                path: "./public_html/my file.txt".into(),
                bytes: 12,
                regular: true,
                link: None,
            }
        );
        assert!(!members[3].regular, "a symlink is not a restorable file");
        assert_eq!(
            home_files(&members),
            vec![
                ("public_html/index.php".to_owned(), 120),
                ("public_html/my file.txt".to_owned(), 12),
            ]
        );
        assert_eq!(
            archived_databases(&members),
            vec![
                ("mariadb".to_owned(), "alice_wp".to_owned(), 4096),
                ("postgresql".to_owned(), "alice_pg".to_owned(), 2048),
            ]
        );
    }

    #[test]
    fn a_dump_made_under_an_earlier_name_is_offered_as_the_present_database() {
        let line = |name: &str| {
            format!(
                "-rw------- root/root 9 2026-12-16 02:00 .xpanel-backup-data/databases/mariadb/{name}.sql\n"
            )
        };
        let key = |name: &str| ("mariadb".to_owned(), name.to_owned());
        let former = [(key("bob_shop"), "robert_shop".to_owned())].into();
        let named = |lines: &[&str]| -> Vec<(String, String)> {
            let text: String = lines.iter().map(|n| line(n)).collect();
            present_databases(&parse_verbose_listing(&text), &former)
                .into_iter()
                .map(|(_, now, then, _)| (now, then))
                .collect()
        };
        let pair = |now: &str, then: &str| (now.to_owned(), then.to_owned());
        assert_eq!(
            named(&["bob_shop", "bob_old"]),
            [pair("robert_shop", "bob_shop"), pair("bob_old", "bob_old")]
        );
        // Two dumps never stand under one name.
        assert_eq!(
            named(&["bob_shop", "robert_shop"]),
            [
                pair("bob_shop", "bob_shop"),
                pair("robert_shop", "robert_shop")
            ]
        );
    }

    #[test]
    fn home_copies_of_the_dump_folder_are_not_databases() {
        let planted = "-rw-r--r-- 20003/20003 9 2026-12-16 02:00 ./.xpanel-backup-data/databases/mariadb/bob_db.sql\n";
        let members = parse_verbose_listing(planted);
        assert!(archived_databases(&members).is_empty());
        assert!(home_files(&members).is_empty());
    }

    #[test]
    fn database_dumps_use_the_admin_defaults_file_and_the_postgres_user_pipe() {
        let base = || {
            args(&[
                "/usr/bin/mariadb-dump",
                "--defaults-extra-file=/etc/xpanel/mariadb-admin.cnf",
            ])
        };
        let printed = mariadb_dump_argv(base(), "alice_wp", None);
        let argv = mariadb_dump_argv(
            base(),
            "alice_wp",
            Some(
                "/var/lib/xpanel-backup-staging/alice-1/.xpanel-backup-data/databases/mariadb/alice_wp.sql",
            ),
        );
        assert_eq!(printed[..9], argv[..9]);
        assert_eq!(printed[9..], ["--", "alice_wp"], "to standard output");
        assert_eq!(
            argv[1],
            "--defaults-extra-file=/etc/xpanel/mariadb-admin.cnf"
        );
        assert_eq!(argv[2..9], xpanel_os::db::DUMP_OPTIONS);
        assert!(argv.iter().all(|a| !a.contains("password")));
        assert_eq!(&argv[argv.len() - 2..], ["--", "alice_wp"]);
        assert_eq!(
            postgres_dump_argv("alice_pg"),
            [
                "/usr/sbin/runuser",
                "-u",
                "postgres",
                "--",
                "/usr/bin/pg_dump",
                "--no-owner",
                "--no-acl",
                "--",
                "alice_pg"
            ]
        );
        assert_eq!(
            root_writer_argv("/stage/x.sql"),
            ["/usr/bin/dd", "of=/stage/x.sql", "status=none"]
        );
    }

    #[test]
    fn account_staging_folders_sit_where_accounts_can_traverse() {
        // `/var/lib/xpanel` (2770 xpanel:xpanel) and `/run/xpanel` (0750 root:xpanel-agent) are
        // closed to accounts; tar and extract run as the account, so their folders sit outside.
        for dir in [BACKUP_STAGING_DIR, crate::backups::RESTORE_STAGING_DIR] {
            assert!(
                !dir.starts_with("/var/lib/xpanel/") && !dir.starts_with("/run/xpanel/"),
                "{dir}"
            );
        }
    }

    #[test]
    fn file_extract_names_only_the_checked_members() {
        let argv = extract_argv(
            "/var/lib/xpanel-account-restores/alice/x.tar.gz",
            "/home/alice/xpanel-restored/x",
            "x.tar.gz",
            true,
            "/var/lib/xpanel-account-restores/alice/x.tar.gz.list",
            &[],
        );
        assert_eq!(
            argv,
            [
                "/usr/bin/tar",
                "--extract",
                "--gzip",
                "--file=/var/lib/xpanel-account-restores/alice/x.tar.gz",
                "--directory=/home/alice/xpanel-restored/x",
                "--no-same-owner",
                "--preserve-permissions",
                "--delay-directory-restore",
                "--skip-old-files",
                "--no-recursion",
                "--null",
                "--verbatim-files-from",
                "--files-from=/var/lib/xpanel-account-restores/alice/x.tar.gz.list",
            ]
        );
        let replace = extract_argv(
            "/s.tar.gz",
            "/home/alice",
            "x.tar.gz",
            false,
            "/s.list",
            &[],
        );
        assert!(!replace.contains(&"--skip-old-files".to_owned()));
    }

    /// Runs `argv` with the umask 0027 that a program run as an account gets.
    fn run_as_restore(argv: &[String], stdin: Option<&Path>) {
        let status = std::process::Command::new("/bin/sh")
            .args(["-c", "umask 027; exec \"$@\"", "sh"])
            .env("LC_ALL", "C")
            .args(argv.iter().map(|arg| file_names::on_disk(arg)))
            .stdin(stdin.map_or_else(std::process::Stdio::null, |path| {
                std::fs::File::open(path).unwrap().into()
            }))
            .status()
            .unwrap();
        assert!(status.success(), "{argv:?}");
    }

    fn set_mode(path: &Path, mode: u32) {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
    }

    fn mode_of(path: &Path) -> u32 {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(path).unwrap().permissions().mode() & 0o7777
    }

    #[tokio::test]
    async fn every_restore_gives_files_and_folders_the_permissions_they_had() {
        let dir = crate::test_dir::TestDir::new("xpanel-restore-modes");
        let files = [
            ("public_html/index.html", 0o644),
            ("public_html/img/upload.txt", 0o664),
            ("public_html/img/private.txt", 0o600),
            ("public_html/there/file.txt", 0o644),
        ];
        let folders = [("public_html", 0o755), ("public_html/img", 0o775)];
        let home = dir.join("home");
        std::fs::create_dir_all(home.join("public_html/img")).unwrap();
        std::fs::create_dir(home.join("public_html/there")).unwrap();
        for (path, mode) in files {
            std::fs::write(home.join(path), "x").unwrap();
            set_mode(&home.join(path), mode);
        }
        std::fs::write(home.join("public_html/not-chosen.txt"), "x").unwrap();
        for (path, mode) in folders {
            set_mode(&home.join(path), mode);
        }
        set_mode(&home.join("public_html/there"), 0o755);
        let archive = dir.join("a.tar.gz");
        run_as_restore(
            &[
                "/usr/bin/tar".to_owned(),
                "--create".to_owned(),
                "--gzip".to_owned(),
                format!("--file={}", archive.display()),
                format!("--directory={}", home.display()),
                ".".to_owned(),
            ],
            None,
        );
        let archived = list_members(&LinuxHostExecutor::default(), &archive, "a.tar.gz")
            .await
            .unwrap();
        let chosen = files.map(|(path, _)| format!("./{path}"));
        let mut named = parent_folders(&archived, chosen.iter());
        assert_eq!(
            named.iter().map(String::as_str).collect::<Vec<_>>(),
            ["./public_html", "./public_html/img", "./public_html/there"]
        );
        let list = dir.join("members.list");
        let list_arg = list.to_string_lossy();
        for restore in ["home", "website", "files", "files kept"] {
            let target = dir.join(format!("restored {restore}"));
            std::fs::create_dir(&target).unwrap();
            let into = target.to_string_lossy();
            let argv = match restore {
                "home" => crate::backups::home_extract_argv(&into, "--gzip", &[]),
                "website" => crate::website_backups::extract_argv(&into, false),
                _ => {
                    // A folder that is there is not named, and keeps its permissions.
                    std::fs::create_dir_all(target.join("public_html/there")).unwrap();
                    set_mode(&target.join("public_html/there"), 0o700);
                    set_mode(&target.join("public_html"), 0o755);
                    named.remove("./public_html");
                    named.remove("./public_html/there");
                    let names: Vec<String> = named.iter().chain(&chosen).cloned().collect();
                    std::fs::write(&list, names.join("\0") + "\0").unwrap();
                    let keep = restore == "files kept";
                    extract_argv("-", &into, "a.tar.gz", keep, &list_arg, &[])
                }
            };
            run_as_restore(&argv, Some(&archive));
            for (path, mode) in files.into_iter().chain(folders) {
                assert_eq!(mode_of(&target.join(path)), mode, "{restore}: {path}");
            }
            if restore.starts_with("files") {
                assert_eq!(mode_of(&target.join("public_html/there")), 0o700);
                assert!(!target.join("public_html/not-chosen.txt").exists());
            }
        }
    }

    #[tokio::test]
    async fn an_empty_folder_of_a_new_account_takes_the_permissions_of_the_archive() {
        let dir = crate::test_dir::TestDir::new("xpanel-restore-new-account");
        for (name, mode) in [("empty", 0o755), ("used", 0o755), ("closed", 0o500)] {
            std::fs::create_dir(dir.join(name)).unwrap();
            if name != "empty" {
                std::fs::write(dir.join(name).join("file"), "x").unwrap();
            }
            set_mode(&dir.join(name), mode);
        }
        let folders = dir.join("folders");
        let names = ["empty", "used", "closed", "missing"]
            .map(|name| format!("{}\0", dir.join(name).to_str().unwrap()));
        std::fs::write(&folders, names.concat()).unwrap();
        let argv = open_folders_argv();
        let out = std::process::Command::new(&argv[0])
            .args(&argv[1..])
            .stdin(std::fs::File::open(&folders).unwrap())
            .output()
            .unwrap();
        let said = String::from_utf8(out.stdout).unwrap();
        let mut opened: Vec<&str> = said
            .split_terminator('\0')
            .filter_map(|path| path.rsplit('/').next())
            .collect();
        opened.sort_unstable();
        // The archive's permissions go over the folders it names; one in use keeps its own.
        assert_eq!(opened, ["closed", "empty"]);
        assert_eq!(mode_of(&dir.join("closed")), 0o700);
        assert_eq!(mode_of(&dir.join("used")), 0o755);
    }

    const RESTORE_LISTING: &str = "\
-rw-r--r-- 20003/20003     120 2026-12-16 02:00 ./public_html/index.php
-rw-r--r-- 20003/20003      12 2026-12-16 02:00 ./public_html/my file.txt
-rw------- 20003/20003       5 2026-12-16 02:00 ./mail/cur/1
-rw------- 20003/20003       1 2026-12-16 02:00 ./.trash/x
";

    fn temp_home() -> (crate::test_dir::TestDir, AccountRecord) {
        let dir = crate::test_dir::TestDir::new("xpanel-plan");
        std::fs::create_dir_all(dir.join("public_html")).unwrap();
        std::fs::write(dir.join("public_html/index.php"), "<?php").unwrap();
        let mut acc = crate::staging::tests::account();
        acc.account.home = dir.to_string_lossy().into_owned();
        (dir, acc)
    }

    /// The temp home as `stat` run as the account reports it.
    fn seen(dir: &Path, remaining: Option<i64>) -> HomeNow {
        fn walk(dir: &Path, base: &Path, out: &mut BTreeMap<String, (bool, u64)>) {
            for e in std::fs::read_dir(dir).unwrap().flatten() {
                let m = std::fs::symlink_metadata(e.path()).unwrap();
                let rel = e
                    .path()
                    .strip_prefix(base)
                    .unwrap()
                    .to_string_lossy()
                    .into_owned();
                out.insert(rel, (m.is_file(), m.len()));
                if m.is_dir() {
                    walk(&e.path(), base, out);
                }
            }
        }
        let mut present = Default::default();
        walk(dir, dir, &mut present);
        HomeNow { present, remaining }
    }

    fn plan_of(
        acc: &AccountRecord,
        paths: &[&str],
        dest: Destination,
        remaining: Option<i64>,
    ) -> Result<FilePlan> {
        let meta = std::fs::metadata(&acc.account.home).unwrap();
        let paths: Vec<String> = paths.iter().map(|p| (*p).to_owned()).collect();
        plan_files(
            "xpanel-backup-alice-20261216T020000Z.tar.gz",
            &meta,
            &parse_verbose_listing(RESTORE_LISTING),
            &paths,
            dest,
            &seen(Path::new(&acc.account.home), remaining),
        )
    }

    #[test]
    fn the_home_is_checked_as_the_account_against_the_remaining_quota() {
        assert_eq!(
            stat_argv(),
            [
                "/usr/bin/xargs",
                "-0",
                "-r",
                "/bin/sh",
                "-c",
                r#"exec /usr/bin/find "$@" -maxdepth 0 -printf '%y\t%s\t%p\0'"#,
                "sh"
            ]
        );
        let listing = "f\t5\t/home/alice/public_html/index.php\0l\t11\t/home/alice/mail/link\0\
                       d\t4096\t/home/alice/public_html\0f\t1\t/etc/passwd\0bad\0";
        let seen = parse_stat_listing("/home/alice", listing);
        assert_eq!(
            seen.into_iter().collect::<Vec<_>>(),
            [
                ("mail/link".to_owned(), (false, 11)),
                ("public_html".to_owned(), (false, 4096)),
                ("public_html/index.php".to_owned(), (true, 5)),
            ]
        );
        assert!(fits(10, None));
        assert!(fits(10, Some(10)));
        assert!(!fits(10, Some(9)));
        assert!(!fits(0, Some(-1)), "an account over its quota has no room");
    }

    #[test]
    fn file_restore_destinations_follow_the_page_grammar() {
        for (mode, want) in [
            ("new-folder", Destination::NewFolder),
            ("in-place", Destination::InPlace),
            ("replace", Destination::Replace),
        ] {
            assert_eq!(destination(&json!({ "destination": mode })).unwrap(), want);
            assert_eq!(want.as_str(), mode);
        }
        for bad in [
            json!({}),
            json!({ "destination": "original" }),
            json!({ "destination": "restored-copy" }),
        ] {
            assert_eq!(destination(&bad).unwrap_err().code, ErrorCode::Validation);
        }
    }

    #[test]
    fn a_folder_selection_expands_and_mail_is_kept_in_place() {
        let (_dir, acc) = temp_home();
        let plan = plan_of(&acc, &["public_html"], Destination::InPlace, None).unwrap();
        let rows: Vec<_> = plan
            .rows
            .iter()
            .map(|r| (r.path.as_str(), r.exists, r.refusal))
            .collect();
        assert_eq!(
            rows,
            [
                ("public_html/index.php", "yes", None),
                ("public_html/my file.txt", "no", None)
            ]
        );
        assert_eq!(plan.planned_bytes, 132);
        let replace = plan_of(&acc, &["public_html"], Destination::Replace, None).unwrap();
        assert_ne!(
            plan.revision, replace.revision,
            "the mode is part of the reviewed plan"
        );

        let mail = plan_of(&acc, &["mail", ".trash"], Destination::InPlace, None).unwrap();
        let refusals: Vec<_> = mail.rows.iter().map(|r| r.refusal).collect();
        assert_eq!(refusals, [Some("reserved"), Some("mail-preserved")]);
        let copy = plan_of(&acc, &["mail"], Destination::NewFolder, None).unwrap();
        assert_eq!(copy.rows[0].refusal, None);
        assert_eq!(
            copy.rows[0].destination,
            "xpanel-restored/xpanel-backup-alice-20261216T020000Z/mail/cur/1"
        );

        assert!(
            !plan_of(&acc, &["public_html"], Destination::InPlace, Some(131))
                .unwrap()
                .fits
        );
        for bad in ["nope", "../etc", "/etc", "public_html/", "a//b"] {
            assert_eq!(
                plan_of(&acc, &[bad], Destination::InPlace, None)
                    .err()
                    .map(|e| e.code),
                Some(ErrorCode::Validation),
                "{bad}"
            );
        }
    }

    #[test]
    fn restore_results_report_kept_restored_and_unverified_files() {
        let (dir, acc) = temp_home();
        let plan = plan_of(&acc, &["public_html", "mail"], Destination::InPlace, None).unwrap();
        // The extraction wrote the missing file at its archived size; the existing one was kept.
        std::fs::write(dir.join("public_html/my file.txt"), "123456789012").unwrap();
        let (results, counts, verify) = restore_results(&seen(&dir, None).present, &plan);
        assert_eq!(
            counts,
            json!({ "restored": 1, "skipped-exists": 1, "failed": 1, "not-attempted": 0 })
        );
        assert!(!verify);
        assert_eq!(results[0]["reason"], json!("mail-preserved"));

        let replace = plan_of(&acc, &["public_html"], Destination::Replace, None).unwrap();
        let (_, counts, verify) = restore_results(&seen(&dir, None).present, &replace);
        // index.php still has its old size (5, not 120): the replace is not proven.
        assert_eq!(counts["failed"], json!(1));
        assert!(verify);
    }

    #[test]
    fn archived_zones_are_offered_with_their_current_state() {
        let listing = "-rw-r----- 0/0 321 2026-12-16 02:00 .xpanel-backup-data/dns/alice.example.json\n-rw-r----- 0/0 9 2026-12-16 02:00 .xpanel-backup-data/dns/gone.example.json\n-rw-r----- 0/0 9 2026-12-16 02:00 .xpanel-backup-data/dns/rendered.example.zone\n";
        let dns = dns_component(
            &parse_verbose_listing(listing),
            &["alice.example".to_owned()],
        );
        assert_eq!(dns["state"], json!("available"));
        assert_eq!(
            dns["zones"],
            json!([
                { "name": "alice.example", "bytes": 321, "current": "exists" },
                { "name": "gone.example", "bytes": 9, "current": "missing" },
            ])
        );
        assert_eq!(dns_component(&[], &[])["state"], json!("not-in-archive"));
    }

    #[test]
    fn an_archived_zone_holds_only_its_saved_records() {
        // The saved zone: three records. Its rendered file also holds the SOA, the DKIM key
        // and the CalDAV/CardDAV SRV and TXT records the compiler adds; none of them is saved.
        let zone: DnsZoneRecord = serde_json::from_value(json!({
            "id": "z1", "accountId": "a1", "name": "alice.example", "serial": 7,
            "records": [
                { "id": "11111111-1111-4111-8111-111111111111", "name": "@", "type": "A", "content": "203.0.113.10", "ttl": 300 },
                { "id": "22222222-2222-4222-8222-222222222222", "name": "@", "type": "MX", "content": "mail.alice.example", "ttl": 300, "priority": 10 },
                { "id": "33333333-3333-4333-8333-333333333333", "name": "_sip._tcp", "type": "SRV", "content": "5 5060 sip.alice.example", "ttl": 300, "priority": 0 },
            ],
        }))
        .unwrap();
        let member = zone_member_json(&zone).unwrap();
        for generated in ["SOA", "_caldavs", "_carddavs", "_domainkey", "path=/"] {
            assert!(!member.contains(generated), "{generated}: {member}");
        }
        let restored = archived_zone_records("alice.example", &member).unwrap();
        assert_eq!(
            restored
                .iter()
                .map(|r| (r.id.as_str(), r.name.as_str(), r.zone.as_str()))
                .collect::<Vec<_>>(),
            [
                ("11111111-1111-4111-8111-111111111111", "@", "alice.example"),
                ("22222222-2222-4222-8222-222222222222", "@", "alice.example"),
                (
                    "33333333-3333-4333-8333-333333333333",
                    "_sip._tcp",
                    "alice.example"
                ),
            ]
        );

        // The account moved to another address after the archive was made.
        let mut now = crate::staging::tests::account().account;
        now.ipv4 = "192.0.2.7".to_owned();
        now.ipv6 = None;
        let then = ArchivedAddresses {
            ipv4: "203.0.113.10".to_owned(),
            ipv6: Some("2001:db8::10".to_owned()),
        };
        let mut records = restored;
        for (id, kind, content) in [
            ("4", xpanel_state::DnsRecordType::Aaaa, "2001:db8::10"),
            ("5", xpanel_state::DnsRecordType::A, "198.51.100.9"),
            (
                "6",
                xpanel_state::DnsRecordType::Txt,
                "v=spf1 a ip4:203.0.113.10 -all",
            ),
        ] {
            records.push(xpanel_state::DnsRecord {
                id: id.to_owned(),
                r#type: kind,
                content: content.to_owned(),
                ..records[0].clone()
            });
        }
        let contents = |then: &ArchivedAddresses| -> Vec<String> {
            (records_here(&records, then, &now).into_iter())
                .map(|r| r.content)
                .collect()
        };
        assert_eq!(
            contents(&then),
            [
                "192.0.2.7",
                "mail.alice.example",
                "5 5060 sip.alice.example",
                "198.51.100.9",
                "v=spf1 a ip4:192.0.2.7 -all"
            ]
        );
        // An archive made before the addresses were kept in it comes back as it is.
        assert_eq!(contents(&ArchivedAddresses::default())[0], "203.0.113.10");

        // A rendered zone file, or a record a zone save would refuse, is not a saved zone.
        for bad in [
            "$ORIGIN alice.example.\n@ 3600 IN SOA ns1. hostmaster. 1 3600 1800 1209600 3600\n",
            r#"[{"id":"11111111-1111-4111-8111-111111111111","name":"@","type":"A","content":"not-an-ip","ttl":300,"priority":null}]"#,
            r#"[{"id":"11111111-1111-4111-8111-111111111111","name":"@","type":"MX","content":"mail.alice.example","ttl":300,"priority":null}]"#,
        ] {
            let err = archived_zone_records("alice.example", bad).unwrap_err();
            assert_eq!(err.code, ErrorCode::Validation, "{bad}");
        }
    }

    const MAIL_LISTING: &str = "\
-rw------- 20003/20003       5 2026-12-16 02:00 ./mail/alice.example.test/info/cur/1.host:2,S
-rw------- 20003/20003       7 2026-12-16 02:00 ./mail/alice.example.test/info/.Sent/cur/2.host:2,S
-rw------- 20003/20003       3 2026-12-16 02:00 ./mail/alice.example.test/info/new/3.host
-rw------- 20003/20003       9 2026-12-16 02:00 ./mail/alice.example.test/info/dovecot.index
-rw------- 20003/20003       4 2026-12-16 02:00 ./mail/alice.example.test/old/cur/4.host
-rw------- 20003/20003       4 2026-12-16 02:00 ./mail/cur/5.host
";

    #[test]
    fn archived_messages_are_grouped_by_mailbox() {
        assert_eq!(
            archived_mailbox("mail/alice.example.test/info/.Sent/cur/2.host:2,S").as_deref(),
            Some("info@alice.example.test")
        );
        for not in [
            "mail/alice.example.test/info/dovecot.index",
            "mail/cur/5.host",
            "mail/../x/cur/1",
            "public_html/mail/a.test/b/cur/1",
            "mail/alice.example.test/info/cur/",
        ] {
            assert_eq!(archived_mailbox(not), None, "{not}");
        }
        let members = parse_verbose_listing(MAIL_LISTING);
        let mail = mail_component(&members, &["info@alice.example.test".to_owned()]);
        assert_eq!(mail["state"], json!("available"));
        assert_eq!(
            mail["mailboxes"],
            json!([
                { "address": "info@alice.example.test", "messages": 3, "bytes": 15, "current": "exists" },
                { "address": "old@alice.example.test", "messages": 1, "bytes": 4, "current": "missing" },
            ])
        );
    }

    #[test]
    fn mail_restore_plans_only_missing_messages_of_existing_mailboxes() {
        let (dir, acc) = temp_home();
        std::fs::create_dir_all(dir.join("mail/alice.example.test/info/cur")).unwrap();
        std::fs::write(
            dir.join("mail/alice.example.test/info/cur/1.host:2,S"),
            "hello",
        )
        .unwrap();
        let meta = std::fs::metadata(&dir).unwrap();
        let members = parse_verbose_listing(MAIL_LISTING);
        let current = ["info@alice.example.test".to_owned()];
        let plan = |boxes: &[&str], remaining| {
            let boxes: Vec<String> = boxes.iter().map(|b| (*b).to_owned()).collect();
            let now = seen(&dir, remaining);
            plan_mail(&acc, "a.tar.gz", &meta, &members, &boxes, &current, &now)
        };
        let p = plan(&["Info@alice.example.test"], None).unwrap();
        assert_eq!(
            p.rows,
            [
                (
                    "mail/alice.example.test/info/.Sent/cur/2.host:2,S".to_owned(),
                    7
                ),
                ("mail/alice.example.test/info/new/3.host".to_owned(), 3),
            ]
        );
        assert_eq!((p.messages, p.present, p.remaining), (3, 1, 0));
        assert!(p.fits);
        let e = plan(&["old@alice.example.test"], None).err().unwrap();
        assert_eq!(e.code, ErrorCode::PreconditionFailed);
        assert_eq!(e.detail["missing"], json!(["old@alice.example.test"]));
        assert!(
            !plan(&["info@alice.example.test"], Some(9)).unwrap().fits,
            "10 planned bytes do not fit 9 remaining bytes"
        );
        assert!(plan(&["info@alice.example.test"], Some(10)).unwrap().fits);
        assert_eq!(plan(&[], None).err().unwrap().code, ErrorCode::Validation);
    }

    fn home(entries: &[(&str, u64, &str)]) -> Vec<HomeEntry> {
        let raw: String = entries
            .iter()
            .map(|(kind, bytes, path)| format!("{kind}\t{bytes}\t1765850400.0000000000\t{path}\0"))
            .collect();
        parse_home_listing(&raw).unwrap()
    }

    #[test]
    fn home_restore_review_lists_each_change_and_keeps_mail() {
        let archived = vec![
            ("public_html/index.php".to_owned(), 120),
            ("public_html/new.txt".to_owned(), 4),
            ("mail/cur/1".to_owned(), 5),
        ];
        let current = home(&[
            ("d", 4096, "public_html"),
            ("f", 90, "public_html/index.php"),
            ("f", 7, "notes.txt"),
        ]);
        let review = |at, current: &[HomeEntry]| {
            home_difference("x.tar.gz", (1000, at), archived.clone(), current)
        };
        let view = review(1, &current).unwrap().page();
        assert_eq!(
            view["counts"],
            json!({ "add": 1, "replace": 1, "keep": 1, "preserve-mail": 1 })
        );
        let states: Vec<_> = view["rows"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| (r["path"].as_str().unwrap(), r["state"].as_str().unwrap()))
            .collect();
        assert_eq!(
            states,
            [
                ("mail/cur/1", "preserve-mail"),
                ("notes.txt", "keep"),
                ("public_html/index.php", "replace"),
                ("public_html/new.txt", "add"),
            ]
        );
        assert!(is_revision(view["revision"].as_str().unwrap()));
        let busy = home(&[
            ("d", 4096, "public_html"),
            ("f", 91, "public_html/index.php"),
            ("f", 7, "tmp/sess_1"),
        ]);
        let again = review(1, &busy).unwrap().page();
        assert_eq!(
            view["revision"], again["revision"],
            "a site that writes does not stop its restore"
        );
        let other = review(2, &busy).unwrap().page();
        assert_ne!(view["revision"], other["revision"]);

        // A file that came back counts as there, though another restore would write it again.
        assert_eq!(review(1, &current).unwrap().absent(), 1);
        let back = home(&[
            ("d", 4096, "public_html"),
            ("f", 120, "public_html/index.php"),
            ("f", 4, "public_html/new.txt"),
        ]);
        let back = review(1, &back).unwrap();
        assert_eq!((back.absent(), back.written().count()), (0, 2));

        // A symlink or a file where the archive has a folder is never written through.
        let planted = home(&[("l", 9, "public_html")]);
        assert_eq!(
            review(1, &planted).unwrap_err().code,
            ErrorCode::PreconditionFailed
        );
        let swapped = home(&[
            ("d", 4096, "public_html"),
            ("l", 11, "public_html/index.php"),
        ]);
        assert!(review(1, &swapped).is_err());
    }

    #[test]
    fn a_restored_file_the_site_wrote_since_reads_back() {
        let at = 1_765_850_400;
        let now = |changed: i64| HomeEntry {
            kind: 'f',
            bytes: 9,
            changed,
            path: String::new(),
        };
        let back = |bytes, now: Option<HomeEntry>| {
            reads_back("public_html/a", Some(bytes), now.as_ref(), at)
        };
        assert!(back(9, Some(now(at - 900))));
        assert!(back(5, Some(now(at + 1))));
        assert!(!back(5, Some(now(at - 900))));
        assert!(!back(5, None));
        assert!(reads_back("tmp/sess_1", Some(5), None, at));
    }

    #[test]
    fn home_listing_must_be_complete() {
        assert!(
            parse_home_listing("f\t1\t1.0\ta\0f\t2\t1.0\tb").is_err(),
            "cut off"
        );
        assert!(parse_home_listing("f\tx\t1.0\ta\0").is_err());
        // A home of any size is reviewed whole; only a page gets a part of its rows.
        let large: String = (0..=MAX_LISTED_FILES)
            .map(|i| format!("f\t1\t1.0\t{i}\0"))
            .collect();
        let rows = parse_home_listing(&large).unwrap();
        assert_eq!(rows.len(), MAX_LISTED_FILES + 1);
        let review = home_difference("x.tar.gz", (1000, 1), Vec::new(), &rows).unwrap();
        assert_eq!(review.rows.len(), MAX_LISTED_FILES + 1);
        let page = review.page();
        assert_eq!(page["rows"].as_array().unwrap().len(), MAX_LISTED_FILES);
        assert_eq!(page["counts"]["keep"], json!(MAX_LISTED_FILES + 1));
        assert_eq!(page["truncated"], json!(true));
        let few = home_difference("x.tar.gz", (1000, 1), Vec::new(), &rows[..2]).unwrap();
        assert_eq!(few.page()["truncated"], json!(false));
        assert_eq!(parse_home_listing("").unwrap(), vec![]);
        let names = home(&[("f", 1, "with\ttab"), ("f", 2, "with\nline")]);
        let paths: Vec<_> = names.iter().map(|e| e.path.as_str()).collect();
        assert_eq!(
            paths,
            ["with\ttab", "with\nline"].map(file_names::name),
            "tabs and newlines stay in names"
        );
    }

    #[tokio::test]
    async fn home_restore_requires_a_reviewed_revision() {
        let acc = crate::staging::tests::account();
        let exec = LinuxHostExecutor::default();
        let root = std::env::temp_dir();
        for revision in ["nothex", "", &"A".repeat(64)] {
            let err = restore_home(
                &exec,
                &root,
                &acc,
                Limit::Unlimited,
                "xpanel-backup-alice-20261216T020000Z.tar.gz",
                revision,
            )
            .await
            .unwrap_err();
            assert_eq!(err.code, ErrorCode::Validation, "{revision}");
            assert_eq!(err.detail.get("stateChanged"), Some(&json!(false)));
        }
    }

    #[test]
    fn a_whole_home_is_restored_only_where_it_fits() {
        assert!(home_room(1000, None, Some(1100)).is_ok());
        assert!(home_room(1000, Some(1000), None).is_ok());
        assert!(home_room(0, Some(0), Some(0)).is_ok());
        assert!(home_room(1000, Some(999), Some(5000)).is_err());
        assert!(home_room(1000, None, Some(1099)).is_err());
    }

    /// Reads and restores further names of a file with the host's own tar.
    #[tokio::test]
    async fn every_name_of_a_hard_linked_file_is_listed_and_restored_with_its_content() {
        let dir = crate::test_dir::TestDir::new("xpanel-restore-links");
        let home = dir.join("home");
        let cur = "mail/alice.example.test/info/cur";
        let sent = "mail/alice.example.test/info/.Sent/cur";
        for folder in [cur, sent, "public_html"] {
            std::fs::create_dir_all(home.join(folder)).unwrap();
        }
        let first = format!("{cur}/1.host:2,S");
        std::fs::write(home.join(&first), "message").unwrap();
        let names = [
            format!("{sent}/1.host:2,S"),
            "public_html/a link to b".to_owned(),
        ];
        for name in &names {
            std::fs::hard_link(home.join(&first), home.join(name)).unwrap();
        }
        let archive = dir.join("a.tar.gz");
        run_as_restore(
            &args(&[
                "/usr/bin/tar",
                "--create",
                "--gzip",
                "--sort=name",
                &format!("--file={}", archive.display()),
                &format!("--directory={}", home.display()),
                ".",
            ]),
            None,
        );
        let members = list_members(&LinuxHostExecutor::default(), &archive, "a.tar.gz")
            .await
            .unwrap();
        let listed: BTreeMap<String, u64> = home_files(&members).into_iter().collect();
        assert_eq!(listed.len(), 3);
        assert!(listed.values().all(|bytes| *bytes == 7), "{listed:?}");
        let mail = mail_component(&members, &[]);
        assert_eq!(mail["mailboxes"][0]["messages"], json!(2));

        let chain = Chain {
            path: archive.clone(),
            members,
            full: None,
        };
        let links = chain.links();
        assert_eq!(links.len(), 2);
        // The home has another file under the name that holds the content.
        let into = dir.join("into");
        let content = into.join(links.values().next().unwrap());
        std::fs::create_dir_all(content.parent().unwrap()).unwrap();
        std::fs::write(&content, "a newer text").unwrap();
        let wanted: Vec<String> = links.keys().map(|name| (*name).to_owned()).collect();
        for (moved, names) in tar_runs(wanted.iter().map(|m| (m, m)), &links, false) {
            let list = dir.join("list");
            let text: String = names.iter().map(|m| format!("{m}\0")).collect();
            std::fs::write(&list, text).unwrap();
            let (into, list) = (into.to_string_lossy(), list.to_string_lossy());
            let argv = extract_argv("-", &into, "a.tar.gz", true, &list, &moved);
            run_as_restore(&argv, Some(&archive));
        }
        for name in &wanted {
            assert_eq!(
                std::fs::read_to_string(into.join(name)).unwrap(),
                "message",
                "{name}"
            );
        }
        assert_eq!(std::fs::read_to_string(&content).unwrap(), "a newer text");
    }

    #[test]
    fn a_run_of_tar_writes_each_member_once() {
        let names = ["./a", "./b", "./c"].map(str::to_owned);
        let links = BTreeMap::from([("./b", "./a"), ("./c", "./a")]);
        let runs = |replace| tar_runs(names.iter().map(|m| (m, m)), &links, replace);
        let pair = |to: &str| vec![("./a".to_owned(), to.to_owned())];
        let one = vec!["./a".to_owned()];
        assert_eq!(
            runs(false),
            [
                (vec![], one.clone()),
                (pair("./b"), one.clone()),
                (pair("./c"), one)
            ]
        );
        let together = ["./b", "./c", "./a"].map(str::to_owned).to_vec();
        assert_eq!(runs(true), [(vec![], together)]);
    }

    #[test]
    fn archive_dates_come_from_the_archive_name() {
        assert_eq!(
            archive_created_at("xpanel-backup-alice-20261216T020304Z.tar.gz").as_deref(),
            Some("2026-12-16T02:03:04Z")
        );
        assert_eq!(
            archive_created_at("xpanel-backup-alice-20261216T020304Z-0123456789ab.tar.zst")
                .as_deref(),
            Some("2026-12-16T02:03:04Z")
        );
        assert_eq!(archive_created_at("notes.tar.gz"), None);
    }

    #[test]
    fn archives_with_escaping_members_are_refused() {
        for bad in ["../etc/passwd", "./a/../../b", "/etc/shadow"] {
            let members = vec![ArchiveMember {
                path: bad.to_owned(),
                bytes: 1,
                regular: true,
                link: None,
            }];
            assert!(assert_members_inside(&members).is_err(), "{bad}");
        }
        // An escaped name is judged by what it stands for.
        let listed = |name: &str| {
            parse_verbose_listing(&format!("-rw-r--r-- 1/1 1 2026-12-16 02:00 {name}\n"))
        };
        assert!(assert_members_inside(&listed("./a/\\056\\056/b")).is_err());
        assert!(assert_members_inside(&listed("./a\\\\b")).is_ok());
        assert!(assert_members_inside(&parse_verbose_listing(LISTING)).is_ok());
    }

    /// A real full and differential made by the host `tar` against one level file: the chain
    /// resolves the differential's unchanged files to the full, leaves out what was deleted
    /// since, and extracting the full's part then the differential rebuilds the home.
    #[tokio::test]
    async fn a_differential_restores_together_with_its_full() {
        let dir = crate::test_dir::TestDir::new("xpanel-chain");
        let home = dir.join("home");
        let archives = dir.join("root/alice");
        std::fs::create_dir_all(home.join("public_html/sub")).unwrap();
        std::fs::create_dir_all(&archives).unwrap();
        for (path, text) in [
            ("public_html/a.txt", "a"),
            ("public_html/b.txt", "b"),
            ("public_html/sub/c.txt", "c"),
            ("sp ace.txt", "x y"),
        ] {
            std::fs::write(home.join(path), text).unwrap();
        }
        let links = [("storage", "../sub"), ("odd -> name", "sub/c.txt")];
        for (name, target) in links {
            symlink(target, home.join("public_html").join(name)).unwrap();
        }
        let hard = home.join("public_html/sub/hard.txt");
        std::fs::hard_link(home.join("public_html/sub/c.txt"), hard).unwrap();
        // tar leaves a socket out, and still names it among the unchanged.
        let _socket = std::os::unix::net::UnixListener::bind(home.join("s")).unwrap();
        let tar = |argv: &[String]| {
            let status = std::process::Command::new("/usr/bin/tar")
                .args(argv)
                .status()
                .unwrap();
            assert!(status.success(), "{argv:?}");
        };
        let level = dir.join("level.snar");
        let full = "xpanel-backup-alice-20261213T020000Z-full.tar.gz";
        let diff = "xpanel-backup-alice-20261216T020000Z-diff-20261213T020000Z.tar.gz";
        let create = |file: &str, level: &Path| {
            vec![
                "--create".to_owned(),
                "--gzip".to_owned(),
                format!("--listed-incremental={}", level.display()),
                format!("--file={}", archives.join(file).display()),
                format!("--directory={}", home.display()),
                ".".to_owned(),
            ]
        };
        tar(&create(full, &level));
        let differential = dir.join("diff.snar");
        std::fs::copy(&level, &differential).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(1100));
        std::fs::write(home.join("public_html/b.txt"), "b2").unwrap();
        std::fs::remove_file(home.join("public_html/a.txt")).unwrap();
        std::fs::write(home.join("public_html/new.txt"), "new").unwrap();
        tar(&create(diff, &differential));

        let mut acc = crate::staging::tests::account();
        acc.account.uid = 20_003;
        let exec = LinuxHostExecutor::default();
        let chain = open_chain(&exec, &dir.join("root"), &acc, diff)
            .await
            .unwrap();
        let mut files = home_files(&chain.members);
        files.sort();
        assert_eq!(
            files,
            [
                ("public_html/b.txt".to_owned(), 2),
                ("public_html/new.txt".to_owned(), 3),
                ("public_html/sub/c.txt".to_owned(), 1),
                ("public_html/sub/hard.txt".to_owned(), 1),
                ("sp ace.txt".to_owned(), 3),
            ]
        );
        let from_full = &chain.full.as_ref().unwrap().members;
        assert_eq!(
            from_full.keys().map(String::as_str).collect::<Vec<_>>(),
            [
                "./public_html/odd -> name",
                "./public_html/storage",
                "./public_html/sub/c.txt",
                "./public_html/sub/hard.txt",
                "./sp ace.txt"
            ]
        );

        let restored = dir.join("restored");
        std::fs::create_dir_all(&restored).unwrap();
        let list = dir.join("members.list");
        std::fs::write(
            &list,
            from_full
                .values()
                .map(|m| format!("{m}\0"))
                .collect::<String>(),
        )
        .unwrap();
        let target = restored.to_string_lossy();
        tar(&extract_argv(
            &archives.join(full).to_string_lossy(),
            &target,
            full,
            false,
            &list.to_string_lossy(),
            &[],
        )[1..]);
        tar(&[
            "--extract".to_owned(),
            "--gzip".to_owned(),
            format!("--file={}", archives.join(diff).display()),
            format!("--directory={target}"),
        ]);
        let read = |p: &str| std::fs::read_to_string(restored.join(p)).ok();
        assert_eq!(read("public_html/b.txt").as_deref(), Some("b2"));
        assert_eq!(read("public_html/new.txt").as_deref(), Some("new"));
        assert_eq!(read("public_html/sub/c.txt").as_deref(), Some("c"));
        assert_eq!(read("sp ace.txt").as_deref(), Some("x y"));
        assert_eq!(read("public_html/sub/hard.txt").as_deref(), Some("c"));
        for (name, target) in links {
            let link = std::fs::read_link(restored.join("public_html").join(name));
            assert_eq!(link.ok(), Some(PathBuf::from(target)), "{name}");
        }
        assert_eq!(
            read("public_html/a.txt"),
            None,
            "deleted before the differential"
        );

        // Without its full, or with a damaged one, a differential is refused, not half restored,
        // and the refusal names the full.
        std::fs::write(archives.join(full), "damaged").unwrap();
        let refused = async || {
            open_chain(&exec, &dir.join("root"), &acc, diff)
                .await
                .err()
                .unwrap()
        };
        // Browsing gives the reason the list of archives gives.
        let browsed = async |file: &str| {
            let body = json!({ "file": file });
            let root = dir.join("root");
            let view = super::files(&exec, &root, &acc, Limit::Unlimited, "browse", &body).await;
            let archive = &view.unwrap()["archive"];
            assert_eq!(archive["integrity"], "rejected", "{file}");
            // The page names the full archive a differential needs.
            assert_eq!(
                archive["base"],
                if file == diff {
                    json!(full)
                } else {
                    json!(null)
                }
            );
            archive["reason"].clone()
        };
        let err = refused().await;
        assert_eq!(err.code, ErrorCode::PreconditionFailed);
        assert!(
            err.message.contains(full) && err.message.contains("damaged"),
            "{err}"
        );
        assert_eq!(browsed(diff).await, "full_damaged");
        assert_eq!(browsed(full).await, "archive_damaged");
        std::fs::remove_file(archives.join(full)).unwrap();
        assert_eq!(browsed(diff).await, "full_missing");
        let err = refused().await;
        assert_eq!(err.code, ErrorCode::PreconditionFailed);
        assert!(err.message.contains(full), "{err}");
        // The full itself, asked for by name, is said to be missing without its path here.
        let err = open_chain(&exec, &dir.join("root"), &acc, full)
            .await
            .err()
            .unwrap();
        assert_eq!(err.code, ErrorCode::NotFound);
        assert!(!err.message.contains("root/alice"), "{err}");
    }

    /// Folders renamed since the full: GNU tar names the old folder of each, and leaves the
    /// unchanged files directly in it to the full. Some names are Windows-1256, as old sites have.
    #[tokio::test]
    async fn a_differential_after_renamed_folders_restores_every_file() {
        let dir = crate::test_dir::TestDir::new("xpanel-chain-renamed");
        let home = dir.join("home");
        let archives = dir.join("root/alice");
        std::fs::create_dir_all(&archives).unwrap();
        let odd = "public_html/v1.0 [a*b]$^\\&,x";
        let picture = file_names::text(b"\xd5\xe6\xd1\xc9.jpg");
        let arabic = file_names::text(b"public_html/\xe3\xe1\xdd");
        let arabic_now = file_names::text(b"public_html/\xe3\xe1\xdd\xc7\xca");
        for (folder, file) in [
            ("public_html/old", "same.txt"),
            ("public_html/old/deep/er", "deep.txt"),
            ("public_html/one", "first.txt"),
            ("public_html/two", "second.txt"),
            ("public_html/inner", "صورة.txt"),
            ("public_html/into", "stays.txt"),
            // What macOS calls the icon of a folder, and line breaks.
            ("public_html/into", "Icon\r"),
            ("public_html/into", "a\n\nb"),
            ("public_html/into", "tail\n"),
            ("public_html/into", "z.txt"),
            ("public_html/into", &picture),
            ("public_html/old", &picture),
            (&arabic, "in it.txt"),
            (odd, "odd.txt"),
        ] {
            let folder_there = home.join(file_names::on_disk(folder));
            std::fs::create_dir_all(&folder_there).unwrap();
            let there = folder_there.join(file_names::on_disk(file));
            std::fs::write(there, format!("{folder}/{file}")).unwrap();
        }
        let old = home.join("public_html/old");
        symlink("deep/er", old.join("link")).unwrap();
        std::fs::hard_link(old.join("same.txt"), old.join("hard.txt")).unwrap();
        let tar = |argv: &[String]| {
            let status = std::process::Command::new("/usr/bin/tar")
                .args(argv)
                .status()
                .unwrap();
            assert!(status.success(), "{argv:?}");
        };
        let level = dir.join("level.snar");
        let full = "xpanel-backup-alice-20261213T020000Z-full.tar.gz";
        let diff = "xpanel-backup-alice-20261216T020000Z-diff-20261213T020000Z.tar.gz";
        let create = |file: &str| {
            tar(&[
                "--create".to_owned(),
                "--gzip".to_owned(),
                format!("--listed-incremental={}", level.display()),
                format!("--file={}", archives.join(file).display()),
                format!("--directory={}", home.display()),
                ".".to_owned(),
            ]);
        };
        create(full);
        std::thread::sleep(std::time::Duration::from_millis(1100));
        let odd_now = "public_html/v1.1 &\\1,[z]";
        for (from, to) in [
            ("public_html/old", "public_html/new"),
            ("public_html/one", "public_html/swap"),
            ("public_html/two", "public_html/one"),
            ("public_html/swap", "public_html/two"),
            ("public_html/inner", "public_html/into/inner"),
            (&arabic, &arabic_now),
            (odd, odd_now),
        ] {
            let there = |name| home.join(file_names::on_disk(name));
            std::fs::rename(there(from), there(to)).unwrap();
        }
        std::fs::write(home.join("public_html/new/later.txt"), "later").unwrap();
        // A read-only folder has to take its files before it gets its permissions back.
        let folders = [
            ("public_html", 0o755),
            ("public_html/new", 0o775),
            ("public_html/new/deep", 0o711),
            ("public_html/new/deep/er", 0o755),
            ("public_html/one", 0o555),
            ("public_html/two", 0o705),
            ("public_html/into", 0o755),
            ("public_html/into/inner", 0o751),
            (odd_now, 0o755),
        ];
        for (folder, mode) in folders {
            set_mode(&home.join(folder), mode);
        }
        create(diff);

        let mut acc = crate::staging::tests::account();
        acc.account.uid = 20_003;
        let exec = LinuxHostExecutor::default();
        let chain = open_chain(&exec, &dir.join("root"), &acc, diff)
            .await
            .unwrap();
        let expected: BTreeMap<String, String> = [
            ("public_html/new/same.txt", "public_html/old/same.txt"),
            ("public_html/new/hard.txt", "public_html/old/same.txt"),
            (
                "public_html/new/deep/er/deep.txt",
                "public_html/old/deep/er/deep.txt",
            ),
            ("public_html/new/later.txt", "later"),
            ("public_html/two/first.txt", "public_html/one/first.txt"),
            ("public_html/one/second.txt", "public_html/two/second.txt"),
            (
                "public_html/into/inner/صورة.txt",
                "public_html/inner/صورة.txt",
            ),
            ("public_html/into/stays.txt", "public_html/into/stays.txt"),
        ]
        .into_iter()
        .map(|(path, text)| (path.to_owned(), text.to_owned()))
        .chain(
            ["Icon\r", "a\n\nb", "tail\n", "z.txt", &picture].map(|name| {
                let path = format!("public_html/into/{name}");
                (file_names::name(&path), path)
            }),
        )
        .chain([
            (format!("{odd_now}/odd.txt"), format!("{odd}/odd.txt")),
            (
                format!("{arabic_now}/in it.txt"),
                format!("{arabic}/in it.txt"),
            ),
            (
                format!("public_html/new/{picture}"),
                format!("public_html/old/{picture}"),
            ),
        ])
        .collect();
        let listed: BTreeMap<String, u64> = home_files(&chain.members).into_iter().collect();
        let sizes = expected
            .iter()
            .map(|(path, text)| (path.clone(), text.len() as u64))
            .collect();
        assert_eq!(listed, sizes);

        let restored = dir.join("restored");
        std::fs::create_dir_all(&restored).unwrap();
        let target = restored.to_string_lossy();
        let list = dir.join("members.list");
        let extract = |archive: &str, keep: bool, (moved, names): &TarRun| {
            if names.is_empty() {
                return;
            }
            let named = names.join("\0") + "\0";
            std::fs::write(&list, file_names::on_disk(&named).as_os_str().as_bytes()).unwrap();
            let archive = archives.join(archive);
            let list = list.to_string_lossy();
            let argv = extract_argv("-", &target, full, keep, &list, moved);
            run_as_restore(&argv, Some(&archive));
        };
        // This folder is there already, read-only.
        let shut = "public_html/one".to_owned();
        std::fs::create_dir_all(restored.join(&shut)).unwrap();
        std::fs::write(restored.join(&shut).join("second.txt"), "now").unwrap();
        set_mode(&restored.join(&shut), 0o555);
        let folders_there = [&shut, &"public_html/gone".to_owned()];
        let opened = open_folders(&exec, &target, (&open_folders_argv(), None), &folders_there)
            .await
            .unwrap();
        assert!(opened.iter().eq([&shut]), "{opened:?}");
        let from_full = &chain.full.as_ref().unwrap().members;
        for run in tar_runs(from_full.iter(), &chain.links(), true) {
            extract(full, false, &run);
        }
        let (_, own): (Vec<String>, Vec<String>) = listed
            .keys()
            .map(|path| format!("./{path}"))
            .partition(|path| from_full.contains_key(path));
        let named = parent_folders(&chain.members, from_full.keys().chain(&own));
        extract(diff, false, &(Vec::new(), own));
        extract(diff, false, &(Vec::new(), named.into_iter().collect()));
        for (folder, mode) in folders {
            assert_eq!(mode_of(&restored.join(folder)), mode, "{folder}");
        }
        for (path, text) in &expected {
            assert_eq!(
                std::fs::read_to_string(restored.join(file_names::on_disk(path)))
                    .ok()
                    .as_ref(),
                Some(text),
                "{path}"
            );
        }
        let new = restored.join("public_html/new");
        let inode = |file: &str| {
            use std::os::unix::fs::MetadataExt;
            std::fs::metadata(new.join(file)).unwrap().ino()
        };
        assert_eq!(inode("same.txt"), inode("hard.txt"), "still one file");
        assert_eq!(
            std::fs::read_link(new.join("link")).unwrap(),
            Path::new("deep/er")
        );
        for gone in ["old", "swap", "inner"] {
            assert!(!restored.join("public_html").join(gone).exists(), "{gone}");
        }
        for home in [&home, &restored] {
            set_mode(&home.join("public_html/one"), 0o755);
        }
    }

    /// One of ten thousand names in Windows-1256 stops no restore and reads back as itself.
    #[tokio::test]
    async fn the_commands_of_a_restore_see_the_bytes_of_a_name() {
        let dir = crate::test_dir::TestDir::new("xpanel-old-names");
        let home = dir.join("home");
        let name = file_names::text(b"\xd5\xe6\xd1\xc9.jpg");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::write(home.join(file_names::on_disk(&name)), "picture").unwrap();
        let exec = LinuxHostExecutor::default();
        let home_s = home.to_str().unwrap();
        let there = stat_as(home_s, (stat_argv(), None), std::slice::from_ref(&name)).await;
        assert_eq!(there.unwrap(), BTreeMap::from([(name.clone(), (true, 7))]));
        let listed = exec
            .for_file_names()
            .run_command(&read_home_argv(home_s))
            .await
            .unwrap();
        let entries = parse_home_listing(&listed.stdout).unwrap();
        assert!(entries.iter().map(|e| &e.path).eq([&name]));

        let archive = dir.join("a.tar.gz");
        run_as_restore(
            &[
                "/usr/bin/tar".to_owned(),
                "--create".to_owned(),
                "--gzip".to_owned(),
                format!("--file={}", archive.display()),
                format!("--directory={home_s}"),
                ".".to_owned(),
            ],
            None,
        );
        let members = list_members(&exec, &archive, "a.tar.gz").await.unwrap();
        assert_eq!(home_files(&members), [(name.clone(), 7)]);

        // The list tar reads, and the expression that gives a member its new name.
        let (list, to) = (dir.join("list"), dir.join("to"));
        std::fs::create_dir(&to).unwrap();
        let ids = (nix::unistd::getuid(), nix::unistd::getgid());
        let owner = nix::unistd::User::from_uid(ids.0).unwrap().unwrap().name;
        let group = nix::unistd::Group::from_gid(ids.1).unwrap().unwrap().name;
        let list_s = list.to_str().unwrap();
        let moved = [(format!("./{name}"), format!("./new {name}"))];
        let argv = extract_argv("-", to.to_str().unwrap(), "a.tar.gz", false, list_s, &moved);
        let args = format!("{list_s}.args");
        let (argv, given) = from_file(&argv, &args);
        assert!(argv.iter().all(|a| *a == file_names::shown(a)), "{argv:?}");
        for (path, content) in [(list_s, &format!("./{name}\0")), (&*args, &given)] {
            exec.for_file_names()
                .write_file(path, content, 0o640, &owner, &group)
                .await
                .unwrap();
        }
        let reader = crate::backups::archive_reader(&archive);
        exec.run_pipeline(&reader, None, &argv, None, exec.timeout)
            .await
            .unwrap();
        let new = to.join(file_names::on_disk(&format!("new {name}")));
        assert_eq!(std::fs::read_to_string(new).unwrap(), "picture");
    }

    /// What a review and a restore do with a name of old bytes hangs on finding it in the home.
    #[tokio::test]
    async fn what_is_in_the_home_is_found_under_a_name_of_any_bytes() {
        let dir = crate::test_dir::TestDir::new("xpanel-old-names-there");
        let home = dir.join("home");
        let home_s = home.to_str().unwrap();
        let folder = file_names::text(b"\xe3\xe1\xdd");
        let [grown, new, breaks, link, gone] = [
            &b"\xd5\xe6\xd1\xc9.jpg"[..],
            b"\xd5\xe6\xd1\xca.jpg",
            b"a\n\xd5\tb",
            b"\xe6",
            b"\xd5",
        ]
        .map(|name| format!("{folder}/{}", file_names::text(name)));
        let at = |name: &str| home.join(file_names::on_disk(name));
        std::fs::create_dir_all(at(&folder)).unwrap();
        for (name, text) in [(&grown, "longer picture"), (&new, "new"), (&breaks, "x")] {
            std::fs::write(at(name), text).unwrap();
        }
        let archive = dir.join("a.tar.gz");
        run_as_restore(
            &[
                "/usr/bin/tar".to_owned(),
                "--create".to_owned(),
                "--gzip".to_owned(),
                format!("--file={}", archive.display()),
                format!("--directory={home_s}"),
                ".".to_owned(),
            ],
            None,
        );
        std::fs::write(at(&grown), "short").unwrap();
        std::fs::remove_file(at(&new)).unwrap();
        symlink("/etc/passwd", at(&link)).unwrap();
        set_mode(&at(&folder), 0o555);

        // The names differ in one byte only, and the link is not followed.
        let asked = [&grown, &new, &breaks, &link, &gone, &folder].map(Clone::clone);
        let there = stat_as(home_s, (stat_argv(), None), &asked).await.unwrap();
        let size = std::fs::metadata(at(&folder)).unwrap().len();
        assert_eq!(
            there,
            BTreeMap::from([
                (grown, (true, 5)),
                (breaks, (true, 1)),
                (link, (false, 11)),
                (folder.clone(), (false, size)),
            ])
        );
        // A merge adds nine bytes to one file and three in a new one.
        let exec = LinuxHostExecutor::default();
        let added = merged_bytes(&exec, &archive, "a.tar.gz", home_s, None).await;
        assert_eq!(added.unwrap(), 12);
        // A read-only folder that is there is opened for the files that go into it.
        let names = exec.for_file_names();
        let opened = open_folders(&names, home_s, (&open_folders_argv(), None), &[&folder]).await;
        assert_eq!(opened.unwrap(), BTreeSet::from([folder.clone()]));
        assert_eq!(mode_of(&at(&folder)), 0o755);
    }

    #[test]
    fn directory_records_are_split_from_the_member_lines() {
        let listing = "\
drwxr-x--- 20003/20003       26 2026-12-16 02:00 ./
D public_html
N sp ace.txt

drwxr-x--- 20003/20003       0 2026-12-16 02:00 ./empty/

-rw-r--r-- 20003/20003       3 2026-12-16 02:00 ./public_html/b.txt
drwxr-x--- 0/20003           0 2026-12-16 02:00 .xpanel-backup-data/
-rw-r----- 0/20003        4096 2026-12-16 02:00 .xpanel-backup-data/databases/mariadb/alice_wp.sql
";
        let Dumpdirs {
            members, unchanged, ..
        } = split_dumpdirs(listing).unwrap();
        assert_eq!(
            unchanged.into_iter().collect::<Vec<_>>(),
            [("./sp ace.txt".to_owned(), "./sp ace.txt".to_owned())]
        );
        let parsed = parse_verbose_listing(&members);
        assert_eq!(parsed.len(), 5);
        assert_eq!(home_files(&parsed), [("public_html/b.txt".to_owned(), 3)]);
        assert_eq!(archived_databases(&parsed).len(), 1);
        for bad in [
            "N ../x",
            "N a/b",
            "N ..",
            "N a\nR ../x\nT ./b",
            "N a\nR ./b\nT /etc",
            "N a\nX ./b/../..",
        ] {
            let listing = format!("drwxr-x--- 1/1 0 2026-12-16 02:00 ./\n{bad}\n\n");
            assert!(split_dumpdirs(&listing).is_err(), "{bad}");
        }
        // A name with line breaks, at the end of the listing too.
        let last = "drwxr-x--- 1/1 9 2026-12-16 02:00 ./\nN a\n\nb\nN tail\n\n\n";
        let names = split_dumpdirs(last).unwrap().unchanged;
        assert!(
            names
                .into_keys()
                .eq(["./a\n\nb", "./tail\n"].map(file_names::name))
        );
    }

    /// Builds real archives with the host `tar` and reads them through the agent's listing.
    #[tokio::test]
    async fn real_archive_listing_refuses_dot_dot_and_absolute_members() {
        let dir = crate::test_dir::TestDir::new("xpanel-restore");
        std::fs::create_dir_all(dir.join("home/public_html")).unwrap();
        std::fs::write(dir.join("home/public_html/index.php"), "<?php").unwrap();
        // tar prints these names with escapes; they are the names of ordinary files.
        std::fs::write(dir.join("home/public_html/صورة.jpg"), "jpg").unwrap();
        std::fs::write(dir.join("home/public_html/a\\b"), "b").unwrap();
        let named = vec![
            ("public_html/a\\b".to_owned(), 1),
            ("public_html/index.php".to_owned(), 5),
            ("public_html/صورة.jpg".to_owned(), 3),
        ];
        let sorted = |members: &[ArchiveMember]| {
            let mut files = home_files(members);
            files.sort();
            files
        };
        std::fs::write(dir.join("outside.txt"), "x").unwrap();
        let exec = LinuxHostExecutor::default();
        let tar = |argv: &[&str]| {
            let status = std::process::Command::new("/usr/bin/tar")
                .args(argv)
                .status()
                .unwrap();
            assert!(status.success());
        };
        let good = dir.join("good.tar.gz");
        tar(&[
            "--create",
            "--gzip",
            &format!("--file={}", good.display()),
            &format!("--directory={}", dir.join("home").display()),
            ".",
        ]);
        let members = list_members(&exec, &good, "good.tar.gz").await.unwrap();
        assert_eq!(sorted(&members), named);
        // An uncompressed archive reads the same.
        let plain = dir.join("plain.tar");
        tar(&[
            "--create",
            &format!("--file={}", plain.display()),
            &format!("--directory={}", dir.join("home").display()),
            ".",
        ]);
        let members = list_members(&exec, &plain, "plain.tar").await.unwrap();
        assert_eq!(sorted(&members), named);

        // The list of a large account is longer than what other commands may answer with.
        let long = "n".repeat(200);
        std::fs::write(dir.join("home").join(&long), "x").unwrap();
        std::fs::write(dir.join("names"), format!("{long}\n").repeat(12_000)).unwrap();
        let large = dir.join("large.tar.gz");
        tar(&[
            "--create",
            "--gzip",
            &format!("--file={}", large.display()),
            &format!("--directory={}", dir.join("home").display()),
            &format!("--files-from={}", dir.join("names").display()),
        ]);
        let members = list_members(&exec, &large, "large.tar.gz").await.unwrap();
        assert_eq!(members.len(), 12_000);

        let dotdot = dir.join("dotdot.tar.gz");
        tar(&[
            "--create",
            "--gzip",
            "--absolute-names",
            &format!("--file={}", dotdot.display()),
            &format!("--directory={}", dir.join("home").display()),
            "../outside.txt",
        ]);
        let err = list_members(&exec, &dotdot, "dotdot.tar.gz")
            .await
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::Validation);

        let absolute = dir.join("absolute.tar.gz");
        tar(&[
            "--create",
            "--gzip",
            "--absolute-names",
            &format!("--file={}", absolute.display()),
            &dir.join("outside.txt").to_string_lossy(),
        ]);
        let err = list_members(&exec, &absolute, "absolute.tar.gz")
            .await
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::Validation);
    }

    #[test]
    fn copy_destination_is_inside_the_home() {
        assert_eq!(
            copy_dir("xpanel-backup-alice-20261216T020000Z.tar.gz"),
            "xpanel-restored/xpanel-backup-alice-20261216T020000Z"
        );
    }
}
