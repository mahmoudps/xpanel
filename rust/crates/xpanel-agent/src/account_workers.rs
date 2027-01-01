//! Workers: programs of an account that run all the time and take no visitors, such as the reader
//! of a queue. A worker has no site, no port and no socket. It runs as the account, in its slice and
//! under the isolation of its applications, and its output goes to the journal.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use xpanel_core::{ErrorCode, Result};
use xpanel_os::account_config;

use crate::account_runtime::{
    RuntimeKind, UnitState, env_file, is_home_relative, is_name, is_shell_text, quote_env,
    quote_exec_arg, refused, root_file, state_name,
};
use crate::language_runtimes::{bin_dir, is_line, path_with};
use crate::ports::AccountRecord;
use crate::reconciler::RenderedConfigFile;

pub const MAX_WORKERS: usize = 10;

/// When systemd starts the worker again by itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum RestartRule {
    Always,
    OnFailure,
    Never,
}

impl RestartRule {
    const fn systemd(self) -> &'static str {
        match self {
            Self::Always => "always",
            Self::OnFailure => "on-failure",
            Self::Never => "no",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Worker {
    pub name: String,
    /// The folder it runs in, relative to the account home.
    pub root: String,
    pub command: String,
    /// The Node.js and Python lines whose programs its command finds first; absent, the server's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub python_version: Option<String>,
    pub restart: RestartRule,
    pub env: BTreeMap<String, String>,
    pub enabled: bool,
    pub updated_at: String,
}

impl Worker {
    fn versions(&self) -> impl Iterator<Item = (RuntimeKind, &str)> {
        let node = self.node_version.as_deref().map(|l| (RuntimeKind::Node, l));
        let python = self
            .python_version
            .as_deref()
            .map(|l| (RuntimeKind::Python, l));
        node.into_iter().chain(python)
    }

    /// The grammar the saved file must keep, beside its variables.
    pub fn is_valid(&self) -> bool {
        is_name(&self.name)
            && is_home_relative(&self.root, 8)
            && is_shell_text(&self.command)
            && self.versions().all(|(kind, line)| is_line(kind, line))
    }
}

pub fn worker_unit(user: &str, name: &str) -> String {
    format!("xpanel-worker-{user}-{name}.service")
}

fn env_path(user: &str, name: &str) -> String {
    // No application has a point in its name.
    account_config::runtime_file(user, &format!("worker.{name}.env"))
}

/// The `worker` object of `worker.save`, without its variables.
pub fn parse(w: &Map<String, Value>, env: BTreeMap<String, String>) -> Option<Worker> {
    let text = |key: &str| w.get(key).and_then(Value::as_str).map(str::to_owned);
    let line = |key: &str| match w.get(key) {
        None | Some(Value::Null) => Some(None),
        Some(Value::String(line)) => Some(Some(line.clone())),
        Some(_) => None,
    };
    let worker = Worker {
        name: text("name")?,
        root: text("root")?,
        command: text("command")?.trim().to_owned(),
        node_version: line("nodeVersion")?,
        python_version: line("pythonVersion")?,
        restart: serde_json::from_value(w.get("restart")?.clone()).ok()?,
        env,
        enabled: false,
        updated_at: String::new(),
    };
    let known = [
        "name",
        "root",
        "command",
        "nodeVersion",
        "pythonVersion",
        "restart",
        "env",
    ];
    (worker.is_valid() && w.keys().all(|k| known.contains(&k.as_str()))).then_some(worker)
}

/// Saves a worker: a new one is saved stopped, an existing one keeps its state.
pub fn save(
    workers: &mut Vec<Worker>,
    worker: &Worker,
    has_version: impl Fn(RuntimeKind, &str) -> bool,
    now: &str,
) -> Result<()> {
    if !worker
        .versions()
        .all(|(kind, line)| has_version(kind, line))
    {
        return Err(refused(
            ErrorCode::PreconditionFailed,
            "this version is not installed on the server",
            Some("version_missing"),
        ));
    }
    let mut record = worker.clone();
    now.clone_into(&mut record.updated_at);
    if let Some(slot) = workers.iter_mut().find(|w| w.name == worker.name) {
        record.enabled = slot.enabled;
        *slot = record;
        return Ok(());
    }
    if workers.len() >= MAX_WORKERS {
        return Err(refused(
            ErrorCode::LimitExceeded,
            "the worker limit is reached",
            None,
        ));
    }
    workers.push(record);
    Ok(())
}

pub fn find<'a>(workers: &'a [Worker], name: &str) -> Result<&'a Worker> {
    workers
        .iter()
        .find(|w| w.name == name)
        .ok_or_else(|| refused(ErrorCode::NotFound, "worker not found", None))
}

/// The unit and the variables of every worker that is on, with the units to start.
pub fn compile(acc: &AccountRecord, workers: &[Worker]) -> (Vec<RenderedConfigFile>, Vec<String>) {
    let a = &acc.account;
    let user = &a.username;
    let mut files = Vec::new();
    let mut units = Vec::new();
    for w in workers.iter().filter(|w| w.enabled) {
        let name = &w.name;
        let root = format!("{}/{}", a.home, w.root);
        let unit = worker_unit(user, name);
        let mut folders: Vec<String> = [".venv/bin", "node_modules/.bin"]
            .map(|f| format!("{root}/{f}"))
            .to_vec();
        folders.extend(w.versions().map(|(kind, line)| bin_dir(kind, line)));
        let env = [
            quote_env("PATH", &path_with(&folders)),
            quote_env("NODE_ENV", "production"),
            quote_env("PYTHONUNBUFFERED", "1"),
        ];
        let isolation = crate::compiler::account_isolation_lines(user, a.uid, &a.home, "", false);
        files.push(root_file(
            format!("/etc/systemd/system/{unit}"),
            format!(
                "# Generated by xPanel (worker {name} for {user}). Manual edits are overwritten.\n\
[Unit]\n\
Description=xPanel worker {name} for {user}\n\
After=network.target\n\
StartLimitIntervalSec=300\n\
StartLimitBurst=10\n\n\
[Service]\n\
Type=simple\n\
WorkingDirectory={root}\n\
Environment={}\n\
EnvironmentFile={}\n\
ExecStart={} /bin/sh -c {}\n\
Restart={}\n\
RestartSec=5s\n\
TimeoutStopSec=60s\n\
LimitNOFILE=65536\n\
{isolation}\n\
RestrictAddressFamilies=AF_NETLINK\n\n\
[Install]\n\
WantedBy=multi-user.target\n",
                env.join(" "),
                env_path(user, name),
                crate::compiler::bind_guard(None).join(" "),
                quote_exec_arg(&format!("exec {}", w.command)),
                w.restart.systemd(),
            ),
            0o644,
        ));
        files.push(env_file(
            env_path(user, name),
            &format!("worker {name} of {user}"),
            &w.env,
        ));
        units.push(unit);
    }
    (files, units)
}

/// The workers that are never expected to be stopped while they are on, by log name and unit.
pub fn expected(user: &str, workers: &[Worker]) -> Vec<(String, String)> {
    workers
        .iter()
        .filter(|w| w.enabled && w.restart == RestartRule::Always)
        .map(|w| (format!("worker:{}", w.name), worker_unit(user, &w.name)))
        .collect()
}

pub fn view(user: &str, workers: &[Worker], states: &BTreeMap<String, UnitState>) -> Vec<Value> {
    workers
        .iter()
        .map(|w| {
            let unit = states.get(&worker_unit(user, &w.name));
            let state = state_name(unit);
            json!({
                "name": w.name,
                "root": w.root,
                "command": w.command,
                "nodeVersion": w.node_version,
                "pythonVersion": w.python_version,
                "restart": w.restart,
                "env": w.env.iter().map(|(k, v)| json!({ "name": k, "value": v })).collect::<Vec<_>>(),
                "enabled": w.enabled,
                "state": state,
                "restarts": unit.and_then(|u| u.restarts),
                "memoryBytes": unit.and_then(|u| u.memory_bytes).filter(|_| state == "running"),
                "updatedAt": w.updated_at,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn account() -> AccountRecord {
        serde_json::from_value(json!({ "id": "a1", "username": "alice", "uid": 2001, "gid": 2001, "home": "/home/alice",
            "primaryDomain": "a.test", "planId": "p1", "ownerId": null, "status": "active", "suspendReason": null,
            "contactEmail": "a@a.test", "ipv4": "203.0.113.5", "shell": "none", "createdAt": "2026-01-01T00:00:00Z" }))
        .unwrap()
    }

    fn asked(change: Value) -> Option<Worker> {
        let mut w = json!({ "name": "queue", "root": "apps/shop", "command": "php artisan queue:work",
            "nodeVersion": null, "pythonVersion": null, "restart": "always", "env": {} });
        for (k, v) in change.as_object().unwrap() {
            w[k] = v.clone();
        }
        parse(w.as_object().unwrap(), BTreeMap::new())
    }

    #[test]
    fn a_worker_keeps_to_its_grammar() {
        assert_eq!(asked(json!({})).unwrap().restart, RestartRule::Always);
        assert!(asked(json!({ "nodeVersion": "24", "pythonVersion": "3.13" })).is_some());
        for bad in [
            json!({ "name": "Queue 1" }),
            json!({ "root": "../bob" }),
            json!({ "command": "" }),
            json!({ "command": "a\nExecStart=/bin/id" }),
            json!({ "restart": "sometimes" }),
            json!({ "nodeVersion": "25" }),
            json!({ "pythonVersion": "../3.13" }),
            json!({ "port": 20001 }),
        ] {
            assert!(asked(bad.clone()).is_none(), "{bad}");
        }
    }

    #[test]
    fn a_new_worker_is_saved_stopped_and_an_edit_keeps_it_running() {
        let worker = asked(json!({ "nodeVersion": "24" })).unwrap();
        let mut all = Vec::new();
        let refused = save(&mut all, &worker, |_, _| false, "t1").unwrap_err();
        assert_eq!(refused.detail["reason"], json!("version_missing"));
        save(
            &mut all,
            &worker,
            |kind, line| kind == RuntimeKind::Node && line == "24",
            "t1",
        )
        .unwrap();
        assert!(!all[0].enabled && all[0].updated_at == "t1");
        all[0].enabled = true;
        save(&mut all, &worker, |_, _| true, "t2").unwrap();
        assert!(all.len() == 1 && all[0].enabled && all[0].updated_at == "t2");
        for i in 1..MAX_WORKERS {
            let mut next = worker.clone();
            next.name = format!("w{i}");
            save(&mut all, &next, |_, _| true, "t").unwrap();
        }
        let mut last = worker.clone();
        last.name = "last".into();
        assert!(save(&mut all, &last, |_, _| true, "t").is_err());
    }

    #[test]
    fn a_worker_runs_as_the_account_without_a_port_and_stops_after_repeated_crashes() {
        let mut worker =
            asked(json!({ "nodeVersion": "24", "command": "node queue.js --name \"a b\"" }))
                .unwrap();
        assert!(
            compile(&account(), std::slice::from_ref(&worker))
                .0
                .is_empty(),
            "off"
        );
        worker.enabled = true;
        worker.env.insert("QUEUE".into(), "mail".into());
        let (files, units) = compile(&account(), std::slice::from_ref(&worker));
        assert_eq!(units, ["xpanel-worker-alice-queue.service"]);
        let unit = &files[0].content;
        for line in [
            "User=alice",
            "Slice=xpanel-2001.slice",
            "WorkingDirectory=/home/alice/apps/shop",
            "SocketBindDeny=any",
            "ProtectHome=tmpfs",
            "Restart=always",
            "StartLimitBurst=10",
            "StartLimitIntervalSec=300",
        ] {
            assert!(unit.lines().any(|l| l == line), "{line}\n{unit}");
        }
        assert!(unit.contains("/home/alice/apps/shop/.venv/bin:/home/alice/apps/shop/node_modules/.bin:/opt/xpanel-runtimes/node/24/bin:/usr/local/bin"));
        assert!(!unit.contains("--allow-tcp") && !unit.contains(".sock"));
        assert!(files[1].path.ends_with("/worker.queue.env") && files[1].mode == 0o600);
        assert!(files[1].content.contains("QUEUE="));
    }

    #[test]
    fn only_a_worker_that_always_runs_is_missed_when_it_stops() {
        let mut all = Vec::new();
        for (name, rule) in [("a", "always"), ("b", "on-failure"), ("c", "never")] {
            let mut w = asked(json!({ "name": name, "restart": rule })).unwrap();
            w.enabled = true;
            all.push(w);
        }
        assert_eq!(
            expected("alice", &all),
            [(
                "worker:a".to_owned(),
                "xpanel-worker-alice-a.service".to_owned()
            )]
        );
    }
}
