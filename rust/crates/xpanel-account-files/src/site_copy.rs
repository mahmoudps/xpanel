//! The parts of a site copy that read or write what the account wrote. The agent runs each as the
//! account, in its sandbox, and never as root:
//!
//! - `site-look`, the request on its input: which of the account's databases the site's settings files name, and the
//!   folders outside its document root that hold its data.
//! - `site-settle`, the request on its input: gives the settings files and the links of a finished copy their new
//!   database, address and folder.
//! - `wordpress-find`: in `wordpress.rs`.
//! - `readdress-sql <json>`: passes a database dump from its input to its output with the new address.

use std::fs;
use std::io::{self, Read, Write};
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::readdress::{Move, Readdress, Renamed, data_folders, rename_database, uses_database};
use crate::wordpress;

/// Files that programs keep their database, address or folder in.
const SETTINGS: [&str; 22] = [
    ".env",
    ".env.local",
    ".env.production",
    ".htaccess",
    ".user.ini",
    "LocalSettings.php",
    "config.inc.php",
    "config.php",
    "configuration.php",
    "database.php",
    "database.yml",
    "db.php",
    "defines.php",
    "env.php",
    "local.php",
    "local.xml",
    "parameters.php",
    "parameters.yml",
    "php.ini",
    "settings.local.php",
    "settings.php",
    "wp-config.php",
];
/// Folders that hold no settings files but may hold very many others.
const NO_SETTINGS: [&str; 6] = [
    "uploads",
    "node_modules",
    "vendor",
    ".git",
    "cache",
    "wp-includes",
];
const SETTINGS_DEPTH: usize = 6;
const MAX_SETTINGS_BYTES: u64 = 1024 * 1024;
const MAX_NAMED: usize = 20;
const MAX_REQUEST_BYTES: u64 = 1024 * 1024;
const WP_CONFIG: &str = "wp-config.php";

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Look {
    pub home: PathBuf,
    pub folder: PathBuf,
    /// Folders of other sites inside this one.
    pub spared: Vec<PathBuf>,
    /// The databases of the account.
    pub databases: Vec<String>,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Looked {
    pub databases: Vec<String>,
    pub data_folders: Vec<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Settle {
    #[serde(rename = "move")]
    pub change: Move,
    pub databases: Vec<Renamed>,
    /// Folders of other sites inside the copy.
    pub spared: Vec<PathBuf>,
}

#[derive(Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Settled {
    /// The settings files that changed, relative to the copy.
    pub settings: Vec<String>,
    /// Databases that no settings file of the copy names after the change.
    pub unnamed: Vec<String>,
    /// Links that lead out of the copy: what they lead to is shared with the site it came from.
    pub shared: Vec<String>,
}

/// Every settings file under `root`, and every link, without entering a link or a `spared` folder.
fn walk(root: &Path, spared: &[PathBuf]) -> io::Result<(Vec<PathBuf>, Vec<PathBuf>)> {
    let (mut settings, mut links) = (Vec::new(), Vec::new());
    let mut open = vec![(root.to_path_buf(), 0, true)];
    while let Some((folder, depth, may_hold)) = open.pop() {
        let entries = match fs::read_dir(&folder) {
            Ok(entries) => entries,
            // A folder the site closed to its own account is not one it reads settings from.
            Err(e) if depth > 0 && e.kind() == io::ErrorKind::PermissionDenied => continue,
            Err(e) => return Err(e),
        };
        for entry in entries {
            let entry = entry?;
            let kind = entry.file_type()?;
            let name = entry.file_name();
            let known = name.to_str().is_some_and(|n| SETTINGS.contains(&n));
            if kind.is_dir() {
                if !spared.contains(&entry.path()) {
                    let may_hold = may_hold
                        && depth < SETTINGS_DEPTH
                        && !name.to_str().is_some_and(|n| NO_SETTINGS.contains(&n));
                    open.push((entry.path(), depth + 1, may_hold));
                }
                continue;
            }
            if kind.is_symlink() {
                links.push(entry.path());
            }
            if known && may_hold {
                settings.push(entry.path());
            }
        }
    }
    settings.sort();
    links.sort();
    Ok((settings, links))
}

/// The text of a settings file; `None` when it is no file, too large for one or closed.
fn read_settings(path: &Path) -> Option<Vec<u8>> {
    let meta = fs::metadata(path).ok()?;
    (meta.is_file() && meta.len() <= MAX_SETTINGS_BYTES)
        .then(|| fs::read(path).ok())
        .flatten()
}

/// WordPress also reads its settings from the folder above, unless that is a WordPress of its own.
fn config_above(folder: &Path) -> Option<PathBuf> {
    let above = folder.parent()?;
    (folder.join("wp-load.php").is_file()
        && !folder.join(WP_CONFIG).exists()
        && !above.join("wp-settings.php").exists())
    .then(|| above.join(WP_CONFIG))
    .filter(|config| config.is_file())
}

pub fn look(request: &Look) -> io::Result<Looked> {
    let (mut files, _) = walk(&request.folder, &request.spared)?;
    files.extend(config_above(&request.folder));
    let texts: Vec<Vec<u8>> = files.iter().filter_map(|f| read_settings(f)).collect();
    let databases = request.databases.iter();
    let mut folders: Vec<String> = texts.iter().flat_map(|t| data_folders(t)).collect();
    folders.sort();
    folders.dedup();
    folders.retain(|f| {
        let path = Path::new(f);
        path.is_dir()
            && path.starts_with(&request.home)
            && path != request.home
            && !path.starts_with(&request.folder)
            && !request.folder.starts_with(path)
            && !path
                .components()
                .any(|c| c == std::path::Component::ParentDir)
    });
    Ok(Looked {
        databases: databases
            .filter(|name| texts.iter().any(|t| uses_database(t, name)))
            .cloned()
            .collect(),
        data_folders: folders,
    })
}

/// Writes `text` in the place of `path`: a link gives way to a file of its own, so that what it led
/// to, which may be a file of the live site, is never written.
fn replace(path: &Path, text: &[u8]) -> io::Result<()> {
    let mode = fs::metadata(path).map_or(0o600, |m| m.permissions().mode() & 0o777);
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let new = path.with_file_name(format!(".{name}.{}", uuid::Uuid::new_v4().simple()));
    let written = (|| {
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&new)?;
        // Closed to others before the first byte: it holds the password of the database.
        file.set_permissions(fs::Permissions::from_mode(0o600))?;
        file.write_all(text)?;
        file.set_permissions(fs::Permissions::from_mode(mode))?;
        file.sync_all()?;
        fs::rename(&new, path)
    })();
    if written.is_err() {
        let _ = fs::remove_file(&new);
    }
    written
}

pub fn settle(request: &Settle) -> io::Result<Settled> {
    let folder = |of: fn(&Renamed) -> &String| {
        (request.change.folders.first())
            .map(|f| PathBuf::from(of(f)))
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "no folder was given"))
    };
    let (from, to) = (folder(|f| &f.from)?, folder(|f| &f.to)?);
    if let Some(config) = config_above(&from)
        && to.join("wp-load.php").is_file()
        && !to.join(WP_CONFIG).exists()
    {
        fs::copy(config, to.join(WP_CONFIG))?;
    }
    let mut done = Settled::default();
    let (files, links) = walk(&to, &request.spared)?;
    let readdress = Readdress::new(&request.change);
    let mut unnamed: Vec<&Renamed> = request.databases.iter().collect();
    for path in files {
        let Some(old) = read_settings(&path) else {
            continue;
        };
        let mut new = readdress.settings(&old);
        for db in &request.databases {
            new = rename_database(&new, &db.from, &db.to);
        }
        unnamed.retain(|db| !uses_database(&new, &db.to));
        let is_link = fs::symlink_metadata(&path)?.is_symlink();
        if new != old {
            replace(&path, &new)?;
            let name = path.strip_prefix(&to).unwrap_or(&path);
            done.settings.push(name.to_string_lossy().into_owned());
        } else if is_link && fs::canonicalize(&path).is_ok_and(|real| !real.starts_with(&to)) {
            // The copy must not change with the live site later.
            replace(&path, &old)?;
        }
    }
    done.unnamed = unnamed.iter().map(|db| db.to.clone()).collect();
    for link in links {
        // One that was a settings file is a file by now.
        let Ok(target) = fs::read_link(&link) else {
            continue;
        };
        if let Ok(inside) = target.strip_prefix(&from) {
            fs::remove_file(&link)?;
            symlink(to.join(inside), &link)?;
        } else if done.shared.len() < MAX_NAMED
            && fs::canonicalize(&link).is_ok_and(|real| !real.starts_with(&to))
        {
            let name = link.strip_prefix(&to).unwrap_or(&link);
            done.shared.push(name.to_string_lossy().into_owned());
        }
    }
    Ok(done)
}

fn invalid(e: impl Into<Box<dyn std::error::Error + Send + Sync>>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, e)
}

fn request<T: DeserializeOwned>() -> io::Result<T> {
    serde_json::from_reader(io::stdin().lock().take(MAX_REQUEST_BYTES)).map_err(invalid)
}

fn print(value: &impl Serialize) -> io::Result<()> {
    let mut out = io::stdout().lock();
    serde_json::to_writer(&mut out, value)?;
    out.write_all(b"\n")
}

pub fn main(words: &[String]) -> ExitCode {
    let words: Vec<&str> = words.iter().map(String::as_str).collect();
    let done = match words[..] {
        _ if nix::unistd::geteuid().is_root() => Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "this part runs as its account, never as root",
        )),
        ["site-look"] => request().and_then(|r| look(&r)).and_then(|l| print(&l)),
        ["site-settle"] => request().and_then(|r| settle(&r)).and_then(|s| print(&s)),
        ["wordpress-find"] => request::<Vec<wordpress::Site>>()
            .and_then(|sites| wordpress::find(&sites))
            .and_then(|found| print(&found)),
        ["readdress-sql", change] => {
            serde_json::from_str(change)
                .map_err(invalid)
                .and_then(|change: Move| {
                    let input = io::BufReader::with_capacity(1 << 16, io::stdin().lock());
                    let output = io::BufWriter::with_capacity(1 << 16, io::stdout().lock());
                    Readdress::new(&change).sql(input, output).map(drop)
                })
        }
        _ => Err(invalid("unknown part")),
    };
    match done {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{e}");
            ExitCode::FAILURE
        }
    }
}
