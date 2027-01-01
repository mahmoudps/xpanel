//! The Node.js, Python and Ruby applications that ran at the source. The readers note what Phusion
//! Passenger, the web server, cPanel's Application Manager and aaPanel say of them, the source
//! server says which program waits behind a port, and [`settle`] makes the plan's `applications` of
//! it: what the import registers with this server's own application service. One that cannot run
//! here is named.

use serde::{Deserialize, Serialize};
use serde_json::Map;

use super::formats::{home_rel, join, rehome, under};
use super::web_config::{self, Passenger, Proxy, Site};
use super::*;
use crate::account_runtime::{MAX_APPS, is_home_relative, is_name, is_route_path, takes_variable};

/// The most files and folders that are noted of one home.
const NOTED: usize = 5000;

/// The files that say which kind of application a folder holds and what its packages are.
const MARKS: [&str; 7] = [
    "__init__.py",
    "app.js",
    "config.ru",
    "Gemfile",
    "package.json",
    "passenger_wsgi.py",
    "requirements.txt",
];

/// What a reader met of the account's applications.
#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
pub(super) struct Found {
    passenger: Vec<(Place, Passenger)>,
    proxies: Vec<(Place, Proxy)>,
    projects: Vec<Project>,
    /// The `applications.json` of cPanel's Application Manager.
    registered: Map<String, Value>,
    /// The [`MARKS`] of the home, by their path.
    marks: BTreeSet<String>,
    /// The folders of the home that hold installed packages ([`Kind::installs`]).
    installed: BTreeSet<String>,
    /// The file that a `passenger_wsgi.py` does no more than load, by the path of the first.
    loads: BTreeMap<String, String>,
    /// The folders with pictures, scripts or style sheets.
    assets: BTreeSet<String>,
}

/// Where a configuration stands.
#[derive(Clone, Serialize, Deserialize)]
enum Place {
    Site(String),
    /// A folder of the home, by its `.htaccess`.
    Folder(String),
}

/// A project of aaPanel or CloudPanel, as its record says it.
#[derive(Default, Clone, Serialize, Deserialize)]
pub(super) struct Project {
    pub(super) site: String,
    pub(super) kind: String,
    /// The command that starts it, and its folder at the source.
    pub(super) command: String,
    pub(super) folder: String,
    pub(super) port: String,
    pub(super) version: String,
    pub(super) variables: BTreeMap<String, String>,
}

impl Found {
    /// What the web server said of the site `name`.
    pub(super) fn site(&mut self, name: &str, site: &Site) {
        let place = || Place::Site(name.to_owned());
        let runs = site.passenger.iter().cloned();
        self.passenger.extend(runs.map(|p| (place(), p)));
        let handed = site.proxies.iter().cloned();
        self.proxies.extend(handed.map(|p| (place(), p)));
    }

    /// What the `.htaccess` of `folder` says.
    pub(super) fn htaccess(&mut self, folder: &str, text: &str) {
        let runs = text.to_ascii_lowercase().contains("passenger");
        let hands_on = ["127.0.0.1:", "localhost:", "[::1]:"]
            .iter()
            .any(|h| text.contains(h));
        if !runs && !hands_on || self.passenger.len() + self.proxies.len() >= NOTED {
            return;
        }
        let source = web_config::Source {
            include: &|_| None,
            own: &|_| false,
        };
        let block = web_config::apache(text, &source);
        let place = || Place::Folder(folder.to_owned());
        let of_it = Passenger::of(&block, "/");
        self.passenger.extend(of_it.map(|p| (place(), p)));
        let handed = web_config::proxied(&block).into_iter();
        self.proxies.extend(handed.map(|p| (place(), p)));
    }

    pub(super) fn project(&mut self, project: Project) {
        self.projects.push(project);
    }

    pub(super) fn registered(&mut self, text: &str) {
        self.registered = serde_json::from_str(text).unwrap_or_default();
    }

    /// Notes a file of the home by its path.
    pub(super) fn file(&mut self, rel: &str) {
        const OTHERS: [&str; 5] = ["node_modules", "vendor", ".venv", "site-packages", ".trash"];
        const ASSETS: [&str; 8] = ["css", "gif", "ico", "jpg", "js", "png", "svg", "webp"];
        for kind in [Kind::Node, Kind::Python, Kind::Ruby] {
            let inside = format!("{}/", kind.installs());
            let own = rel
                .match_indices(&inside)
                .find(|(at, _)| *at == 0 || rel[..*at].ends_with('/'));
            if let Some((at, _)) = own
                && self.installed.len() < NOTED
            {
                self.installed
                    .insert(rel[..at + kind.installs().len()].to_owned());
            }
        }
        let (folder, name) = rel.rsplit_once('/').unwrap_or(("", rel));
        let mark = MARKS.contains(&name);
        let ending = name.rsplit_once('.').map(|(_, ending)| ending);
        let asset = ending.is_some_and(|e| ASSETS.contains(&e));
        if !(mark || asset) || folder.split('/').any(|f| OTHERS.contains(&f)) {
            return;
        }
        if mark && self.marks.len() < NOTED {
            self.marks.insert(rel.to_owned());
        }
        if asset && self.assets.len() < NOTED && !self.assets.contains(folder) {
            self.assets.insert(folder.to_owned());
        }
    }

    /// Notes what the `passenger_wsgi.py` at `rel` loads. CloudLinux writes one that loads the
    /// customer's file by a module that Python 3.12 no longer has.
    pub(super) fn wsgi(&mut self, rel: &str, text: &str) {
        static LOADS: OnceLock<Regex> = OnceLock::new();
        static NAMES: OnceLock<Regex> = OnceLock::new();
        let loads = re(
            &LOADS,
            r#"(?m)^(\w+)\s*=\s*imp\.load_source\(\s*['"]\w+['"]\s*,\s*['"]([\w./-]+\.py)['"]\s*\)"#,
        );
        let names = re(&NAMES, r"(?m)^application\s*=\s*(\w+)\.(\w+)\s*$");
        if let (Some(loads), Some(names)) = (loads.captures(text), names.captures(text))
            && loads[1] == names[1]
            && CALLABLES.contains(&&names[2])
        {
            self.loads.insert(rel.to_owned(), loads[2].to_owned());
        }
    }
}

/// Whether the file at `rel` is the start file Passenger takes for Python.
pub(super) fn is_wsgi(rel: &str) -> bool {
    rel.rsplit('/').next() == Some("passenger_wsgi.py")
}

/// The names under which this server looks for the WSGI application of a start file.
const CALLABLES: [&str; 2] = ["application", "app"];

/// A program of the source that waits for visitors, as `facts` tell it.
#[derive(Default, Deserialize)]
#[serde(default)]
struct Listener {
    at: String,
    pid: String,
    unit: String,
    version: String,
    program: String,
    folder: String,
    command: Vec<String>,
    variables: BTreeMap<String, String>,
}

#[derive(Default, Clone, Copy, PartialEq, Eq)]
enum Kind {
    #[default]
    Node,
    Python,
    Ruby,
}

impl Kind {
    fn word(self) -> &'static str {
        match self {
            Self::Node => "node",
            Self::Python => "python",
            Self::Ruby => "ruby",
        }
    }

    /// The variable that tells a program in which mode it runs.
    fn mode(self) -> &'static str {
        match self {
            Self::Node => "NODE_ENV",
            Self::Python => "WSGI_ENV",
            Self::Ruby => "RACK_ENV",
        }
    }

    /// The folder of the application that its packages are installed in.
    fn installs(self) -> &'static str {
        match self {
            Self::Node => "node_modules",
            Self::Python => ".venv",
            Self::Ruby => "vendor/bundle",
        }
    }

    fn packages(self) -> &'static str {
        match self {
            Self::Node => "package.json",
            Self::Python => "requirements.txt",
            Self::Ruby => "Gemfile",
        }
    }
}

/// An application on its way into the plan.
#[derive(Default)]
struct App {
    name: String,
    site: String,
    path: String,
    /// Its folder in the home here, and its start file in that folder.
    root: String,
    startup: String,
    kind: Kind,
    version: Option<String>,
    variables: BTreeMap<String, String>,
    /// The port or the socket it waited on.
    port: Option<String>,
    running: bool,
    unit: Option<String>,
}

/// Why an application is not registered here.
enum Why {
    /// It is another kind of program.
    Program(String),
    /// Its command does more than to start one file.
    Command,
    Asgi,
    /// The file that starts it is not known, or lies outside the account.
    Start,
    /// It lies in the home folder itself.
    Home,
    /// A path or a file has a name that no application has here.
    Named(String),
}

impl Why {
    fn notice(&self, site: &str) -> String {
        match self {
            Self::Program(program) => format!(
                "the application of {site} is the program {}, and the applications of an account run on Node.js, Python or Ruby here; its files are here, and the site does not answer as before until the program runs again, as a project of xWHM or in a container",
                clip(program, 60)
            ),
            Self::Command => format!(
                "the application of {site} was started by a command with more in it than a startup file; its files are here, so write a startup file that does the same and add it under Applications"
            ),
            Self::Asgi => format!(
                "the application of {site} answered through ASGI, and a Python application is started through WSGI here; its files are here, so add it under Applications with a startup file that gives a WSGI application, or run it in a container"
            ),
            Self::Start => format!(
                "the old server does not say which file of the account starts the application of {site}; its files are here, so add it under Applications with its startup file"
            ),
            Self::Home => format!(
                "the application of {site} lies in the home folder itself, and an application here has a folder of its own; move its files into one and add it under Applications"
            ),
            Self::Named(name) => format!(
                "the application of {site} has the path or file name {}, which an application cannot have here; its files are here, so give it another one and add it under Applications",
                clip(name, 200)
            ),
        }
    }
}

/// Where the home of the source lies here.
struct Homes {
    old: Vec<String>,
    place: String,
    new: String,
}

impl Homes {
    /// `path` of the source, or of the home here, below the home here.
    fn rel(&self, path: &str) -> Option<String> {
        let old = self.old.iter().find_map(|h| home_rel(path, h));
        old.map(|rel| join(&self.place, &rel))
            .or_else(|| home_rel(path, &self.new))
    }

    /// `path` as a program in `folder` reads it, without `.` and `..`.
    fn from(&self, folder: &str, path: &str) -> Option<String> {
        let whole = if path.starts_with('/') {
            path.to_owned()
        } else {
            format!("{folder}/{path}")
        };
        let mut out: Vec<&str> = Vec::new();
        for part in whole.split('/') {
            match part {
                "" | "." => {}
                ".." => {
                    out.pop()?;
                }
                part => out.push(part),
            }
        }
        self.rel(&format!("/{}", out.join("/")))
    }

    fn value(&self, value: &str) -> String {
        let new = join(&self.new, &self.place);
        rehome(value, &self.old, &new).unwrap_or_else(|| value.to_owned())
    }
}

/// The version in the path of a program: `/opt/alt/python311/bin/python3` is 3.11 and
/// `/opt/plesk/node/20/bin/node` is 20.
fn version_of_path(path: &str) -> Option<String> {
    const HEADS: [&str; 12] = [
        "",
        "v",
        "node",
        "nodejs",
        "node-v",
        "alt-nodejs",
        "ea-nodejs",
        "python",
        "alt-python",
        "ruby",
        "alt-ruby",
        "ea-ruby",
    ];
    path.rsplit('/').find_map(|part| {
        let at = part.find(|c: char| c.is_ascii_digit())?;
        let (head, version) = part.split_at(at);
        let digits = version
            .split('.')
            .all(|n| (1..=3).contains(&n.len()) && n.bytes().all(|b| b.is_ascii_digit()));
        if !HEADS.contains(&head) || !digits || version == "3" {
            return None;
        }
        // Python and Ruby leave the dot out: 311 is 3.11.
        let joined = !version.contains('.') && version.len() > 1 && !head.contains("node");
        let short = head.ends_with("python") || head.ends_with("ruby");
        Some(match joined && short {
            true => format!("{}.{}", &version[..1], &version[1..]),
            false => version.to_owned(),
        })
    })
}

/// The number in what a program says to `--version`: `v22.1.0`, `Python 3.12.3`.
fn version_said(said: &str) -> Option<String> {
    let word = said.split_whitespace().map(|w| w.trim_start_matches('v'));
    let mut numbers = word.filter(|w| w.starts_with(|c: char| c.is_ascii_digit()));
    let number = numbers.next()?;
    let end = number.find(|c: char| !c.is_ascii_digit() && c != '.');
    Some(
        number[..end.unwrap_or(number.len())]
            .trim_end_matches('.')
            .to_owned(),
    )
}

/// Makes `applications` of what the reader noted and of the programs in `facts`, and names what
/// does not become one. It returns the processes of the ones that did.
pub(super) fn settle(read: &mut ReadResult, facts: &Value) -> BTreeSet<String> {
    let plan = read.plan.as_object_mut();
    let source = plan
        .and_then(|p| p.remove("applicationSource"))
        .unwrap_or_default();
    let text = |v: &Value| v.as_str().unwrap_or_default().to_owned();
    let homes = Homes {
        old: source["homes"]
            .as_array()
            .into_iter()
            .flatten()
            .map(text)
            .collect(),
        place: text(&source["place"]),
        new: text(&source["home"]),
    };
    let found: Found = serde_json::from_value(source["found"].clone()).unwrap_or_default();
    let listeners: Vec<Listener> =
        serde_json::from_value(facts["listens"].clone()).unwrap_or_default();
    let sites = Sites::of(&read.plan["domains"]);
    let mut apps: Vec<App> = Vec::new();
    let mut left: Vec<(String, Why)> = Vec::new();
    let mut add = |site: &str, path: &str, app: std::result::Result<App, Why>| match app {
        Ok(app) => apps.push(App {
            site: site.to_owned(),
            path: path.to_owned(),
            ..app
        }),
        Err(why) => left.push((shown(site, path), why)),
    };
    let mut taken = BTreeSet::new();
    // cPanel's record says of its own applications what Passenger's lines do not.
    let mut recorded = BTreeMap::new();
    for (name, app) in &found.registered {
        let site = sites.site(app["domain"].as_str().unwrap_or_default());
        let path = format!(
            "/{}",
            app["base_uri"]
                .as_str()
                .unwrap_or_default()
                .trim_matches('/')
        );
        if let Some(site) = site {
            recorded.insert((site, path), (name, app));
        }
    }
    let mut runs = Vec::new();
    for (place, p) in &found.passenger {
        for (site, base, folder) in sites.places(place) {
            let given = p
                .settings
                .get("baseuri")
                .map(|b| format!("/{}", b.trim_matches('/')));
            let path = given.unwrap_or_else(|| below(&base, &p.path));
            runs.push((site, path, folder, p.clone()));
        }
    }
    for ((site, path), (_, app)) in &recorded {
        if !runs.iter().any(|(s, p, ..)| s == site && p == path) {
            let root = app["path"].as_str().unwrap_or_default();
            let root = match root.starts_with('/') {
                true => root.to_owned(),
                false => format!("{}/{root}", homes.new),
            };
            let settings = BTreeMap::from([("approot".to_owned(), root)]);
            let p = Passenger {
                settings,
                ..Passenger::default()
            };
            let folder = sites.places(&Place::Site(site.clone()));
            let folder = folder.into_iter().map(|(.., folder)| folder).next();
            runs.push((site.clone(), path.clone(), folder.unwrap_or_default(), p));
        }
    }
    let mut sent_first: Vec<(String, String)> = Vec::new();
    for (site, path, folder, p) in runs {
        if !taken.insert((site.clone(), path.clone())) {
            continue;
        }
        let record = recorded.get(&(site.clone(), path.clone()));
        let app = passenger(&p, &folder, &found, &homes).map(|mut app| {
            app.running = true;
            if let Some((name, record)) = record {
                app.name.clone_from(name);
                app.running = matches!(text_of_any(&record["enabled"]).as_str(), "1" | "true");
                for (key, value) in record["envvars"].as_object().into_iter().flatten() {
                    app.variables.insert(key.clone(), text_of_any(value));
                }
                if record["deployment_mode"] == "development" {
                    app.variables
                        .insert(app.kind.mode().to_owned(), "development".to_owned());
                }
            }
            app
        });
        if path == "/" && app.is_ok() {
            sent_first.push((site.clone(), folder));
        } else if app.as_ref().is_ok_and(|app| app.kind != Kind::Node) {
            read.note(
                "partial",
                "application-path",
                format!(
                    "the old web server gave the application of {} its addresses without {path}, and here they come whole; let it answer under {path}",
                    shown(&site, &path)
                ),
            );
        }
        add(&site, &path, app);
    }
    let mut unknown = BTreeMap::<String, Vec<String>>::new();
    let mut projects: Vec<&Project> = found.projects.iter().collect();
    let mut ports = BTreeSet::new();
    for (place, proxy) in &found.proxies {
        for (site, base, folder) in sites.places(place) {
            let place = (site.clone(), below(&base, &proxy.path), proxy.to.clone());
            if ports.contains(&place) {
                continue; // the same program again: over HTTPS, or for its WebSocket
            }
            let listener = listeners.iter().find(|l| l.at == proxy.to);
            let project = projects.iter().position(|p| p.port == proxy.to);
            let project = project.map(|at| projects.remove(at));
            // A rule in a folder below the site's hands the program a shorter path.
            let free = base == "/" && !taken.contains(&(site.clone(), proxy.path.clone()));
            let app = match (listener, project) {
                (Some(l), project) if free => {
                    Some(started(l, &found, &homes).map(|app| of_record(app, project)))
                }
                (None, Some(project)) if free => Some(recorded_project(project, &found, &homes)),
                _ => None,
            };
            let Some(app) = app else {
                unknown.entry(site).or_default().push(proxy.said.clone());
                continue;
            };
            taken.insert((site.clone(), proxy.path.clone()));
            ports.insert(place);
            if proxy.path == "/" && proxy.files_first && app.is_ok() {
                sent_first.push((site.clone(), folder));
            }
            add(
                &site,
                &proxy.path,
                app.map(|app| App {
                    port: Some(proxy.to.clone()),
                    ..app
                }),
            );
        }
    }
    // A project that no visitor reached has no line in the web server's configuration.
    for project in projects {
        if let Some(site) = sites.site(&project.site)
            && taken.insert((site.clone(), "/".to_owned()))
        {
            add(&site, "/", recorded_project(project, &found, &homes));
        }
    }
    for (site, said) in unknown {
        read.note(
            "skipped",
            "web-config-not-imported",
            web_config::rest_notice(&site, &said),
        );
    }
    for (site, folder) in sent_first {
        let inside = |a: &&String| **a == folder || under(a, &folder).is_some();
        if found.assets.iter().any(|a| inside(&a)) {
            read.note(
                "partial",
                "application-static-files",
                format!(
                    "the old web server sent the files of {folder} itself before it asked the application of {site}; here the application answers every address of the site, so let it send those files too"
                ),
            );
        }
    }
    let mut out = Vec::new();
    for mut app in apps {
        match app.checked(read, &homes) {
            Ok(()) => out.push(app),
            Err(why) => left.push((shown(&app.site, &app.path), why)),
        }
    }
    for (site, why) in left {
        read.note("skipped", "application-not-carried", why.notice(&site));
    }
    if out.len() > MAX_APPS {
        let more: Vec<String> = out
            .split_off(MAX_APPS)
            .iter()
            .map(|a| shown(&a.site, &a.path))
            .collect();
        read.note(
            "skipped",
            "application-not-carried",
            format!(
                "an account runs {MAX_APPS} applications here at most, so these are not added; their files are here: {}",
                listed(&more, ", ", 600)
            ),
        );
    }
    let services = read.plan["services"].as_array_mut().into_iter().flatten();
    for row in services.filter(|r| r["service"] == "programs") {
        row["found"] = json!(out.len());
    }
    // A program with workers waits on its port with each of them.
    let ports: BTreeSet<&str> = out.iter().filter_map(|app| app.port.as_deref()).collect();
    let its = listeners.iter().filter(|l| ports.contains(l.at.as_str()));
    let carried = its.map(|l| l.pid.clone()).collect();
    let mut names = BTreeSet::new();
    let list = out
        .into_iter()
        .map(|app| app.plan(&found, &mut names))
        .collect();
    read.plan["applications"] = Value::Array(list);
    carried
}

/// `site` with the path the application answers under, as a visitor writes it.
fn shown(site: &str, path: &str) -> String {
    format!("{site}{}", if path == "/" { "" } else { path })
}

/// `path` of a place that itself answers under `base`.
fn below(base: &str, path: &str) -> String {
    format!("/{}", join(base.trim_matches('/'), path.trim_matches('/')))
}

fn text_of_any(v: &Value) -> String {
    v.as_str().map_or_else(|| v.to_string(), str::to_owned)
}

/// The sites of the plan with their folders.
struct Sites(Vec<(String, String)>, BTreeMap<String, String>);

impl Sites {
    fn of(domains: &Value) -> Self {
        let all = || domains.as_array().into_iter().flatten();
        let text = |v: &Value| v.as_str().unwrap_or_default().to_owned();
        let sites = all().filter(|d| d["kind"] != "alias" && d["redirect"].is_null());
        let aliases = all().filter(|d| d["kind"] == "alias");
        Self(
            sites
                .map(|d| (text(&d["name"]), text(&d["docRoot"])))
                .collect(),
            aliases
                .map(|d| (text(&d["name"]), text(&d["parent"])))
                .collect(),
        )
    }

    /// The site that answers to `name`.
    fn site(&self, name: &str) -> Option<String> {
        let name = name.to_ascii_lowercase();
        let name = name.strip_prefix("www.").unwrap_or(&name);
        let name = self.1.get(name).map_or(name, String::as_str);
        self.0
            .iter()
            .any(|(n, _)| n == name)
            .then(|| name.to_owned())
    }

    /// Each site a place belongs to, with the path it has there and the site's folder.
    fn places(&self, place: &Place) -> Vec<(String, String, String)> {
        let folder = match place {
            Place::Site(name) => {
                let site = self.site(name);
                let found = self.0.iter().find(|(n, _)| Some(n) == site.as_ref());
                return found
                    .map(|(n, folder)| (n.clone(), "/".to_owned(), folder.clone()))
                    .into_iter()
                    .collect();
            }
            Place::Folder(folder) => folder,
        };
        let holds = |root: &str| root == folder || under(folder, root).is_some();
        let nearest = self
            .0
            .iter()
            .filter(|(_, root)| holds(root))
            .map(|(_, root)| root.len())
            .max();
        self.0
            .iter()
            .filter(|(_, root)| holds(root) && Some(root.len()) == nearest)
            .map(|(name, root)| {
                let rel = under(folder, root)
                    .filter(|_| root != folder)
                    .unwrap_or_default();
                (name.clone(), format!("/{rel}"), root.clone())
            })
            .collect()
    }
}

/// The kind of application in `root` by the file Passenger starts of each.
fn kind_of(root: &str, found: &Found) -> Option<Kind> {
    let has = |name: &str| found.marks.contains(&join(root, name));
    [
        ("config.ru", Kind::Ruby),
        ("passenger_wsgi.py", Kind::Python),
        ("app.js", Kind::Node),
        ("package.json", Kind::Node),
    ]
    .into_iter()
    .find_map(|(name, kind)| has(name).then_some(kind))
}

/// What Phusion Passenger ran by the settings `p` for a site served from `folder`.
fn passenger(
    p: &Passenger,
    folder: &str,
    found: &Found,
    homes: &Homes,
) -> std::result::Result<App, Why> {
    let says = |name: &str| p.settings.get(name).map(String::as_str);
    if says("appstartcommand").is_some() {
        return Err(Why::Command);
    }
    let root = match says("approot") {
        Some(root) => homes.rel(root).ok_or(Why::Start)?,
        // Passenger takes the folder above the site's.
        None => folder.rsplit_once('/').map_or("", |(up, _)| up).to_owned(),
    };
    let programs = [
        ("nodejs", Kind::Node),
        ("python", Kind::Python),
        ("ruby", Kind::Ruby),
    ];
    let kind = match says("apptype").map(str::to_ascii_lowercase).as_deref() {
        Some("node" | "nodejs") => Some(Kind::Node),
        Some("wsgi" | "python") => Some(Kind::Python),
        Some("rack" | "ruby" | "rails") => Some(Kind::Ruby),
        Some(other) => return Err(Why::Program(other.to_owned())),
        None => kind_of(&root, found).or_else(|| {
            programs
                .iter()
                .find(|(name, _)| says(name).is_some())
                .map(|(_, kind)| *kind)
        }),
    };
    let kind = kind.ok_or(Why::Start)?;
    let program = programs
        .iter()
        .find(|(_, k)| *k == kind)
        .and_then(|(name, _)| says(name));
    let usual = match kind {
        Kind::Node => "app.js",
        Kind::Python => "passenger_wsgi.py",
        Kind::Ruby => "config.ru",
    };
    let startup = says("startupfile").unwrap_or(usual);
    let startup = match startup.starts_with('/') {
        true => under(&homes.rel(startup).ok_or(Why::Start)?, &root)
            .ok_or(Why::Start)?
            .to_owned(),
        false => startup.trim_start_matches("./").to_owned(),
    };
    let startup = found
        .loads
        .get(&join(&root, &startup))
        .cloned()
        .unwrap_or(startup);
    let mut variables = p.variables.clone();
    if let Some(mode) = says("appenv").filter(|m| *m != "production") {
        variables.insert(kind.mode().to_owned(), mode.to_owned());
    }
    Ok(App {
        root,
        startup,
        kind,
        version: program.and_then(version_of_path),
        variables,
        ..App::default()
    })
}

/// The application of a running program, by the command that started it.
fn started(l: &Listener, found: &Found, homes: &Homes) -> std::result::Result<App, Why> {
    // A program that writes its own title leaves one word.
    let words: Vec<&str> = match l.command.as_slice() {
        [title] => title.split_whitespace().collect(),
        words => words.iter().map(String::as_str).collect(),
    };
    let name = |path: &str| path.rsplit('/').next().unwrap_or_default().to_owned();
    let program = name(&l.program);
    let numbered = |head: &str| {
        let rest = program.strip_prefix(head);
        rest.is_some_and(|r| r.chars().all(|c| c.is_ascii_digit() || c == '.'))
    };
    let kind = match program.as_str() {
        "node" | "nodejs" => Kind::Node,
        "uwsgi" => return Err(Why::Command),
        _ if numbered("python") => Kind::Python,
        _ if numbered("ruby") => Kind::Ruby,
        _ => return Err(Why::Program(program)),
    };
    let mut variables = l.variables.clone();
    let mut folder = l.folder.clone();
    let start = match kind {
        Kind::Node => {
            let (start, options) = node_start(&words)?;
            if !options.is_empty() {
                let set = variables.remove("NODE_OPTIONS").into_iter();
                let all: Vec<String> = set.chain(options).collect();
                variables.insert("NODE_OPTIONS".to_owned(), all.join(" "));
            }
            start.to_owned()
        }
        Kind::Python => {
            let (start, inside) = python_start(&words)?;
            if let Some(inside) = inside {
                folder = match inside.starts_with('/') {
                    true => inside.to_owned(),
                    false => format!("{folder}/{inside}"),
                };
            }
            start
        }
        Kind::Ruby => "config.ru".to_owned(),
    };
    let mut file = homes.from(&folder, &start).ok_or(Why::Start)?;
    if kind == Kind::Python && !start.ends_with(".py") {
        let package = join(&file, "__init__.py");
        file = match found.marks.contains(&package) {
            true => package,
            false => file + ".py",
        };
    }
    if kind == Kind::Ruby && !found.marks.contains(&file) {
        return Err(Why::Start);
    }
    // The program runs in its folder here too, unless that is the home or its file lies elsewhere.
    let above = file.rsplit_once('/').map_or("", |(up, _)| up);
    let root = homes
        .from(&folder, ".")
        .filter(|root| {
            !root.is_empty() && under(&file, root).is_some_and(|rel| rel.split('/').count() <= 4)
        })
        .unwrap_or_else(|| above.to_owned());
    Ok(App {
        startup: under(&file, &root).unwrap_or(&file).to_owned(),
        root,
        kind,
        version: version_said(&l.version).or_else(|| version_of_path(&l.program)),
        variables,
        running: true,
        unit: Some(l.unit.clone()).filter(|u| !u.is_empty()),
        ..App::default()
    })
}

/// The start file in the command of a Node.js program, and the options before it as
/// `NODE_OPTIONS` takes them.
fn node_start<'a>(words: &[&'a str]) -> std::result::Result<(&'a str, Vec<String>), Why> {
    let mut words = words.iter().copied().skip(1);
    let mut options = Vec::new();
    let start = loop {
        let word = words.next().ok_or(Why::Start)?;
        if !word.starts_with('-') {
            break word;
        }
        let option = match word {
            "-r" | "--require" => format!("--require={}", words.next().ok_or(Why::Command)?),
            "--import" | "--loader" | "--experimental-loader" => {
                format!("{word}={}", words.next().ok_or(Why::Command)?)
            }
            // A debugger's port is nothing the visitors asked for.
            _ if word.starts_with("--inspect") => continue,
            _ if word.starts_with("--") && !word.starts_with("--env-file") => word.to_owned(),
            _ => return Err(Why::Command),
        };
        if option.contains(|c: char| c.is_whitespace() || c == '"' || c == '\\') {
            return Err(Why::Command);
        }
        options.push(option);
    };
    match words.next() {
        None => Ok((start, options)),
        Some(_) => Err(Why::Command),
    }
}

/// The start file in the command of a Python program: the script itself, or without an ending the
/// module it names to a WSGI server, with the folder the server was told to go to.
fn python_start(words: &[&str]) -> std::result::Result<(String, Option<String>), Why> {
    static CALLED: OnceLock<Regex> = OnceLock::new();
    static MODULE: OnceLock<Regex> = OnceLock::new();
    let bare = |w: &str| w.trim_matches(['[', ']', ':']).to_owned();
    let name = |w: &str| bare(w.rsplit('/').next().unwrap_or_default());
    let at = |names: &[&str]| {
        words
            .iter()
            .take(3)
            .any(|w| names.contains(&name(w).as_str()))
    };
    let all = words.join(" ").to_ascii_lowercase();
    if at(&["uvicorn", "hypercorn", "daphne"]) || all.contains("uvicornworker") {
        return Err(Why::Asgi);
    }
    if !at(&["gunicorn", "waitress-serve", "waitress"]) {
        let mut rest = words
            .iter()
            .skip(1)
            .filter(|w| !matches!(**w, "-u" | "-O" | "-OO" | "-B"));
        let script = rest.next().ok_or(Why::Start)?;
        return match rest.next() {
            None if script.ends_with(".py") => Ok(((*script).to_owned(), None)),
            _ => Err(Why::Command),
        };
    }
    let mut inside = None;
    for (at, word) in words.iter().enumerate() {
        if *word == "--chdir" {
            inside = words.get(at + 1).map(|w| (*w).to_owned());
        } else if let Some(folder) = word.strip_prefix("--chdir=") {
            inside = Some(folder.to_owned());
        }
    }
    let called = re(
        &CALLED,
        r"^([A-Za-z_]\w*(?:\.[A-Za-z_]\w*)*):([A-Za-z_]\w*)$",
    );
    let module = re(&MODULE, r"^[A-Za-z_]\w*(?:\.[A-Za-z_]\w*)*$");
    let file = |module: &str| module.replace('.', "/");
    for word in words.iter().skip(1) {
        let word = bare(word);
        if let Some(found) = called.captures(&word) {
            return match CALLABLES.contains(&&found[2]) {
                true => Ok((file(&found[1]), inside)),
                false => Err(Why::Command),
            };
        }
    }
    // A module alone means the `application` in it.
    let last = words.last().map(|w| bare(w)).unwrap_or_default();
    match module.is_match(&last) && !at(&[last.as_str()]) {
        true => Ok((file(&last), inside)),
        false => Err(Why::Command),
    }
}

/// `app` with what the panel's record of it says beside.
fn of_record(mut app: App, project: Option<&Project>) -> App {
    if let Some(project) = project {
        app.version = app.version.or_else(|| version_said(&project.version));
        for (name, value) in &project.variables {
            app.variables
                .entry(name.clone())
                .or_insert_with(|| value.clone());
        }
    }
    app
}

/// A project that did not run, by its record alone.
fn recorded_project(
    project: &Project,
    found: &Found,
    homes: &Homes,
) -> std::result::Result<App, Why> {
    let mut words: Vec<String> = project
        .command
        .split_whitespace()
        .map(str::to_owned)
        .collect();
    let mut variables = BTreeMap::new();
    while let Some((name, value)) = words.first().and_then(|w| w.split_once('=')) {
        variables.insert(name.to_owned(), value.to_owned());
        words.remove(0);
    }
    if words.is_empty() {
        return Err(Why::Start);
    }
    let first = words
        .first()
        .map(|w| w.rsplit('/').next().unwrap_or_default());
    let program = match (project.kind.as_str(), first) {
        ("Node", Some("node" | "nodejs")) => "node",
        ("Node", _) => return Err(Why::Command),
        ("Python", first) => {
            if !first.is_some_and(|f| f.starts_with("python")) {
                words.insert(0, "python3".to_owned());
            }
            "python3"
        }
        (other, _) => return Err(Why::Program(other.to_owned())),
    };
    let listener = Listener {
        program: program.to_owned(),
        folder: project.folder.clone(),
        command: words,
        variables,
        ..Listener::default()
    };
    let app = started(&listener, found, homes)?;
    let app = App {
        running: false,
        ..app
    };
    Ok(of_record(app, Some(project)))
}

impl App {
    /// Whether it is one that the application service takes, with the variables that it does not
    /// take named and left out.
    fn checked(&mut self, read: &mut ReadResult, homes: &Homes) -> std::result::Result<(), Why> {
        if self.root.is_empty() {
            return Err(Why::Home);
        }
        let (root, startup) = (&self.root, &self.startup);
        for (fits, name) in [
            (is_home_relative(root, 8), root),
            (is_home_relative(startup, 4), startup),
            (is_route_path(&self.path), &self.path),
        ] {
            if !fits {
                return Err(Why::Named(name.clone()));
            }
        }
        if self
            .variables
            .get(self.kind.mode())
            .is_some_and(|m| m == "production")
        {
            self.variables.remove(self.kind.mode());
        }
        let mut odd = Vec::new();
        for (name, value) in std::mem::take(&mut self.variables) {
            let value = homes.value(&value);
            if takes_variable(&name, &value) && self.variables.len() < 32 {
                self.variables.insert(name, value);
            } else if !matches!(name.as_str(), "PORT" | "BUNDLE_GEMFILE" | "BUNDLE_PATH") {
                odd.push(clip(&name, 80));
            }
        }
        if !odd.is_empty() {
            read.note(
                "partial",
                "application-variables",
                format!(
                    "these variables of the application of {} have a name or a value that an application here does not take, so they are left out: {}",
                    shown(&self.site, &self.path),
                    listed(&odd, ", ", 600)
                ),
            );
        }
        Ok(())
    }

    fn plan(self, found: &Found, names: &mut BTreeSet<String>) -> Value {
        let folder = self.root.rsplit('/').next().unwrap_or_default();
        let said = if self.name.is_empty() {
            folder
        } else {
            &self.name
        };
        let word = |c: char| match c.to_ascii_lowercase() {
            c if c.is_ascii_alphanumeric() => c,
            _ => '-',
        };
        let base: String = said.chars().map(word).take(28).collect();
        let base = Some(base.trim_matches('-'))
            .filter(|b| is_name(b))
            .unwrap_or("app");
        let numbered = (2..).map(|n| format!("{base}-{n}"));
        let name = std::iter::once(base.to_owned())
            .chain(numbered)
            .find(|n| !names.contains(n));
        let name = name.unwrap_or_default();
        names.insert(name.clone());
        json!({
            "name": name,
            "site": self.site,
            "path": self.path,
            "root": self.root,
            "startup": self.startup,
            "runtime": self.kind.word(),
            "version": self.version,
            "mode": self.variables.get(self.kind.mode()).map_or("production", String::as_str),
            "port": self.port,
            "running": self.running,
            "packages": found.marks.contains(&join(&self.root, self.kind.packages())),
            "installed": found.installed.contains(&join(&self.root, self.kind.installs())),
            "variables": self.variables.keys().collect::<Vec<_>>(),
            "env": self.variables,
            "unit": self.unit,
        })
    }
}

/// What [`settle`] needs of the reader: what it noted and where the home of the source lies here.
pub(super) fn to_json(s: &mut ReadState) -> Value {
    json!({
        "found": std::mem::take(&mut s.applications),
        "homes": s.old_homes,
        "place": s.old_home_place,
        "home": s.new_home(),
    })
}

/// Adds what `site` says to a plan that is read already.
pub(super) fn add(read: &mut ReadResult, name: &str, site: &Site) {
    let source = &mut read.plan["applicationSource"]["found"];
    let mut found: Found = serde_json::from_value(source.take()).unwrap_or_default();
    found.site(name, site);
    *source = json!(found);
}

#[cfg(test)]
mod tests {
    use super::super::formats::tests::{Item, codes, staged, tar_of};
    use super::*;

    /// What becomes of `found` with the programs `listens`, for the sites and folders of `sites`.
    fn settled(
        sites: &[(&str, &str)],
        found: Found,
        listens: &Value,
    ) -> (ReadResult, BTreeSet<String>) {
        let domains = sites.iter().map(|(name, folder)| {
            json!({ "name": name, "kind": "addon", "docRoot": folder, "parent": null, "redirect": null })
        });
        let mut read = ReadResult {
            plan: json!({
                "warnings": [],
                "domains": domains.collect::<Vec<_>>(),
                "services": [{ "service": "programs", "held": "unsaid", "found": 0 }],
                "applicationSource": { "found": found, "homes": ["/home/old"], "place": "", "home": "/home/new" },
            }),
            unmapped: Vec::new(),
            certificates: Vec::new(),
            dkim: BTreeMap::new(),
            user_ini: Vec::new(),
        };
        let carried = settle(&mut read, &json!({ "listens": listens }));
        (read, carried)
    }

    fn proxy(path: &str, to: &str) -> Site {
        Site {
            proxies: vec![Proxy {
                path: path.to_owned(),
                to: to.to_owned(),
                files_first: false,
                said: format!("proxy_pass http://127.0.0.1:{to}"),
            }],
            ..Site::default()
        }
    }

    fn listener(at: &str, folder: &str, command: &[&str]) -> Value {
        let program = command[0].split(' ').next();
        json!({
            "at": at, "pid": at, "unit": "", "version": "", "program": program, "folder": folder,
            "command": command, "variables": {},
        })
    }

    /// The one application of a program that waits on port 3000 for the site a.example, or its notice.
    fn of_command(folder: &str, command: &[&str]) -> std::result::Result<Value, String> {
        let mut found = Found::default();
        found.site("a.example", &proxy("/", "3000"));
        found.file("shop/config.ru");
        found.file("py/store/__init__.py");
        let mut worker = listener("3000", folder, command);
        worker["pid"] = json!("3001");
        let list = json!([listener("3000", folder, command), worker]);
        let (read, carried) = settled(&[("a.example", "public_html")], found, &list);
        let app = read.plan["applications"][0].clone();
        let both = ["3000", "3001"].map(str::to_owned);
        assert_eq!(
            carried,
            BTreeSet::from_iter(both.into_iter().filter(|_| app.is_object()))
        );
        if app.is_object() {
            return Ok(app);
        }
        assert_eq!(codes(&read.plan), ["application-not-carried"]);
        Err(read.plan["warnings"].to_string())
    }

    #[test]
    fn what_cloudlinux_wrote_for_passenger_is_an_application_with_its_variables() {
        let node = "# DO NOT REMOVE. CLOUDLINUX PASSENGER CONFIGURATION BEGIN\nPassengerAppRoot \"/home/old/shop\"\n\
            PassengerBaseURI \"/\"\nPassengerNodejs \"/home/old/nodevenv/shop/20/bin/node\"\nPassengerAppType node\n\
            PassengerStartupFile server.js\n# DO NOT REMOVE. CLOUDLINUX PASSENGER CONFIGURATION END\n\
            # DO NOT REMOVE OR MODIFY. CLOUDLINUX ENV VARS CONFIGURATION BEGIN\n<IfModule Litespeed>\n\
            SetEnv API_KEY word1\nSetEnv DATA /home/old/shop/data\nSetEnv PORT 3000\nSetEnv odd-name word2\n</IfModule>\n";
        let python = "PassengerAppRoot \"/home/old/api\"\nPassengerBaseURI \"/api\"\n\
            PassengerPython \"/home/old/virtualenv/api/3.9/bin/python3.9\"\n";
        let mut found = Found::default();
        found.htaccess("public_html", node);
        found.htaccess("public_html/api", python);
        for file in [
            "shop/package.json",
            "shop/node_modules/left/node_modules/pad/index.js",
            "api/passenger_wsgi.py",
            "api/old.venv/pyvenv.cfg",
            "public_html/logo.svg",
        ] {
            found.file(file);
        }
        let loads = "import imp\nimport os\nimport sys\n\nsys.path.insert(0, os.path.dirname(__file__))\n\n\
            wsgi = imp.load_source('wsgi', 'shop/wsgi.py')\napplication = wsgi.application\n";
        found.wsgi("api/passenger_wsgi.py", loads);
        let (read, _) = settled(&[("a.example", "public_html")], found, &Value::Null);
        let shop = json!({
            "name": "shop", "site": "a.example", "path": "/", "root": "shop", "startup": "server.js",
            "runtime": "node", "version": "20", "mode": "production", "port": null, "running": true,
            "packages": true, "installed": true, "variables": ["API_KEY", "DATA"],
            "env": { "API_KEY": "word1", "DATA": "/home/new/shop/data" }, "unit": null,
        });
        let api = json!({
            "name": "api", "site": "a.example", "path": "/api", "root": "api", "startup": "shop/wsgi.py",
            "runtime": "python", "version": "3.9", "mode": "production", "port": null, "running": true,
            "packages": false, "installed": false, "variables": [], "env": {}, "unit": null,
        });
        assert_eq!(read.plan["applications"], json!([shop, api]));
        assert_eq!(read.plan["services"][0]["found"], 2);
        assert!(read.plan["applicationSource"].is_null());
        let mut said = codes(&read.plan);
        said.sort();
        assert_eq!(
            said,
            [
                "application-path",
                "application-static-files",
                "application-variables"
            ]
        );
        let said = read.plan["warnings"].to_string();
        assert!(
            said.contains("odd-name") && !said.contains("word"),
            "{said}"
        );
    }

    #[test]
    fn an_archive_of_cpanel_gives_the_applications_of_its_application_manager() {
        let record = br#"{"My Shop":{"name":"My Shop","path":"shop","domain":"bob.example","base_uri":"/","deployment_mode":"development","enabled":1,"envvars":{"API_KEY":"word1"}},
            "off":{"name":"off","path":"/home/bob/off","domain":"www.bob.example","base_uri":"/off","deployment_mode":"production","enabled":0,"envvars":{}},
            "gone":{"name":"gone","path":"gone","domain":"gone.example","base_uri":"/","enabled":1,"envvars":{}}}"#;
        let (read, _) = staged(&tar_of(&[
            Item::File("cpmove-bob/cp/bob", b"USER=bob\nDNS=bob.example\nHOMEDIR=/home/bob\n"),
            Item::File("cpmove-bob/userdata/main", b"---\nmain_domain: bob.example\n"),
            Item::File(
                "cpmove-bob/userdata/bob.example",
                b"---\ndocumentroot: /home/bob/public_html\nserveralias: www.bob.example\nservername: bob.example\n",
            ),
            Item::File("cpmove-bob/userdata/applications.json", record),
            Item::Dir("cpmove-bob/homedir/public_html"),
            Item::File("cpmove-bob/homedir/shop/app.js", b"js"),
            Item::File("cpmove-bob/homedir/off/config.ru", b"run"),
        ]));
        let apps = read.plan["applications"].as_array().unwrap();
        let told: Vec<[&Value; 7]> = apps
            .iter()
            .map(|a| {
                [
                    "name", "path", "root", "startup", "runtime", "mode", "running",
                ]
                .map(|k| &a[k])
            })
            .collect();
        assert_eq!(
            told,
            [
                [
                    &json!("my-shop"),
                    &json!("/"),
                    &json!("shop"),
                    &json!("app.js"),
                    &json!("node"),
                    &json!("development"),
                    &json!(true),
                ],
                [
                    &json!("off"),
                    &json!("/off"),
                    &json!("off"),
                    &json!("config.ru"),
                    &json!("ruby"),
                    &json!("production"),
                    &json!(false),
                ],
            ]
        );
        assert_eq!(apps[0]["env"]["API_KEY"], "word1");
        assert!(!read.plan["warnings"].to_string().contains("word1"));
    }

    #[test]
    fn a_program_behind_a_port_is_an_application_by_the_command_that_started_it() {
        for (folder, command, root, startup, runtime) in [
            (
                "/home/old/shop",
                &["node", "app.js"][..],
                "shop",
                "app.js",
                "node",
            ),
            (
                "/home/old/shop",
                &["node /home/old/shop/dist/main.js"],
                "shop",
                "dist/main.js",
                "node",
            ),
            (
                "/",
                &["/usr/bin/node", "/home/old/shop/app.js"],
                "shop",
                "app.js",
                "node",
            ),
            (
                "/home/old",
                &["node", "shop/app.js"],
                "shop",
                "app.js",
                "node",
            ),
            (
                "/home/old/py",
                &["python3", "-u", "run.py"],
                "py",
                "run.py",
                "python",
            ),
            (
                "/home/old/py",
                &[
                    "/home/old/py/venv/bin/python",
                    "/home/old/py/venv/bin/gunicorn",
                    "-w",
                    "4",
                    "-b",
                    "127.0.0.1:3000",
                    "shop.wsgi:application",
                ],
                "py",
                "shop/wsgi.py",
                "python",
            ),
            (
                "/home/old/py",
                &[
                    "python3.12",
                    "/usr/bin/gunicorn",
                    "--chdir",
                    "src",
                    "--bind=:3000",
                    "shop.wsgi",
                ],
                "py/src",
                "shop/wsgi.py",
                "python",
            ),
            (
                "/home/old/py",
                &["python3", "/usr/bin/gunicorn", "store:app"],
                "py",
                "store/__init__.py",
                "python",
            ),
            (
                "/home/old/py",
                &["python3", "-m", "waitress", "--port=3000", "main:app"],
                "py",
                "main.py",
                "python",
            ),
            (
                "/home/old/shop",
                &["ruby", "/usr/bin/puma", "-p", "3000"],
                "shop",
                "config.ru",
                "ruby",
            ),
        ] {
            let app =
                of_command(folder, command).unwrap_or_else(|said| panic!("{command:?}: {said}"));
            assert_eq!(
                [&app["root"], &app["startup"], &app["runtime"]],
                [root, startup, runtime],
                "{command:?}"
            );
            assert_eq!(
                (&app["port"], &app["running"]),
                (&json!("3000"), &json!(true))
            );
        }
        let app = of_command(
            "/home/old/shop",
            &[
                "node",
                "-r",
                "dotenv/config",
                "--max-old-space-size=512",
                "app.js",
            ],
        )
        .unwrap();
        assert_eq!(
            app["env"]["NODE_OPTIONS"],
            "--require=dotenv/config --max-old-space-size=512"
        );
    }

    #[test]
    fn a_program_that_cannot_run_as_an_application_is_named_with_the_reason() {
        for (folder, command, reason) in [
            (
                "/home/old/x",
                &["/usr/bin/java", "-jar", "x.jar"][..],
                "is the program java",
            ),
            ("/home/old/x", &["dotnet", "x.dll"], "is the program dotnet"),
            (
                "/home/old/x",
                &["python3", "/usr/bin/uvicorn", "main:app"],
                "through ASGI",
            ),
            (
                "/home/old/x",
                &[
                    "python3",
                    "/usr/bin/gunicorn",
                    "-k",
                    "uvicorn.workers.UvicornWorker",
                    "main:app",
                ],
                "through ASGI",
            ),
            (
                "/home/old/x",
                &["python3", "manage.py", "runserver", "3000"],
                "a command with more in it",
            ),
            (
                "/home/old/x",
                &["python3", "/usr/bin/gunicorn", "main:create_app()"],
                "a command with more in it",
            ),
            (
                "/home/old/x",
                &["node", "app.js", "--secret=word1"],
                "a command with more in it",
            ),
            (
                "/home/old/x",
                &["node", "-e", "word1"],
                "a command with more in it",
            ),
            ("/srv/x", &["node", "app.js"], "does not say which file"),
            (
                "/home/old/x",
                &["ruby", "/usr/bin/puma"],
                "does not say which file",
            ),
            (
                "/home/old",
                &["node", "app.js"],
                "lies in the home folder itself",
            ),
            (
                "/home/old/a b",
                &["node", "app.js"],
                "path or file name a b",
            ),
        ] {
            let said = of_command(folder, command).expect_err("no application");
            assert!(said.contains(reason), "{command:?}: {said}");
            assert!(!said.contains("word1"), "{said}");
        }
    }

    #[test]
    fn every_reason_an_application_stays_behind_is_told_in_arabic() {
        let arabic = xpanel_core::translator(xpanel_core::Locale::Ar);
        let all = [
            Why::Program("java".to_owned()),
            Why::Command,
            Why::Asgi,
            Why::Start,
            Why::Home,
            Why::Named("a b".to_owned()),
        ];
        for why in all {
            let said = why.notice("a.example/api");
            assert!(arabic.translation(&said).is_some(), "{said}");
        }
    }

    #[test]
    fn a_port_that_no_known_program_answers_stays_a_named_rule() {
        let mut found = Found::default();
        found.site("a.example", &proxy("/", "3000"));
        found.site("a.example", &proxy("/live", "4000"));
        // The same program over HTTPS and for its WebSocket.
        found.site("a.example", &proxy("/", "3000"));
        // A folder's own rule changes the path the program is asked for.
        found.htaccess(
            "public_html/sub",
            "RewriteEngine On\nRewriteRule ^(.*)$ http://127.0.0.1:3000/$1 [P]\n",
        );
        let list = json!([listener("3000", "/home/old/shop", &["node", "app.js"])]);
        let (read, _) = settled(&[("a.example", "public_html")], found, &list);
        assert_eq!(read.plan["applications"].as_array().unwrap().len(), 1);
        assert_eq!(codes(&read.plan), ["web-config-not-imported"]);
        let said = read.plan["warnings"].to_string();
        assert!(
            said.contains("127.0.0.1:4000") && said.contains("$1 [P]"),
            "{said}"
        );
    }

    #[test]
    fn a_project_that_is_stopped_comes_from_its_record() {
        let project = |kind: &str, command: &str| Project {
            site: "a.example".to_owned(),
            kind: kind.to_owned(),
            command: command.to_owned(),
            folder: "/home/old/shop".to_owned(),
            port: "3000".to_owned(),
            version: "v18.20.1".to_owned(),
            variables: BTreeMap::from([("KEY".to_owned(), "word1".to_owned())]),
        };
        let one = |project: Project| {
            let mut found = Found::default();
            found.project(project);
            let (read, _) = settled(&[("a.example", "public_html")], found, &Value::Null);
            (
                read.plan["applications"][0].clone(),
                read.plan["warnings"].to_string(),
            )
        };
        let (app, _) = one(project("Node", "MODE=x node app.js"));
        assert_eq!(
            (&app["running"], &app["version"]),
            (&json!(false), &json!("18.20.1"))
        );
        assert_eq!(app["env"], json!({ "KEY": "word1", "MODE": "x" }));
        assert_eq!(
            one(project("Python", "gunicorn main:app")).0["startup"],
            "main.py"
        );
        for (kind, command, reason) in [
            ("Node", "npm run start", "a command with more in it"),
            ("Java", "/usr/bin/java -jar x.jar", "is the program Java"),
        ] {
            let (app, said) = one(project(kind, command));
            assert!(app.is_null() && said.contains(reason), "{said}");
        }
    }

    #[test]
    fn an_account_gets_as_many_applications_as_it_may_have_each_with_its_own_name() {
        let mut found = Found::default();
        let names: Vec<String> = (0..12).map(|n| format!("s{n}.example")).collect();
        let sites: Vec<(&str, &str)> = names.iter().map(|n| (n.as_str(), n.as_str())).collect();
        for name in &names {
            let p = Passenger {
                path: "/".to_owned(),
                settings: [
                    ("approot", format!("/home/old/{name}/app")),
                    ("apptype", "node".to_owned()),
                ]
                .map(|(k, v)| (k.to_owned(), v))
                .into(),
                ..Passenger::default()
            };
            found.site(
                name,
                &Site {
                    passenger: vec![p],
                    ..Site::default()
                },
            );
        }
        let (read, _) = settled(&sites, found, &Value::Null);
        let apps = read.plan["applications"].as_array().unwrap();
        let names: BTreeSet<&str> = apps.iter().map(|a| a["name"].as_str().unwrap()).collect();
        assert_eq!((apps.len(), names.len()), (MAX_APPS, MAX_APPS));
        assert!(names.contains("app") && names.contains("app-10"));
        assert!(
            read.plan["warnings"]
                .to_string()
                .contains("s10.example, s11.example")
        );
    }

    #[test]
    fn the_version_of_a_runtime_is_read_from_its_path_and_from_its_answer() {
        for (path, version) in [
            ("/opt/alt/alt-nodejs18/root/usr/bin/node", Some("18")),
            ("/opt/plesk/node/20/bin/node", Some("20")),
            ("/home/old7/virtualenv/api/3.11/bin/python", Some("3.11")),
            ("/opt/alt/python311/bin/python3", Some("3.11")),
            (
                "/home/old/.nvm/versions/node/v20.11.1/bin/node",
                Some("20.11.1"),
            ),
            ("/usr/bin/python3", None),
            ("/usr/bin/node", None),
        ] {
            assert_eq!(version_of_path(path).as_deref(), version, "{path}");
        }
        assert_eq!(version_said("v22.1.0").as_deref(), Some("22.1.0"));
        assert_eq!(version_said("Python 3.12.3").as_deref(), Some("3.12.3"));
        assert_eq!(version_said("bash: not found"), None);
    }
}
