//! Files of an addon domain that becomes its own account: its document root and Maildirs are
//! copied from the source account to the new account, read back, and the copied-from trees go
//! to the source account's trash.
//!
//! Root never writes inside an account tree and never follows a link there: every listing and
//! read runs as the source user and every write as the target user (`runuser -u <account>`), so
//! each side is limited to what that account may do. `tar` stores links as links.

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use xpanel_core::protocol::AccountFileRequest;
use xpanel_core::{ErrorCode, Limit, Result, XpanelError, file_names};

use crate::account_files::AccountFileRunner;
use crate::error::xpanel_err;
use crate::executor::LinuxHostExecutor;
use crate::ports::{AccountRecord, is_account_home};

pub const COPY_ITEMS_LIMIT: usize = 64;
pub const COPY_ENTRIES_LIMIT: usize = 50_000;
pub const COPY_BYTES_LIMIT: u64 = 4 * 1024 * 1024 * 1024;
const LIST_OUTPUT_LIMIT: usize = 32 * 1024 * 1024;
const COPY_TIMEOUT: Duration = Duration::from_secs(3600);

fn refused(code: ErrorCode, message: impl Into<String>) -> XpanelError {
    let mut err = XpanelError::new(code, message);
    err.detail.insert("stateChanged".to_owned(), json!(false));
    err
}

/// A copy path relative to an account home: plain segments, never the trash or panel folders.
pub fn assert_tree_path(path: &str) -> Result<String> {
    let ok = !path.is_empty()
        && path.len() <= 1024
        && path.split('/').all(|seg| {
            !seg.is_empty()
                && seg != "."
                && seg != ".."
                && seg
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._@+-".contains(&b))
        })
        && !matches!(path.split('/').next(), Some(".trash" | ".xpanel"));
    if ok {
        Ok(path.to_owned())
    } else {
        Err(refused(ErrorCode::Validation, "a copy path is invalid"))
    }
}

fn argv(parts: &[&str]) -> Vec<String> {
    parts.iter().map(|p| (*p).to_owned()).collect()
}

/// The tree under `dir` as one stream, read with the reading account's own permissions.
pub fn tar_reader(dir: &str) -> Vec<String> {
    argv(&["/usr/bin/tar", "-C", dir, "-cf", "-", "."])
}

/// Unpacks the stream into `dir` without replacing an existing file or directory metadata.
/// `--keep-old-files` alone keeps both; GNU tar refuses it beside `--no-overwrite-dir`.
pub fn tar_writer(dir: &str) -> Vec<String> {
    argv(&[
        "/usr/bin/tar",
        "-C",
        dir,
        "-xf",
        "-",
        "--no-same-owner",
        "--keep-old-files",
    ])
}

fn active(account: &AccountRecord) -> Result<&str> {
    let a = &account.account;
    if a.status != xpanel_core::AccountStatus::Active || !is_account_home(&a.home, &a.username) {
        return Err(refused(ErrorCode::NotFound, "account not found"));
    }
    Ok(&a.home)
}

/// The bounds of the commands that name every file of a domain, with names of any bytes.
fn lister() -> LinuxHostExecutor {
    LinuxHostExecutor::with_limits(600_000, LIST_OUTPUT_LIMIT).for_file_names()
}

/// NUL-terminated `find` output as the account sees it; `None` when the directory is missing.
async fn run_as(
    exec: &LinuxHostExecutor,
    user: Option<&str>,
    cmd: &[&str],
) -> Result<Option<String>> {
    let res = exec.run_command_as(&argv(cmd), user).await?;
    if !res.ok {
        return Ok(None);
    }
    if res.stdout.len() >= LIST_OUTPUT_LIMIT {
        return Err(refused(
            ErrorCode::LimitExceeded,
            "the domain has too many files for one bounded copy",
        ));
    }
    Ok(Some(res.stdout))
}

/// Every entry below `dir`: relative path to (kind, size).
async fn list(
    exec: &LinuxHostExecutor,
    user: Option<&str>,
    dir: &str,
) -> Result<Option<BTreeMap<String, (char, u64)>>> {
    let Some(out) = run_as(
        exec,
        user,
        &[
            "/usr/bin/find",
            dir,
            "-mindepth",
            "1",
            "-printf",
            "%y %s %P\\0",
        ],
    )
    .await?
    else {
        return Ok(None);
    };
    let mut entries = BTreeMap::new();
    for item in out.split('\0').filter(|i| !i.is_empty()) {
        let mut parts = item.splitn(3, ' ');
        let (Some(kind), Some(size), Some(path)) = (parts.next(), parts.next(), parts.next())
        else {
            return Err(xpanel_err(
                ErrorCode::ServiceUnavailable,
                "unreadable file listing",
            ));
        };
        entries.insert(
            file_names::name(path),
            (
                kind.chars().next().unwrap_or('?'),
                size.parse().unwrap_or(0),
            ),
        );
    }
    Ok(Some(entries))
}

/// SHA-256 of every regular file below `dir`, by relative path. `find` prints the names and
/// `sha256sum` the digests in the same order: the one of Ubuntu 26.04 (uutils) does not print the
/// bytes of a name that is not UTF-8.
async fn hashes(
    exec: &LinuxHostExecutor,
    user: Option<&str>,
    dir: &str,
) -> Result<BTreeMap<String, String>> {
    let out = run_as(
        exec,
        user,
        &[
            "/usr/bin/find",
            dir,
            "-type",
            "f",
            "-printf",
            "./%P\\0",
            "-exec",
            "/usr/bin/sha256sum",
            "-z",
            "{}",
            "+",
        ],
    )
    .await?
    .ok_or_else(|| {
        xpanel_err(
            ErrorCode::ServiceUnavailable,
            "the copied files could not be read back",
        )
    })?;
    let unreadable = || xpanel_err(ErrorCode::ServiceUnavailable, "unreadable checksum");
    let (mut names, mut digests) = (Vec::new(), Vec::new());
    for record in out.split_terminator('\0') {
        match record.strip_prefix("./") {
            Some(name) => names.push(file_names::name(name)),
            None => digests.push(record.split_once("  ").ok_or_else(unreadable)?.0.to_owned()),
        }
    }
    if names.len() != digests.len() {
        return Err(unreadable());
    }
    Ok(names.into_iter().zip(digests).collect())
}

/// `POST /transfers/convert-addon/copy`: `{ source, target, items: [{ from, to }] }`. Everything
/// is checked before the first write; a target file that exists refuses the whole copy.
pub async fn copy(
    exec: &LinuxHostExecutor,
    source: &AccountRecord,
    target: &AccountRecord,
    items: &[(String, String)],
) -> Result<Value> {
    let (src_home, dst_home) = (active(source)?, active(target)?);
    let (src, dst) = (&source.account.username, &target.account.username);
    if source.account.id == target.account.id {
        return Err(refused(
            ErrorCode::Validation,
            "the source and target accounts must differ",
        ));
    }
    if items.is_empty() || items.len() > COPY_ITEMS_LIMIT {
        return Err(refused(
            ErrorCode::Validation,
            "between 1 and 64 copy items are required",
        ));
    }
    let lister = lister();
    let mut plans = Vec::new();
    let mut skipped = Vec::new();
    let (mut entries, mut bytes) = (0usize, 0u64);
    for (from, to) in items {
        let (from, to) = (assert_tree_path(from)?, assert_tree_path(to)?);
        let (src_dir, dst_dir) = (format!("{src_home}/{from}"), format!("{dst_home}/{to}"));
        let Some(tree) = list(&lister, Some(src), &src_dir).await? else {
            skipped.push(from);
            continue;
        };
        entries += tree.len();
        bytes += tree
            .values()
            .filter(|(k, _)| *k == 'f')
            .map(|(_, s)| s)
            .sum::<u64>();
        if entries > COPY_ENTRIES_LIMIT || bytes > COPY_BYTES_LIMIT {
            return Err(refused(
                ErrorCode::LimitExceeded,
                "the domain files are larger than one bounded copy",
            ));
        }
        let present = list(&lister, Some(dst), &dst_dir)
            .await?
            .unwrap_or_default();
        if let Some(path) = tree
            .iter()
            .find(|(p, (k, _))| {
                present
                    .get(*p)
                    .is_some_and(|(pk, _)| *k != 'd' || *pk != 'd')
            })
            .map(|(p, _)| p)
        {
            let mut err = refused(
                ErrorCode::Conflict,
                "a target file already exists; nothing was overwritten",
            );
            err.detail.insert(
                "path".to_owned(),
                json!(format!("{to}/{}", file_names::shown(path))),
            );
            return Err(err);
        }
        plans.push((src_dir, dst_dir, to, tree));
    }
    let written = |e: XpanelError| {
        let mut e = e;
        e.detail.insert("stateChanged".to_owned(), json!(true));
        e.detail
            .insert("verificationRequired".to_owned(), json!(true));
        e
    };
    let mut digest = Sha256::new();
    let (mut files, mut copied_bytes, mut directories) = (0u64, 0u64, 0u64);
    for (src_dir, dst_dir, to, tree) in &plans {
        let mkdir = exec
            .run_command_as(&argv(&["/usr/bin/mkdir", "-p", "--", dst_dir]), Some(dst))
            .await
            .map_err(written)?;
        if !mkdir.ok {
            return Err(written(xpanel_err(
                ErrorCode::PreconditionFailed,
                format!(
                    "the target folder could not be created: {}",
                    mkdir.stderr.trim()
                ),
            )));
        }
        exec.run_pipeline(
            &tar_reader(src_dir),
            Some(src),
            &tar_writer(dst_dir),
            Some(dst),
            COPY_TIMEOUT,
        )
        .await
        .map_err(written)?;
        let (want, got) = (
            hashes(&lister, Some(src), src_dir).await.map_err(written)?,
            hashes(&lister, Some(dst), dst_dir).await.map_err(written)?,
        );
        for (path, hash) in &want {
            if got.get(path) != Some(hash) {
                let mut err = written(xpanel_err(
                    ErrorCode::PreconditionFailed,
                    "a copied file did not read back with the same bytes",
                ));
                err.detail.insert(
                    "path".to_owned(),
                    json!(format!("{to}/{}", file_names::shown(path))),
                );
                return Err(err);
            }
            digest.update(format!("{to}/{path}\0{hash}\n"));
        }
        files += want.len() as u64;
        copied_bytes += tree
            .values()
            .filter(|(k, _)| *k == 'f')
            .map(|(_, s)| s)
            .sum::<u64>();
        directories += tree.values().filter(|(k, _)| *k == 'd').count() as u64;
    }
    Ok(json!({
        "files": files,
        "bytes": copied_bytes,
        "directories": directories,
        "skipped": skipped,
        "digest": digest.finalize().iter().map(|b| format!("{b:02x}")).collect::<String>(),
    }))
}

/// `POST /transfers/convert-addon/cleanup`: `{ source, paths }`. Each copied-from tree goes to
/// the source account's trash through the confined file helper: recoverable, never deleted.
pub async fn cleanup(
    runner: &AccountFileRunner,
    source: &AccountRecord,
    disk_quota_mb: Limit,
    paths: &[String],
) -> Result<Value> {
    let home = active(source)?.to_owned();
    if paths.len() > COPY_ITEMS_LIMIT {
        return Err(refused(
            ErrorCode::Validation,
            "a bounded path list is required",
        ));
    }
    let paths = paths
        .iter()
        .map(|p| assert_tree_path(p))
        .collect::<Result<BTreeSet<_>>>()?;
    let (mut trashed, mut failed) = (0usize, Vec::new());
    for path in paths.into_iter().rev() {
        match runner
            .execute_request(
                source,
                &home,
                disk_quota_mb,
                AccountFileRequest::Trash { path: path.clone() },
            )
            .await
        {
            Ok(_) => trashed += 1,
            Err(e) if e.code == ErrorCode::NotFound => {}
            Err(_) => failed.push(path),
        }
    }
    Ok(json!({ "trashed": trashed, "failed": failed, "complete": failed.is_empty() }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn copy_reads_as_the_source_user_and_writes_as_the_target_user() {
        let reader =
            LinuxHostExecutor::user_argv(&tar_reader("/home/alice/shop.test"), Some("alice"))
                .unwrap();
        let writer =
            LinuxHostExecutor::user_argv(&tar_writer("/home/shop/public_html"), Some("shop"))
                .unwrap();
        assert_eq!(
            reader,
            [
                "/usr/sbin/runuser",
                "-u",
                "alice",
                "--",
                "/usr/bin/tar",
                "-C",
                "/home/alice/shop.test",
                "-cf",
                "-",
                "."
            ]
        );
        assert_eq!(
            writer,
            [
                "/usr/sbin/runuser",
                "-u",
                "shop",
                "--",
                "/usr/bin/tar",
                "-C",
                "/home/shop/public_html",
                "-xf",
                "-",
                "--no-same-owner",
                "--keep-old-files"
            ]
        );
        // Only account names run a side of the copy: never a system user.
        assert!(LinuxHostExecutor::user_argv(&tar_reader("/"), Some("root:x")).is_err());
    }

    /// Two names in Windows-1256 that differ only in bytes that are not UTF-8 stay two files.
    #[tokio::test]
    async fn a_copy_is_read_back_by_the_bytes_of_its_names() {
        let dir = crate::test_dir::TestDir::new("xpanel-addon-names");
        let files = [&b"\xd5\xe6.jpg"[..], b"\xd1\xe6.jpg", b"a\nb"].map(file_names::text);
        for name in &files {
            std::fs::write(dir.join(file_names::on_disk(name)), name).unwrap();
        }
        let (exec, dir) = (lister(), dir.to_str().unwrap());
        let there = list(&exec, None, dir).await.unwrap().unwrap();
        let size = |name: &String| (name.clone(), ('f', name.len() as u64));
        assert_eq!(there, files.iter().map(size).collect());
        let digest = |name: &String| {
            (
                name.clone(),
                crate::crypto_util::sha256_hex(name.as_bytes()),
            )
        };
        assert_eq!(
            hashes(&exec, None, dir).await.unwrap(),
            files.iter().map(digest).collect()
        );
    }

    #[test]
    fn copy_paths_stay_inside_the_home() {
        assert!(assert_tree_path("mail/shop.test").is_ok());
        assert!(assert_tree_path("public_html/sub-1").is_ok());
        for bad in [
            "", "../x", "a/./b", "/abs", ".trash/x", ".xpanel", "a b", "a//b",
        ] {
            assert!(assert_tree_path(bad).is_err(), "{bad}");
        }
    }
}
