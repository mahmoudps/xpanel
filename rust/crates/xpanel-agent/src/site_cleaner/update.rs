//! Closing the way in: a WordPress or a plugin of it gets the version its publisher gives now,
//! and everybody is signed out by new secret keys.

use std::time::Duration;

use time::OffsetDateTime;
use xpanel_core::protocol::AccountFileRequest;
use xpanel_core::{ErrorCode, Result};

use super::clean::{held, trash_for_good};
use super::originals::Software;
use super::programs::{Program, installed, names};
use super::{Found, KEEP_DAYS, Original, Record, WRITES, allowed, helper, iso, joined, pages};
use crate::account_software::{AccountRun, account_command};
use crate::antivirus::quarantine_folder;
use crate::host_call::refused;
use crate::ports::{AccountRecord, DomainRecord, StateSnapshot};
use crate::routes::AgentAppState;

const PACKAGE_MAX: &str = "209715200";
/// PHP looks for a changed file every two seconds.
const SETTLE: Duration = Duration::from_secs(3);
/// WordPress' own names: the first four sign cookies, the others go with them.
const KEYS: [&str; 8] = [
    "AUTH_KEY",
    "SECURE_AUTH_KEY",
    "LOGGED_IN_KEY",
    "NONCE_KEY",
    "AUTH_SALT",
    "SECURE_AUTH_SALT",
    "LOGGED_IN_SALT",
    "NONCE_SALT",
];

/// The folder of the home that holds what an update exchanges.
fn target(program: &Program) -> String {
    match program.slug {
        Some(_) => format!(
            "{}/wp-content/plugins",
            joined(&program.root, &program.install)
        ),
        None => program.folder(),
    }
}

/// The published program and the address of its package.
fn package(program: &Program, version: &str) -> (Software, String) {
    let base = "https://downloads.wordpress.org";
    let version = version.to_owned();
    match &program.slug {
        Some(slug) => {
            let url = format!("{base}/plugin/{slug}.{version}.zip");
            let slug = slug.clone();
            (Software::Plugin { slug, version }, url)
        }
        None => {
            // Without its themes and plugins: those of the website stay.
            let url = format!("{base}/release/wordpress-{version}-no-content.zip");
            let language = "en_US".to_owned();
            (Software::WordPress { version, language }, url)
        }
    }
}

/// Loads and unpacks a package as the account and compares it with its published sums. The
/// answer is the folder that holds the program's parts.
async fn fetched(
    state: &AgentAppState,
    acc: &AccountRecord,
    program: &Program,
    version: &str,
    id: &str,
) -> Result<String> {
    let (software, url) = package(program, version);
    let unverified = || {
        refused(
            ErrorCode::PreconditionFailed,
            "not_verified",
            "the new version could not be checked against its publisher's sums",
        )
    };
    let sums = software.sums().await?.ok_or_else(unverified)?;
    let archive = held(&format!("{id}.zip"));
    let command = [
        "/usr/bin/curl",
        "-q",
        "--fail",
        "--silent",
        "--show-error",
        "--proto",
        "=https",
        "--max-time",
        "170",
        "--max-filesize",
        PACKAGE_MAX,
        "--output",
        &format!("{}/{archive}", acc.account.home.trim_end_matches('/')),
        &url,
    ]
    .map(str::to_owned);
    let run = AccountRun {
        unit: None,
        cwd: None,
        env: Vec::new(),
        max_secs: 180,
        properties: &["MemoryMax=128M", "TasksMax=16"],
        writable_home: true,
    };
    let argv = account_command(acc, &run, &command)?;
    let done = state.executor.for_unit_job().run_command(&argv).await?;
    if !done.ok {
        trash_for_good(state, acc, archive).await;
        return Err(refused(
            ErrorCode::ServiceUnavailable,
            "not_loaded",
            "the new version could not be loaded from its publisher",
        ));
    }
    let folder = held(&format!("{id}-new"));
    let extract = AccountFileRequest::Extract {
        path: archive.clone(),
        destination: folder.clone(),
    };
    let unpacked = helper(state, acc, extract).await;
    trash_for_good(state, acc, archive).await;
    unpacked?;
    let name = program.slug.as_deref().unwrap_or("wordpress");
    let root = format!("{folder}/{name}");
    let (mut after, mut checked) = (String::new(), 0);
    loop {
        let request = AccountFileRequest::CheckOriginals {
            path: root.clone(),
            after: std::mem::take(&mut after),
            since: 0,
            also: Vec::new(),
            sums: sums.clone(),
            folders: vec![String::new()],
        };
        let slice = helper(state, acc, request).await?;
        checked += slice["checked"].as_u64().unwrap_or(0);
        let differs = |key: &str| slice[key].as_array().is_some_and(|all| !all.is_empty());
        if differs("changed") || differs("unknown") {
            return Err(unverified());
        }
        match slice["next"].as_str() {
            Some(next) => next.clone_into(&mut after),
            None => break,
        }
    }
    if checked == 0 {
        return Err(unverified());
    }
    Ok(match program.slug {
        Some(_) => folder,
        None => root,
    })
}

async fn moved(state: &AgentAppState, acc: &AccountRecord, from: &str, to: &str) -> Result<bool> {
    let request = AccountFileRequest::Move {
        path: from.to_owned(),
        destination: to.to_owned(),
    };
    match helper(state, acc, request).await {
        Ok(_) => Ok(true),
        Err(e) if e.code == ErrorCode::NotFound => Ok(false),
        Err(e) => Err(e),
    }
}

async fn folder(state: &AgentAppState, acc: &AccountRecord, path: &str) -> Result<()> {
    let request = AccountFileRequest::Mkdir {
        path: path.to_owned(),
        mode: 0o700,
    };
    helper(state, acc, request).await.map(drop)
}

/// Puts every part in `from` into `to`; what stood there goes to `aside`. A part that cannot be
/// exchanged takes the ones before it back.
pub(super) async fn exchange(
    state: &AgentAppState,
    acc: &AccountRecord,
    from: &str,
    to: &str,
    aside: &str,
) -> Result<()> {
    let mut parts = names(state, acc, from, "directory").await?;
    parts.extend(names(state, acc, from, "file").await?);
    // An empty `wp-content` of a package is not the website's.
    parts.retain(|name| name != "wp-content");
    if parts.is_empty() {
        return Err(refused(
            ErrorCode::NotFound,
            "gone",
            "the kept version is no longer there",
        ));
    }
    folder(state, acc, aside).await?;
    let mut done: Vec<&String> = Vec::new();
    for part in &parts {
        let [new, place, old] = [from, to, aside].map(|at| format!("{at}/{part}"));
        let taken = moved(state, acc, &place, &old).await;
        let put = match taken {
            Ok(_) => moved(state, acc, &new, &place).await,
            Err(e) => Err(e),
        };
        if let Err(e) = put {
            moved(state, acc, &old, &place).await.ok();
            for part in done.iter().rev() {
                let [new, place, old] = [from, to, aside].map(|at| format!("{at}/{part}"));
                moved(state, acc, &place, &new).await.ok();
                moved(state, acc, &old, &place).await.ok();
            }
            return Err(e);
        }
        done.push(part);
    }
    Ok(())
}

/// WordPress shows its own notice for the seconds in which its files are exchanged.
async fn notice(state: &AgentAppState, acc: &AccountRecord, program: &Program, on: bool) {
    if program.slug.is_some() {
        return;
    }
    let path = format!("{}/.maintenance", program.folder());
    if on {
        let now = OffsetDateTime::now_utc().unix_timestamp();
        let request = AccountFileRequest::Write {
            path,
            content: format!("<?php $upgrading = {now}; ?>"),
            overwrite: true,
            mode: allowed(0o644),
        };
        helper(state, acc, request).await.ok();
    } else {
        trash_for_good(state, acc, path).await;
    }
}

/// Exchanges a program for its newest version. The website is compared before and after; a page
/// that got worse brings the old version back.
pub(super) async fn program(
    state: &AgentAppState,
    snapshot: &StateSnapshot,
    acc: &AccountRecord,
    domain: &DomainRecord,
    program: &Program,
    actor: &str,
) -> Result<()> {
    let newest = program.newest.clone().filter(|_| program.is_old());
    let newest = newest.ok_or_else(|| {
        refused(
            ErrorCode::Conflict,
            "already_newest",
            "this program already has its newest version",
        )
    })?;
    quarantine_folder(state, acc).await?;
    let id = uuid::Uuid::new_v4().to_string();
    let (work, to) = (held(&format!("{id}-new")), target(program));
    let new = fetched(state, acc, program, &newest, &id).await;
    let new = match new {
        Ok(new) => new,
        Err(e) => {
            trash_for_good(state, acc, work).await;
            return Err(e);
        }
    };
    let before = pages::read(snapshot, acc, domain).await;
    let now = OffsetDateTime::now_utc();
    let place = program.folder();
    // Written down before the change: work that ends halfway can then be taken back.
    let one = WRITES.lock().await;
    let mut record = Record::read(&acc.account.id)?;
    record.originals.push(Original {
        id: id.clone(),
        found: Found::updated(program, place[program.root.len()..].trim_matches('/')),
        way: "updated".to_owned(),
        after: Some(newest.clone()),
        at: iso(now),
        keep_until: iso(now + time::Duration::days(KEEP_DAYS)),
        actor: actor.to_owned(),
        program: Some(program.clone()),
    });
    record.write(&acc.account.id)?;
    drop(one);
    notice(state, acc, program, true).await;
    let exchanged = exchange(state, acc, &new, &to, &held(&id)).await;
    notice(state, acc, program, false).await;
    trash_for_good(state, acc, work).await;
    if let Err(e) = exchanged {
        // Everything went back, unless a part of the old version is still kept.
        if is_empty(state, acc, &held(&id)).await {
            forget(acc, &id).await?;
            trash_for_good(state, acc, held(&id)).await;
        }
        return Err(e);
    }
    tokio::time::sleep(SETTLE).await;
    if program.slug.is_none()
        && let Some(port) = crate::site_health::port(snapshot, acc, domain)
    {
        // The new version brings its tables up to date there; it answers without a sign-in.
        let path = joined(&program.install, "wp-admin/upgrade.php?step=upgrade_db");
        pages::get(&domain.name, port, &format!("/{path}")).await;
    }
    if let Some(page) = pages::worse(snapshot, acc, domain, &before).await {
        tracing::warn!(domain = %domain.name, page, "the update made this page worse");
        let new = back(state, acc, &id, program).await?;
        trash_for_good(state, acc, new).await;
        forget(acc, &id).await?;
        return Err(refused(
            ErrorCode::PreconditionFailed,
            "site_worse",
            "a page of the website got worse with the new version; the old version is back",
        ));
    }
    let _one = WRITES.lock().await;
    let mut record = Record::read(&acc.account.id)?;
    set_version(&mut record, program, &newest);
    record.write(&acc.account.id)
}

/// Takes one entry off the list of what is kept.
async fn forget(acc: &AccountRecord, id: &str) -> Result<()> {
    let _one = WRITES.lock().await;
    let mut record = Record::read(&acc.account.id)?;
    record.originals.retain(|o| o.id != id);
    record.write(&acc.account.id)
}

/// Whether a folder of the home holds nothing, or is not there.
async fn is_empty(state: &AgentAppState, acc: &AccountRecord, path: &str) -> bool {
    let request = AccountFileRequest::List {
        path: path.to_owned(),
        show_hidden: true,
    };
    match helper(state, acc, request).await {
        Ok(list) => list.as_array().is_some_and(Vec::is_empty),
        Err(e) => e.code == ErrorCode::NotFound,
    }
}

fn set_version(record: &mut Record, program: &Program, version: &str) {
    let same = |p: &&mut Program| {
        p.root == program.root && p.install == program.install && p.slug == program.slug
    };
    if let Some(p) = record.programs.iter_mut().find(same) {
        version.clone_into(&mut p.version);
    }
}

/// Brings the kept version of a program back; the answer is where the other one lies now.
async fn back(
    state: &AgentAppState,
    acc: &AccountRecord,
    id: &str,
    program: &Program,
) -> Result<String> {
    let spare = held(&format!("{id}-back"));
    notice(state, acc, program, true).await;
    let exchanged = exchange(state, acc, &held(id), &target(program), &spare).await;
    notice(state, acc, program, false).await;
    exchanged?;
    trash_for_good(state, acc, held(id)).await;
    Ok(spare)
}

pub(super) async fn undo(
    state: &AgentAppState,
    acc: &AccountRecord,
    record: &mut Record,
    original: &Original,
) -> Result<()> {
    let Some(program) = &original.program else {
        return Ok(());
    };
    let now = installed(state, acc, program).await;
    let ours = |v: &String| *v == program.version || Some(v) == original.after.as_ref();
    let is_untouched = now.as_ref() == Some(&program.version);
    if now.is_some_and(|version| !ours(&version)) {
        return Err(refused(
            ErrorCode::Conflict,
            "changed",
            "this program got another version since the update, so it stays as it is",
        ));
    }
    // An update that ended before it changed anything left the old version where it was.
    if is_untouched && is_empty(state, acc, &held(&original.id)).await {
        return Ok(());
    }
    let path = back(state, acc, &original.id, program).await?;
    // Somebody may have worked in the newer version: the account finds it in its trash.
    if let Err(e) = helper(state, acc, AccountFileRequest::Trash { path }).await {
        tracing::warn!(error = %e.message, "the newer version stays in the quarantine folder");
    }
    set_version(record, program, &program.version);
    Ok(())
}

// ---- Secret keys ------------------------------------------------------------------------------

/// The configuration with new secret keys, one line for each; a key it lacks is added before the
/// line that names the tables.
fn with_new_keys(config: &str, new: impl Fn() -> String) -> Option<String> {
    let line = |key: &str| format!("define( '{key}', '{}' );", new());
    let names = |text: &str| -> Option<&'static str> {
        let rest = text.trim_start().strip_prefix("define")?.trim_start();
        let rest = rest.strip_prefix('(')?.trim_start().get(1..)?;
        let end = rest.find(['\'', '"'])?;
        let whole = text.trim_end().ends_with(';');
        KEYS.into_iter().find(|key| *key == &rest[..end] && whole)
    };
    let present: Vec<&str> = config.lines().filter_map(names).collect();
    let mut out = String::with_capacity(config.len() + 1024);
    let mut named = false;
    for text in config.split_inclusive('\n') {
        if text.trim_start().starts_with("$table_prefix") {
            named = true;
            for key in KEYS.iter().filter(|k| !present.contains(k)) {
                out.push_str(&line(key));
                out.push('\n');
            }
        }
        match names(text) {
            Some(key) => {
                out.push_str(&line(key));
                out.push('\n');
            }
            None => out.push_str(text),
        }
    }
    named.then_some(out)
}

/// Gives a WordPress new secret keys: every sign-in of every user ends, an intruder's too.
pub(super) async fn keys(state: &AgentAppState, acc: &AccountRecord, install: &str) -> Result<()> {
    let path = format!("{install}/wp-config.php");
    let now = helper(state, acc, AccountFileRequest::Read { path: path.clone() }).await?;
    let config = now["content"].as_str().unwrap_or_default();
    let random = || {
        let part = || uuid::Uuid::new_v4().simple().to_string();
        part() + &part()
    };
    let next = with_new_keys(config, random).ok_or_else(|| {
        refused(
            ErrorCode::PreconditionFailed,
            "unknown_configuration",
            "the configuration of this WordPress is written in an unusual way; change the keys by hand",
        )
    })?;
    let request = AccountFileRequest::WriteChecked {
        path: path.clone(),
        content: next,
        remove: false,
        expected_exists: true,
        expected_content: config.to_owned(),
        expected_mtime: now["mtime"].as_str().unwrap_or_default().to_owned(),
        mode: mode_of(state, acc, &path).await,
    };
    helper(state, acc, request).await?;
    let _one = WRITES.lock().await;
    let mut record = Record::read(&acc.account.id)?;
    let at = iso(OffsetDateTime::now_utc());
    record.renewed.insert(install.to_owned(), at);
    record.write(&acc.account.id)
}

/// The mode a file has; a secret file when it cannot be read.
async fn mode_of(state: &AgentAppState, acc: &AccountRecord, path: &str) -> u32 {
    let (folder, name) = path.rsplit_once('/').unwrap_or(("", path));
    let request = AccountFileRequest::List {
        path: folder.to_owned(),
        show_hidden: false,
    };
    let list = helper(state, acc, request).await.unwrap_or_default();
    let mut entries = list.as_array().into_iter().flatten();
    let entry = entries.find(|e| e["name"] == name);
    let mode = entry.and_then(|e| e["mode"].as_u64());
    mode.map_or(0o600, |mode| allowed(mode as u32))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_key_is_replaced_and_a_missing_one_added() {
        let config = "<?php\ndefine('DB_NAME', 'a');\ndefine( 'AUTH_KEY',  'old;' );\r\n  define(\"NONCE_SALT\", \"old\");\n$table_prefix = 'wp_';\nrequire 'x';\n";
        let got = with_new_keys(config, || "new".to_owned()).unwrap();
        assert!(!got.contains("old"));
        assert_eq!(got.matches("'new' );").count(), KEYS.len());
        assert!(got.starts_with("<?php\ndefine('DB_NAME', 'a');\ndefine( 'AUTH_KEY', 'new' );\n"));
        assert!(got.ends_with("$table_prefix = 'wp_';\nrequire 'x';\n"));
        for key in KEYS {
            assert_eq!(got.matches(&format!("'{key}'")).count(), 1, "{key}");
        }
        assert_eq!(with_new_keys("<?php\nrequire 'a';\n", String::new), None);
    }

    #[test]
    fn a_package_comes_from_its_publisher() {
        let mut program = Program {
            root: "www".to_owned(),
            install: "blog".to_owned(),
            slug: Some("forms".to_owned()),
            name: "Forms".to_owned(),
            version: "1".to_owned(),
            newest: Some("2.1".to_owned()),
        };
        let (_, url) = package(&program, "2.1");
        assert_eq!(url, "https://downloads.wordpress.org/plugin/forms.2.1.zip");
        assert_eq!(target(&program), "www/blog/wp-content/plugins");
        program.slug = None;
        let (_, url) = package(&program, "7.0");
        assert!(url.ends_with("/release/wordpress-7.0-no-content.zip"));
        assert_eq!(target(&program), "www/blog");
    }
}
