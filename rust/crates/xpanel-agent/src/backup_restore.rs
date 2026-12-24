//! What an account archive holds beyond the home files: database dumps staged by root under
//! `.xpanel-backup-data/`, and the partial restores that read them back. Component restore loads
//! selected databases; file restore extracts selected home files as the account user, either in
//! place or under `xpanel-restored/<archive>/`.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use xpanel_core::{ErrorCode, Limit, Result};

use crate::backups::{
    ArchiveLink, MAX_BACKUP_BYTES, MAX_LOCAL_COPY_BYTES, archive_link,
    assert_backup_account_target, bounded_writer, is_valid_account_backup_name, local_unavailable,
    sha256_file_hex, tar_compression_flag,
};
use crate::crypto_util::sha256_hex;
use crate::error::{xpanel_err, xpanel_err_detail};
use crate::executor::{HostAction, LinuxHostExecutor, MAX_FILE_LISTING_BYTES};
use crate::job_progress;
use crate::peer_auth::open_nofollow_readonly;
use crate::ports::{AccountRecord, DatabaseRecord, DnsZoneRecord, ServiceUserRecord};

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
    pub regular: bool,
}

/// Reads `tar --list --verbose --numeric-owner` output: mode, owner, size, date, time, name.
pub fn parse_verbose_listing(listing: &str) -> Vec<ArchiveMember> {
    let mut out = Vec::new();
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
        let regular = fields[0].starts_with('-');
        out.push(ArchiveMember {
            path: crate::cpanel_import::tar_unquote(name)
                .to_string_lossy()
                .into_owned(),
            bytes: fields[2].parse().unwrap_or(0),
            regular,
        });
    }
    out
}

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
        && !name.starts_with('-')
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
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

/// `mariadb-dump` with the admin defaults file (`base`), writing the dump file itself.
pub(crate) fn mariadb_dump_argv(mut base: Vec<String>, name: &str, file: &str) -> Vec<String> {
    base.extend(
        [
            "--single-transaction",
            "--routines",
            "--triggers",
            "--events",
            "--hex-blob",
        ]
        .map(str::to_owned),
    );
    base.push(format!("--result-file={file}"));
    base.extend(["--".to_owned(), name.to_owned()]);
    base
}

/// `pg_dump` (run as `postgres`) piped into `dd`, which root runs to write the root-owned file.
/// `postgres` is a system user, not an account, so it is named in the argv rather than through
/// the account run-as path, which accepts account names only.
pub(crate) fn postgres_dump_argv(name: &str, file: &str) -> (Vec<String>, Vec<String>) {
    (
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
        ]),
        vec![
            "/usr/bin/dd".to_owned(),
            format!("of={file}"),
            "status=none".to_owned(),
        ],
    )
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
                let dump = crate::mariadb_ops::admin_args(crate::mariadb_ops::client_bin(&[
                    "/usr/bin/mariadb-dump",
                    "/usr/bin/mysqldump",
                ])?);
                job_progress::watch_size(
                    &file,
                    None,
                    exec(
                        executor,
                        writer(mariadb_dump_argv(dump, name, &file_s))?,
                        None,
                    ),
                )
                .await?;
            } else {
                let (reader, sink) = postgres_dump_argv(name, &file_s);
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
    let meta = open_nofollow_readonly(&path)?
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
/// read from the full. Files the full has but the differential does not name were deleted
/// before the differential was made, so they are not part of it.
pub(crate) struct Chain {
    pub path: PathBuf,
    /// The archive's own members, then the unchanged files of its full.
    pub members: Vec<ArchiveMember>,
    pub full: Option<ChainFull>,
}

pub(crate) struct ChainFull {
    pub path: PathBuf,
    /// The member names read from the full.
    pub members: std::collections::BTreeSet<String>,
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
        let members = list_members(executor, &path, file).await?;
        return Ok(Chain {
            path,
            members,
            full: None,
        });
    };
    let full_path = archive_path(root, account, &base).map_err(|_| {
        xpanel_err(
            ErrorCode::PreconditionFailed,
            format!(
                "the full archive {base} this differential restores over is not on this server"
            ),
        )
    })?;
    let res = executor
        .for_file_listing()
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
        return Err(xpanel_err(
            ErrorCode::PreconditionFailed,
            "the backup archive could not be read",
        ));
    }
    let (listing, unchanged) = split_dumpdirs(&res.stdout)?;
    let mut members = parse_verbose_listing(&listing);
    assert_members_inside(&members)?;
    let taken: std::collections::BTreeSet<String> = list_members(executor, &full_path, &base)
        .await?
        .into_iter()
        .filter(|m| unchanged.contains(&m.path))
        .inspect(|m| members.push(m.clone()))
        .map(|m| m.path)
        .collect();
    Ok(Chain {
        path,
        members,
        full: Some(ChainFull {
            path: full_path,
            members: taken,
        }),
    })
}

/// Splits `tar --list --incremental -vv` output into the member lines and the paths its
/// directory records name as unchanged. A record follows its directory's line, one
/// `<N|Y|D> <name>` per entry, and ends with an empty line.
pub(crate) fn split_dumpdirs(
    listing: &str,
) -> Result<(String, std::collections::BTreeSet<String>)> {
    let mut members = String::new();
    let mut unchanged = std::collections::BTreeSet::new();
    // The directory whose record may follow, and whether its record is being read.
    let mut dir: Option<String> = None;
    let mut in_record = false;
    for line in listing.lines() {
        let opens = dir.is_some()
            && (line.is_empty() || ["N ", "Y ", "D "].iter().any(|f| line.starts_with(f)));
        if in_record || opens {
            if line.is_empty() {
                in_record = false;
                dir = None;
                continue;
            }
            in_record = true;
            let (flag, name) = line.split_at_checked(2).unwrap_or(("", ""));
            if name.is_empty() || name == "." || name == ".." || name.contains('/') {
                return Err(xpanel_err(
                    ErrorCode::Validation,
                    "the archive contains a path outside the account home",
                ));
            }
            if flag == "N " {
                unchanged.insert(format!("{}{name}", dir.as_deref().unwrap_or("./")));
            }
            continue;
        }
        dir = parse_verbose_listing(line)
            .pop()
            .filter(|m| line.starts_with('d') && m.path.ends_with('/'))
            .map(|m| m.path);
        members.push_str(line);
        members.push('\n');
    }
    Ok((members, unchanged))
}

/// Refuses the whole archive when any member name is absolute or climbs with `..`.
fn assert_members_inside(members: &[ArchiveMember]) -> Result<()> {
    for m in members {
        let name = m.path.split(" -> ").next().unwrap_or("");
        if name.starts_with('/') || name.split('/').any(|seg| seg == "..") {
            return Err(xpanel_err(
                ErrorCode::Validation,
                "the archive contains a path outside the account home",
            ));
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
    let mut boxes = std::collections::BTreeMap::<String, (u64, u64)>::new();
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
    present: std::collections::BTreeMap<String, (bool, u64)>,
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

/// `stat` run as the account over the home paths it reads on stdin, never following a final
/// symlink: a folder the account controls never makes root look elsewhere.
fn stat_argv() -> Vec<String> {
    [
        "/usr/bin/xargs",
        "-0",
        "-r",
        "/usr/bin/stat",
        "--printf=%f\\t%s\\t%n\\0",
        "--",
    ]
    .iter()
    .map(|s| (*s).to_owned())
    .collect()
}

/// `mode\tsize\t<home>/<path>\0` records, keyed by the path relative to the home.
fn parse_stat_listing(home: &str, out: &str) -> std::collections::BTreeMap<String, (bool, u64)> {
    out.split_terminator('\0')
        .filter_map(|record| {
            let mut parts = record.splitn(3, '\t');
            let mode = u32::from_str_radix(parts.next()?, 16).ok()?;
            let bytes = parts.next()?.parse().ok()?;
            let path = parts.next()?.strip_prefix(home)?.strip_prefix('/')?;
            Some((path.to_owned(), (mode & 0o170_000 == 0o100_000, bytes)))
        })
        .collect()
}

/// Which of `paths` (relative to the home) exist for the account; a path missing or hidden from
/// the account is absent.
async fn stat_as_account(
    account: &AccountRecord,
    paths: &[String],
) -> Result<std::collections::BTreeMap<String, (bool, u64)>> {
    if paths.is_empty() {
        return Ok(Default::default());
    }
    let home = &account.account.home;
    let input: Vec<u8> = paths
        .iter()
        .flat_map(|p| format!("{home}/{p}\0").into_bytes())
        .collect();
    let lister = LinuxHostExecutor::default().for_file_listing();
    let res = lister
        .run_command_input(&stat_argv(), Some(&account.account.username), Some(&input))
        .await?;
    // xargs answers 123 when stat missed a path; anything else means the check did not run.
    if !(res.ok || res.code == 123) || res.stdout.len() >= MAX_FILE_LISTING_BYTES {
        return Err(xpanel_err(
            ErrorCode::PreconditionFailed,
            "the home could not be checked as the account",
        ));
    }
    Ok(parse_stat_listing(home, &res.stdout))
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
}

fn expect_archive(body: &Value, path: &Path) -> Result<()> {
    if sha256_file_hex(path)? != body_str(body, "expectedArchiveSha256")? {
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
            let dbs: Vec<Value> = archived_databases(&members)
                .into_iter()
                .map(|(engine, name, bytes)| {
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
                    "sha256": sha256_file_hex(&path)?,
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
            expect_archive(body, &path)?;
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
            let archived = archived_databases(&members);
            let mut restored = Vec::new();
            job_progress::phase("databases");
            for (index, name) in wanted.iter().enumerate() {
                // A stop is taken between databases; each one loads whole or not at all.
                if job_progress::cancel_requested() {
                    break;
                }
                job_progress::units(index as u64, Some(wanted.len() as u64), "databases");
                job_progress::item(Some(name));
                let Some((engine, _, _)) = archived.iter().find(|(_, n, _)| n == name) else {
                    return Err(xpanel_err(
                        ErrorCode::NotFound,
                        format!("the archive holds no dump of {name}"),
                    ));
                };
                let reader = vec![
                    "/usr/bin/tar".to_owned(),
                    "--extract".to_owned(),
                    "--to-stdout".to_owned(),
                    tar_compression_flag(file).to_owned(),
                    format!("--file={}", path.display()),
                    "--".to_owned(),
                    dump_member(engine, name),
                ];
                if engine == "postgresql" {
                    crate::postgres::load_into_database(
                        executor, account, databases, name, &reader,
                    )
                    .await?;
                } else {
                    crate::mariadb_ops::load_into_database(
                        executor, account, databases, name, &reader, None,
                    )
                    .await?;
                }
                restored.push(name.clone());
            }
            job_progress::units(
                restored.len() as u64,
                Some(wanted.len() as u64),
                "databases",
            );
            job_progress::item(None);
            let skipped: Vec<&String> = wanted.iter().filter(|n| !restored.contains(n)).collect();
            Ok(
                json!({ "file": file, "restored": { "databases": restored }, "skipped": { "databases": skipped } }),
            )
        }
        "zones" => {
            expect_archive(body, &path)?;
            let wanted = body_list(body, "zones")?;
            if wanted.is_empty() || wanted.len() > MAX_LISTED_MAILBOXES {
                return Err(xpanel_err(
                    ErrorCode::Validation,
                    "choose the zones to restore",
                ));
            }
            let members = list_members(executor, &path, file).await?;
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
                if !res.ok {
                    return Err(xpanel_err(
                        ErrorCode::PreconditionFailed,
                        format!("the archived zone {zone} could not be read"),
                    ));
                }
                let records = archived_zone_records(zone, &res.stdout)?;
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
    let mut chosen = std::collections::BTreeMap::new();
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
    after: &std::collections::BTreeMap<String, (bool, u64)>,
    plan: &FilePlan,
) -> (Vec<Value>, Value, bool) {
    let mut counts = std::collections::BTreeMap::from([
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
                let reason = if e.code == ErrorCode::Validation {
                    "unsafe"
                } else {
                    "file"
                };
                return Ok(json!({
                    "archive": { "file": file, "integrity": "rejected", "reason": reason, "bytes": null, "sha256": null },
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
            "archive": { "file": file, "integrity": "verified", "reason": null, "bytes": bytes, "sha256": sha256_file_hex(&path)? },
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
    if let Err(e) = extract_chain(executor, account, &chain, file, dest, &members).await {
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
/// untouched.
fn extract_argv(
    staged: &str,
    target: &str,
    file: &str,
    keep_existing: bool,
    list: &str,
) -> Vec<String> {
    let mut argv = vec![
        "/usr/bin/tar".to_owned(),
        "--extract".to_owned(),
        tar_compression_flag(file).to_owned(),
        format!("--file={staged}"),
        format!("--directory={target}"),
        "--no-same-owner".to_owned(),
    ];
    // GNU tar refuses `--no-overwrite-dir` beside `--skip-old-files`; skipping already keeps
    // an existing directory's metadata.
    argv.push(
        if keep_existing {
            "--skip-old-files"
        } else {
            "--no-overwrite-dir"
        }
        .to_owned(),
    );
    argv.extend([
        "--null".to_owned(),
        "--verbatim-files-from".to_owned(),
        format!("--files-from={list}"),
    ]);
    argv
}

/// Extracts `members` of a chain, each from the archive that holds it: the full's unchanged
/// files first, then the archive's own.
async fn extract_chain(
    executor: &LinuxHostExecutor,
    account: &AccountRecord,
    chain: &Chain,
    file: &str,
    dest: Destination,
    members: &[String],
) -> Result<()> {
    let (from_full, own): (Vec<String>, Vec<String>) = members
        .iter()
        .cloned()
        .partition(|m| chain.full.as_ref().is_some_and(|f| f.members.contains(m)));
    if let Some(full) = &chain.full
        && !from_full.is_empty()
    {
        extract_as_account(executor, account, &full.path, file, dest, &from_full).await?;
    }
    if !own.is_empty() {
        extract_as_account(executor, account, &chain.path, file, dest, &own).await?;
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
    members: &[String],
) -> Result<()> {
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
        // The member list is root-owned and readable by the account.
        executor
            .run_action(&HostAction::WriteFile {
                path: list.clone(),
                content: members.iter().map(|m| format!("{m}\0")).collect(),
                mode: 0o640,
                owner: "root".to_owned(),
                group: user.to_owned(),
            })
            .await?;
        let executor = executor.for_account_data();
        executor
            .run_pipeline(
                &crate::backups::archive_reader(archive),
                None,
                &extract_argv("-", &target, file, dest != Destination::Replace, &list),
                Some(user),
                executor.timeout,
            )
            .await
    }
    .await;
    let _ = executor
        .run_action(&HostAction::RemovePath { path: list })
        .await;
    res
}

// --- Full home restore ---------------------------------------------------------------------------

/// One entry of the home as the account sees it: `find -printf '%y\t%s\t%T@\t%P\0'`.
#[derive(Debug, Clone, PartialEq, Eq)]
struct HomeEntry {
    kind: char,
    bytes: u64,
    mtime: String,
    path: String,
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
        let (Some(kind), Some(bytes), Some(mtime), Some(path)) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            return Err(invalid());
        };
        entries.push(HomeEntry {
            kind: kind.chars().next().ok_or_else(invalid)?,
            bytes: bytes.parse().map_err(|_| invalid())?,
            mtime: mtime.to_owned(),
            path: path.to_owned(),
        });
    }
    entries.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(entries)
}

/// The home read as the account, so a planted symlink never makes root list elsewhere. Mail,
/// its settings and in-progress backup archives are left out: a home restore keeps them.
async fn read_home(
    executor: &LinuxHostExecutor,
    account: &AccountRecord,
) -> Result<Vec<HomeEntry>> {
    let home = &account.account.home;
    let argv: Vec<String> = [
        "/usr/bin/find",
        home,
        "-mindepth",
        "1",
        "(",
        "-path",
        &format!("{home}/mail"),
        "-o",
        "-path",
        &format!("{home}/etc"),
        "-o",
        "-path",
        &format!("{home}/.xpanel-backup-*"),
        "-o",
        "-path",
        &xpanel_os::web::account_probe_target(home),
        ")",
        "-prune",
        "-o",
        "-printf",
        "%y\\t%s\\t%T@\\t%P\\0",
    ]
    .iter()
    .map(|s| (*s).to_owned())
    .collect();
    let executor = executor.for_file_listing();
    let res = executor
        .run_command_as(&argv, Some(&account.account.username))
        .await?;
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

/// Compares the archive's home files with the home. A file in both is `replace` (the archive copy
/// is written over it); contents are not compared, so nothing is reported as unchanged.
fn home_difference(
    file: &str,
    archive_meta: (u64, i64),
    archived: &[(String, u64)],
    current: &[HomeEntry],
) -> Result<Value> {
    let now: std::collections::BTreeMap<&str, &HomeEntry> =
        current.iter().map(|e| (e.path.as_str(), e)).collect();
    let stored: std::collections::BTreeMap<&str, u64> =
        archived.iter().map(|(p, b)| (p.as_str(), *b)).collect();
    let mut paths: std::collections::BTreeSet<&str> = stored.keys().copied().collect();
    paths.extend(
        current
            .iter()
            .filter(|e| e.kind != 'd')
            .map(|e| e.path.as_str()),
    );
    let mut counts = std::collections::BTreeMap::from([
        ("add", 0u64),
        ("replace", 0),
        ("keep", 0),
        ("preserve-mail", 0),
    ]);
    let mut rows = Vec::with_capacity(paths.len());
    for path in paths {
        let archive_bytes = stored.get(path).copied();
        let present = now.get(path).copied();
        if archive_bytes.is_some() && !mail_path(path) {
            let parts: Vec<&str> = path.split('/').collect();
            for i in 1..parts.len() {
                if now
                    .get(parts[..i].join("/").as_str())
                    .is_some_and(|e| e.kind != 'd')
                {
                    return Err(xpanel_err(
                        ErrorCode::PreconditionFailed,
                        "a restore target parent is not a normal directory",
                    ));
                }
            }
            if present.is_some_and(|e| e.kind != 'f') {
                return Err(xpanel_err(
                    ErrorCode::PreconditionFailed,
                    "a restore target cannot be replaced safely",
                ));
            }
        }
        let state = if mail_path(path) {
            "preserve-mail"
        } else if archive_bytes.is_none() {
            "keep"
        } else if present.is_none() {
            "add"
        } else {
            "replace"
        };
        *counts.entry(state).or_default() += 1;
        rows.push(json!({
            "path": path,
            "state": state,
            "archiveBytes": archive_bytes,
            "currentBytes": present.map(|e| e.bytes),
        }));
    }
    let revision = sha256_hex(
        json!({
            "file": file,
            "archive": [archive_meta.0, archive_meta.1],
            "archived": archived,
            "current": current.iter().map(|e| json!([e.kind.to_string(), e.bytes, e.mtime, e.path])).collect::<Vec<_>>(),
        })
        .to_string()
        .as_bytes(),
    );
    Ok(json!({
        "file": file,
        "bytes": archive_meta.0,
        "revision": revision,
        "scope": "home",
        "mailPreserved": true,
        "rows": rows,
        "counts": counts,
    }))
}

/// The reviewed difference between one account archive and the home, with its revision.
pub async fn home_preview(
    executor: &LinuxHostExecutor,
    root: &Path,
    account: &AccountRecord,
    file: &str,
) -> Result<Value> {
    use std::os::unix::fs::MetadataExt as _;
    let chain = open_chain(executor, root, account, file).await?;
    let members = chain.members;
    let meta = std::fs::metadata(&chain.path)
        .map_err(|_| xpanel_err(ErrorCode::NotFound, "backup archive not found"))?;
    let current = read_home(executor, account).await?;
    home_difference(
        file,
        (meta.len(), meta.mtime()),
        &home_files(&members),
        &current,
    )
}

/// The review as a page shows it: the first files, with counts that cover all of them.
pub async fn home_preview_page(
    executor: &LinuxHostExecutor,
    root: &Path,
    account: &AccountRecord,
    file: &str,
) -> Result<Value> {
    let mut preview = home_preview(executor, root, account, file).await?;
    preview["truncated"] = json!(cut_rows(&mut preview["rows"]));
    Ok(preview)
}

fn cut_rows(rows: &mut Value) -> bool {
    let Some(rows) = rows.as_array_mut().filter(|r| r.len() > MAX_LISTED_FILES) else {
        return false;
    };
    rows.truncate(MAX_LISTED_FILES);
    true
}

fn is_revision(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// Restores the home files of one archive after the owner reviewed them: the reviewed revision
/// is required, a separate recovery archive of the current home is kept first, mail is never touched, and every restored file is read back at its archived size.
pub async fn restore_home(
    executor: &LinuxHostExecutor,
    root: &Path,
    account: &AccountRecord,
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
    if reviewed["revision"] != expected_revision {
        return Err(xpanel_err_detail(
            ErrorCode::Conflict,
            "archive or home files changed after review",
            &unchanged,
        ));
    }
    if reviewed["counts"]["add"].as_u64().unwrap_or(0)
        + reviewed["counts"]["replace"].as_u64().unwrap_or(0)
        == 0
    {
        return Err(xpanel_err_detail(
            ErrorCode::PreconditionFailed,
            "the reviewed archive requires no home-file changes",
            &unchanged,
        ));
    }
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
    if current["revision"] != expected_revision {
        return Err(xpanel_err_detail(
            ErrorCode::Conflict,
            "home files changed while the recovery archive was prepared",
            &kept,
        ));
    }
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
    let restored = async {
        // A differential's unchanged files come from its full, mail and its settings left out.
        let chain = open_chain(executor, root, account, file).await?;
        if let Some(full) = &chain.full {
            let unchanged: Vec<String> = full
                .members
                .iter()
                .filter(|m| !mail_path(m.strip_prefix("./").unwrap_or(m)))
                .cloned()
                .collect();
            if !unchanged.is_empty() {
                extract_as_account(
                    executor,
                    account,
                    &full.path,
                    file,
                    Destination::Replace,
                    &unchanged,
                )
                .await?;
            }
        }
        crate::backups::restore_account_backup(executor, root, account, file).await
    }
    .await;
    if let Err(e) = restored {
        tracing::warn!(account = %account.account.username, error = %e.message, "home restore stopped");
        return Err(xpanel_err_detail(
            ErrorCode::PreconditionFailed,
            "restore requires inspection; the recovery archive is retained",
            &inspect,
        ));
    }
    job_progress::phase("verify");
    let after = read_home(executor, account).await.ok();
    let read_back = after.as_ref().is_some_and(|home| {
        let sizes: std::collections::HashMap<&str, u64> = home
            .iter()
            .filter(|e| e.kind == 'f')
            .map(|e| (e.path.as_str(), e.bytes))
            .collect();
        reviewed["rows"]
            .as_array()
            .into_iter()
            .flatten()
            .all(|row| {
                let state = row["state"].as_str();
                !matches!(state, Some("add" | "replace"))
                    || row["path"]
                        .as_str()
                        .and_then(|path| sizes.get(path))
                        .copied()
                        == row["archiveBytes"].as_u64()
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
    fn home_copies_of_the_dump_folder_are_not_databases() {
        let planted = "-rw-r--r-- 20003/20003 9 2026-12-16 02:00 ./.xpanel-backup-data/databases/mariadb/bob_db.sql\n";
        let members = parse_verbose_listing(planted);
        assert!(archived_databases(&members).is_empty());
        assert!(home_files(&members).is_empty());
    }

    #[test]
    fn database_dumps_use_the_admin_defaults_file_and_the_postgres_user_pipe() {
        let argv = mariadb_dump_argv(
            vec![
                "/usr/bin/mariadb-dump".into(),
                "--defaults-extra-file=/etc/xpanel/mariadb-admin.cnf".into(),
            ],
            "alice_wp",
            "/var/lib/xpanel-backup-staging/alice-1/.xpanel-backup-data/databases/mariadb/alice_wp.sql",
        );
        assert_eq!(
            argv[1],
            "--defaults-extra-file=/etc/xpanel/mariadb-admin.cnf"
        );
        assert!(argv.contains(&"--single-transaction".to_owned()));
        assert!(argv.iter().all(|a| !a.contains("password")));
        assert_eq!(&argv[argv.len() - 2..], ["--", "alice_wp"]);
        let (reader, writer) = postgres_dump_argv("alice_pg", "/stage/x.sql");
        assert_eq!(
            reader,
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
        assert_eq!(writer, ["/usr/bin/dd", "of=/stage/x.sql", "status=none"]);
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
                "--skip-old-files",
                "--null",
                "--verbatim-files-from",
                "--files-from=/var/lib/xpanel-account-restores/alice/x.tar.gz.list",
            ]
        );
        let replace = extract_argv("/s.tar.gz", "/home/alice", "x.tar.gz", false, "/s.list");
        assert!(!replace.contains(&"--skip-old-files".to_owned()));
        assert!(replace.contains(&"--no-overwrite-dir".to_owned()));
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
        fn walk(
            dir: &Path,
            base: &Path,
            out: &mut std::collections::BTreeMap<String, (bool, u64)>,
        ) {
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
    fn the_home_is_checked_by_stat_as_the_account_against_the_remaining_quota() {
        assert_eq!(
            stat_argv(),
            [
                "/usr/bin/xargs",
                "-0",
                "-r",
                "/usr/bin/stat",
                "--printf=%f\\t%s\\t%n\\0",
                "--"
            ]
        );
        let listing = "81a4\t5\t/home/alice/public_html/index.php\0a1ff\t11\t/home/alice/mail/link\0\
                       41ed\t4096\t/home/alice/public_html\081a4\t1\t/etc/passwd\0bad\0";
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
        let view = home_difference("x.tar.gz", (1000, 1), &archived, &current).unwrap();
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
        let touched = home(&[
            ("d", 4096, "public_html"),
            ("f", 91, "public_html/index.php"),
            ("f", 7, "notes.txt"),
        ]);
        let again = home_difference("x.tar.gz", (1000, 1), &archived, &touched).unwrap();
        assert_ne!(
            view["revision"], again["revision"],
            "a home change invalidates the review"
        );

        // A symlink or a file where the archive has a folder is never written through.
        let planted = home(&[("l", 9, "public_html")]);
        assert_eq!(
            home_difference("x.tar.gz", (1000, 1), &archived, &planted)
                .unwrap_err()
                .code,
            ErrorCode::PreconditionFailed
        );
        let swapped = home(&[
            ("d", 4096, "public_html"),
            ("l", 11, "public_html/index.php"),
        ]);
        assert!(home_difference("x.tar.gz", (1000, 1), &archived, &swapped).is_err());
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
        let mut rows = json!(rows.iter().map(|r| r.path.as_str()).collect::<Vec<_>>());
        assert!(cut_rows(&mut rows));
        assert_eq!(rows.as_array().unwrap().len(), MAX_LISTED_FILES);
        assert!(!cut_rows(&mut rows));
        assert_eq!(parse_home_listing("").unwrap(), vec![]);
        let names = home(&[("f", 1, "with\ttab"), ("f", 2, "with\nline")]);
        let paths: Vec<_> = names.iter().map(|e| e.path.as_str()).collect();
        assert_eq!(
            paths,
            ["with\ttab", "with\nline"],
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
        let dir = std::env::temp_dir().join(format!("xpanel-chain-{}", uuid::Uuid::new_v4()));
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
                ("sp ace.txt".to_owned(), 3),
            ]
        );
        let from_full = &chain.full.as_ref().unwrap().members;
        assert_eq!(
            from_full.iter().map(String::as_str).collect::<Vec<_>>(),
            ["./public_html/sub/c.txt", "./sp ace.txt"]
        );

        let restored = dir.join("restored");
        std::fs::create_dir_all(&restored).unwrap();
        let list = dir.join("members.list");
        std::fs::write(
            &list,
            from_full
                .iter()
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
        assert_eq!(
            read("public_html/a.txt"),
            None,
            "deleted before the differential"
        );

        // Without its full a differential is refused, not half restored.
        std::fs::remove_file(archives.join(full)).unwrap();
        let err = open_chain(&exec, &dir.join("root"), &acc, diff)
            .await
            .err()
            .unwrap();
        assert_eq!(err.code, ErrorCode::PreconditionFailed);
        let _ = std::fs::remove_dir_all(&dir);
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
        let (members, unchanged) = split_dumpdirs(listing).unwrap();
        assert_eq!(unchanged.into_iter().collect::<Vec<_>>(), ["./sp ace.txt"]);
        let parsed = parse_verbose_listing(&members);
        assert_eq!(parsed.len(), 5);
        assert_eq!(home_files(&parsed), [("public_html/b.txt".to_owned(), 3)]);
        assert_eq!(archived_databases(&parsed).len(), 1);
        for bad in ["N ../x", "N a/b", "N .."] {
            let listing = format!("drwxr-x--- 1/1 0 2026-12-16 02:00 ./\n{bad}\n\n");
            assert!(split_dumpdirs(&listing).is_err(), "{bad}");
        }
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
