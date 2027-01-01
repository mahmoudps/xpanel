//! The applications of an import (`plan.applications`), registered with the service of the
//! account's own Applications page: the same checks, the same package step and the same start. What
//! stands there already stays as it is; a second run repeats only a step that failed. Whatever fails
//! is named in the account's mapping with the step that is left; no application fails a move.

use std::cmp::Reverse;
use std::time::Duration;

use axum::http::Method;
use serde_json::{Value, json};
use tokio::time::{Instant, sleep};

use super::carry::Report;
use crate::AppState;
use crate::routes::CallerContext;

/// How long the packages of one account's applications may take together.
const PACKAGES: Duration = Duration::from_secs(30 * 60);
const POLL: Duration = Duration::from_secs(2);
/// How many times in a row a started application must be seen running, and how often it is asked.
const STEADY: usize = 4;
const ASKED: usize = 20;

/// Where the applications of an import come from.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum From {
    /// An uploaded backup: the server keeps the runtimes it has.
    Upload,
    /// Another server: a runtime this one lacks is installed.
    Server,
    /// This server under its old panel: packages that are there stay as they are, for the old
    /// panel runs on them again after a return.
    Here,
}

/// Registers each application of the import `rec`.
pub(super) async fn register(
    state: &AppState,
    caller: &CallerContext,
    rec: &Value,
    from: From,
    report: &mut Report,
) {
    let host = Host::of(state, caller, rec);
    for app in planned(rec) {
        let shown = Shown::of(app);
        match host.add(app, from).await {
            Ok((here, None)) => report.same("app", &shown.subject, Some(&shown.source), &here),
            Ok((here, Some(note))) => {
                report.converted("app", &shown.subject, Some(&shown.source), &here, &note);
            }
            Err(note) => report.not_carried("app", &shown.subject, Some(&shown.source), &note),
        }
    }
}

/// After a sync: the files that came hold the source's packages, which belong to its system, so they
/// are installed here again, and an application that is on starts anew with its new files.
pub(super) async fn synced(
    state: &AppState,
    caller: &CallerContext,
    rec: &Value,
    report: &mut Report,
) {
    let host = Host::of(state, caller, rec);
    for app in planned(rec) {
        let shown = Shown::of(app);
        let own = match host.view().await {
            Ok(view) => standing(&view, app),
            Err(why) => {
                let left = format!(
                    "application-packages-failed: the applications could not be read after the sync: {why}; install its packages under Applications and restart it"
                );
                let name = text(app, "name");
                report.converted("app", &shown.subject, Some(&shown.source), name, &left);
                continue;
            }
        };
        let Some(own) = own else {
            continue; // the account removed it
        };
        if !same_program(&own, app) {
            continue;
        }
        let name = text(&own, "name");
        let run = own["enabled"] == true || down(&own, app);
        match host.finish(name, app["packages"] == true, run).await {
            Err(left) => report.converted("app", &shown.subject, Some(&shown.source), name, &left),
            Ok(()) if run && failed_before(rec, &shown.subject) => {
                report.same("app", &shown.subject, Some(&shown.source), name);
            }
            Ok(()) => {}
        }
    }
}

/// Whether the mapping of `rec` says that a step of this application failed.
fn failed_before(rec: &Value, subject: &str) -> bool {
    let mut rows = rec["result"]["mapping"].as_array().into_iter().flatten();
    rows.any(|row| {
        let note = text(row, "note");
        row["kind"] == "app"
            && row["subject"] == subject
            && ["application-packages-failed", "application-not-started"]
                .iter()
                .any(|code| note.starts_with(code))
    })
}

fn planned(rec: &Value) -> impl Iterator<Item = &Value> {
    let apps = rec["plan"]["applications"].as_array();
    apps.into_iter().flatten()
}

/// The application of the account that has the name or the address of `app`.
fn standing(view: &Value, app: &Value) -> Option<Value> {
    let mut domains = view["domains"].as_array().into_iter().flatten();
    let domain = domains.find(|d| d["name"] == app["site"])?;
    let mut there = view["apps"].as_array().into_iter().flatten();
    let same_place = |a: &&Value| a["domainId"] == domain["id"] && a["path"] == app["path"];
    let own = there.find(|a| a["name"] == app["name"] || same_place(a));
    own.cloned()
}

fn same_program(own: &Value, app: &Value) -> bool {
    own["root"] == app["root"] && own["startup"] == app["startup"]
}

/// Whether an application that ran at the source ended here.
fn down(own: &Value, app: &Value) -> bool {
    app["running"] == true && own["state"] == "failed"
}

fn text<'a>(v: &'a Value, key: &str) -> &'a str {
    v[key].as_str().unwrap_or_default()
}

/// The words the report has for an application: its address, and its runtime with the version it had
/// at the source.
struct Shown {
    subject: String,
    source: String,
}

impl Shown {
    fn of(app: &Value) -> Self {
        let path = text(app, "path").trim_end_matches('/');
        Self {
            subject: format!("{}{path}", text(app, "site")),
            source: runtime_shown(text(app, "runtime"), app["version"].as_str()),
        }
    }
}

fn runtime_shown(runtime: &str, version: Option<&str>) -> String {
    let name = match runtime {
        "node" => "Node.js",
        "python" => "Python",
        _ => "Ruby",
    };
    version.map_or_else(|| name.to_owned(), |v| format!("{name} {v}"))
}

/// The first `parts` numbers of a version: `v22.1.0` is 22 for Node.js and `Python 3.12.3` is 3.12.
fn numbers(version: &str, parts: usize) -> Vec<u32> {
    let from = version
        .find(|c: char| c.is_ascii_digit())
        .unwrap_or(version.len());
    version[from..]
        .split('.')
        .map_while(|n| n.parse().ok())
        .take(parts)
        .collect()
}

/// Whether `here` is another version than `there` as far as a program notices: the first number
/// of Node.js, the first two of Python and Ruby.
fn differs(runtime: &str, there: &str, here: &str) -> bool {
    let parts = if runtime == "node" { 1 } else { 2 };
    let (there, here) = (numbers(there, parts), numbers(here, parts));
    !there.is_empty() && !here.is_empty() && there != here
}

/// The version of `there` closest to `wanted`: the same, else the next one, else the last before it.
fn nearest(wanted: &str, there: &[String]) -> Option<String> {
    let want = numbers(wanted, 2);
    let newer = there
        .iter()
        .filter(|v| numbers(v, 2) >= want)
        .min_by_key(|v| numbers(v, 2));
    newer
        .or_else(|| there.iter().min_by_key(|v| Reverse(numbers(v, 2))))
        .cloned()
}

/// The line of Node.js among `lines` for a program that ran on `wanted`: the same one, or, where
/// the server's own version `own` is older or missing, the nearest. None where `own` serves.
fn node_line(wanted: &str, own: Option<&str>, lines: &[String]) -> Option<String> {
    let want = *numbers(wanted, 1).first()?;
    let own = own.and_then(|v| numbers(v, 1).first().copied());
    let line = nearest(&want.to_string(), lines)?;
    let serves = own.is_some_and(|own| own == want || (own > want && line != want.to_string()));
    (!serves).then_some(line)
}

/// This server as an account's applications see it.
struct Host<'a> {
    state: &'a AppState,
    caller: &'a CallerContext,
    user: &'a str,
    import: &'a str,
    until: Instant,
}

impl<'a> Host<'a> {
    fn of(state: &'a AppState, caller: &'a CallerContext, rec: &'a Value) -> Self {
        Self {
            state,
            caller,
            user: text(&rec["plan"]["account"], "username"),
            import: text(rec, "id"),
            until: Instant::now() + PACKAGES,
        }
    }

    async fn ask(&self, method: Method, path: &str, body: Option<Value>) -> Result<Value, String> {
        let answer = self
            .state
            .forward_agent_json(Some(self.caller), method, path, body);
        answer
            .await
            .map_err(|e| e.message.chars().take(300).collect())
    }

    async fn view(&self) -> Result<Value, String> {
        self.ask(
            Method::GET,
            &format!("/accounts/{}/runtime", self.user),
            None,
        )
        .await
    }

    /// One operation of the Applications page, bound to the settings as they are now.
    async fn change(&self, mut op: Value) -> Result<Value, String> {
        op["expectedRevision"] = self.view().await?["revision"].clone();
        self.ask(
            Method::POST,
            &format!("/accounts/{}/runtime", self.user),
            Some(op),
        )
        .await
    }

    async fn app(&self, name: &str) -> Result<Value, String> {
        let view = self.view().await?;
        let mut apps = view["apps"].as_array().into_iter().flatten();
        let app = apps.find(|a| a["name"] == name);
        Ok(app.cloned().unwrap_or_default())
    }

    /// Adds one application: what runs it here and what is left to do, or why it is not here.
    async fn add(&self, app: &Value, from: From) -> Result<(String, Option<String>), String> {
        let install = from != From::Upload;
        let as_it_was = from == From::Here && app["installed"] == true;
        let (root, startup) = (text(app, "root"), text(app, "startup"));
        let failed = |why: String| {
            format!(
                "application-not-added: {why}; its files are here, so add it under Applications with the folder {root} and the startup file {startup}"
            )
        };
        let (name, runtime) = (text(app, "name"), text(app, "runtime"));
        let mut view = self.view().await.map_err(failed)?;
        let mut domains = view["domains"].as_array().into_iter().flatten();
        let domain = domains
            .find(|d| d["name"] == app["site"])
            .cloned()
            .ok_or_else(|| failed("the site is not here".to_owned()))?;
        if let Some(own) = standing(&view, app) {
            let (name, lacks) = (text(&own, "name").to_owned(), own["deps"] == "failed");
            let left = match (lacks || down(&own, app)) && same_program(&own, app) {
                true => self.finish(&name, lacks, app["running"] == true).await,
                false => Ok(()),
            };
            return Ok((name, left.err()));
        }
        if view["plan"]["apps"] == false {
            return Err(format!(
                "application-plan: the account's plan has no applications; its files are here, so switch applications on in the plan and add it under Applications with the folder {root} and the startup file {startup}"
            ));
        }
        let mut here = runtime_of(&view, runtime);
        let line = match (runtime, app["version"].as_str()) {
            ("node", Some(wanted)) => self.node(wanted, &here, install).await,
            _ => None,
        };
        if line.is_some() {
            // It runs beside the server's own, and brings its own npm.
        } else if install && here["available"] != true {
            let wanted: &[&str] = match runtime {
                "node" => &["nodejs", "npm"],
                "python" => &["python3-venv"],
                _ => &[],
            };
            self.install(wanted).await.ok();
            view = self.view().await.map_err(failed)?;
            here = runtime_of(&view, runtime);
        } else if install && runtime == "node" && app["packages"] == true && !as_it_was {
            self.install(&["npm"]).await.ok();
        }
        if line.is_none() && here["available"] != true {
            let runtime = runtime_shown(runtime, None);
            return Err(format!(
                "application-runtime-missing: this server has no {runtime}; its files are here, so install {runtime} under App runtimes in xWHM and add it under Applications with the folder {root} and the startup file {startup}"
            ));
        }
        let mut version = line
            .clone()
            .unwrap_or_else(|| text(&here, "version").to_owned());
        let mut environment = Value::Null;
        if runtime == "python"
            && !as_it_was
            && let Some(wanted) = app["version"]
                .as_str()
                .filter(|w| differs(runtime, w, &version))
            && let Some(other) = self.python(wanted, &version, install).await
            && app["packages"] == true
        {
            // A version that is not the system's runs from an environment of its own.
            let made = self.environment(name, &other).await;
            if made.is_ok() {
                version = other;
                environment = json!(name);
            }
        }
        let mut wanted = json!({
            "name": name, "runtime": runtime, "root": app["root"], "startup": app["startup"],
            "domainId": domain["id"], "path": app["path"], "env": app["env"],
        });
        if !environment.is_null() {
            wanted["pythonEnv"] = environment.clone();
        }
        if let Some(line) = line {
            wanted["version"] = json!(line);
        }
        self.change(json!({ "op": "app.save", "app": wanted }))
            .await
            .map_err(failed)?;
        let shown_here = runtime_shown(runtime, Some(&version));
        let needs = !as_it_was
            && (app["packages"] == true || (runtime == "python" && environment.is_null()));
        let running = app["running"] == true;
        let there = app["version"].as_str();
        let note = match self.finish(name, needs, running).await {
            Err(left) => left,
            Ok(()) if there.is_some_and(|v| differs(runtime, v, &version)) => {
                let there = runtime_shown(runtime, there);
                format!(
                    "application-version: it ran on {there} and runs on {shown_here} here, the nearest version of this server; open its pages once"
                )
            }
            Ok(()) if !running => format!(
                "application-off: it did not run on the old server either; start the application {name} under Applications when it should"
            ),
            Ok(()) => return Ok((shown_here, None)),
        };
        Ok((shown_here, Some(note)))
    }

    /// Installs the packages of the application `name` where it `needs` them and starts it where it is
    /// to run; the error is what is left to do.
    async fn finish(&self, name: &str, needs: bool, run: bool) -> Result<(), String> {
        let packages = match needs {
            true => self.packages(name).await,
            false => Ok(()),
        };
        let started = match run {
            true => self.start(name).await,
            false => Ok(()),
        };
        Err(match (packages, started) {
            (Ok(()), Ok(())) => return Ok(()),
            (Err(step), Err(_)) => format!(
                "application-packages-failed: its packages were not installed: {step}; it did not start without them, so read the log of the application {name} under Applications, install its packages there and start it"
            ),
            (Err(step), Ok(())) => format!(
                "application-packages-failed: its packages were not installed: {step}; install them for the application {name} under Applications"
            ),
            (Ok(()), Err(why)) => format!(
                "application-not-started: it is added and did not start: {why}; read the log of the application {name} under Applications, install its packages there where the log names one, and start it"
            ),
        })
    }

    /// Installs components of the Software Center that this server lacks.
    async fn install(&self, ids: &[&str]) -> Result<(), String> {
        let _turn = crate::transfer_runs::INSTALLING.lock().await;
        let center = self
            .ask(Method::GET, "/host/software-center?page=runtime", None)
            .await?;
        let rows = center["components"].as_array().into_iter().flatten();
        let lacking: Vec<&str> = rows
            .filter(|c| c["state"] == "absent" || c["state"] == "partial")
            .filter_map(|c| c["id"].as_str())
            .filter(|id| ids.contains(id))
            .collect();
        if lacking.is_empty() {
            return Ok(());
        }
        let change = json!({
            "action": "install", "componentIds": lacking, "expectedRevision": center["revision"],
        });
        let import = Some(self.import);
        crate::transfer_runs::host_job(
            self.state,
            self.caller,
            "/host/software-center/apply",
            &change,
            import,
        )
        .await
        .map_err(|e| e.message)
    }

    /// The Node.js line that runs a program written for `wanted`, installed where it is not here;
    /// None where the server's own version, `system`, is to run it.
    async fn node(&self, wanted: &str, system: &Value, install: bool) -> Option<String> {
        let own = (system["available"] == true).then(|| text(system, "version"));
        let lines = self.lines("node").await;
        let all: Vec<String> = lines.iter().map(|(line, _)| line.clone()).collect();
        let line = node_line(wanted, own, &all)?;
        let here = lines.contains(&(line.clone(), true));
        (here || (install && self.install_line("node", &line).await)).then_some(line)
    }

    /// The lines of `language` this panel can install beside the server's own version, and whether
    /// each is here.
    async fn lines(&self, language: &str) -> Vec<(String, bool)> {
        let read = self.ask(Method::GET, "/host/language-runtimes", None).await;
        let read = read.unwrap_or_default();
        let rows = read["versions"].as_array().into_iter().flatten();
        rows.filter(|r| r["language"] == language)
            .map(|r| (text(r, "line").to_owned(), !r["installed"].is_null()))
            .collect()
    }

    /// Installs a line of `language` that is not here; whether it is here after that.
    async fn install_line(&self, language: &str, line: &str) -> bool {
        let _turn = crate::transfer_runs::INSTALLING.lock().await;
        let there = self.lines(language).await;
        let Some((_, here)) = there.iter().find(|(l, _)| l == line) else {
            return false;
        };
        *here
            || crate::transfer_runs::host_job(
                self.state,
                self.caller,
                &format!("/host/language-runtimes/{language}/{line}"),
                &json!({}),
                Some(self.import),
            )
            .await
            .is_ok()
    }

    /// The Python version of this server that is nearest to `wanted`, once `wanted` itself was asked
    /// for; None where it is the system's own, `system`.
    async fn python(&self, wanted: &str, system: &str, install: bool) -> Option<String> {
        let minor = |v: &str| {
            numbers(v, 2)
                .iter()
                .map(u32::to_string)
                .collect::<Vec<_>>()
                .join(".")
        };
        let installed = || async {
            let read = self
                .ask(Method::GET, "/host/application-projects", None)
                .await;
            let read = read.unwrap_or_default();
            let rows = read["python"].as_array().into_iter().flatten();
            let there = rows.filter(|p| p["installed"] == true);
            let mut all: Vec<String> = there.map(|p| text(p, "version").to_owned()).collect();
            all.push(minor(system));
            all
        };
        let mut there = installed().await;
        if install && !there.contains(&minor(wanted)) {
            let id = format!("python{}", minor(wanted).replace('.', ""));
            self.install(&[&id]).await.ok();
            there = installed().await;
            if !there.contains(&minor(wanted)) && self.install_line("python", &minor(wanted)).await
            {
                there = installed().await;
            }
        }
        nearest(wanted, &there).filter(|v| *v != minor(system))
    }

    /// Makes the Python environment `name` of the account.
    async fn environment(&self, name: &str, version: &str) -> Result<(), String> {
        let revision = self.view().await?["revision"].clone();
        let op = json!({ "op": "pyenv.create", "expectedRevision": revision, "name": name, "version": version });
        let body = json!({ "account": self.user, "op": op });
        crate::transfer_runs::host_job(
            self.state,
            self.caller,
            "/host/application-projects",
            &body,
            Some(self.import),
        )
        .await
        .map_err(|e| e.message)
    }

    /// Installs the packages of the application `name` as its account.
    async fn packages(&self, name: &str) -> Result<(), String> {
        self.change(json!({ "op": "app.deps", "name": name }))
            .await?;
        loop {
            sleep(POLL).await;
            match text(&self.app(name).await?, "deps") {
                "running" if Instant::now() > self.until => {
                    return Err("they were not ready in time".to_owned());
                }
                "running" => {}
                "succeeded" => return Ok(()),
                _ => return Err("the install ended with an error".to_owned()),
            }
        }
    }

    /// Starts the application `name`, anew where it is on, and sees it run for a while.
    async fn start(&self, name: &str) -> Result<(), String> {
        let op = match self.app(name).await?["enabled"] == true {
            true => "app.restart",
            false => "app.start",
        };
        self.change(json!({ "op": op, "name": name })).await?;
        let mut steady = 0;
        for _ in 0..ASKED {
            sleep(POLL).await;
            let app = self.app(name).await?;
            steady = match text(&app, "state") {
                "running" if app["restarts"].as_u64().unwrap_or(0) == 0 => steady + 1,
                "failed" => break,
                _ => 0,
            };
            if steady == STEADY {
                return Ok(());
            }
        }
        Err("the program ended after its start".to_owned())
    }
}

/// What the view says of `runtime` on this server.
fn runtime_of(view: &Value, runtime: &str) -> Value {
    let mut all = view["host"]["runtimes"].as_array().into_iter().flatten();
    let found = all.find(|r| r["kind"] == runtime);
    found.cloned().unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_second_run_knows_its_application_and_whether_a_step_of_it_failed() {
        let app = json!({ "name": "shop", "site": "a.example", "path": "/", "root": "shop",
            "startup": "app.js", "running": true, "packages": true });
        let own = json!({ "name": "store", "domainId": "d1", "path": "/", "root": "shop",
            "startup": "app.js", "state": "failed" });
        let view = |own: &Value| json!({ "domains": [{ "id": "d1", "name": "a.example" }], "apps": [own] });
        let here = standing(&view(&own), &app).unwrap();
        assert!(same_program(&here, &app) && down(&here, &app));
        let mut other = own.clone();
        other["path"] = json!("/api");
        assert_eq!(standing(&view(&other), &app), None);
        // What the customer stopped or changed here stays as it is.
        other["state"] = json!("stopped");
        other["startup"] = json!("server.js");
        assert!(!down(&other, &app) && !same_program(&other, &app));

        let row = |note: &str| json!({ "result": { "mapping": [{ "kind": "app", "subject": "a.example", "note": note }] } });
        assert!(failed_before(
            &row("application-not-started: it ended"),
            "a.example"
        ));
        assert!(!failed_before(
            &row("application-version: it ran on Node.js 18"),
            "a.example"
        ));
    }

    #[test]
    fn the_nearest_version_is_the_same_the_next_or_the_last_before() {
        let there = ["3.10", "3.12", "3.13"].map(str::to_owned);
        for (wanted, takes) in [
            ("3.12.4", "3.12"),
            ("3.11", "3.12"),
            ("3.9", "3.10"),
            ("3.14", "3.13"),
        ] {
            assert_eq!(nearest(wanted, &there).as_deref(), Some(takes), "{wanted}");
        }
        assert_eq!(nearest("3.9", &[]), None);
    }

    #[test]
    fn a_program_of_node_runs_on_its_own_line_and_never_on_an_older_one() {
        let lines = ["26", "24", "22", "20", "18"].map(str::to_owned);
        for (wanted, own, takes) in [
            ("v22.24.0", Some("v10.24.0"), Some("22")),
            ("v22.24.0", Some("v22.1.0"), None),
            ("v20.1.0", Some("v24.1.0"), Some("20")),
            // No line is as old, and the server's own is newer than the program.
            ("v14.21.0", Some("v22.1.0"), None),
            ("v14.21.0", Some("v10.24.0"), Some("18")),
            ("v27.0.0", Some("v24.1.0"), Some("26")),
            ("v22.24.0", None, Some("22")),
        ] {
            assert_eq!(
                node_line(wanted, own, &lines).as_deref(),
                takes,
                "{wanted} on {own:?}"
            );
        }
        assert_eq!(node_line("", None, &lines), None);
        assert_eq!(node_line("v22.1.0", None, &[]), None);
    }

    #[test]
    fn a_program_notices_the_first_number_of_node_and_two_of_python() {
        assert!(!differs("node", "v22.1.0", "v22.22.0"));
        assert!(differs("node", "18", "v22.22.0"));
        assert!(!differs("python", "3.12", "Python 3.12.3"));
        assert!(differs("python", "3.11.2", "3.12.3"));
        assert!(
            !differs("python", "", "3.12.3"),
            "an unknown version is no other"
        );
    }
}
