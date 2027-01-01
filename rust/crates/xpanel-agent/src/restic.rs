//! Backup repositories: restic keeps the archives of a destination encrypted and without
//! repeating what did not change. One archive is one snapshot of its uncompressed tar, so that an
//! archive that comes back is restored like any other.
//!
//! restic runs as root on archives that are already made: it never walks a home that its owner
//! could change under it, and no account ever sees the key. The key is read from its file and the
//! login of a storage from the environment, so neither shows in a process list.

use std::path::{Path, PathBuf};

use serde::Deserialize;
use serde_json::json;
use xpanel_core::{ErrorCode, Result};

use crate::backup_transport::{RemoteArchive, Stored, archive_in};
use crate::backups::{Compression, lowest_priority};
use crate::error::xpanel_err_detail;
use crate::executor::{CommandResult, LinuxHostExecutor};

/// The one version every server uses, whatever its system packages.
pub const VERSION: &str = "0.20.0";
pub const BIN_DIR: &str = "/opt/xpanel/bin";
const DOWNLOAD_MAX: u64 = 64 * 1024 * 1024;
/// The folder of the repository under the folder of the destination.
pub const FOLDER: &str = "xpanel-repository";
/// The host and the tag of every snapshot: a restored server goes on where the lost one stopped,
/// whatever its name.
const HOST: &str = "xpanel";
const TRIAL: &str = "xpanel-trial";
/// restic's exit codes for a repository that is not there and for one that is locked.
const NOT_THERE: i32 = 10;
const LOCKED: i32 = 11;
const WRONG_KEY: i32 = 12;
/// How long to wait for the work of another server on the same repository.
const LOCK_WAIT: &str = "10m";

fn refused(reason: &str, message: &str) -> xpanel_core::XpanelError {
    xpanel_err_detail(
        ErrorCode::PreconditionFailed,
        message,
        &[("reason", json!(reason)), ("stateChanged", json!(false))],
    )
}

/// The build for this processor, the SHA-256 of its download and of the program in it.
fn release() -> Result<(&'static str, &'static str, &'static str)> {
    match std::env::consts::ARCH {
        "x86_64" => Ok((
            "amd64",
            "0ccd9fa7885074a24603b051e01bf9bd8b5e45d6a1791e9d9887e9e9372107f7",
            "c109579d3a1a4d26094bef5400ac5645fceb1043414c05f51b8fb48272001c72",
        )),
        "aarch64" => Ok((
            "arm64",
            "1188daded239bccb5952a01d2ad33e77a0d3dc34f9d9fc1e7fdda618d44938ef",
            "763416877dfa22cd26ac032b9cf45ea3f3363c6dad1070fa97044e4b7cf90e7b",
        )),
        _ => Err(refused(
            "restic_processor",
            "no reviewed restic build exists for this processor",
        )),
    }
}

fn file_digest(path: &Path) -> Option<String> {
    std::fs::read(path)
        .ok()
        .map(|bytes| crate::crypto_util::sha256_hex(&bytes))
}

/// The pinned program in `dir`, fetched the first time a repository is used. Its digest is compared
/// once for every start of the agent.
pub async fn program(dir: &Path) -> Result<PathBuf> {
    static READY: tokio::sync::Mutex<Vec<PathBuf>> = tokio::sync::Mutex::const_new(Vec::new());
    let path = dir.join("restic");
    // Held while it is fetched, so that two destinations never fetch it twice.
    let mut ready = READY.lock().await;
    if !ready.contains(&path) {
        fetch_program(dir).await?;
        ready.push(path.clone());
    }
    Ok(path)
}

async fn fetch_program(dir: &Path) -> Result<()> {
    let (arch, download, program) = release()?;
    let path = dir.join("restic");
    let here = path.clone();
    let digest = tokio::task::spawn_blocking(move || file_digest(&here))
        .await
        .unwrap_or_default();
    if digest.as_deref() == Some(program) {
        return Ok(());
    }
    let failed = |e: String| {
        xpanel_err_detail(
            ErrorCode::ServiceUnavailable,
            "the restic release could not be downloaded",
            &[
                ("reason", json!("restic_download")),
                ("output", json!(e)),
                ("stateChanged", json!(false)),
            ],
        )
    };
    std::fs::create_dir_all(dir).map_err(|e| failed(e.to_string()))?;
    let part = crate::cpanel_fetch::Removed(dir.join(format!(".restic-{}", uuid::Uuid::new_v4())));
    let argv = [
        "/usr/bin/curl",
        "-q",
        "--fail",
        "--silent",
        "--show-error",
        "--location",
        "--proto",
        "=https",
        "--max-time",
        "300",
        "--max-filesize",
        &DOWNLOAD_MAX.to_string(),
        "--output",
        &part.0.to_string_lossy(),
        "--",
        &format!(
            "https://github.com/restic/restic/releases/download/v{VERSION}/restic_{VERSION}_linux_{arch}.bz2"
        ),
    ]
    .map(str::to_owned);
    let done = LinuxHostExecutor::with_limits(310_000, 4096)
        .run_command(&argv)
        .await?;
    if !done.ok {
        return Err(failed(done.stderr.trim().to_owned()));
    }
    tokio::task::spawn_blocking(move || {
        let wrong = || {
            refused(
                "restic_digest",
                "the restic release does not match its reviewed digest",
            )
        };
        if file_digest(&part.0).as_deref() != Some(download) {
            return Err(wrong());
        }
        let packed = std::fs::File::open(&part.0).map_err(|e| failed(e.to_string()))?;
        let mut bytes = Vec::new();
        std::io::Read::read_to_end(
            &mut std::io::Read::take(bzip2::read::BzDecoder::new(packed), DOWNLOAD_MAX),
            &mut bytes,
        )
        .map_err(|e| failed(e.to_string()))?;
        if crate::crypto_util::sha256_hex(&bytes) != program {
            return Err(wrong());
        }
        crate::state_store::atomic_write_bytes(&path, &bytes, 0o755)
    })
    .await
    .map_err(|e| failed(e.to_string()))?
}

/// The repository of one destination.
#[derive(Debug, Clone)]
pub struct Repository {
    pub program: PathBuf,
    /// As `--repo` takes it; it holds no login.
    pub location: String,
    /// Extended options of the storage, each a `-o` of its own.
    pub options: Vec<String>,
    /// With the login of the storage in the environment of what it runs.
    pub executor: LinuxHostExecutor,
    pub key_file: PathBuf,
    pub cache: PathBuf,
}

#[derive(Deserialize)]
struct Snapshot {
    id: String,
    paths: Vec<String>,
    #[serde(default)]
    summary: Option<Summary>,
}

#[derive(Deserialize)]
struct Summary {
    total_bytes_processed: u64,
}

/// What restic may take of this server: a quarter of the processors, and a small heap, so that a
/// server of 1 GB goes on serving its sites.
pub fn bounded_environment() -> Vec<(&'static str, String)> {
    let cores = std::thread::available_parallelism().map_or(1, usize::from);
    vec![
        ("GOMAXPROCS", (cores / 4).clamp(1, 4).to_string()),
        ("GOGC", "20".to_owned()),
        ("HOME", "/root".to_owned()),
    ]
}

/// The program that prints the archive uncompressed: changed bytes in a compressed stream change
/// all that follow, and nothing would be found again.
fn reader(archive: &Path) -> Vec<String> {
    let name = archive.to_string_lossy();
    let argv: &[&str] = match Compression::of(&name) {
        Some(Compression::Gzip) => &["/usr/bin/gzip", "-dc", "--"],
        Some(Compression::Zstd) => &["/usr/bin/zstd", "-dcq", "--"],
        _ => &["/usr/bin/cat", "--"],
    };
    argv.iter()
        .map(|a| (*a).to_owned())
        .chain([name.into_owned()])
        .collect()
}

/// The name an archive has in a repository, where it is a plain tar.
pub fn stored_name(file: &str) -> String {
    let stem = file
        .strip_suffix(".tar.gz")
        .or_else(|| file.strip_suffix(".tar.zst"))
        .or_else(|| file.strip_suffix(".tar"))
        .unwrap_or(file);
    format!("{stem}.tar")
}

/// The last line restic said, without the JSON around it.
fn said(out: &CommandResult) -> String {
    let line = out
        .stderr
        .lines()
        .map(str::trim)
        .rfind(|l| !l.is_empty())
        .unwrap_or("no detail");
    let text = serde_json::from_str::<serde_json::Value>(line)
        .ok()
        .and_then(|v| {
            let message = v.get("message").or_else(|| v.pointer("/error/message"));
            message.and_then(|m| m.as_str()).map(str::to_owned)
        });
    text.unwrap_or_else(|| line.to_owned())
        .chars()
        .take(300)
        .collect()
}

impl Repository {
    fn argv(&self, args: &[&str]) -> Vec<String> {
        let mut argv = lowest_priority(vec![self.program.to_string_lossy().into_owned()]);
        for option in &self.options {
            argv.extend(["-o".to_owned(), option.clone()]);
        }
        argv.extend(
            [
                "--repo",
                &self.location,
                "--password-file",
                &self.key_file.to_string_lossy(),
                "--cache-dir",
                &self.cache.to_string_lossy(),
                "--cleanup-cache",
                "--json",
            ]
            .map(str::to_owned),
        );
        argv.extend(args.iter().map(|a| (*a).to_owned()));
        argv
    }

    /// Runs restic. A lock left by a run that was cut is removed; another server's is waited for.
    async fn run(&self, args: &[&str], input: Option<&[u8]>) -> Result<CommandResult> {
        let run = async |args: &[&str]| {
            (self.executor)
                .run_command_input(&self.argv(args), None, input)
                .await
        };
        let out = run(args).await?;
        if out.code != LOCKED {
            return Ok(out);
        }
        run(&["unlock"]).await?;
        run(&[&["--retry-lock", LOCK_WAIT], args].concat()).await
    }

    fn failed(&self, out: &CommandResult) -> xpanel_core::XpanelError {
        match out.code {
            WRONG_KEY => refused(
                "repository_key",
                "the backup repository at the destination was made with another recovery key",
            ),
            NOT_THERE => refused(
                "repository_missing",
                "the destination has no backup repository; test the destination again",
            ),
            _ => refused(
                "repository_failed",
                &format!("the backup repository answered: {}", said(out)),
            ),
        }
    }

    async fn done(&self, args: &[&str], input: Option<&[u8]>) -> Result<String> {
        let out = self.run(args, input).await?;
        if out.ok {
            Ok(out.stdout)
        } else {
            Err(self.failed(&out))
        }
    }

    /// Opens the repository, and makes it when the destination has none.
    pub async fn open_or_make(&self) -> Result<()> {
        let out = self.run(&["cat", "config"], None).await?;
        if out.ok {
            return Ok(());
        }
        if out.code != NOT_THERE {
            return Err(self.failed(&out));
        }
        self.done(&["init"], None).await.map(drop)
    }

    /// A restore of random bytes through the whole path: kept, brought back, compared, removed.
    /// Answers what went wrong, when anything did.
    pub async fn trial(&self, payload: &[u8], back: &Path) -> Result<()> {
        self.open_or_make().await?;
        let name = "/trial";
        let args = [
            "backup",
            "--quiet",
            "--host",
            HOST,
            "--tag",
            TRIAL,
            "--stdin",
            "--stdin-filename",
            name,
        ];
        let kept = self.done(&args, Some(payload)).await?;
        let id = snapshot_id(&kept)?;
        let read = self.dump(&id, name, back).await;
        let removed = self.forget(&[&id]).await;
        read?;
        if std::fs::read(back).ok().as_deref() != Some(payload) {
            return Err(refused(
                "repository_trial",
                "the trial restore brought back other bytes than were stored",
            ));
        }
        removed
    }

    /// Keeps the archive `local` as `/<folder>/<name>.tar`. Reading that fails leaves no snapshot.
    pub async fn keep(&self, folder: &str, local: &Path) -> Result<()> {
        let file = local.file_name().unwrap_or_default().to_string_lossy();
        let name = format!("/{folder}/{}", stored_name(&file));
        let reader = reader(local);
        let mut args = vec![
            "backup",
            "--quiet",
            "--host",
            HOST,
            "--tag",
            HOST,
            "--stdin-from-command",
            "--stdin-filename",
            &name,
            "--",
        ];
        args.extend(reader.iter().map(String::as_str));
        let out = self.done(&args, None).await?;
        snapshot_id(&out).map(drop)
    }

    /// Every archive in the repository.
    pub async fn list(&self) -> Result<Vec<RemoteArchive>> {
        let executor = self.executor.for_file_listing();
        let this = Self {
            executor,
            ..self.clone()
        };
        let out = this
            .done(&["snapshots", "--host", HOST, "--tag", HOST], None)
            .await?;
        let rows: Vec<Snapshot> = serde_json::from_str(out.trim()).map_err(|_| {
            refused(
                "repository_list",
                "the list of the backup repository cannot be read",
            )
        })?;
        Ok(rows
            .into_iter()
            .filter_map(|row| {
                let (folder, file) = row.paths.first()?.strip_prefix('/')?.split_once('/')?;
                let bytes = row.summary.map_or(0, |s| s.total_bytes_processed);
                let mut archive = archive_in(folder, file, bytes)?;
                archive.stored = Stored::Snapshot(row.id);
                Some(archive)
            })
            .collect())
    }

    /// Brings the file `name` of a snapshot over the private file `into`. restic compares every
    /// piece with its digest, so what arrives is what was kept.
    pub async fn dump(&self, id: &str, name: &str, into: &Path) -> Result<()> {
        let into = into.to_string_lossy();
        self.done(&["dump", "--target", &into, "--", id, name], None)
            .await
            .map(drop)
    }

    /// Removes snapshots and the data only they held.
    pub async fn forget(&self, ids: &[&str]) -> Result<()> {
        for ids in ids.chunks(500) {
            let args = [
                &["forget", "--quiet", "--prune", "--max-unused", "10%", "--"],
                ids,
            ];
            self.done(&args.concat(), None).await?;
        }
        Ok(())
    }
}

/// The snapshot a backup made, by its summary line.
fn snapshot_id(printed: &str) -> Result<String> {
    printed
        .lines()
        .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
        .find_map(|v| v["snapshot_id"].as_str().map(str::to_owned))
        .ok_or_else(|| {
            refused(
                "repository_unproven",
                "the backup repository did not say that the archive was kept",
            )
        })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) fn test_tools() -> PathBuf {
        std::env::temp_dir().join(format!("xpanel-test-restic-{VERSION}"))
    }

    /// The pinned program, fetched once per machine by the code servers fetch it with.
    pub(crate) async fn test_program() -> PathBuf {
        program(&test_tools()).await.unwrap()
    }

    pub(crate) async fn test_repository(dir: &Path) -> Repository {
        let keys = crate::recovery_key::tests::saved_store(dir);
        Repository {
            program: test_program().await,
            location: dir.join("repository").to_string_lossy().into_owned(),
            options: Vec::new(),
            executor: LinuxHostExecutor::default().with_env(bounded_environment()),
            key_file: keys.file,
            cache: dir.join("cache"),
        }
    }

    #[tokio::test]
    async fn an_archive_comes_back_as_its_tar_and_only_changes_are_kept() {
        let dir = crate::test_dir::TestDir::new("xpanel-restic");
        let repository = test_repository(&dir).await;
        assert!(repository.list().await.is_err(), "no repository yet");
        let back = dir.join("back");
        std::fs::write(&back, "").unwrap();
        repository.trial(b"random bytes", &back).await.unwrap();
        assert!(repository.list().await.unwrap().is_empty());

        // More than the 8 MiB of the longest piece, so that there are always two.
        let pseudo: Vec<u8> = (0..2_500_000u32)
            .flat_map(|n| {
                n.wrapping_mul(2_654_435_761)
                    .rotate_left(n % 31)
                    .to_le_bytes()
            })
            .collect();
        let keep = async |name: &str, bytes: &[u8]| {
            let plain = dir.join(name.trim_end_matches(".gz"));
            std::fs::write(&plain, bytes).unwrap();
            let done = std::process::Command::new("gzip")
                .args(["-n", "-f"])
                .arg(&plain)
                .status()
                .unwrap();
            assert!(done.success());
            repository.keep("alice", &dir.join(name)).await
        };
        let size = || {
            fn of(path: &Path) -> u64 {
                std::fs::read_dir(path).map_or(0, |entries| {
                    entries
                        .flatten()
                        .map(|e| match e.metadata() {
                            Ok(m) if m.is_dir() => of(&e.path()),
                            Ok(m) => m.len(),
                            Err(_) => 0,
                        })
                        .sum()
                })
            }
            of(&dir.join("repository/data"))
        };
        let first = "xpanel-backup-alice-20261230T020000Z.tar.gz";
        let second = "xpanel-backup-alice-20261231T020000Z.tar.gz";
        keep(first, &pseudo).await.unwrap();
        let one = size();
        let mut later = pseudo.clone();
        later.extend_from_slice(b"one more line");
        keep(second, &later).await.unwrap();
        assert!(size() - one < one, "{one} and then {}", size());

        // A reader that fails leaves nothing behind.
        let gone = dir.join("xpanel-backup-alice-20261231T030000Z.tar.gz");
        assert!(repository.keep("alice", &gone).await.is_err());

        let listed = repository.list().await.unwrap();
        let names: Vec<_> = listed.iter().map(|a| (a.file.as_str(), a.bytes)).collect();
        assert_eq!(
            names,
            [
                (stored_name(first).as_str(), pseudo.len() as u64),
                (stored_name(second).as_str(), later.len() as u64)
            ]
        );
        let id = |a: &RemoteArchive| match &a.stored {
            Stored::Snapshot(id) => id.clone(),
            other => panic!("{other:?}"),
        };
        let name = format!("/alice/{}", listed[0].file);
        repository
            .dump(&id(&listed[0]), &name, &back)
            .await
            .unwrap();
        assert!(std::fs::read(&back).unwrap() == pseudo);

        repository.forget(&[&id(&listed[0])]).await.unwrap();
        assert_eq!(repository.list().await.unwrap(), listed[1..]);
    }

    #[tokio::test]
    async fn another_key_does_not_open_the_repository() {
        let (dir, other) = (
            crate::test_dir::TestDir::new("xpanel-restic"),
            crate::test_dir::TestDir::new("xpanel-restic-other"),
        );
        let repository = test_repository(&dir).await;
        repository.open_or_make().await.unwrap();
        let key_file = crate::recovery_key::tests::saved_store(&other).file;
        let stranger = Repository {
            key_file,
            ..repository.clone()
        };
        let refused = stranger.open_or_make().await.unwrap_err();
        assert!(
            refused.message.contains("another recovery key"),
            "{refused:?}"
        );
        repository.open_or_make().await.unwrap();
    }

    #[test]
    fn what_is_kept_under_its_stored_name_is_listed_again() {
        for (folder, file) in [
            ("alice", "xpanel-backup-alice-20261230T020000Z.tar.zst"),
            (
                crate::backups::PANEL_BACKUP_SUBDIR,
                "xpanel-control-20261230T020000Z.tar.gz",
            ),
        ] {
            let stored = stored_name(file);
            assert!(archive_in(folder, &stored, 1).is_some(), "{stored}");
        }
    }

    #[test]
    fn nothing_secret_is_in_the_command_line_or_the_log() {
        let repository = Repository {
            program: "/opt/xpanel/bin/restic".into(),
            location: "s3:https://s3.example.test/bucket/backups/xpanel-repository".into(),
            options: vec!["s3.region=eu".into()],
            executor: LinuxHostExecutor::default()
                .with_env(vec![("AWS_SECRET_ACCESS_KEY", "the-secret".into())]),
            key_file: "/etc/xpanel/backup-recovery.key".into(),
            cache: "/var/lib/xpanel/backup-cache".into(),
        };
        let shown = format!("{:?} {repository:?}", repository.argv(&["snapshots"]));
        assert!(!shown.contains("the-secret"), "{shown}");
        assert!(shown.contains("AWS_SECRET_ACCESS_KEY"));
    }
}
