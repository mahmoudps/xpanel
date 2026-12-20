//! Long-running programs of the server owner. systemd already restarts what stops, so a daemon is
//! one unit with `Restart=`: no supervisor stays in memory.

use std::path::Path;
use std::sync::Arc;

use axum::Router;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use xpanel_core::{AccountStatus, ErrorCode, Result};
use xpanel_os::systemd::{
    account_slice_name, assert_host_command_argv, assert_task_directory_path,
};
use xpanel_state::paths::server_file;

use crate::account_runtime::quote_exec_arg;
use crate::executor::HostAction;
use crate::host_call::{
    self as call, HostCall, argv, invalid, new_id, plain_text, refused, revision, run, saved,
    unit_log, unit_view,
};
use crate::ports::{StateSnapshot, now_iso_millis_utc};
use crate::reconciler::RenderedConfigFile;
use crate::routes::AgentAppState;
use crate::state_store::read_json_if_exists;

const FILE: &str = "daemons.json";
const DAEMONS_MAX: usize = 50;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Profile {
    restart_sec: u32,
    burst: u32,
    window_sec: u32,
}

impl Default for Profile {
    fn default() -> Self {
        Self {
            restart_sec: 3,
            burst: 5,
            window_sec: 60,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Daemon {
    id: String,
    name: String,
    command: String,
    user: String,
    #[serde(default)]
    directory: String,
    restart: Restart,
    #[serde(default)]
    enabled: bool,
    #[serde(default)]
    remark: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum Restart {
    Always,
    OnFailure,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
struct Daemons {
    #[serde(default)]
    profile: Profile,
    #[serde(default)]
    daemons: Vec<Daemon>,
}

pub(crate) fn routes() -> Router<Arc<AgentAppState>> {
    Router::new()
        .route(
            "/host/daemons",
            call::get(view).merge(call::post(daemon_save)),
        )
        .route(
            "/host/daemons/{id}",
            call::put(daemon_save).merge(call::delete(daemon_remove)),
        )
        .route(
            "/host/daemons/{id}/start",
            call::post(|op| act(op, "start")),
        )
        .route("/host/daemons/{id}/stop", call::post(|op| act(op, "stop")))
        .route(
            "/host/daemons/{id}/restart",
            call::post(|op| act(op, "restart")),
        )
        .route("/host/daemons/{id}/log", call::get(log))
        .route(
            "/host/daemon-profile",
            call::get(profile_view).merge(call::put(profile_save)),
        )
}

fn unit(name: &str) -> String {
    format!("xpanel-daemon-{name}.service")
}

/// A name a unit can carry.
pub(crate) fn is_unit_word(name: &str) -> bool {
    (1..=31).contains(&name.len())
        && name.starts_with(|c: char| c.is_ascii_lowercase())
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

fn check(next: &Daemons, previous: &Daemons, accounts: &[String]) -> Result<()> {
    let Profile {
        restart_sec,
        burst,
        window_sec,
    } = next.profile;
    if !(1..=600).contains(&restart_sec)
        || !(1..=100).contains(&burst)
        || !(10..=86_400).contains(&window_sec)
    {
        return Err(invalid(
            "daemon_profile",
            "wait 1 to 600 seconds, allow 1 to 100 restarts, and count them in 10 to 86400 seconds",
        ));
    }
    if next.daemons.len() > DAEMONS_MAX {
        return Err(refused(
            ErrorCode::Conflict,
            "list_full",
            "the list is full",
        ));
    }
    for (at, daemon) in next.daemons.iter().enumerate() {
        if !is_unit_word(&daemon.name) {
            return Err(invalid(
                "daemon_name",
                "a name starts with a letter and has up to 31 lowercase letters, digits or hyphens",
            ));
        }
        if next.daemons[..at].iter().any(|d| d.name == daemon.name) {
            return Err(refused(
                ErrorCode::Conflict,
                "name_taken",
                "another entry already has this name",
            ));
        }
        // A saved daemon of an account suspended since then stays; only a new or changed one is refused.
        if daemon.user != "root"
            && !accounts.contains(&daemon.user)
            && !previous.daemons.contains(daemon)
        {
            return Err(invalid(
                "daemon_user",
                "a daemon runs as root or as an active hosting account",
            ));
        }
        assert_host_command_argv(&daemon.command)?;
        if !daemon.directory.is_empty() {
            assert_task_directory_path(&daemon.directory)?;
        }
    }
    Ok(())
}

fn render_unit(daemon: &Daemon, profile: &Profile) -> Result<String> {
    let slice = match daemon.user.as_str() {
        "root" => String::new(),
        user => format!("Slice={}\n", account_slice_name(user)?),
    };
    let directory = match daemon.directory.as_str() {
        "" => String::new(),
        // `WorkingDirectory=` takes the rest of the line as it is, except `%`.
        path => format!("WorkingDirectory={}\n", path.replace('%', "%%")),
    };
    let command: Vec<String> = assert_host_command_argv(&daemon.command)?
        .iter()
        .map(|word| quote_exec_arg(word))
        .collect();
    let restart = match daemon.restart {
        Restart::Always => "always",
        Restart::OnFailure => "on-failure",
    };
    Ok(format!(
        "# Managed by xPanel — daemon {name}\n\
         [Unit]\n\
         Description=xPanel daemon: {name}\n\
         After=network.target\n\
         StartLimitIntervalSec={window}\n\
         StartLimitBurst={burst}\n\n\
         [Service]\n\
         Type=simple\n\
         User={user}\n\
         {slice}{directory}\
         ExecStart={command}\n\
         StandardInput=null\n\
         Restart={restart}\n\
         RestartSec={wait}\n\n\
         [Install]\n\
         WantedBy=multi-user.target\n",
        name = daemon.name,
        window = profile.window_sec,
        burst = profile.burst,
        user = daemon.user,
        command = command.join(" "),
        wait = profile.restart_sec,
    ))
}

/// The unit of every daemon. One whose account is gone or suspended loses its unit and stops; it
/// never holds back the rest of the server.
pub(crate) fn append_generation(
    root: &Path,
    snapshot: &StateSnapshot,
    files: &mut Vec<RenderedConfigFile>,
    post_actions: &mut Vec<HostAction>,
) -> Result<bool> {
    let saved: Option<Daemons> = read_json_if_exists(&root.join(server_file(FILE)))?;
    let Some(Daemons { profile, daemons }) = saved else {
        return Ok(false);
    };
    let accounts = active_accounts(snapshot);
    let before = files.len();
    for daemon in daemons
        .iter()
        .filter(|d| d.user == "root" || accounts.contains(&d.user))
    {
        let unit = unit(&daemon.name);
        files.push(RenderedConfigFile {
            path: format!("/etc/systemd/system/{unit}"),
            content: render_unit(daemon, &profile)?,
            mode: 0o644,
            owner: "root".to_owned(),
            group: "root".to_owned(),
        });
        post_actions.extend(switch_daemon(unit, daemon.enabled));
    }
    Ok(files.len() > before)
}

/// Turns a unit of the owner on or off. It starts in the background, so a program that does not
/// hold is shown as failed on its page and never fails a server change.
pub(crate) fn switch_daemon(unit: String, on: bool) -> [HostAction; 2] {
    if !on {
        return crate::reconciler::switch_unit(unit, false);
    }
    [
        HostAction::Systemd {
            verb: "enable".to_owned(),
            unit: unit.clone(),
        },
        HostAction::Exec {
            argv: argv(["/usr/bin/systemctl", "start", "--no-block", "--", &unit]),
            run_as_user: None,
        },
    ]
}

fn active_accounts(snapshot: &StateSnapshot) -> Vec<String> {
    snapshot
        .accounts
        .iter()
        .filter(|a| a.account.status == AccountStatus::Active)
        .map(|a| a.account.username.clone())
        .collect()
}

fn load(op: &HostCall) -> Result<Daemons> {
    Ok(saved(&op.state, FILE)?.unwrap_or_default())
}

fn find<'a>(all: &'a Daemons, id: &str) -> Result<&'a Daemon> {
    all.daemons.iter().find(|d| d.id == id).ok_or_else(|| {
        refused(
            ErrorCode::NotFound,
            "entry_unknown",
            "this entry no longer exists",
        )
    })
}

async fn view(op: HostCall) -> Result<Value> {
    let all = load(&op)?;
    let mut rows = Vec::new();
    for daemon in &all.daemons {
        let mut row = json!(daemon);
        row["observed"] = unit_view(&op.state, &unit(&daemon.name)).await?;
        rows.push(row);
    }
    let accounts = active_accounts(&op.state.store.read_snapshot()?);
    let users = [vec!["root".to_owned()], accounts].concat();
    Ok(json!({
        "revision": revision(&all),
        "rows": rows,
        "users": users,
        "observedAt": now_iso_millis_utc(),
    }))
}

/// Saves, applies, and runs the daemon from its new unit.
async fn change(op: &HostCall, next: Daemons, restart: &[&str]) -> Result<String> {
    let previous = load(op)?;
    op.require_revision(&revision(&previous))?;
    check(
        &next,
        &previous,
        &active_accounts(&op.state.store.read_snapshot()?),
    )?;
    op.save_and_apply(FILE, &previous, &next).await?;
    for name in restart {
        verb(op, "restart", name).await?;
    }
    Ok(revision(&next))
}

async fn verb(op: &HostCall, verb: &str, name: &str) -> Result<()> {
    let unit = unit(name);
    if verb != "stop" {
        // A program that failed too often is held back until this is cleared.
        let clear = argv(["/usr/bin/systemctl", "reset-failed", "--", &unit]);
        op.state.executor.run_command(&clear).await?;
    }
    let asked = argv(["/usr/bin/systemctl", verb, "--", &unit]);
    run(&op.state, asked, "the service manager refused this action").await?;
    Ok(())
}

async fn daemon_save(op: HostCall) -> Result<Value> {
    let previous = load(&op)?;
    let field = |name: &str| op.body[name].as_str().unwrap_or("").trim().to_owned();
    let id = match op.param("id") {
        "" => new_id(),
        id => find(&previous, id)?.id.clone(),
    };
    let daemon = Daemon {
        name: field("name"),
        command: field("command").replace("\r\n", "\n"),
        user: field("user"),
        directory: field("directory"),
        restart: match field("restart").as_str() {
            "on-failure" => Restart::OnFailure,
            "always" => Restart::Always,
            _ => {
                return Err(invalid(
                    "daemon_restart",
                    "choose when the daemon starts again",
                ));
            }
        },
        enabled: op.body["enabled"].as_bool().unwrap_or(true),
        remark: plain_text(&op.body, "remark", 200)?,
        id: id.clone(),
    };
    let (name, enabled) = (daemon.name.clone(), daemon.enabled);
    let mut next = previous;
    match next.daemons.iter_mut().find(|d| d.id == id) {
        Some(row) => *row = daemon,
        None => next.daemons.push(daemon),
    }
    let restart = [name.as_str()];
    let revision = change(&op, next, if enabled { &restart } else { &[] }).await?;
    Ok(json!({
        "id": id,
        "name": name,
        "revision": revision,
        "observed": unit_view(&op.state, &unit(&name)).await?,
    }))
}

async fn daemon_remove(op: HostCall) -> Result<Value> {
    let mut next = load(&op)?;
    let name = find(&next, op.param("id"))?.name.clone();
    next.daemons.retain(|d| d.name != name);
    let revision = change(&op, next, &[]).await?;
    Ok(json!({ "name": name, "revision": revision }))
}

async fn act(op: HostCall, action: &'static str) -> Result<Value> {
    let all = load(&op)?;
    let name = find(&all, op.param("id"))?.name.clone();
    verb(&op, action, &name).await?;
    let observed = unit_view(&op.state, &unit(&name)).await?;
    Ok(json!({ "name": name, "observed": observed }))
}

async fn log(op: HostCall) -> Result<Value> {
    let all = load(&op)?;
    let name = find(&all, op.param("id"))?.name.clone();
    unit_log(&op.state, &unit(&name)).await
}

async fn profile_view(op: HostCall) -> Result<Value> {
    let all = load(&op)?;
    Ok(json!({ "revision": revision(&all), "policy": all.profile }))
}

async fn profile_save(op: HostCall) -> Result<Value> {
    let mut next = load(&op)?;
    next.profile = serde_json::from_value(op.body["policy"].clone()).map_err(|_| {
        invalid(
            "settings_invalid",
            "these settings are not complete or not valid",
        )
    })?;
    let policy = json!(next.profile);
    let revision = change(&op, next, &[]).await?;
    Ok(json!({ "revision": revision, "policy": policy }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn daemon(name: &str, user: &str) -> Daemon {
        Daemon {
            id: new_id(),
            name: name.to_owned(),
            command: "/usr/bin/worker\n--rate=50%\n$HOME \"x\"".to_owned(),
            user: user.to_owned(),
            directory: "/srv/worker".to_owned(),
            restart: Restart::OnFailure,
            enabled: true,
            remark: String::new(),
        }
    }

    #[test]
    fn a_daemon_runs_its_own_words_in_its_account() {
        let unit = render_unit(&daemon("worker", "alice"), &Profile::default()).unwrap();
        assert!(
            unit.contains("\nUser=alice\nSlice=xpanel-alice.slice\nWorkingDirectory=/srv/worker\n"),
            "{unit}"
        );
        assert!(
            unit.contains("ExecStart=\"/usr/bin/worker\" \"--rate=50%%\" \"$$HOME \\\"x\\\"\"\n")
        );
        assert!(
            unit.contains("StartLimitBurst=5\n")
                && unit.contains("Restart=on-failure\nRestartSec=3\n")
        );
    }

    #[test]
    fn a_daemon_needs_a_free_name_an_active_account_and_a_program_path() {
        let accounts = ["alice".to_owned()];
        let of = |daemons| Daemons {
            profile: Profile::default(),
            daemons,
        };
        let none = Daemons::default();
        check(
            &of(vec![daemon("worker", "alice"), daemon("other", "root")]),
            &none,
            &accounts,
        )
        .unwrap();
        assert!(
            check(
                &of(vec![daemon("a", "root"), daemon("a", "root")]),
                &none,
                &accounts
            )
            .is_err()
        );
        assert!(check(&of(vec![daemon("a", "bob")]), &none, &accounts).is_err());
        assert!(check(&of(vec![daemon("../a", "root")]), &none, &accounts).is_err());
        let kept = daemon("a", "bob");
        let saved = of(vec![kept.clone()]);
        let more = of(vec![kept, daemon("b", "root")]);
        check(&more, &saved, &accounts).unwrap();
        let mut relative = daemon("a", "root");
        relative.command = "worker".to_owned();
        assert!(check(&of(vec![relative]), &none, &accounts).is_err());
    }
}
