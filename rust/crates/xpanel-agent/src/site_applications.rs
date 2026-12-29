//! Site applications from the signed catalog (cPanel Site Software): install a signed release
//! into an owned site, list, update, roll back, remove, and recover an interrupted change.
//!
//! Root keeps the verified releases by digest (`site_software`); every account file change runs
//! as the account, in its slice and sandbox, as one short Python process per stage that opens
//! every path relative to a held directory descriptor with `O_NOFOLLOW`, so a link the site
//! planted cannot redirect a write. Root never unpacks anything into the account tree: a release
//! is a list of regular files whose bytes reach the worker on standard input, each checked
//! against its signed digest before it becomes visible.
//!
//! `~/.xpanel-apps/instances/<key>.json` is the installed record: one summary line (read by the
//! panel), then the file lists. `~/.xpanel-apps/journal/<key>/` holds one transaction: the
//! preimages of every file it touches, written before the first change. The rename of the staged
//! record over the installed one is the commit point; until then recovery restores the
//! preimages, and a file that is neither its preimage nor what the transaction wrote is someone
//! else's data, so recovery stops and keeps the journal.
//!
//! The account database an application asks for is desired state, so the API creates it (and
//! retires or discards it) through its normal database path and hands the credentials here in
//! the request body; they reach the rendered config through the worker's standard input only.
//!
//! A request checks its change at once (the revisions it was reviewed against, the installed
//! application, the stored release and the database it needs); the change itself runs as a job
//! of the agent (`application.install`, `.update`, `.rollback`, `.remove`) whose meter follows
//! its stages. It cannot be stopped: from the snapshot on, only recovery may put files back.

use std::ffi::CString;
use std::fs::File;
use std::io::Read;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::fs::{FileExt, MetadataExt};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::OnceLock;
use std::time::Duration;

use base64::Engine as _;
use regex::Regex;
use serde_json::{Map, Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::Command;
use xpanel_core::{AccountStatus, ErrorCode, Result, XpanelError};

use crate::account_software::{AccountRun, PYTHON, account_command};
use crate::crypto_util::sha256_hex;
use crate::error::{host_gated, xpanel_err_detail};
use crate::job_progress;
use crate::ports::{AccountRecord, DomainRecord, now_iso_millis_utc};
use crate::site_software::{
    self, Catalog, CatalogPaths, is_application_id, is_application_version, is_artifact_path,
    is_digest, version_key,
};

/// The account's application store, relative to its home.
pub const STORE_DIR: &str = ".xpanel-apps";
const MAX_INSTANCES: usize = 64;
const MAX_REPLY_BYTES: usize = 8 * 1024 * 1024;
const SUMMARY_BYTES: usize = 4096;
const SYSTEMD_RUN: &str = "/usr/bin/systemd-run";
/// The panel's own challenge and CGI directories at the top of a document root.
const RESERVED: [&str; 2] = [".well-known", "cgi-bin"];
/// Per-stage limits in seconds; the unit ends itself before the agent stops waiting.
const OBSERVE_SECS: u32 = 50;
const APPLY_SECS: u32 = 110;
const COMMIT_SECS: u32 = 20;
/// The release bytes reach the worker in parts of this size, each reported as the apply's progress.
const PAYLOAD_PART: usize = 1024 * 1024;
const CONFIG_MODE: &str = "0640";

/// Changes run one at a time on this server: each holds the account files of one site and may
/// stream a release of up to 128 MiB.
fn change_lock() -> &'static tokio::sync::Mutex<()> {
    static LOCK: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| tokio::sync::Mutex::new(()))
}

fn refused(code: ErrorCode, message: &str, reason: &str) -> XpanelError {
    xpanel_err_detail(
        code,
        message,
        &[("stateChanged", json!(false)), ("reason", json!(reason))],
    )
}

fn invalid(message: &str) -> XpanelError {
    xpanel_err_detail(
        ErrorCode::Validation,
        message,
        &[("stateChanged", json!(false))],
    )
}

/// A missing catalog is a host state: root must import a signed catalog first.
fn catalog_gated(e: XpanelError) -> XpanelError {
    if e.detail.get("reason").and_then(Value::as_str) != Some("application_catalog_unavailable") {
        return e;
    }
    let mut gated = host_gated(
        "no signed application catalog is configured on this server: root must import a catalog \
         signed by a trusted release key in WHM Site Software before applications can be installed",
    );
    gated.detail.insert("stateChanged".to_owned(), json!(false));
    gated
}

/// A directory under the document root; `""` selects the root itself.
pub fn read_path(raw: Option<&str>) -> Result<String> {
    match raw {
        None | Some("") => Ok(String::new()),
        Some(p)
            if is_artifact_path(p)
                && !RESERVED.contains(
                    &p.split('/')
                        .next()
                        .unwrap_or_default()
                        .to_ascii_lowercase()
                        .as_str(),
                ) =>
        {
            Ok(p.to_owned())
        }
        Some(_) => Err(refused(
            ErrorCode::Validation,
            "choose a directory under the document root",
            "application_path_invalid",
        )),
    }
}

/// One application directory of one owned site.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Target {
    pub domain_id: String,
    pub domain: String,
    pub path: String,
    /// The directory relative to the home.
    pub root: String,
    /// Names the record and the journal of this directory.
    pub key: String,
}

fn key_of(root: &str) -> String {
    sha256_hex(root.as_bytes())[..32].to_owned()
}

/// The target of `path` under the folder `domain` serves; one outside the home has no confined
/// target.
pub fn target(acc: &AccountRecord, domain: &DomainRecord, path: &str) -> Result<Target> {
    if domain.account_id != acc.account.id || domain.suspended {
        return Err(refused(
            ErrorCode::NotFound,
            "the domain is not an active site of this account",
            "application_domain_not_found",
        ));
    }
    let served = domain.served_folder();
    let relative = served
        .strip_prefix(&format!("{}/", acc.account.home))
        .map(|r| r.trim_end_matches('/'))
        .filter(|r| is_artifact_path(r))
        .ok_or_else(|| {
            refused(
                ErrorCode::PreconditionFailed,
                "this document root cannot host an application",
                "application_root_unsupported",
            )
        })?;
    let root = if path.is_empty() {
        relative.to_owned()
    } else {
        format!("{relative}/{path}")
    };
    Ok(Target {
        domain_id: domain.id.clone(),
        domain: domain.name.clone(),
        path: path.to_owned(),
        key: key_of(&root),
        root,
    })
}

// ---------------------------------------------------------------- Worker

/// The account-side worker. It reads one JSON request line, then the file bytes of `apply`, on
/// standard input, and prints one JSON line.
const WORKER_SCRIPT: &str = r#"

import errno, hashlib, json, os, stat, sys

STORE = '.xpanel-apps'
CHUNK = 1 << 20
DIRECTORY = os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW | os.O_CLOEXEC
REGULAR = os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK | os.O_CLOEXEC
# The panel writes these into a new document root, so they do not make it occupied.
HOUSEKEEPING = {'.well-known', 'cgi-bin', '.user.ini'}


class Refused(Exception):
    pass


def sha(data):
    return hashlib.sha256(data).hexdigest()


def beneath(base, path, create=False):
    fd = os.dup(base)
    try:
        for part in path.split('/') if path else []:
            try:
                step = os.open(part, DIRECTORY, dir_fd=fd)
            except FileNotFoundError:
                if not create:
                    os.close(fd)
                    return None
                os.mkdir(part, 0o755, dir_fd=fd)
                step = os.open(part, DIRECTORY, dir_fd=fd)
                os.fchmod(step, 0o755)
            os.close(fd)
            fd = step
    except BaseException:
        os.close(fd)
        raise
    return fd


def split(path):
    head, _, name = path.rpartition('/')
    return head, name


def read_bytes(parent, name):
    if parent is None:
        return None
    try:
        fd = os.open(name, REGULAR, dir_fd=parent)
    except FileNotFoundError:
        return None
    try:
        if not stat.S_ISREG(os.fstat(fd).st_mode):
            raise Refused('application_path_conflict')
        chunks = []
        while True:
            chunk = os.read(fd, CHUNK)
            if not chunk:
                return b''.join(chunks)
            chunks.append(chunk)
    finally:
        os.close(fd)


def measure(parent, name):
    if parent is None:
        return None
    try:
        fd = os.open(name, REGULAR, dir_fd=parent)
    except FileNotFoundError:
        return None
    try:
        info = os.fstat(fd)
        if not stat.S_ISREG(info.st_mode):
            raise Refused('application_path_conflict')
        digest = hashlib.sha256()
        while True:
            chunk = os.read(fd, CHUNK)
            if not chunk:
                return {'sha256': digest.hexdigest(), 'bytes': info.st_size, 'mode': stat.S_IMODE(info.st_mode)}
            digest.update(chunk)
    finally:
        os.close(fd)


def measure_path(root, path):
    head, name = split(path)
    parent = beneath(root, head) if root is not None else None
    try:
        return measure(parent, name)
    finally:
        if parent is not None:
            os.close(parent)


def durable(parent, name, data):
    temporary = name + '.tmp'
    fd = os.open(temporary, os.O_WRONLY | os.O_CREAT | os.O_TRUNC | os.O_NOFOLLOW | os.O_CLOEXEC, 0o600, dir_fd=parent)
    try:
        view = memoryview(data)
        while view:
            view = view[os.write(fd, view):]
        os.fsync(fd)
    finally:
        os.close(fd)
    os.replace(temporary, name, src_dir_fd=parent, dst_dir_fd=parent)
    os.fsync(parent)


def syncfs(fd):
    # syncfs(2) flushes only the filesystem holding fd: a sync of every filesystem took 12-15 s on a busy host.
    try:
        import ctypes
        call = ctypes.CDLL(None, use_errno=True).syncfs
    except (ImportError, OSError, AttributeError):
        raise Refused('application_sync_unavailable')
    if call(fd) != 0:
        code = ctypes.get_errno()
        raise OSError(code, os.strerror(code))


def plain(parent, name, data):
    fd = os.open(name, os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW | os.O_CLOEXEC, 0o600, dir_fd=parent)
    try:
        view = memoryview(data)
        while view:
            view = view[os.write(fd, view):]
    finally:
        os.close(fd)


def remove_tree(parent, name):
    try:
        fd = os.open(name, DIRECTORY, dir_fd=parent)
    except FileNotFoundError:
        return
    except OSError as error:
        if error.errno != errno.ENOTDIR and error.errno != errno.ELOOP:
            raise
        os.unlink(name, dir_fd=parent)
        return
    try:
        for entry in os.listdir(fd):
            remove_tree(fd, entry)
    finally:
        os.close(fd)
    os.rmdir(name, dir_fd=parent)


def ensure(home, name):
    store = beneath(home, STORE, True)
    os.fchmod(store, 0o700)
    return beneath(store, name, True)


def journal_of(home, key):
    store = beneath(home, STORE)
    if store is None:
        return None, None
    journals = beneath(store, 'journal')
    journal = beneath(journals, key) if journals is not None else None
    return journals, journal


def record_bytes(home, key):
    store = beneath(home, STORE)
    instances = beneath(store, 'instances') if store is not None else None
    return read_bytes(instances, key + '.json')


def parsed(raw):
    if not raw:
        return None
    summary, _, detail = raw.partition(b'\n')
    return {**json.loads(summary), **json.loads(detail)}


def tops(manifest):
    names = set()
    if manifest:
        rows = list(manifest['files']) + (manifest['previous']['files'] if manifest.get('previous') else [])
        names = {row['path'].split('/')[0] for row in rows}
        if manifest.get('config'):
            names.add(manifest['config'].split('/')[0])
    return names


def observe(home, request):
    key, active = request['key'], request.get('active')
    raw = record_bytes(home, key)
    blocked = False
    _, journal = journal_of(home, key)
    if journal is not None:
        info = read_bytes(journal, 'journal.json')
        blocked = info is None or json.loads(info)['transactionId'] != active
        if not blocked:
            staged = read_bytes(journal, 'next.json')
            raw = raw if staged is None else staged
    manifest = parsed(raw)
    root = beneath(home, request['root'])
    names = sorted(name for name in os.listdir(root) if not name.startswith('.xpanel-tmp-')) if root is not None else []
    digests, clean = [], True
    for row in (manifest['files'] if manifest else []):
        try:
            found = measure_path(root, row['path'])
        except (Refused, OSError):
            found = None
        digests.append(found['sha256'] if found else '')
        clean = clean and digests[-1] == row['sha256']
    unmanaged = [name for name in names if name not in tops(manifest)]
    unmanaged_revision = sha('\0'.join(unmanaged).encode())
    installation = None
    if manifest:
        installation = {name: manifest[name] for name in ('appId', 'version', 'artifactSha256', 'files', 'previous', 'database', 'config')}
    return {
        'revision': sha(json.dumps([key, sha(raw or b''), digests, unmanaged_revision, blocked]).encode()),
        'unmanagedRevision': unmanaged_revision,
        'empty': manifest is None and set(unmanaged) <= HOUSEKEEPING,
        'managedClean': clean,
        'recoveryRequired': blocked,
        'installation': installation,
    }


def snapshot(home, request):
    key = request['key']
    journals = ensure(home, 'journal')
    try:
        os.mkdir(key, 0o700, dir_fd=journals)
    except FileExistsError:
        raise Refused('application_transaction_active')
    try:
        journal = beneath(journals, key)
        os.mkdir('pre', 0o700, dir_fd=journal)
        pre = beneath(journal, 'pre')
        root = beneath(home, request['root'])
        rows = []
        fresh = set(request['fresh'])
        for index, path in enumerate(request['paths']):
            head, name = split(path)
            parent = beneath(root, head) if root is not None else None
            data = read_bytes(parent, name)
            row = {'path': path}
            if data is not None:
                if path in fresh:
                    raise Refused('application_path_conflict')
                plain(pre, str(index), data)
                row.update(index=index, sha256=sha(data), mode=stat.S_IMODE(os.stat(name, dir_fd=parent, follow_symlinks=False).st_mode))
            if parent is not None:
                os.close(parent)
            rows.append(row)
        # One sync, not one fsync per file: 3300 fsyncs took 30 s and the account lease is held meanwhile.
        syncfs(pre)
        durable(journal, 'journal.json', json.dumps({
            'transactionId': request['transactionId'], 'beforeRevision': request['beforeRevision'],
            'next': request['next'], 'database': request['database'], 'files': rows,
        }).encode())
        os.fsync(journals)
    except BaseException:
        remove_tree(journals, key)
        raise
    return {'durable': True}


def owned_journal(home, request):
    _, journal = journal_of(home, request['key'])
    if journal is None:
        raise Refused('application_transaction_missing')
    info = read_bytes(journal, 'journal.json')
    if info is None or json.loads(info)['transactionId'] != request['transactionId']:
        raise Refused('application_transaction_mismatch')
    return journal, json.loads(info)


def planned_directories(home, root, paths):
    parts = root.split('/')
    wanted = {'/'.join(parts[:index]) for index in range(1, len(parts) + 1)}
    for path in paths:
        heads = path.split('/')[:-1]
        wanted.update(root + '/' + '/'.join(heads[:index]) for index in range(1, len(heads) + 1))
    missing = []
    for directory in sorted(wanted, key=lambda item: (item.count('/'), item)):
        fd = beneath(home, directory)
        if fd is None:
            missing.append(directory)
        else:
            os.close(fd)
    return missing


def temporary_name(transaction, index):
    return '.xpanel-tmp-' + transaction + '-' + str(index)


def apply(home, request):
    journal, _ = owned_journal(home, request)
    transaction, writes = request['transactionId'], request['write']
    made = planned_directories(home, request['root'], [row['path'] for row in writes])
    durable(journal, 'applied.json', json.dumps({'writes': {row['path']: row['sha256'] for row in writes}, 'made': made}).encode())
    root = beneath(home, request['root'], True)
    filesystems = {}
    for index, row in enumerate(writes):
        head, name = split(row['path'])
        parent = beneath(root, head, True)
        device = os.fstat(parent).st_dev
        if device not in filesystems:
            filesystems[device] = os.dup(parent)
        temporary = temporary_name(transaction, index)
        fd = os.open(temporary, os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW | os.O_CLOEXEC, 0o600, dir_fd=parent)
        digest, left = hashlib.sha256(), row['bytes']
        try:
            while left:
                chunk = sys.stdin.buffer.read(min(left, CHUNK))
                if not chunk:
                    raise Refused('application_payload_truncated')
                digest.update(chunk)
                view = memoryview(chunk)
                while view:
                    view = view[os.write(fd, view):]
                left -= len(chunk)
            if digest.hexdigest() != row['sha256']:
                raise Refused('application_payload_digest')
            os.fchmod(fd, int(row['mode'], 8))
        finally:
            os.close(fd)
        os.close(parent)
    # Everything is on disk before the first visible change, so a full quota changes nothing the site can see.
    # One sync per filesystem written, not one fsync per file.
    for fd in filesystems.values():
        syncfs(fd)
        os.close(fd)
    for index, row in enumerate(writes):
        head, name = split(row['path'])
        parent = beneath(root, head)
        os.replace(temporary_name(transaction, index), name, src_dir_fd=parent, dst_dir_fd=parent)
        if index + 1 == len(writes) or split(writes[index + 1]['path'])[0] != head:
            os.fsync(parent)
        os.close(parent)
    for path in request['remove']:
        head, name = split(path)
        parent = beneath(root, head)
        if parent is not None:
            try:
                os.unlink(name, dir_fd=parent)
            except FileNotFoundError:
                pass
            os.close(parent)
    prune(root, sorted({split(path)[0] for path in request['remove'] if '/' in path}, key=len, reverse=True))
    durable(journal, 'next.json', request['manifest'].encode())
    return {'applied': True}


def prune(root, directories):
    for directory in directories:
        walked = directory
        while walked:
            head, name = split(walked)
            parent = beneath(root, head)
            if parent is None:
                break
            try:
                os.rmdir(name, dir_fd=parent)
            except OSError:
                os.close(parent)
                break
            os.close(parent)
            walked = head


def commit(home, request):
    journal, _ = owned_journal(home, request)
    key = request['key']
    staged = read_bytes(journal, 'next.json')
    if staged is None:
        raise Refused('application_transaction_unapplied')
    instances = ensure(home, 'instances')
    if staged:
        os.replace('next.json', key + '.json', src_dir_fd=journal, dst_dir_fd=instances)
    else:
        try:
            os.unlink(key + '.json', dir_fd=instances)
        except FileNotFoundError:
            pass
    os.fsync(instances)
    journals, _ = journal_of(home, key)
    remove_tree(journals, key)
    return {'committed': True}


def sweep(root, rows, transaction):
    for head in {split(row['path'])[0] for row in rows}:
        parent = beneath(root, head) if root is not None else None
        if parent is None:
            continue
        for name in os.listdir(parent):
            if name.startswith('.xpanel-tmp-' + transaction + '-'):
                os.unlink(name, dir_fd=parent)
        os.close(parent)


def recover(home, request):
    key = request['key']
    journals, journal = journal_of(home, key)
    if journal is None:
        return {'state': 'none'}
    raw = read_bytes(journal, 'journal.json')
    if raw is None:
        remove_tree(journals, key)
        return {'state': 'none'}
    info = json.loads(raw)
    if info['transactionId'] != request['transactionId']:
        raise Refused('application_transaction_mismatch')
    result = {'beforeRevision': info['beforeRevision'], 'database': info['database']}
    if sha(record_bytes(home, key) or b'') == info['next']:
        remove_tree(journals, key)
        return {'state': 'committed', **result}
    root = beneath(home, request['root'])
    applied = read_bytes(journal, 'applied.json')
    if applied is None:
        remove_tree(journals, key)
        return {'state': 'not_started', **result}
    applied = json.loads(applied)
    sweep(root, info['files'], request['transactionId'])
    pending = []
    for row in info['files']:
        found = measure_path(root, row['path'])
        current = found['sha256'] if found else None
        if current == row.get('sha256'):
            continue
        if current is not None and current != applied['writes'].get(row['path']):
            return {'state': 'unknown', **result}
        pending.append(row)
    pre = beneath(journal, 'pre')
    root = beneath(home, request['root'], True) if pending else root
    for row in pending:
        head, name = split(row['path'])
        if 'index' not in row:
            parent = beneath(root, head)
            os.unlink(name, dir_fd=parent)
            os.close(parent)
            continue
        parent = beneath(root, head, True)
        data = read_bytes(pre, str(row['index']))
        if sha(data) != row['sha256']:
            return {'state': 'unknown', **result}
        temporary = temporary_name(request['transactionId'], row['index'])
        fd = os.open(temporary, os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW | os.O_CLOEXEC, 0o600, dir_fd=parent)
        try:
            view = memoryview(data)
            while view:
                view = view[os.write(fd, view):]
            os.fchmod(fd, row['mode'])
            os.fsync(fd)
        finally:
            os.close(fd)
        os.replace(temporary, name, src_dir_fd=parent, dst_dir_fd=parent)
        os.fsync(parent)
        os.close(parent)
    for directory in reversed(applied['made']):
        head, name = split(directory)
        parent = beneath(home, head)
        if parent is not None:
            try:
                os.rmdir(name, dir_fd=parent)
            except OSError:
                pass
            os.close(parent)
    root = beneath(home, request['root'])
    for row in info['files']:
        found = measure_path(root, row['path'])
        if (found['sha256'] if found else None) != row.get('sha256'):
            return {'state': 'unknown', **result}
    remove_tree(journals, key)
    return {'state': 'restored', **result}


def pending(home, request):
    key = request['key']
    journals, journal = journal_of(home, key)
    raw = read_bytes(journal, 'journal.json') if journal is not None else None
    if raw is None:
        # A snapshot that stopped before its journal changed nothing.
        if journal is not None:
            remove_tree(journals, key)
        return {'transactions': []}
    info = json.loads(raw)
    committed = sha(record_bytes(home, key) or b'') == info['next']
    expected = observe(home, {**request, 'active': info['transactionId']})['revision'] if committed else None
    return {'transactions': [{'transactionId': info['transactionId'], 'beforeRevision': info['beforeRevision'], 'expectedCommittedRevision': expected}]}


def main():
    request = json.loads(sys.stdin.buffer.readline())
    home = os.open('.', DIRECTORY)
    operations = {'observe': observe, 'snapshot': snapshot, 'apply': apply, 'commit': commit, 'recover': recover, 'pending': pending}
    print(json.dumps({'ok': True, 'result': operations[request['op']](home, request)}))


try:
    main()
except Refused as refusal:
    print(json.dumps({'ok': False, 'reason': str(refusal)}))
    sys.exit(1)
except OSError as error:
    full = error.errno in (errno.EDQUOT, errno.ENOSPC)
    conflict = error.errno in (errno.ELOOP, errno.ENOTDIR, errno.EISDIR)
    print(json.dumps({'ok': False, 'reason': 'application_disk_full' if full else 'application_path_conflict' if conflict else 'application_worker_failed'}))
    sys.exit(1)
"#;

/// Where the worker runs: as the account, confined, or (tests) as the current user in a folder.
pub enum Runner {
    Account(Box<AccountRecord>),
    #[cfg(test)]
    Local(PathBuf),
    /// A worker whose script a test changed, to fail one stage.
    #[cfg(test)]
    Altered(PathBuf, String),
}

/// The `systemd-run` argv of one worker stage as the account: its slice, the system read-only,
/// only the home writable, and a runtime limit below the agent's wait.
pub fn worker_argv(acc: &AccountRecord, secs: u32) -> Result<Vec<String>> {
    account_command(
        acc,
        &AccountRun {
            unit: None,
            cwd: None,
            env: vec![("HOME", acc.account.home.clone())],
            max_secs: secs,
            properties: &["MemoryMax=128M", "TasksMax=4", "TimeoutStopSec=5s"],
            writable_home: true,
        },
        &[
            PYTHON.to_owned(),
            "-I".to_owned(),
            "-c".to_owned(),
            WORKER_SCRIPT.to_owned(),
        ],
    )
}

/// Whether this host can run the worker at all.
pub fn worker_available() -> bool {
    Path::new(PYTHON).is_file() && Path::new(SYSTEMD_RUN).is_file()
}

fn provider_gated() -> XpanelError {
    let mut e = host_gated(
        "site applications need Python 3 (/usr/bin/python3) and systemd-run on this server to change account files",
    );
    e.detail.insert("stateChanged".to_owned(), json!(false));
    e
}

impl Runner {
    fn command(&self, secs: u32) -> Result<Command> {
        match self {
            Runner::Account(acc) => {
                if !worker_available() {
                    return Err(provider_gated());
                }
                let a = &acc.account;
                let home = std::fs::symlink_metadata(&a.home).ok();
                if !home.is_some_and(|m| m.is_dir() && m.uid() == a.uid && m.gid() == a.gid) {
                    return Err(refused(
                        ErrorCode::PreconditionFailed,
                        "the account home identity could not be verified",
                        "application_home_unverified",
                    ));
                }
                let argv = worker_argv(acc, secs)?;
                let argv = crate::systemd_run::host_argv(&argv);
                let mut cmd = Command::new(&argv[0]);
                cmd.args(&argv[1..]);
                Ok(cmd)
            }
            #[cfg(test)]
            Runner::Local(home) => {
                let mut cmd = Command::new("python3");
                cmd.args(["-I", "-c", WORKER_SCRIPT]).current_dir(home);
                Ok(cmd)
            }
            #[cfg(test)]
            Runner::Altered(home, script) => {
                let mut cmd = Command::new("python3");
                cmd.args(["-I", "-c", script]).current_dir(home);
                Ok(cmd)
            }
        }
    }

    /// Runs one stage. The request line and the file bytes go on standard input, so neither a
    /// secret nor a file ever reaches an argument list.
    async fn call(&self, request: &Value, payload: &[u8], secs: u32) -> Result<Value> {
        let mut cmd = self.command(secs)?;
        cmd.env_clear()
            .env("PATH", "/usr/sbin:/usr/bin:/sbin:/bin")
            .env("LC_ALL", "C")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        let mut child = cmd.spawn().map_err(|_| provider_gated())?;
        let mut head = request.to_string().into_bytes();
        head.push(b'\n');
        let stdin = child.stdin.take();
        // What the worker has taken of the release is the progress of the job's apply.
        let write = async move {
            let Some(mut pipe) = stdin else { return };
            if pipe.write_all(&head).await.is_err() {
                return;
            }
            let mut sent = 0;
            for part in payload.chunks(PAYLOAD_PART) {
                if pipe.write_all(part).await.is_err() {
                    return;
                }
                sent += part.len() as u64;
                job_progress::bytes(sent, Some(payload.len() as u64));
            }
        };
        let stdout = child.stdout.take();
        let read = async move {
            let mut out = Vec::new();
            if let Some(pipe) = stdout {
                let _ = pipe
                    .take(MAX_REPLY_BYTES as u64 + 1)
                    .read_to_end(&mut out)
                    .await;
            }
            out
        };
        let run = async {
            let ((), out, _) = tokio::join!(write, read, child.wait());
            out
        };
        let out = tokio::time::timeout(Duration::from_secs(u64::from(secs) + 10), run)
            .await
            .map_err(|_| {
                refused(
                    ErrorCode::ServiceUnavailable,
                    "the application stage did not finish in time",
                    "application_worker_timeout",
                )
            })?;
        let reply: Option<Value> = (out.len() <= MAX_REPLY_BYTES)
            .then(|| serde_json::from_slice(&out).ok())
            .flatten();
        match reply {
            Some(r) if r["ok"] == true && r["result"].is_object() => Ok(r["result"].clone()),
            r => Err(refused(
                ErrorCode::PreconditionFailed,
                "the application files could not be changed or read",
                r.as_ref()
                    .and_then(|r| r["reason"].as_str())
                    .filter(|s| s.starts_with("application_") && s.len() <= 64)
                    .unwrap_or("application_worker_failed"),
            )),
        }
    }

    async fn observe(&self, t: &Target, active: Option<&str>) -> Result<Value> {
        let o = self
            .call(
                &json!({ "op": "observe", "root": t.root, "key": t.key, "active": active }),
                &[],
                OBSERVE_SECS,
            )
            .await?;
        observation(o).ok_or_else(|| {
            refused(
                ErrorCode::ServiceUnavailable,
                "the application files could not be read back",
                "application_observation_invalid",
            )
        })
    }
}

/// The worker's observation, checked for shape; anything else is refused.
fn observation(o: Value) -> Option<Value> {
    let ok = o["revision"].as_str().is_some_and(is_digest)
        && o["unmanagedRevision"].as_str().is_some_and(is_digest)
        && o["empty"].is_boolean()
        && o["managedClean"].is_boolean()
        && o["recoveryRequired"].is_boolean()
        && (o["installation"].is_null()
            || (o["installation"]["appId"]
                .as_str()
                .is_some_and(is_application_id)
                && o["installation"]["version"]
                    .as_str()
                    .is_some_and(is_application_version)
                && o["installation"]["files"].is_array()));
    ok.then_some(o)
}

// ---------------------------------------------------------------- Records

/// One installed application, from the summary line of its record.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Instance {
    pub domain: String,
    pub path: String,
    pub app_id: String,
    pub version: String,
    pub previous_version: Option<String>,
    pub database: Option<String>,
    pub updated_at: String,
    /// Digest of the summary line, so a root action names exactly the row it reviewed.
    pub revision: String,
    pub key: String,
}

fn is_stamp(s: &str) -> bool {
    s.len() == 24
        && s.bytes().enumerate().all(|(i, b)| match i {
            4 | 7 => b == b'-',
            10 => b == b'T',
            13 | 16 => b == b':',
            19 => b == b'.',
            23 => b == b'Z',
            _ => b.is_ascii_digit(),
        })
}

fn is_database_name(s: &str) -> bool {
    let (head, tail) = s.split_once('_').unwrap_or(("", ""));
    (1..=16).contains(&head.len())
        && head.as_bytes()[0].is_ascii_lowercase()
        && head
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        && (1..=47).contains(&tail.len())
        && tail
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

fn database_of(v: &Value) -> Option<Option<(String, String)>> {
    match v {
        Value::Null => Some(None),
        Value::Object(o) if o.len() == 2 => {
            let name = o.get("name")?.as_str().filter(|s| is_database_name(s))?;
            let user = o.get("user")?.as_str().filter(|s| is_database_name(s))?;
            Some(Some((name.to_owned(), user.to_owned())))
        }
        _ => None,
    }
}

/// The record lives in the account's home, so it is untrusted input: it only ever selects that
/// account's own objects.
pub fn parse_summary(line: &str, key: &str) -> Option<Instance> {
    let v: Value = serde_json::from_str(line).ok()?;
    let domain = v["domain"].as_str().filter(|d| {
        (1..=253).contains(&d.len())
            && d.bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'.' || b == b'-')
    })?;
    let path = v["path"]
        .as_str()
        .filter(|p| p.is_empty() || is_artifact_path(p))?;
    let previous = match &v["previousVersion"] {
        Value::Null => None,
        p => Some(p.as_str().filter(|p| is_application_version(p))?.to_owned()),
    };
    let ok = v["schemaVersion"] == 1
        && v["artifactSha256"].as_str().is_some_and(is_digest)
        && (v["config"].is_null() || v["config"].as_str().is_some_and(is_artifact_path));
    ok.then_some(())?;
    Some(Instance {
        domain: domain.to_owned(),
        path: path.to_owned(),
        app_id: v["appId"]
            .as_str()
            .filter(|a| is_application_id(a))?
            .to_owned(),
        version: v["version"]
            .as_str()
            .filter(|a| is_application_version(a))?
            .to_owned(),
        previous_version: previous,
        database: database_of(&v["database"])?.map(|(name, _)| name),
        updated_at: v["updatedAt"].as_str().filter(|s| is_stamp(s))?.to_owned(),
        revision: sha256_hex(line.as_bytes()),
        key: key.to_owned(),
    })
}

fn open_at(dir: Option<&OwnedFd>, name: &str, flags: libc::c_int) -> Option<OwnedFd> {
    let c = CString::new(name).ok()?;
    let at = dir.map_or(libc::AT_FDCWD, |d| d.as_raw_fd());
    // SAFETY: `c` is a valid C string and `at` an open descriptor or AT_FDCWD.
    let fd = unsafe { libc::openat(at, c.as_ptr(), flags | libc::O_NOFOLLOW | libc::O_CLOEXEC) };
    // SAFETY: a non-negative return is a new descriptor this function now owns.
    (fd >= 0).then(|| unsafe { OwnedFd::from_raw_fd(fd) })
}

/// Root reads only the summary line of each record, through no-follow descriptors owned by the
/// account, so a planted link or a huge record never redirects or floods the read.
pub fn read_instances(home: &Path, uid: u32) -> Vec<Instance> {
    let dir = libc::O_RDONLY | libc::O_DIRECTORY;
    let owned = |fd: &OwnedFd| {
        // SAFETY: the descriptor is open; `File` borrows it only for the metadata call.
        let f = std::mem::ManuallyDrop::new(unsafe { File::from_raw_fd(fd.as_raw_fd()) });
        f.metadata().ok().filter(|m| m.uid() == uid)
    };
    let Some(home) = home.to_str().and_then(|h| open_at(None, h, dir)) else {
        return Vec::new();
    };
    let Some(instances) = open_at(Some(&home), STORE_DIR, dir)
        .filter(|d| owned(d).is_some())
        .and_then(|store| open_at(Some(&store), "instances", dir))
        .filter(|d| owned(d).is_some())
    else {
        return Vec::new();
    };
    let Ok(entries) = std::fs::read_dir(format!("/proc/self/fd/{}", instances.as_raw_fd())) else {
        return Vec::new();
    };
    let mut names: Vec<String> = entries
        .filter_map(|e| e.ok()?.file_name().into_string().ok())
        .filter(|n| {
            n.len() == 37
                && n.ends_with(".json")
                && n[..32]
                    .bytes()
                    .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        })
        .collect();
    names.sort();
    names
        .into_iter()
        .take(MAX_INSTANCES)
        .filter_map(|name| {
            let fd = open_at(Some(&instances), &name, libc::O_RDONLY | libc::O_NONBLOCK)?;
            let meta = owned(&fd).filter(std::fs::Metadata::is_file)?;
            let _ = meta;
            let file = File::from(fd);
            let mut buf = vec![0u8; SUMMARY_BYTES];
            let n = file.read_at(&mut buf, 0).ok()?;
            let end = buf[..n].iter().position(|b| *b == b'\n')?;
            parse_summary(std::str::from_utf8(&buf[..end]).ok()?, &name[..32])
        })
        .collect()
}

/// Records whose domain the account still owns and whose name still matches that directory; a
/// tampered or stale record drops out.
pub fn owned_instances(
    acc: &AccountRecord,
    domains: &[DomainRecord],
    records: Vec<Instance>,
) -> Vec<(Instance, String)> {
    records
        .into_iter()
        .filter_map(|r| {
            let d = domains
                .iter()
                .find(|d| d.account_id == acc.account.id && d.name == r.domain)?;
            let t = target(acc, d, &read_path(Some(&r.path)).ok()?).ok()?;
            (t.key == r.key).then(|| (r, d.id.clone()))
        })
        .collect()
}

fn instance_row(i: &Instance, domain_id: &str) -> Value {
    json!({
        "domainId": domain_id, "domain": i.domain, "path": i.path, "appId": i.app_id,
        "version": i.version, "previousVersion": i.previous_version, "database": i.database,
        "updatedAt": i.updated_at,
    })
}

// ---------------------------------------------------------------- Changes

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Install,
    Update,
    Rollback,
    Remove,
}

impl Action {
    fn name(self) -> &'static str {
        match self {
            Action::Install => "install",
            Action::Update => "update",
            Action::Rollback => "rollback",
            Action::Remove => "remove",
        }
    }
}

/// The application database the API created for an install, with its one-time password.
#[derive(Clone)]
pub struct Grant {
    pub name: String,
    pub user: String,
    pub password: String,
    pub host: String,
}

/// One reviewed change of one application directory.
pub struct Change {
    pub domain_id: String,
    pub path: String,
    pub action: Action,
    pub app_id: String,
    pub version: Option<String>,
    pub expected_revision: String,
    pub expected_catalog_revision: String,
    pub grant: Option<Grant>,
}

/// `{ domainId, path?, action, appId, version (install and update), expectedRevision,
/// expectedCatalogRevision, database? }`.
pub fn read_change(body: &Value) -> Result<Change> {
    let bad = || invalid("choose an owned domain and a reviewed application change");
    let o = body.as_object().ok_or_else(bad)?;
    let action = match o.get("action").and_then(Value::as_str) {
        Some("install") => Action::Install,
        Some("update") => Action::Update,
        Some("rollback") => Action::Rollback,
        Some("remove") => Action::Remove,
        _ => return Err(bad()),
    };
    let versioned = matches!(action, Action::Install | Action::Update);
    let allowed = [
        "domainId",
        "path",
        "action",
        "appId",
        "version",
        "expectedRevision",
        "expectedCatalogRevision",
        "database",
    ];
    if o.keys().any(|k| !allowed.contains(&k.as_str()))
        || o.contains_key("version") != versioned
        || ![
            "domainId",
            "appId",
            "expectedRevision",
            "expectedCatalogRevision",
        ]
        .iter()
        .all(|k| o.contains_key(*k))
    {
        return Err(bad());
    }
    let text = |k: &str| o.get(k).and_then(Value::as_str).unwrap_or_default();
    let domain_id = text("domainId");
    if !(1..=64).contains(&domain_id.len())
        || !domain_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        || !is_application_id(text("appId"))
        || !is_digest(text("expectedRevision"))
        || !is_digest(text("expectedCatalogRevision"))
        || (versioned && !is_application_version(text("version")))
    {
        return Err(bad());
    }
    let path = match o.get("path") {
        None => String::new(),
        Some(Value::String(p)) => read_path(Some(p))?,
        Some(_) => return Err(bad()),
    };
    let grant = match o.get("database") {
        None | Some(Value::Null) => None,
        Some(Value::Object(d)) if d.len() == 4 => {
            let field = |k: &str| d.get(k).and_then(Value::as_str).unwrap_or_default();
            let password = field("password");
            if !is_database_name(field("name"))
                || !is_database_name(field("user"))
                || field("host") != "localhost"
                || !(16..=128).contains(&password.len())
                || !password
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
            {
                return Err(bad());
            }
            Some(Grant {
                name: field("name").to_owned(),
                user: field("user").to_owned(),
                password: password.to_owned(),
                host: "localhost".to_owned(),
            })
        }
        Some(_) => return Err(bad()),
    };
    Ok(Change {
        domain_id: domain_id.to_owned(),
        path,
        action,
        app_id: text("appId").to_owned(),
        version: versioned.then(|| text("version").to_owned()),
        expected_revision: text("expectedRevision").to_owned(),
        expected_catalog_revision: text("expectedCatalogRevision").to_owned(),
        grant,
    })
}

/// The installed version without its database and config: what the readback compares.
fn version_of(installation: &Value) -> Value {
    json!({
        "appId": installation["appId"], "version": installation["version"],
        "artifactSha256": installation["artifactSha256"], "files": installation["files"],
    })
}

fn file_map(files: &Value) -> std::collections::BTreeMap<String, String> {
    files
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|f| {
            Some((
                f["path"].as_str()?.to_owned(),
                f["sha256"].as_str()?.to_owned(),
            ))
        })
        .collect()
}

/// What the files of one change must read back as.
struct Plan {
    next: Option<Value>,
    database: Value,
    config: Value,
    prior: Value,
}

/// True when `obs` is exactly the planned result of the change from `before`.
fn is_expected(obs: &Value, plan: &Plan, before: &Value) -> bool {
    if obs["recoveryRequired"] != false || obs["managedClean"] != true {
        return false;
    }
    let Some(next) = &plan.next else {
        // A removal keeps what the site owner added, so a kept directory may become unmanaged.
        return obs["installation"].is_null();
    };
    let i = &obs["installation"];
    obs["unmanagedRevision"] == before["unmanagedRevision"]
        && version_of(i) == *next
        && i["previous"] == plan.prior
        && i["database"] == plan.database
        && i["config"] == plan.config
}

/// The fixed placeholders; the values are URL-safe text, so a template needs no quoting rules.
fn render_config(template: &[u8], grant: Option<&Grant>) -> Result<Vec<u8>> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let bad = || {
        refused(
            ErrorCode::PreconditionFailed,
            "the application config template is invalid",
            "application_config_invalid",
        )
    };
    let text = std::str::from_utf8(template).map_err(|_| bad())?;
    let re = RE.get_or_init(|| Regex::new(r"__XPANEL_([A-Z0-9_]{1,32})__").expect("static regex"));
    let mut out = String::with_capacity(text.len());
    let mut last = 0;
    for c in re.captures_iter(text) {
        let whole = c.get(0).expect("match");
        let name = &c[1];
        let value = match (name, grant) {
            (
                "SECRET_1" | "SECRET_2" | "SECRET_3" | "SECRET_4" | "SECRET_5" | "SECRET_6"
                | "SECRET_7" | "SECRET_8",
                _,
            ) => random_token()?,
            ("DB_NAME", Some(g)) => g.name.clone(),
            ("DB_USER", Some(g)) => g.user.clone(),
            ("DB_PASSWORD", Some(g)) => g.password.clone(),
            ("DB_HOST", Some(g)) => g.host.clone(),
            _ => return Err(bad()),
        };
        out.push_str(&text[last..whole.start()]);
        out.push_str(&value);
        last = whole.end();
    }
    out.push_str(&text[last..]);
    Ok(out.into_bytes())
}

fn random_token() -> Result<String> {
    let mut raw = [0u8; 32];
    File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut raw))
        .map_err(|_| {
            refused(
                ErrorCode::ServiceUnavailable,
                "no random source is available",
                "application_random_unavailable",
            )
        })?;
    Ok(base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(raw))
}

fn find_release<'a>(
    catalog: &'a Catalog,
    app_id: &str,
    version: &str,
) -> Result<&'a site_software::Release> {
    let release = catalog
        .applications
        .iter()
        .find(|a| a.id == app_id)
        .and_then(|a| a.releases.iter().find(|r| r.version == version))
        .ok_or_else(|| {
            refused(
                ErrorCode::NotFound,
                "the application release is not in the signed catalog",
                "application_not_in_catalog",
            )
        })?;
    if version_key(&xpanel_os::panel_release::version())
        < version_key(&release.minimum_panel_version)
    {
        return Err(refused(
            ErrorCode::PreconditionFailed,
            "the application release requires a newer panel version",
            "application_panel_too_old",
        ));
    }
    Ok(release)
}

/// Where a release is stored on this server; root uploads it in WHM Site Software first.
fn stored_release(paths: &CatalogPaths, release: &site_software::Release) -> Result<PathBuf> {
    let stored = site_software::stored_path(paths, &release.artifact.sha256);
    if !stored.is_file() {
        return Err(refused(
            ErrorCode::PreconditionFailed,
            "this application release is not stored on this server; upload it in WHM Site Software first",
            "application_artifact_missing",
        ));
    }
    Ok(stored)
}

fn artifact_invalid() -> XpanelError {
    refused(
        ErrorCode::PreconditionFailed,
        "the stored application release does not match the signed catalog",
        "application_artifact_invalid",
    )
}

/// The verified release and the bytes of the files a change writes, read only after the whole
/// release matched its signed digest again.
fn load_release(
    paths: &CatalogPaths,
    release: &site_software::Release,
    app_id: &str,
    version: &str,
) -> Result<(site_software::Artifact, File)> {
    let stored = stored_release(paths, release)?;
    let artifact = site_software::verify_artifact(&stored, &release.artifact, app_id, version)
        .map_err(|_| artifact_invalid())?;
    let file = File::open(&stored).map_err(|_| {
        refused(
            ErrorCode::PreconditionFailed,
            "the stored application release could not be read",
            "application_artifact_invalid",
        )
    })?;
    Ok((artifact, file))
}

fn read_range(file: &File, offset: u64, bytes: u64) -> Result<Vec<u8>> {
    let mut buf = vec![0u8; usize::try_from(bytes).unwrap_or(usize::MAX)];
    file.read_exact_at(&mut buf, offset).map_err(|_| {
        refused(
            ErrorCode::PreconditionFailed,
            "the stored application release could not be read",
            "application_artifact_invalid",
        )
    })?;
    Ok(buf)
}

fn conflict(message: &str) -> XpanelError {
    xpanel_err_detail(
        ErrorCode::Conflict,
        message,
        &[("stateChanged", json!(false))],
    )
}

/// The stored catalog a change reads; a removal may use an expired one, since it reads no
/// release from it.
async fn read_catalog(paths: &CatalogPaths, action: Action) -> Result<Catalog> {
    let paths = paths.clone();
    tokio::task::spawn_blocking(move || {
        if action == Action::Remove {
            site_software::removal_catalog(&paths)
        } else {
            site_software::stored_catalog(&paths)
        }
    })
    .await
    .map_err(|_| invalid("the catalog read failed"))?
    .map_err(catalog_gated)
}

/// The database of an install: the one the API created, exactly when the release asks for one.
/// Without it the API is told the name to create (`application_database_required`).
fn install_database(acc: &AccountRecord, needs: bool, grant: Option<&Grant>) -> Result<Value> {
    let username = &acc.account.username;
    match (needs, grant) {
        (true, None) => {
            let name = format!(
                "{username}_app{}",
                &uuid::Uuid::new_v4().simple().to_string()[..8]
            );
            Err(xpanel_err_detail(
                ErrorCode::PreconditionFailed,
                "this application needs a database; create it, then send the change again",
                &[
                    ("stateChanged", json!(false)),
                    ("reason", json!("application_database_required")),
                    ("accountId", json!(acc.account.id)),
                    ("database", json!({ "name": name, "user": name })),
                ],
            ))
        }
        (true, Some(g)) => {
            if !g.name.starts_with(&format!("{username}_"))
                || !g.user.starts_with(&format!("{username}_"))
            {
                return Err(invalid(
                    "the application database must belong to this account",
                ));
            }
            Ok(json!({ "name": g.name, "user": g.user }))
        }
        (false, Some(_)) => Err(invalid(
            "only the install of an application that needs a database takes one",
        )),
        (false, None) => Ok(Value::Null),
    }
}

/// The application directories with a change checked or running, and the accounts with a database
/// export. A second change of one directory answers at once instead of reading the first one's
/// journal as an interrupted change.
fn busy_targets() -> &'static std::sync::Mutex<std::collections::HashSet<String>> {
    static BUSY: OnceLock<std::sync::Mutex<std::collections::HashSet<String>>> = OnceLock::new();
    BUSY.get_or_init(Default::default)
}

/// Keeps one application directory, or what else `claim` is given, busy until it is dropped.
pub(crate) struct Busy(String);

impl Busy {
    fn take(acc: &AccountRecord, t: &Target) -> Result<Self> {
        Self::claim(format!("{}/{}", acc.account.home, t.root)).ok_or_else(|| {
            refused(
                ErrorCode::Conflict,
                "a change of this application directory is already running",
                "application_change_running",
            )
        })
    }

    /// `None` while `key` is busy.
    pub(crate) fn claim(key: String) -> Option<Self> {
        let free = busy_targets()
            .lock()
            .expect("busy targets")
            .insert(key.clone());
        free.then(|| Self(key))
    }
}

impl Drop for Busy {
    fn drop(&mut self) {
        busy_targets().lock().expect("busy targets").remove(&self.0);
    }
}

/// A change that passed the checks its request answers at once, ready to run as a job.
pub struct Checked {
    change: Change,
    target: Target,
    /// The target as the request read it; the job snapshots only this state.
    before: Value,
    version: Option<String>,
    release: Option<site_software::Release>,
    busy: Busy,
}

impl Checked {
    /// The kind of the change's job.
    pub fn kind(&self) -> &'static str {
        match self.change.action {
            Action::Install => "application.install",
            Action::Update => "application.update",
            Action::Rollback => "application.rollback",
            Action::Remove => "application.remove",
        }
    }

    /// The job's planned steps; a removal reads no release.
    pub fn steps(&self) -> &'static [&'static str] {
        if self.release.is_some() {
            &["release", "snapshot", "apply", "readback", "commit"]
        } else {
            &["snapshot", "apply", "readback", "commit"]
        }
    }

    /// One English line for the jobs list.
    pub fn summary(&self) -> String {
        let (c, t) = (&self.change, &self.target);
        let at = if t.path.is_empty() {
            t.domain.clone()
        } else {
            format!("{}/{}", t.domain, t.path)
        };
        let version = self.version.as_deref().unwrap_or_default();
        match c.action {
            Action::Install => format!("Install {} {version} on {at}", c.app_id),
            Action::Update => format!("Update {} to {version} on {at}", c.app_id),
            Action::Rollback => format!("Roll back {} to {version} on {at}", c.app_id),
            Action::Remove => format!("Remove {} from {at}", c.app_id),
        }
    }
}

/// The checks of one reviewed change that its request answers at once, before any file
/// changes: the catalog and target revisions it was reviewed against, the installed
/// application, the signed release stored on this server, and the database the API names for an
/// install (`application_database_required` tells it the name to create).
pub async fn check_change(
    runner: &Runner,
    paths: &CatalogPaths,
    acc: &AccountRecord,
    t: &Target,
    change: Change,
) -> Result<Checked> {
    let busy = Busy::take(acc, t)?;
    let action = change.action;
    let catalog = read_catalog(paths, action).await?;
    if change.expected_catalog_revision != catalog.revision {
        return Err(conflict(
            "the signed application catalog changed; review it again",
        ));
    }
    let before = runner.observe(t, None).await?;
    let installed = &before["installation"];
    if before["revision"] != change.expected_revision.as_str() {
        return Err(conflict("the application target changed; read it again"));
    }
    if before["recoveryRequired"] == true {
        return Err(refused(
            ErrorCode::PreconditionFailed,
            "a previous application change needs recovery first",
            "application_recovery_required",
        ));
    }
    if before["managedClean"] != true && action != Action::Remove {
        return Err(refused(
            ErrorCode::PreconditionFailed,
            "application files were changed outside this tool",
            "application_files_modified",
        ));
    }
    if action == Action::Install && installed.is_null() && before["empty"] != true {
        return Err(refused(
            ErrorCode::PreconditionFailed,
            "the install directory already has files",
            "application_target_not_empty",
        ));
    }
    if (action == Action::Install) != installed.is_null()
        || (action != Action::Install && installed["appId"] != change.app_id.as_str())
    {
        return Err(refused(
            ErrorCode::PreconditionFailed,
            "the selected action does not match the installed application",
            "application_action_mismatch",
        ));
    }
    let current_version = installed["version"].as_str().unwrap_or_default();
    let version = match action {
        Action::Install => change.version.clone(),
        Action::Update => {
            let v = change.version.clone().unwrap_or_default();
            if version_key(&v) <= version_key(current_version) {
                return Err(conflict("an update must select a newer signed version"));
            }
            Some(v)
        }
        Action::Rollback => {
            let prior = installed["previous"]["version"]
                .as_str()
                .filter(|p| version_key(p) < version_key(current_version))
                .ok_or_else(|| {
                    refused(
                        ErrorCode::PreconditionFailed,
                        "no prior verified version is available for rollback",
                        "application_rollback_unavailable",
                    )
                })?;
            Some(prior.to_owned())
        }
        Action::Remove => None,
    };
    let release = match &version {
        Some(v) => {
            let release = find_release(&catalog, &change.app_id, v)?.clone();
            if action == Action::Rollback
                && installed["previous"]["artifactSha256"] != release.artifact.sha256.as_str()
            {
                return Err(conflict(
                    "the prior application release no longer matches the signed catalog",
                ));
            }
            stored_release(paths, &release)?;
            Some(release)
        }
        None => None,
    };
    match (action, &release) {
        (Action::Install, Some(r)) => {
            // The header names the database; the job verifies the whole release before use.
            let stored = stored_release(paths, r)?;
            let needs =
                tokio::task::spawn_blocking(move || site_software::stored_needs_database(&stored))
                    .await
                    .map_err(|_| invalid("the release read failed"))?
                    .map_err(|_| artifact_invalid())?;
            install_database(acc, needs, change.grant.as_ref())?;
        }
        _ if change.grant.is_some() => {
            return Err(invalid(
                "only the install of an application that needs a database takes one",
            ));
        }
        _ => {}
    }
    Ok(Checked {
        change,
        target: t.clone(),
        before,
        version,
        release,
        busy,
    })
}

/// Runs a checked change to the end, as the account, in the job its request started: verify the
/// release, snapshot, apply, read back, commit. Changes run one at a time on this server, and
/// the catalog and the target must still be what the request checked. A failure after the
/// snapshot runs recovery, and the error says what the files are now. The result is the
/// application as the change left it, and the database a removal returns to the API to retire.
pub async fn run_change(
    runner: &Runner,
    paths: &CatalogPaths,
    acc: &AccountRecord,
    checked: Checked,
) -> Result<Value> {
    let _held = change_lock().lock().await;
    let Checked {
        change,
        target: t,
        before,
        version,
        release,
        busy: _busy,
    } = checked;
    let t = &t;
    let action = change.action;
    if read_catalog(paths, action).await?.revision != change.expected_catalog_revision {
        return Err(conflict(
            "the signed application catalog changed; review it again",
        ));
    }
    let installed = &before["installation"];
    let loaded = match release {
        Some(release) => {
            job_progress::phase("release");
            let (paths, app) = (paths.clone(), change.app_id.clone());
            let v = version.clone().unwrap_or_default();
            Some(
                tokio::task::spawn_blocking(move || {
                    load_release(&paths, &release, &app, &v).map(|(a, f)| (a, f, release))
                })
                .await
                .map_err(|_| invalid("the release read failed"))??,
            )
        }
        None => None,
    };
    let database = match (action, &loaded) {
        (Action::Install, Some((artifact, _, _))) => {
            install_database(acc, artifact.database, change.grant.as_ref())?
        }
        (Action::Remove, _) => installed["database"].clone(),
        _ => Value::Null,
    };
    let config = match (action, &loaded) {
        (Action::Install, Some((artifact, _, _))) => artifact
            .config
            .as_ref()
            .map_or(Value::Null, |(p, _)| json!(p)),
        _ => installed["config"].clone(),
    };
    let next = loaded.as_ref().map(|(artifact, _, release)| {
        json!({
            "appId": change.app_id, "version": version, "artifactSha256": release.artifact.sha256,
            "files": artifact.files.iter().map(|f| json!({
                "path": f.path, "sha256": f.sha256, "bytes": f.bytes, "mode": "0644",
            })).collect::<Vec<_>>(),
        })
    });
    let prior = if installed.is_null() {
        Value::Null
    } else {
        version_of(installed)
    };
    let plan = Plan {
        next: next.clone(),
        database: if action == Action::Install {
            database.clone()
        } else {
            installed["database"].clone()
        },
        config: config.clone(),
        prior: prior.clone(),
    };
    let record = match &next {
        Some(n) => format!(
            "{}\n{}\n",
            json!({
                "schemaVersion": 1, "domain": t.domain, "path": t.path, "appId": n["appId"],
                "version": n["version"], "previousVersion": prior["version"].clone(),
                "artifactSha256": n["artifactSha256"], "database": plan.database,
                "config": config, "updatedAt": now_iso_millis_utc(),
            }),
            json!({ "files": n["files"], "previous": prior })
        ),
        None => String::new(),
    };
    let current = file_map(&installed["files"]);
    let wanted = file_map(next.as_ref().map_or(&Value::Null, |n| &n["files"]));
    let touches_config = matches!(action, Action::Install | Action::Remove);
    let mut changed: Vec<String> = current
        .keys()
        .chain(wanted.keys())
        .filter(|p| current.get(*p) != wanted.get(*p))
        .cloned()
        .collect();
    let mut fresh: Vec<String> = wanted
        .keys()
        .filter(|p| !current.contains_key(*p))
        .cloned()
        .collect();
    if let (true, Some(c)) = (touches_config, config.as_str()) {
        changed.push(c.to_owned());
        if action == Action::Install {
            fresh.push(c.to_owned());
        }
    }
    changed.sort();
    changed.dedup();
    let mut remove: Vec<String> = current
        .keys()
        .filter(|p| !wanted.contains_key(*p))
        .cloned()
        .collect();
    if let (Action::Remove, Some(c)) = (action, config.as_str()) {
        remove.push(c.to_owned());
    }
    // The bytes each written file needs, from the verified release, plus the rendered config.
    let (writes, payload) = match &loaded {
        Some((artifact, file, _)) => {
            let mut rows = Vec::new();
            let mut payload = Vec::new();
            for f in artifact
                .files
                .iter()
                .filter(|f| current.get(&f.path) != Some(&f.sha256))
            {
                payload.extend(read_range(file, f.offset, f.bytes)?);
                rows.push(
                    json!({ "path": f.path, "sha256": f.sha256, "bytes": f.bytes, "mode": "0644" }),
                );
            }
            if let (Action::Install, Some((path, template))) = (action, &artifact.config) {
                let t = artifact
                    .files
                    .iter()
                    .find(|f| &f.path == template)
                    .ok_or_else(|| invalid("the config template is not in the release"))?;
                let rendered =
                    render_config(&read_range(file, t.offset, t.bytes)?, change.grant.as_ref())?;
                rows.push(json!({
                    "path": path, "sha256": sha256_hex(&rendered), "bytes": rendered.len(), "mode": CONFIG_MODE,
                }));
                payload.extend(rendered);
            }
            (rows, payload)
        }
        None => (Vec::new(), Vec::new()),
    };
    let tx = uuid::Uuid::new_v4().to_string();
    let base = json!({ "root": t.root, "key": t.key, "transactionId": tx });
    let with = |extra: Value| {
        let mut m: Map<String, Value> = base.as_object().cloned().unwrap_or_default();
        m.extend(extra.as_object().cloned().unwrap_or_default());
        Value::Object(m)
    };
    // The target must still be what the request checked when the snapshot starts.
    job_progress::phase("snapshot");
    if runner.observe(t, None).await? != before {
        return Err(conflict(
            "the application target changed before the snapshot",
        ));
    }
    runner
        .call(
            &with(json!({
                "op": "snapshot", "beforeRevision": before["revision"],
                "next": sha256_hex(record.as_bytes()),
                "database": if action == Action::Install { database.clone() } else { Value::Null },
                "paths": changed, "fresh": fresh,
            })),
            &[],
            OBSERVE_SECS,
        )
        .await?;
    let mut commit_attempted = false;
    let outcome: Result<Value> = async {
        job_progress::phase("apply");
        if runner.observe(t, Some(&tx)).await? != before {
            return Err(conflict(
                "the application target changed after the snapshot",
            ));
        }
        runner
            .call(
                &with(
                    json!({ "op": "apply", "write": writes, "remove": remove, "manifest": record }),
                ),
                &payload,
                APPLY_SECS,
            )
            .await?;
        job_progress::phase("readback");
        let readback = runner.observe(t, Some(&tx)).await?;
        if !is_expected(&readback, &plan, &before) {
            return Err(refused(
                ErrorCode::ServiceUnavailable,
                "the application files did not read back as planned",
                "application_readback_unverified",
            ));
        }
        commit_attempted = true;
        job_progress::phase("commit");
        runner
            .call(&with(json!({ "op": "commit" })), &[], COMMIT_SECS)
            .await?;
        let after = runner.observe(t, None).await?;
        if after["revision"] != readback["revision"] {
            return Err(refused(
                ErrorCode::ServiceUnavailable,
                "the committed application could not be verified",
                "application_commit_unverified",
            ));
        }
        Ok(after)
    }
    .await;
    let after = match outcome {
        Ok(after) => after,
        Err(e) => {
            return Err(recover_after(
                runner,
                &with(json!({ "op": "recover" })),
                commit_attempted,
                e,
            )
            .await);
        }
    };
    Ok(json!({
        "application": {
            "action": action.name(), "appId": change.app_id, "version": version,
            "domainId": t.domain_id, "path": t.path, "revision": after["revision"],
            "artifactSha256": next.as_ref().map_or(Value::Null, |n| n["artifactSha256"].clone()),
        },
        "retired": if action == Action::Remove { database } else { Value::Null },
    }))
}

/// Recovery after a failed stage: the error then says whether the files are back as they were.
async fn recover_after(
    runner: &Runner,
    request: &Value,
    commit_attempted: bool,
    error: XpanelError,
) -> XpanelError {
    job_progress::phase("recover");
    let state = match runner.call(request, &[], APPLY_SECS).await {
        Ok(r) => match r["state"].as_str() {
            Some("none") if commit_attempted => "committed",
            Some("none") => "not_started",
            Some("committed") => "committed",
            Some("restored") => "restored",
            Some("not_started") => "not_started",
            _ => "unknown",
        },
        Err(_) => "unknown",
    };
    let mut e = error;
    e.detail.insert("recovery".to_owned(), json!(state));
    match state {
        "restored" | "not_started" => {
            e.detail.insert("stateChanged".to_owned(), json!(false));
            e
        }
        "committed" => {
            e.detail.insert("stateChanged".to_owned(), json!(true));
            e.detail
                .insert("verificationRequired".to_owned(), json!(true));
            e
        }
        _ => xpanel_err_detail(
            ErrorCode::ServiceUnavailable,
            "the application change stopped and its recovery could not be verified; use Recover",
            &[
                ("stateChanged", json!(true)),
                ("unknownOutcome", json!(true)),
                ("reason", json!("application_recovery_required")),
            ],
        ),
    }
}

/// Recovers the journals a lost process left on one target. `discard` names the databases of
/// installs that were rolled back, which the API removes.
pub async fn recover(runner: &Runner, t: &Target) -> Result<Value> {
    let _held = change_lock().lock().await;
    let pending = runner
        .call(
            &json!({ "op": "pending", "root": t.root, "key": t.key }),
            &[],
            OBSERVE_SECS,
        )
        .await?;
    let list = pending["transactions"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let mut results = Vec::new();
    let mut discard = Vec::new();
    for item in list.iter().take(32) {
        let Some(tx) = item["transactionId"].as_str() else {
            continue;
        };
        let r = runner
            .call(
                &json!({ "op": "recover", "root": t.root, "key": t.key, "transactionId": tx }),
                &[],
                APPLY_SECS,
            )
            .await;
        let state = match r.as_ref().ok().and_then(|r| r["state"].as_str()) {
            Some("none") if !item["expectedCommittedRevision"].is_null() => "committed",
            Some("none") => "not_started",
            Some("committed") => "committed",
            Some("restored") => "restored",
            Some("not_started") => "not_started",
            _ => "unknown",
        };
        let observed = runner.observe(t, None).await.ok();
        let verified =
            state != "unknown" && observed.is_some_and(|o| o["recoveryRequired"] == false);
        if verified
            && state != "committed"
            && let Ok(r) = &r
            && database_of(&r["database"]).flatten().is_some()
        {
            discard.push(r["database"].clone());
        }
        results.push(json!({ "transactionId": tx, "state": state, "verified": verified }));
    }
    Ok(json!({ "results": results, "discard": discard }))
}

// ---------------------------------------------------------------- Views

/// The account's active sites, by name.
pub fn sites(acc: &AccountRecord, domains: Vec<DomainRecord>) -> Vec<DomainRecord> {
    let mut owned: Vec<DomainRecord> = domains
        .into_iter()
        .filter(|d| d.account_id == acc.account.id && !d.suspended)
        .collect();
    owned.sort_by(|a, b| a.name.cmp(&b.name));
    owned.truncate(1000);
    owned
}

fn unavailable_target(domain_id: &str, path: &str, reason: &str) -> Value {
    json!({
        "domainId": domain_id, "path": path, "state": "unavailable", "reason": reason,
        "revision": null, "installation": null, "recoveryRequired": null, "modified": null,
        "writesAvailable": false,
    })
}

/// The catalog part of the view, and whether a removal may still bind to an expired catalog.
fn catalog_part(paths: &CatalogPaths) -> (Value, Option<String>, bool) {
    match site_software::stored_catalog(paths) {
        Ok(c) => (
            json!({
                "state": "read", "reason": null, "revision": c.revision, "sequence": c.sequence,
                "expiresAt": c.expires_at,
                "applications": c.applications.iter().map(|a| json!({
                    "id": a.id, "name": a.name,
                    "versions": a.releases.iter().map(|r| r.version.clone()).collect::<Vec<_>>(),
                })).collect::<Vec<_>>(),
            }),
            Some(c.revision),
            true,
        ),
        Err(e) => {
            let configured = e.detail.get("reason").and_then(Value::as_str)
                != Some("application_catalog_unavailable");
            let unread = |reason: &str| {
                json!({ "state": "unavailable", "reason": reason, "revision": null, "sequence": null,
                    "expiresAt": null, "applications": [] })
            };
            // Only a date stands between the owner and removal: the revision is what the
            // removal binds to.
            match configured
                .then(|| site_software::removal_catalog(paths).ok())
                .flatten()
            {
                Some(held) => {
                    let mut v = unread("expired");
                    v["revision"] = json!(held.revision);
                    v["sequence"] = json!(held.sequence);
                    v["expiresAt"] = json!(held.expires_at);
                    (v, Some(held.revision), false)
                }
                None => (
                    unread(if configured {
                        "not-verified"
                    } else {
                        "not-configured"
                    }),
                    None,
                    false,
                ),
            }
        }
    }
}

/// The selected target: its revision and installation as the worker reads them.
async fn selected(
    runner: &Runner,
    acc: &AccountRecord,
    domain: &DomainRecord,
    path: &str,
    catalog_ok: bool,
) -> Value {
    if !catalog_ok {
        return unavailable_target(&domain.id, path, "application_catalog_unavailable");
    }
    let observed = match target(acc, domain, path) {
        Ok(t) => runner.observe(&t, None).await,
        Err(e) => Err(e),
    };
    match observed {
        Ok(o) => {
            let i = &o["installation"];
            json!({
                "domainId": domain.id, "path": path, "state": "read", "reason": null,
                "revision": o["revision"],
                "installation": if i.is_null() { Value::Null } else {
                    json!({ "appId": i["appId"], "version": i["version"], "previousVersion": i["previous"]["version"] })
                },
                "recoveryRequired": o["recoveryRequired"],
                "modified": o["managedClean"] == false,
                "writesAvailable": o["recoveryRequired"] == false,
            })
        }
        Err(e) => {
            let reason = match e.detail.get("reason").and_then(Value::as_str) {
                Some(r) if r.starts_with("application_") => r.to_owned(),
                _ => "application_provider_unavailable".to_owned(),
            };
            unavailable_target(&domain.id, path, &reason)
        }
    }
}

/// `GET /accounts/{u}/applications[?domainId&path]`: the account's sites, installed
/// applications, the verified catalog (every application; the API keeps those root offers),
/// and the selected target.
pub async fn account_view(
    runner: &Runner,
    paths: &CatalogPaths,
    acc: &AccountRecord,
    domains: Vec<DomainRecord>,
    selection: Option<(String, String)>,
) -> Result<Value> {
    if acc.account.status != AccountStatus::Active {
        return Err(refused(
            ErrorCode::Forbidden,
            "this account is not active",
            "application_account_inactive",
        ));
    }
    let owned = sites(acc, domains);
    let chosen = match &selection {
        Some((id, _)) => Some(owned.iter().find(|d| &d.id == id).cloned().ok_or_else(|| {
            refused(
                ErrorCode::NotFound,
                "the domain is not an active site of this account",
                "application_domain_not_found",
            )
        })?),
        None => None,
    };
    let (catalog, revision, _) = {
        let paths = paths.clone();
        tokio::task::spawn_blocking(move || catalog_part(&paths))
            .await
            .map_err(|_| invalid("the catalog read failed"))?
    };
    let (home, uid) = (PathBuf::from(&acc.account.home), acc.account.uid);
    let records = tokio::task::spawn_blocking(move || read_instances(&home, uid))
        .await
        .unwrap_or_default();
    let instances: Vec<Value> = owned_instances(acc, &owned, records)
        .iter()
        .map(|(i, id)| instance_row(i, id))
        .collect();
    let selected = match (chosen, &selection) {
        (Some(d), Some((_, path))) => selected(runner, acc, &d, path, revision.is_some()).await,
        _ => Value::Null,
    };
    Ok(json!({
        "context": { "accountId": acc.account.id, "username": acc.account.username },
        "catalog": catalog,
        "domains": owned
            .iter()
            .map(|d| json!({ "id": d.id, "name": d.name, "docRoot": d.served_folder() }))
            .collect::<Vec<_>>(),
        "instances": instances,
        "selected": selected,
    }))
}

/// `GET /host/site-software/target?domainId&path` (root): one site's application target, for
/// the one-click install and the installed-software actions.
pub async fn target_view(
    runner: &Runner,
    paths: &CatalogPaths,
    acc: &AccountRecord,
    domain: &DomainRecord,
    path: &str,
) -> Value {
    let (catalog, revision, current) = {
        let paths = paths.clone();
        tokio::task::spawn_blocking(move || catalog_part(&paths))
            .await
            .unwrap_or((Value::Null, None, false))
    };
    let _ = catalog;
    let s = if acc.account.status == AccountStatus::Active {
        selected(runner, acc, domain, path, revision.is_some()).await
    } else {
        unavailable_target(&domain.id, path, "application_account_inactive")
    };
    json!({
        "username": acc.account.username, "accountId": acc.account.id,
        "domainId": domain.id, "domain": domain.name, "path": path,
        "state": s["state"], "reason": s["reason"], "revision": s["revision"],
        "catalogRevision": revision, "catalogCurrent": current,
        "installation": s["installation"], "recoveryRequired": s["recoveryRequired"],
        "modified": s["modified"], "writesAvailable": s["writesAvailable"],
    })
}

/// `GET /host/site-software/instances` (root): every account's installed applications.
pub fn all_instances(accounts: &[AccountRecord], domains: &[DomainRecord]) -> Value {
    let mut accounts: Vec<&AccountRecord> = accounts.iter().collect();
    accounts.sort_by(|a, b| a.account.username.cmp(&b.account.username));
    let rows: Vec<Value> = accounts
        .into_iter()
        .flat_map(|acc| {
            let records = read_instances(Path::new(&acc.account.home), acc.account.uid);
            owned_instances(acc, domains, records)
                .into_iter()
                .map(|(i, id)| {
                    let mut row = instance_row(&i, &id);
                    row["username"] = json!(acc.account.username);
                    row["accountId"] = json!(acc.account.id);
                    row["revision"] = json!(i.revision);
                    row["accountStatus"] = json!(acc.account.status);
                    row
                })
                .collect::<Vec<_>>()
        })
        .collect();
    json!({ "instances": rows })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::site_software::tests::{sandbox, signer};
    use ed25519_dalek::Signer;
    use std::os::unix::fs::PermissionsExt;

    const DOM: &str = "11111111-1111-4111-8111-111111111111";

    fn account_at(home: &Path) -> AccountRecord {
        let mut acc = crate::account_software::tests::account();
        acc.account.home = home.to_string_lossy().into_owned();
        acc
    }

    fn domain(acc: &AccountRecord, doc_root: &str) -> DomainRecord {
        serde_json::from_value(json!({
            "id": DOM, "accountId": acc.account.id, "name": "alice.example.test",
            "kind": "primary", "docRoot": doc_root, "siteType": "php",
        }))
        .unwrap()
    }

    /// A release with two files, a config template and, when asked, a database.
    fn release(version: &str, index: &[u8], database: bool) -> Vec<u8> {
        let template: &[u8] =
            b"db=__XPANEL_DB_NAME__ user=__XPANEL_DB_USER__ pw=__XPANEL_DB_PASSWORD__ key=__XPANEL_SECRET_1__\n";
        let files: [(&str, &[u8]); 3] = [
            ("config.sample", template),
            ("index.php", index),
            ("lib/app.php", b"<?php // app\n"),
        ];
        let rows: Vec<String> = files
            .iter()
            .map(|(p, b)| {
                format!(
                    r#"{{"path":"{p}","sha256":"{}","bytes":{},"mode":"0644"}}"#,
                    sha256_hex(b),
                    b.len()
                )
            })
            .collect();
        let config = if database {
            r#"{"path":"config.php","template":"config.sample"}"#
        } else {
            "null"
        };
        let mut out = format!(
            r#"{{"schemaVersion":1,"appId":"demo","version":"{version}","setup":{{"database":{database},"config":{config}}},"files":[{}]}}"#,
            rows.join(",")
        )
        .into_bytes();
        out.push(b'\n');
        for (_, b) in files {
            out.extend_from_slice(b);
        }
        out
    }

    /// Signs a catalog of `releases` (newest first) and stores each release under its digest.
    fn publish(paths: &CatalogPaths, releases: &[(&str, &[u8])]) -> String {
        let now = time::OffsetDateTime::now_utc();
        let stamp = |t: time::OffsetDateTime| {
            format!(
                "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.000Z",
                t.year(),
                u8::from(t.month()),
                t.day(),
                t.hour(),
                t.minute(),
                t.second()
            )
        };
        let rows: Vec<String> = releases
            .iter()
            .map(|(v, a)| {
                format!(
                    r#"{{"version":"{v}","minimumPanelVersion":"0.1.0","artifact":{{"format":"xpanel-files-v1","sha256":"{}","bytes":{}}}}}"#,
                    sha256_hex(a),
                    a.len()
                )
            })
            .collect();
        let payload = format!(
            r#"{{"schemaVersion":1,"sequence":5,"issuedAt":"{}","expiresAt":"{}","applications":[{{"id":"demo","name":"Demo CMS","releases":[{}]}}]}}"#,
            stamp(now - time::Duration::minutes(1)),
            stamp(now + time::Duration::days(7)),
            rows.join(",")
        );
        let mut signed = b"xpanel-application-catalog-v1\n".to_vec();
        signed.extend_from_slice(payload.as_bytes());
        let envelope = json!({
            "keyId": "rel-1", "payload": payload,
            "signature": hex::encode(signer().sign(&signed).to_bytes()),
        })
        .to_string();
        let catalog = site_software::import_catalog(paths, &envelope).unwrap();
        let store = paths.dir.join("artifacts");
        std::fs::create_dir_all(&store).unwrap();
        for (_, a) in releases {
            std::fs::write(store.join(sha256_hex(a)), a).unwrap();
        }
        catalog.revision
    }

    fn change(action: &str, version: Option<&str>, rev: &str, catalog: &str, path: &str) -> Change {
        let mut body = json!({
            "domainId": DOM, "path": path, "action": action, "appId": "demo",
            "expectedRevision": rev, "expectedCatalogRevision": catalog,
        });
        if let Some(v) = version {
            body["version"] = json!(v);
        }
        read_change(&body).unwrap()
    }

    fn grant() -> Grant {
        Grant {
            name: "alice_appdeadbeef".into(),
            user: "alice_appdeadbeef".into(),
            password: "p4ssw0rd-only-on-stdin-xyz".into(),
            host: "localhost".into(),
        }
    }

    /// Checks a change and runs it here to its end, as the job of its request would.
    async fn run(
        runner: &Runner,
        paths: &CatalogPaths,
        acc: &AccountRecord,
        t: &Target,
        c: Change,
    ) -> Result<Value> {
        let checked = check_change(runner, paths, acc, t, c).await?;
        run_change(runner, paths, acc, checked).await
    }

    #[test]
    fn the_worker_runs_as_the_account_in_its_sandbox_with_no_secret_in_argv() {
        let acc = crate::account_software::tests::account();
        let argv = worker_argv(&acc, 110).unwrap();
        assert_eq!(argv[0], SYSTEMD_RUN);
        for want in [
            "--uid=2001",
            "--gid=2001",
            "--property=Slice=xpanel-2001.slice",
            "--property=NoNewPrivileges=yes",
            "--property=ProtectSystem=strict",
            "--property=ReadWritePaths=/home/alice",
            "--property=RuntimeMaxSec=110s",
            "--property=MemoryMax=128M",
            "--working-directory=/home/alice",
            "--pipe",
        ] {
            assert!(argv.iter().any(|a| a == want), "{want} missing in {argv:?}");
        }
        let at = argv.iter().position(|a| a == "--").unwrap();
        assert_eq!(&argv[at + 1..at + 4], [PYTHON, "-I", "-c"]);
        assert_eq!(
            argv.len(),
            at + 5,
            "the request travels on stdin, not in argv"
        );
        let mut root = acc.clone();
        root.account.uid = 0;
        assert!(worker_argv(&root, 50).is_err());
    }

    #[test]
    fn paths_and_targets_stay_under_the_document_root_in_the_home() {
        assert_eq!(read_path(None).unwrap(), "");
        assert_eq!(read_path(Some("blog/v2")).unwrap(), "blog/v2");
        for bad in [
            "../x",
            "a/../b",
            "/abs",
            ".well-known",
            "CGI-BIN/x",
            ".ssh",
            "a//b",
            "a b",
        ] {
            assert_eq!(
                read_path(Some(bad)).unwrap_err().code,
                ErrorCode::Validation,
                "{bad}"
            );
        }
        let acc = crate::account_software::tests::account();
        let t = target(&acc, &domain(&acc, "/home/alice/public_html/"), "blog").unwrap();
        assert_eq!((t.root.as_str(), t.key.len()), ("public_html/blog", 32));
        // Visitors reach only the run directory of a site that has one.
        let mut run = domain(&acc, "/home/alice/public_html/");
        run.site = Some(xpanel_os::SiteOptions {
            run_directory: Some("public".to_owned()),
            ..Default::default()
        });
        assert_eq!(
            target(&acc, &run, "blog").unwrap().root,
            "public_html/public/blog"
        );
        assert_eq!(
            target(&acc, &domain(&acc, "/var/www/html"), "")
                .unwrap_err()
                .code,
            ErrorCode::PreconditionFailed
        );
        let mut foreign = domain(&acc, "/home/alice/public_html");
        foreign.account_id = "other".into();
        assert_eq!(
            target(&acc, &foreign, "").unwrap_err().code,
            ErrorCode::NotFound
        );
    }

    #[test]
    fn change_requests_follow_their_grammar() {
        let rev = "a".repeat(64);
        assert_eq!(
            change("install", Some("1.0.0"), &rev, &rev, "")
                .version
                .as_deref(),
            Some("1.0.0")
        );
        let bad = |body: Value| read_change(&body).err().expect("refused").code;
        let base = json!({ "domainId": DOM, "action": "remove", "appId": "demo",
            "expectedRevision": rev, "expectedCatalogRevision": rev });
        assert!(read_change(&base).is_ok());
        let mut v = base.clone();
        v["version"] = json!("1.0.0");
        assert_eq!(bad(v), ErrorCode::Validation, "a removal names no version");
        let mut v = base.clone();
        v["action"] = json!("install");
        assert_eq!(
            bad(v),
            ErrorCode::Validation,
            "an install names its version"
        );
        let mut v = base.clone();
        v["extra"] = json!(1);
        assert_eq!(bad(v), ErrorCode::Validation);
        let mut v = base.clone();
        v["database"] = json!({ "name": "alice_app1", "user": "alice_app1", "password": "short", "host": "localhost" });
        assert_eq!(
            bad(v),
            ErrorCode::Validation,
            "a weak or odd password is refused"
        );
        let mut v = base;
        v["path"] = json!("../etc");
        assert_eq!(bad(v), ErrorCode::Validation);
    }

    #[test]
    fn config_placeholders_are_fixed_and_secrets_are_fresh() {
        let out = render_config(
            b"a=__XPANEL_DB_NAME__ b=__XPANEL_SECRET_1__ c=__XPANEL_SECRET_1__",
            Some(&grant()),
        )
        .unwrap();
        let text = String::from_utf8(out).unwrap();
        let parts: Vec<&str> = text.split(' ').collect();
        assert_eq!(parts[0], "a=alice_appdeadbeef");
        assert_eq!(parts[1].len(), 2 + 43);
        assert_ne!(
            parts[1][2..],
            parts[2][2..],
            "each secret is drawn on its own"
        );
        assert!(render_config(b"__XPANEL_OTHER__", Some(&grant())).is_err());
        assert!(render_config(b"__XPANEL_DB_PASSWORD__", None).is_err());
    }

    #[test]
    fn a_tampered_record_line_never_selects_anything() {
        let good = r#"{"schemaVersion":1,"domain":"alice.example.test","path":"","appId":"demo","version":"1.0.0","previousVersion":null,"artifactSha256":"0000000000000000000000000000000000000000000000000000000000000000","database":null,"config":null,"updatedAt":"2026-12-16T00:00:00.000Z"}"#;
        assert!(parse_summary(good, "k").is_some());
        for (from, to) in [
            (r#""path":"""#, r#""path":"../x""#),
            (r#""appId":"demo""#, r#""appId":"Demo""#),
            (
                r#""database":null"#,
                r#""database":{"name":"root","user":"root"}"#,
            ),
            (r#""domain":"alice.example.test""#, r#""domain":"a/b""#),
        ] {
            assert!(
                parse_summary(&good.replace(from, to), "k").is_none(),
                "{to}"
            );
        }
    }

    /// The worker is a Python script.
    fn no_python() -> bool {
        let python = std::process::Command::new("python3").arg("-V").output();
        if python.is_err() {
            xpanel_core::testing::skip("python3 is not installed");
        }
        python.is_err()
    }

    fn sandbox_home() -> (crate::test_dir::TestDir, AccountRecord, DomainRecord) {
        let home = crate::test_dir::TestDir::new("xpanel-apps");
        std::fs::create_dir_all(home.join("public_html/.well-known")).unwrap();
        let acc = account_at(&home);
        let d = domain(&acc, &format!("{}/public_html", home.display()));
        (home, acc, d)
    }

    /// Install, update, roll back and remove as the worker really runs, in a scratch home: about
    /// forty worker processes, so it runs in the full lane.
    #[tokio::test]
    #[ignore = "slow"]
    async fn the_worker_installs_updates_and_removes_a_verified_release() {
        if no_python() {
            return;
        }
        let (_keys, paths) = sandbox();
        let (home, acc, d) = sandbox_home();
        let runner = Runner::Local(home.to_path_buf());
        let old = release("1.0.0", b"<?php echo 1;\n", true);
        let new = release("1.1.0", b"<?php echo 2;\n", true);
        let catalog = publish(&paths, &[("1.1.0", &new), ("1.0.0", &old)]);
        let t = target(&acc, &d, "blog").unwrap();

        let before = runner.observe(&t, None).await.unwrap();
        assert_eq!(before["empty"], true);
        let rev = before["revision"].as_str().unwrap().to_owned();
        // A release that asks for a database is not installed before the API created one.
        let e = run(
            &runner,
            &paths,
            &acc,
            &t,
            change("install", Some("1.0.0"), &rev, &catalog, "blog"),
        )
        .await
        .unwrap_err();
        assert_eq!(e.detail["reason"], "application_database_required");
        assert!(
            e.detail["database"]["name"]
                .as_str()
                .unwrap()
                .starts_with("alice_app")
        );
        assert!(!home.join("public_html/blog").exists());

        let mut c = change("install", Some("1.0.0"), &rev, &catalog, "blog");
        c.grant = Some(grant());
        let out = run(&runner, &paths, &acc, &t, c).await.unwrap();
        assert_eq!(out["application"]["version"], "1.0.0");
        assert_eq!(out["retired"], Value::Null);
        let site = home.join("public_html/blog");
        assert_eq!(
            std::fs::read(site.join("index.php")).unwrap(),
            b"<?php echo 1;\n"
        );
        let config = std::fs::read_to_string(site.join("config.php")).unwrap();
        assert!(config.starts_with(
            "db=alice_appdeadbeef user=alice_appdeadbeef pw=p4ssw0rd-only-on-stdin-xyz key="
        ));
        assert_eq!(
            std::fs::metadata(site.join("config.php")).unwrap().mode() & 0o777,
            0o640
        );
        assert_eq!(
            std::fs::metadata(site.join("lib/app.php")).unwrap().mode() & 0o777,
            0o644
        );
        assert!(
            !out.to_string().contains("p4ssw0rd"),
            "the password never comes back"
        );

        let listed = read_instances(&home, std::fs::metadata(&home).unwrap().uid());
        let owned = owned_instances(&acc, std::slice::from_ref(&d), listed.clone());
        assert_eq!(owned.len(), 1);
        assert_eq!(
            (owned[0].0.version.as_str(), owned[0].0.database.as_deref()),
            ("1.0.0", Some("alice_appdeadbeef"))
        );
        assert!(
            read_instances(&home, 0).is_empty() || std::fs::metadata(&home).unwrap().uid() == 0,
            "records of another owner are ignored"
        );

        // An edited managed file blocks the update; the site owner's change is never overwritten.
        let rev = runner.observe(&t, None).await.unwrap()["revision"]
            .as_str()
            .unwrap()
            .to_owned();
        std::fs::write(site.join("lib/app.php"), b"edited").unwrap();
        let edited = runner.observe(&t, None).await.unwrap();
        assert_eq!(edited["managedClean"], false);
        let e = run(
            &runner,
            &paths,
            &acc,
            &t,
            change(
                "update",
                Some("1.1.0"),
                edited["revision"].as_str().unwrap(),
                &catalog,
                "blog",
            ),
        )
        .await
        .unwrap_err();
        assert_eq!(e.detail["reason"], "application_files_modified");
        std::fs::write(site.join("lib/app.php"), b"<?php // app\n").unwrap();
        assert_eq!(
            runner.observe(&t, None).await.unwrap()["revision"],
            rev.as_str()
        );

        let out = run(
            &runner,
            &paths,
            &acc,
            &t,
            change("update", Some("1.1.0"), &rev, &catalog, "blog"),
        )
        .await
        .unwrap();
        assert_eq!(out["application"]["version"], "1.1.0");
        assert_eq!(
            std::fs::read(site.join("index.php")).unwrap(),
            b"<?php echo 2;\n"
        );
        assert_eq!(
            std::fs::read_to_string(site.join("config.php")).unwrap(),
            config,
            "an update leaves the owner's config alone"
        );

        let rev = runner.observe(&t, None).await.unwrap()["revision"]
            .as_str()
            .unwrap()
            .to_owned();
        let out = run(
            &runner,
            &paths,
            &acc,
            &t,
            change("rollback", None, &rev, &catalog, "blog"),
        )
        .await
        .unwrap();
        assert_eq!(out["application"]["version"], "1.0.0");

        // The owner's own upload survives the removal; the database goes back to the API.
        std::fs::write(site.join("upload.jpg"), b"mine").unwrap();
        let rev = runner.observe(&t, None).await.unwrap()["revision"]
            .as_str()
            .unwrap()
            .to_owned();
        let out = run(
            &runner,
            &paths,
            &acc,
            &t,
            change("remove", None, &rev, &catalog, "blog"),
        )
        .await
        .unwrap();
        assert_eq!(
            out["retired"],
            json!({ "name": "alice_appdeadbeef", "user": "alice_appdeadbeef" })
        );
        assert!(
            !site.join("index.php").exists()
                && !site.join("config.php").exists()
                && !site.join("lib").exists()
        );
        assert_eq!(std::fs::read(site.join("upload.jpg")).unwrap(), b"mine");
        assert!(read_instances(&home, std::fs::metadata(&home).unwrap().uid()).is_empty());
    }

    #[tokio::test]
    async fn a_tampered_release_or_a_planted_link_changes_nothing() {
        if no_python() {
            return;
        }
        let (_keys, paths) = sandbox();
        let (home, acc, d) = sandbox_home();
        let runner = Runner::Local(home.to_path_buf());
        let art = release("1.0.0", b"<?php echo 1;\n", false);
        let catalog = publish(&paths, &[("1.0.0", &art)]);
        let t = target(&acc, &d, "").unwrap();
        let rev = runner.observe(&t, None).await.unwrap()["revision"]
            .as_str()
            .unwrap()
            .to_owned();

        // The stored release no longer matches its signed digest: refused before any change.
        let stored = paths.dir.join("artifacts").join(sha256_hex(&art));
        let mut bad = art.clone();
        *bad.last_mut().unwrap() ^= 1;
        std::fs::write(&stored, &bad).unwrap();
        let e = run(
            &runner,
            &paths,
            &acc,
            &t,
            change("install", Some("1.0.0"), &rev, &catalog, ""),
        )
        .await
        .unwrap_err();
        assert_eq!(e.detail["reason"], "application_artifact_invalid");
        assert!(!home.join("public_html/index.php").exists());
        std::fs::write(&stored, &art).unwrap();

        // A wrong catalog revision is a conflict.
        let e = run(
            &runner,
            &paths,
            &acc,
            &t,
            change("install", Some("1.0.0"), &rev, &"b".repeat(64), ""),
        )
        .await
        .unwrap_err();
        assert_eq!(e.code, ErrorCode::Conflict);

        // A link the site planted where the application goes is never followed.
        let outside = home.join("outside");
        std::fs::create_dir_all(&outside).unwrap();
        std::os::unix::fs::symlink(&outside, home.join("public_html/blog")).unwrap();
        let linked = target(&acc, &d, "blog").unwrap();
        let e = runner.observe(&linked, None).await.unwrap_err();
        assert_eq!(e.detail["reason"], "application_path_conflict");
        assert_eq!(std::fs::read_dir(&outside).unwrap().count(), 0);
    }

    /// The request checks the change at once; the job runs it and ends with what the files are:
    /// a commit that fails is recovered to the preimage, and the next change installs.
    #[tokio::test]
    async fn a_change_runs_as_a_job_and_ends_with_its_true_state() {
        if no_python() {
            return;
        }
        let (_keys, paths) = sandbox();
        let (home, acc, d) = sandbox_home();
        let art = release("1.0.0", b"<?php echo 1;\n", false);
        let catalog = publish(&paths, &[("1.0.0", &art)]);
        let t = target(&acc, &d, "").unwrap();
        let state = crate::test_dir::TestDir::new("xpanel-app-jobs");
        let db: std::sync::Arc<dyn crate::ports::AgentDbPort> = std::sync::Arc::new(
            crate::state_store::LocalAgentDb::new(Path::new(":memory:"), &state),
        );
        let jobs = crate::job_progress::TrackedJobs::new(db.clone());
        let script = WORKER_SCRIPT.replacen(
            "def commit(home, request):\n",
            "def commit(home, request):\n    raise Refused('application_disk_full')\n",
            1,
        );
        assert_ne!(script, WORKER_SCRIPT, "the commit stage was found");
        let failing = Runner::Altered(home.to_path_buf(), script);
        let runner = Runner::Local(home.to_path_buf());
        let rev = runner.observe(&t, None).await.unwrap()["revision"]
            .as_str()
            .unwrap()
            .to_owned();
        let install = || change("install", Some("1.0.0"), &rev, &catalog, "");
        let spec = |checked: &Checked| crate::job_progress::JobSpec {
            kind: checked.kind(),
            account_id: Some(acc.account.id.clone()),
            actor: "root".to_owned(),
            summary: checked.summary(),
            steps: checked.steps(),
            cancellable: false,
        };
        let states = |row: &crate::ports::DurableJobRecord| -> Vec<String> {
            row.detail["meter"]["steps"]
                .as_array()
                .unwrap()
                .iter()
                .map(|s| s["state"].as_str().unwrap().to_owned())
                .collect()
        };

        let checked = check_change(&failing, &paths, &acc, &t, install())
            .await
            .unwrap();
        assert_eq!(checked.kind(), "application.install");
        assert_eq!(
            checked.summary(),
            "Install demo 1.0.0 on alice.example.test"
        );
        // A second change of the same directory answers at once while the first one is pending.
        let e = check_change(&runner, &paths, &acc, &t, install())
            .await
            .err()
            .unwrap();
        assert_eq!(e.detail["reason"], "application_change_running");
        let (p, a) = (paths.clone(), acc.clone());
        let e = jobs
            .run(spec(&checked), async move {
                run_change(&failing, &p, &a, checked).await
            })
            .await
            .unwrap_err();
        assert_eq!(e.detail["recovery"], "restored");
        let row = db
            .list_durable_jobs(Some("application."), Some("failed"), 10)
            .await
            .unwrap()
            .remove(0);
        assert_eq!(row.kind, "application.install");
        assert_eq!(row.detail["cancellable"], false);
        assert_eq!(
            row.detail["failure"]["detail"]["reason"],
            "application_disk_full"
        );
        assert_eq!(row.detail["failure"]["detail"]["recovery"], "restored");
        assert_eq!(row.detail["failure"]["detail"]["stateChanged"], false);
        assert_eq!(row.detail["meter"]["phase"], "recover");
        assert_eq!(states(&row), ["done", "done", "done", "done", "failed"]);
        assert!(!home.join("public_html/index.php").exists());
        assert_eq!(
            runner.observe(&t, None).await.unwrap()["revision"],
            rev.as_str()
        );

        let checked = check_change(&runner, &paths, &acc, &t, install())
            .await
            .unwrap();
        let (p, a, h) = (paths.clone(), acc.clone(), home.to_path_buf());
        let out = jobs
            .run(spec(&checked), async move {
                run_change(&Runner::Local(h), &p, &a, checked).await
            })
            .await
            .unwrap();
        assert_eq!(out["application"]["version"], "1.0.0");
        assert_eq!(out["application"]["artifactSha256"], sha256_hex(&art));
        let row = db
            .list_durable_jobs(Some("application."), Some("succeeded"), 10)
            .await
            .unwrap()
            .remove(0);
        assert_eq!(row.detail["result"], out);
        assert_eq!(states(&row), ["done"; 5]);
        assert_eq!(
            std::fs::read(home.join("public_html/index.php")).unwrap(),
            b"<?php echo 1;\n"
        );
        assert_eq!(
            out["application"]["revision"],
            runner.observe(&t, None).await.unwrap()["revision"]
        );
    }

    #[tokio::test]
    async fn an_interrupted_change_is_recovered_to_its_preimage() {
        if no_python() {
            return;
        }
        let (home, acc, d) = sandbox_home();
        let runner = Runner::Local(home.to_path_buf());
        let t = target(&acc, &d, "").unwrap();
        std::fs::write(home.join("public_html/index.php"), b"original").unwrap();
        let before = runner.observe(&t, None).await.unwrap();
        let tx = uuid::Uuid::new_v4().to_string();
        let base = json!({ "root": t.root, "key": t.key, "transactionId": tx });
        let mut snap = base.clone();
        snap["op"] = json!("snapshot");
        snap["beforeRevision"] = before["revision"].clone();
        snap["next"] = json!(sha256_hex(b"x"));
        snap["database"] = json!({ "name": "alice_appdeadbeef", "user": "alice_appdeadbeef" });
        snap["paths"] = json!(["index.php"]);
        snap["fresh"] = json!([]);
        runner.call(&snap, &[], OBSERVE_SECS).await.unwrap();
        let mut apply = base.clone();
        apply["op"] = json!("apply");
        apply["write"] = json!([{ "path": "index.php", "sha256": sha256_hex(b"new"), "bytes": 3, "mode": "0644" }]);
        apply["remove"] = json!([]);
        apply["manifest"] = json!("x");
        runner.call(&apply, b"new", APPLY_SECS).await.unwrap();
        assert_eq!(
            std::fs::read(home.join("public_html/index.php")).unwrap(),
            b"new"
        );
        // The agent died here: the journal blocks the target until it is recovered.
        assert_eq!(
            runner.observe(&t, None).await.unwrap()["recoveryRequired"],
            true
        );
        let out = recover(&runner, &t).await.unwrap();
        assert_eq!(out["results"][0]["state"], "restored", "{out}");
        assert_eq!(out["results"][0]["verified"], true);
        assert_eq!(
            out["discard"],
            json!([{ "name": "alice_appdeadbeef", "user": "alice_appdeadbeef" }])
        );
        assert_eq!(
            std::fs::read(home.join("public_html/index.php")).unwrap(),
            b"original"
        );
        assert_eq!(
            runner.observe(&t, None).await.unwrap()["revision"],
            before["revision"]
        );
        let _ = std::fs::set_permissions(&home, std::fs::Permissions::from_mode(0o755));
    }

    /// Without `syncfs(2)` a snapshot cannot be made durable, so it refuses and leaves no journal.
    #[tokio::test]
    async fn a_snapshot_without_syncfs_refuses_and_leaves_no_journal() {
        use std::io::Write as _;
        if no_python() {
            return;
        }
        let script = WORKER_SCRIPT.replacen(".syncfs\n", ".absent_syncfs\n", 1);
        assert_ne!(script, WORKER_SCRIPT, "the syncfs lookup was found");
        let (home, acc, d) = sandbox_home();
        let runner = Runner::Local(home.to_path_buf());
        let t = target(&acc, &d, "").unwrap();
        std::fs::write(home.join("public_html/index.php"), b"original").unwrap();
        let before = runner.observe(&t, None).await.unwrap();
        let snap = json!({
            "op": "snapshot", "root": t.root, "key": t.key,
            "transactionId": uuid::Uuid::new_v4().to_string(),
            "beforeRevision": before["revision"], "next": sha256_hex(b"x"),
            "database": null, "paths": ["index.php"], "fresh": [],
        });
        let mut child = std::process::Command::new("python3")
            .args(["-I", "-c", &script])
            .current_dir(&home)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(format!("{snap}\n").as_bytes())
            .unwrap();
        let out = child.wait_with_output().unwrap();
        let reply: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(
            reply,
            json!({ "ok": false, "reason": "application_sync_unavailable" })
        );
        let after = runner.observe(&t, None).await.unwrap();
        assert_eq!(after["recoveryRequired"], false, "{after}");
        assert_eq!(after["revision"], before["revision"]);
    }
}
