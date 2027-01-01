//! The setup page and its few routes. Every route but the page's own files and the pairing asks for
//! the session the terminal's code opened.

use std::collections::VecDeque;
use std::convert::Infallible;
use std::net::IpAddr;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use axum::extract::{Request, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use futures::stream::{self, Stream, StreamExt};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::sync::broadcast;

use crate::choices::{Choices, Refused, is_panel_name, one_line};
use crate::job;
use crate::pairing::{COOKIE, Pairing, token_of};
use crate::progress::{Kind, Run, RunState};
use crate::survey::{Survey, addresses_of, measure};

/// The longest log kept: a full install writes about two thousand lines.
const LINES_KEPT: usize = 20_000;
const POLICY: &str = "default-src 'self'; img-src 'self' data:; style-src 'self' 'unsafe-inline'; frame-ancestors 'none'; base-uri 'none'; form-action 'self'";

/// The verified release this program came with, as `xpanel-install.sh` laid it out.
#[derive(Debug, Clone)]
pub struct Release {
    pub version: String,
    pub source: PathBuf,
    /// The options `xpanel-install.sh` gives `scripts/install.sh`: the archive, its digest and the keys.
    pub inputs: Vec<String>,
    /// Where the installer keeps the administrator's first password.
    pub password: PathBuf,
}

impl Release {
    fn program(&self, name: &str) -> String {
        self.source
            .join("rust/bin")
            .join(name)
            .display()
            .to_string()
    }

    /// The command of a run. A release an earlier try prepared is taken up again.
    fn command(
        &self,
        kind: Kind,
        choices: &Choices,
        args: Vec<String>,
    ) -> Result<Vec<String>, Refused> {
        if kind == Kind::Certificate {
            let mut argv = vec![
                self.program("xpanel-ctl"),
                "tls".to_owned(),
                "apply".to_owned(),
            ];
            argv.extend(choices.certificate_arguments()?);
            return Ok(argv);
        }
        let prepared = Path::new("/opt/xpanel/releases")
            .join(&self.version)
            .exists();
        let mut argv = vec![
            "bash".to_owned(),
            self.source.join("scripts/install.sh").display().to_string(),
            if prepared {
                "--resume-prepared"
            } else {
                "--new-install"
            }
            .to_owned(),
        ];
        if kind == Kind::Plan {
            argv.push("--dry-run".to_owned());
        }
        argv.extend(self.inputs.iter().cloned());
        argv.extend(args);
        Ok(argv)
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Line {
    n: usize,
    text: String,
}

#[derive(Debug, Clone)]
enum News {
    Run(Box<Run>),
    Lines(Vec<Line>),
}

struct Held {
    pairing: Pairing,
    survey: Option<Survey>,
    choices: Option<Choices>,
    run: Option<Run>,
    lines: VecDeque<Line>,
    written: usize,
    runs: u64,
    /// The panel is installed, by a run of this service.
    installed: bool,
    seen: Instant,
}

pub struct App {
    release: Release,
    held: Mutex<Held>,
    news: broadcast::Sender<News>,
}

/// What the terminal shows while the page is used.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Glance {
    pub code: String,
    pub opened: bool,
    pub running: bool,
    pub installed: bool,
    /// The name the panel answers on, once it is installed.
    pub panel: Option<String>,
    pub percent: u8,
    pub error: Option<String>,
}

type Shared = Arc<App>;

/// Why a request was refused. The page holds the words of each code, in its reader's language.
struct Refusal(StatusCode, &'static str);

impl IntoResponse for Refusal {
    fn into_response(self) -> Response {
        (self.0, Json(json!({ "code": self.1 }))).into_response()
    }
}

fn invalid(code: &'static str) -> Refusal {
    Refusal(StatusCode::UNPROCESSABLE_ENTITY, code)
}

fn refused(choice: Refused) -> Refusal {
    invalid(choice.code())
}

impl App {
    pub fn new(release: Release) -> Shared {
        Arc::new(Self {
            release,
            held: Mutex::new(Held {
                pairing: Pairing::new(),
                survey: None,
                choices: None,
                run: None,
                lines: VecDeque::new(),
                written: 0,
                runs: 0,
                installed: false,
                seen: Instant::now(),
            }),
            news: broadcast::channel(256).0,
        })
    }

    fn held(&self) -> MutexGuard<'_, Held> {
        self.held.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn glance(&self) -> Glance {
        let held = self.held();
        Glance {
            code: held.pairing.code().to_owned(),
            opened: held.survey.is_some(),
            running: held
                .run
                .as_ref()
                .is_some_and(|r| r.state == RunState::Running && r.kind != Kind::Plan),
            installed: held.installed,
            panel: held
                .choices
                .as_ref()
                .filter(|_| held.installed)
                .map(|c| c.hostname.clone()),
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            percent: held
                .run
                .as_ref()
                .filter(|r| r.kind != Kind::Plan)
                .map_or(0, |r| r.percent as u8),
            error: held
                .run
                .as_ref()
                .filter(|r| r.kind != Kind::Plan)
                .and_then(|r| r.error.clone()),
        }
    }

    /// How long nothing asked for the page and nothing ran.
    pub fn quiet(&self) -> Duration {
        let held = self.held();
        if held
            .run
            .as_ref()
            .is_some_and(|r| r.state == RunState::Running)
            || self.news.receiver_count() > 0
        {
            Duration::ZERO
        } else {
            held.seen.elapsed()
        }
    }

    fn start(self: &Arc<Self>, kind: Kind, choices: Choices) -> Result<Run, Refusal> {
        let mut held = self.held();
        if held
            .run
            .as_ref()
            .is_some_and(|r| r.state == RunState::Running)
        {
            return Err(Refusal(StatusCode::CONFLICT, "running"));
        }
        let survey = held.survey.as_ref().ok_or_else(|| invalid("unmeasured"))?;
        if kind != Kind::Certificate && survey.refuses() {
            return Err(invalid("server"));
        }
        if (kind == Kind::Certificate) != held.installed {
            return Err(invalid("step"));
        }
        let offer = survey.offer();
        let args = if kind == Kind::Certificate {
            choices.certificate_arguments_for(&offer).map_err(refused)?;
            Vec::new()
        } else {
            choices.arguments(&offer).map_err(refused)?
        };
        let argv = self
            .release
            .command(kind, &choices, args)
            .map_err(refused)?;
        held.runs += 1;
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        let run = Run::new(
            held.runs,
            kind,
            choices.certificate || kind == Kind::Certificate,
            now,
        );
        held.choices = Some(choices);
        held.lines.clear();
        held.written = 0;
        held.run = Some(run.clone());
        drop(held);
        let app = Arc::clone(self);
        tokio::spawn(async move { app.follow(argv).await });
        Ok(run)
    }

    async fn follow(self: Arc<Self>, argv: Vec<String>) {
        let begun = Instant::now();
        let ended = job::run(&argv, |lines| self.write(lines, begun.elapsed())).await;
        if let Err(error) = &ended {
            self.write(
                vec![format!("ERROR: {}: {error}", argv[0])],
                begun.elapsed(),
            );
        }
        let mut held = self.held();
        held.seen = Instant::now();
        if let Some(run) = &mut held.run {
            run.end(ended.ok().and_then(|status| status.code()), begun.elapsed());
            let run = run.clone();
            held.installed |= run.kind == Kind::Install
                && (run.state == RunState::Succeeded || run.certificate_missing);
            let _ = self.news.send(News::Run(Box::new(run)));
        }
    }

    fn write(&self, texts: Vec<String>, at: Duration) {
        let mut held = self.held();
        let mut fresh = Vec::with_capacity(texts.len());
        for text in texts {
            held.written += 1;
            if let Some(run) = &mut held.run {
                run.line(&text, at);
            }
            let line = Line {
                n: held.written,
                text,
            };
            held.lines.push_back(line.clone());
            if held.lines.len() > LINES_KEPT {
                held.lines.pop_front();
            }
            fresh.push(line);
        }
        let _ = self.news.send(News::Lines(fresh));
        if let Some(run) = &held.run {
            let _ = self.news.send(News::Run(Box::new(run.clone())));
        }
    }
}

pub fn router(app: Shared) -> Router {
    let inside = Router::new()
        .route("/api/overview", get(overview))
        .route("/api/names", post(names))
        .route("/api/review", post(review))
        .route("/api/runs", post(start))
        .route("/api/password", post(password))
        .route("/api/events", get(events))
        .route_layer(middleware::from_fn_with_state(Arc::clone(&app), known));
    Router::new()
        .route("/api/pair", post(pair))
        .merge(inside)
        .fallback(page)
        .layer(middleware::from_fn(guard))
        .with_state(app)
}

/// The headers every answer carries, and the origin every change must come from.
async fn guard(request: Request, next: Next) -> Response {
    let refused = request.method() != Method::GET && !from_this_page(request.headers());
    let api = request.uri().path().starts_with("/api/");
    let mut response = if refused {
        Refusal(StatusCode::FORBIDDEN, "origin").into_response()
    } else {
        // A connection that sends its body slowly keeps its place only this long.
        let (head, body) = request.into_parts();
        let whole = tokio::time::timeout(
            Duration::from_secs(15),
            axum::body::to_bytes(body, 16 * 1024),
        );
        match whole.await {
            Ok(Ok(body)) => next.run(Request::from_parts(head, body.into())).await,
            _ => Refusal(StatusCode::BAD_REQUEST, "request").into_response(),
        }
    };
    let headers = response.headers_mut();
    for (name, value) in [
        ("content-security-policy", POLICY),
        ("x-content-type-options", "nosniff"),
        ("x-frame-options", "DENY"),
        ("referrer-policy", "no-referrer"),
        ("x-robots-tag", "noindex, nofollow"),
    ] {
        headers.insert(name, HeaderValue::from_static(value));
    }
    if api || !headers.contains_key(header::CACHE_CONTROL) {
        headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    }
    response
}

fn from_this_page(headers: &HeaderMap) -> bool {
    let text = |name| {
        headers
            .get(name)
            .and_then(|v: &HeaderValue| v.to_str().ok())
    };
    match (text(header::ORIGIN), text(header::HOST)) {
        (Some(origin), Some(host)) => origin.strip_prefix("https://") == Some(host),
        _ => false,
    }
}

async fn known(State(app): State<Shared>, request: Request, next: Next) -> Response {
    let paired = request
        .headers()
        .get(header::COOKIE)
        .and_then(|c| c.to_str().ok())
        .and_then(token_of)
        .is_some_and(|token| {
            let mut held = app.held();
            let knows = held.pairing.knows(token);
            if knows {
                held.seen = Instant::now();
            }
            knows
        });
    if paired {
        next.run(request).await
    } else {
        Refusal(StatusCode::UNAUTHORIZED, "unpaired").into_response()
    }
}

#[derive(Deserialize)]
struct Code {
    code: String,
}

async fn pair(State(app): State<Shared>, Json(given): Json<Code>) -> Result<Response, Refusal> {
    // Each try costs its connection a second, and one that leaves before learns nothing.
    tokio::time::sleep(Duration::from_secs(1)).await;
    let token = app.held().pairing.pair(&given.code);
    let token = token.ok_or(Refusal(StatusCode::FORBIDDEN, "code_wrong"))?;
    let cookie = format!("{COOKIE}={token}; Path=/; Secure; HttpOnly; SameSite=Strict");
    Ok(([(header::SET_COOKIE, cookie)], Json(json!({ "ok": true }))).into_response())
}

/// The address the browser used, when it is one and not a name.
fn reached(headers: &HeaderMap) -> Option<IpAddr> {
    let host = headers.get(header::HOST)?.to_str().ok()?;
    let bare = host
        .strip_prefix('[')
        .and_then(|v6| v6.split_once(']'))
        .map_or_else(
            || host.rsplit_once(':').map_or(host, |(name, _)| name),
            |(v6, _)| v6,
        );
    bare.parse()
        .ok()
        .filter(xpanel_os::validate::is_public_address)
}

async fn overview(State(app): State<Shared>, headers: HeaderMap) -> Result<Response, Refusal> {
    // Once an install started, its own changes would read as findings: the survey before it stays.
    let settled = {
        let held = app.held();
        held.survey
            .clone()
            .filter(|_| held.run.as_ref().is_some_and(|r| r.kind != Kind::Plan))
    };
    let survey = match settled {
        Some(survey) => survey,
        None => {
            let version = app.release.version.clone();
            let reached = reached(&headers);
            tokio::task::spawn_blocking(move || measure(&version, reached))
                .await
                .map_err(|_| Refusal(StatusCode::INTERNAL_SERVER_ERROR, "unread"))?
        }
    };
    let mut held = app.held();
    held.survey = Some(survey.clone());
    Ok(Json(json!({ "survey": survey, "choices": held.choices, "run": held.run })).into_response())
}

#[derive(Deserialize)]
struct Name {
    hostname: String,
}

async fn names(State(app): State<Shared>, Json(asked): Json<Name>) -> Result<Response, Refusal> {
    if !is_panel_name(&asked.hostname) {
        return Err(refused(Refused::Name));
    }
    let own = app
        .held()
        .survey
        .as_ref()
        .map(|s| s.addresses.clone())
        .unwrap_or_default();
    let found = tokio::task::spawn_blocking(move || {
        // A record added a moment ago is hidden by the resolver's memory of its absence.
        let _ = std::process::Command::new("resolvectl")
            .arg("flush-caches")
            .output();
        let mut names = xpanel_os::web::panel_names(&asked.hostname).to_vec();
        names.dedup();
        let state_of = |name: String| {
            let addresses = addresses_of(&name);
            let state = match addresses.iter().filter(|a| own.contains(a)).count() {
                _ if addresses.is_empty() => "missing",
                // One address elsewhere is enough for the authority to ask the wrong server.
                here if here == addresses.len() => "here",
                _ => "elsewhere",
            };
            let shown: Vec<_> = addresses
                .iter()
                .filter(|a| state == "here" || !own.contains(a))
                .collect();
            json!({ "name": name, "state": state, "addresses": shown })
        };
        names.into_iter().map(state_of).collect::<Vec<_>>()
    })
    .await
    .map_err(|_| Refusal(StatusCode::INTERNAL_SERVER_ERROR, "unread"))?;
    Ok(Json(json!({ "names": found })).into_response())
}

async fn review(
    State(app): State<Shared>,
    Json(choices): Json<Choices>,
) -> Result<Response, Refusal> {
    let offer = app
        .held()
        .survey
        .as_ref()
        .map(Survey::offer)
        .unwrap_or_default();
    let args = choices.arguments(&offer).map_err(refused)?;
    Ok(Json(json!({ "command": one_line(&app.release.version, &args) })).into_response())
}

#[derive(Deserialize)]
struct Start {
    kind: Kind,
    choices: Choices,
}

async fn start(State(app): State<Shared>, Json(asked): Json<Start>) -> Result<Response, Refusal> {
    let run = app.start(asked.kind, asked.choices)?;
    let _ = app.news.send(News::Run(Box::new(run.clone())));
    Ok(Json(run).into_response())
}

/// The administrator's first password, for the page the terminal's code opened. The panel asks for a
/// new one at the first sign-in.
async fn password(State(app): State<Shared>) -> Result<Response, Refusal> {
    let unavailable = || Refusal(StatusCode::SERVICE_UNAVAILABLE, "unavailable");
    if !app.held().installed {
        return Err(unavailable());
    }
    let text = tokio::fs::read_to_string(&app.release.password)
        .await
        .map_err(|_| unavailable())?;
    Ok(Json(json!({ "password": text.trim() })).into_response())
}

async fn events(State(app): State<Shared>) -> Sse<impl Stream<Item = Result<Event, Infallible>>> {
    let (news, first) = {
        let held = app.held();
        let mut first = Vec::new();
        if !held.lines.is_empty() {
            first.push(News::Lines(held.lines.iter().cloned().collect()));
        }
        first.extend(held.run.clone().map(|run| News::Run(Box::new(run))));
        (app.news.subscribe(), first)
    };
    let live = stream::unfold((news, app), |(mut news, app)| async move {
        match news.recv().await {
            Ok(item) => Some((item, (news, app))),
            // A browser that fell behind gets the whole log again: its first line starts it over.
            Err(broadcast::error::RecvError::Lagged(_)) => {
                let all = {
                    news = news.resubscribe();
                    app.held().lines.iter().cloned().collect()
                };
                Some((News::Lines(all), (news, app)))
            }
            Err(broadcast::error::RecvError::Closed) => None,
        }
    });
    let events = stream::iter(first).chain(live).map(|item| {
        let event = match item {
            News::Run(run) => Event::default().event("run").json_data(run),
            News::Lines(lines) => Event::default().event("lines").json_data(lines),
        };
        Ok(event.unwrap_or_default())
    });
    Sse::new(events).keep_alive(KeepAlive::new().interval(Duration::from_secs(15)))
}

/// The page's own files out of the release, and nothing else of it.
async fn page(State(app): State<Shared>, request: Request) -> Response {
    let path = request.uri().path().trim_start_matches('/');
    let name = if path.is_empty() { "setup.html" } else { path };
    let relative = Path::new(name);
    let plain = relative
        .components()
        .all(|c| matches!(c, Component::Normal(_)));
    let offered = name == "setup.html" || name.starts_with("assets/") || name.starts_with("fonts/");
    let kind = match relative.extension().and_then(|e| e.to_str()) {
        Some("html") => "text/html; charset=utf-8",
        Some("js") => "text/javascript",
        Some("css") => "text/css",
        Some("woff2") => "font/woff2",
        Some("svg") => "image/svg+xml",
        _ => return StatusCode::NOT_FOUND.into_response(),
    };
    if request.method() != Method::GET || !plain || !offered {
        return StatusCode::NOT_FOUND.into_response();
    }
    match tokio::fs::read(app.release.source.join("apps/ui/dist").join(relative)).await {
        Ok(bytes) => {
            // Built files carry their digest in the name; the page itself is asked for each time.
            let keep = if name == "setup.html" {
                "no-store"
            } else {
                "private, max-age=86400"
            };
            (
                [(header::CONTENT_TYPE, kind), (header::CACHE_CONTROL, keep)],
                bytes,
            )
                .into_response()
        }
        Err(_) => StatusCode::NOT_FOUND.into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::choices::tests::choices;
    use crate::survey::judge;
    use crate::survey::tests::facts;
    use axum::body::{Body, to_bytes};
    use tower::ServiceExt as _;

    struct Page {
        app: Shared,
        cookie: Option<String>,
    }

    impl Page {
        fn new() -> Self {
            let source = std::env::temp_dir().join(format!(
                "xpanel-setup-{}-{}",
                std::process::id(),
                rand::random::<u32>()
            ));
            std::fs::create_dir_all(source.join("apps/ui/dist/assets")).unwrap();
            std::fs::create_dir_all(source.join("scripts")).unwrap();
            std::fs::write(
                source.join("apps/ui/dist/setup.html"),
                "<title>Install xPanel</title>",
            )
            .unwrap();
            std::fs::write(source.join("apps/ui/dist/index.html"), "the panel").unwrap();
            std::fs::write(source.join("password"), "first-one\n").unwrap();
            // Stands in for the installer: prints what it was given, then its stages.
            std::fs::write(
                source.join("scripts/install.sh"),
                "echo \"$@\"\necho '[2/6] Installing'\necho 'ERROR: no route'\nexit ${STATUS:-3}\n",
            )
            .unwrap();
            let release = Release {
                version: "0.1.260".to_owned(),
                password: source.join("password"),
                source,
                inputs: vec!["--key-id=trial".to_owned()],
            };
            Self {
                app: App::new(release),
                cookie: None,
            }
        }

        async fn send(
            &self,
            method: &str,
            path: &str,
            body: Option<serde_json::Value>,
            origin: &str,
        ) -> (StatusCode, HeaderMap, serde_json::Value) {
            let mut request = axum::http::Request::builder()
                .method(method)
                .uri(path)
                .header("host", "203.0.113.10:2085");
            if !origin.is_empty() {
                request = request.header("origin", origin);
            }
            if let Some(cookie) = &self.cookie {
                request = request.header("cookie", cookie);
            }
            if body.is_some() {
                request = request.header("content-type", "application/json");
            }
            let request = request
                .body(body.map_or_else(Body::empty, |b| Body::from(b.to_string())))
                .unwrap();
            let response = router(Arc::clone(&self.app))
                .oneshot(request)
                .await
                .unwrap();
            let (status, headers) = (response.status(), response.headers().clone());
            let bytes = to_bytes(response.into_body(), 1 << 20).await.unwrap();
            let value = serde_json::from_slice(&bytes)
                .unwrap_or_else(|_| json!(String::from_utf8_lossy(&bytes)));
            (status, headers, value)
        }

        async fn post(
            &self,
            path: &str,
            body: serde_json::Value,
        ) -> (StatusCode, serde_json::Value) {
            let (status, _, value) = self
                .send("POST", path, Some(body), "https://203.0.113.10:2085")
                .await;
            (status, value)
        }

        async fn open(&mut self) {
            let code = self.app.glance().code;
            let (status, headers, _) = self
                .send(
                    "POST",
                    "/api/pair",
                    Some(json!({ "code": code })),
                    "https://203.0.113.10:2085",
                )
                .await;
            assert_eq!(status, StatusCode::OK);
            let cookie = headers["set-cookie"].to_str().unwrap();
            assert!(cookie.contains("; Secure; HttpOnly; SameSite=Strict"));
            self.cookie = Some(cookie.split(';').next().unwrap().to_owned());
            self.app.held().survey = Some(judge(facts()));
        }

        async fn ended(&self) -> Run {
            for _ in 0..100 {
                if let Some(run) = self
                    .app
                    .held()
                    .run
                    .clone()
                    .filter(|r| r.state != RunState::Running)
                {
                    return run;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            panic!("the run did not end");
        }
    }

    impl Drop for Page {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.app.release.source);
        }
    }

    #[tokio::test]
    async fn only_the_code_opens_the_page() {
        let mut page = Page::new();
        for path in ["/api/overview", "/api/events"] {
            assert_eq!(
                page.send("GET", path, None, "").await.0,
                StatusCode::UNAUTHORIZED,
                "{path}"
            );
        }
        for path in ["/api/names", "/api/review", "/api/runs", "/api/password"] {
            assert_eq!(
                page.post(path, json!({})).await.0,
                StatusCode::UNAUTHORIZED,
                "{path}"
            );
        }
        assert_eq!(
            page.post("/api/pair", json!({ "code": "AAAA-AAAA" }))
                .await
                .0,
            StatusCode::FORBIDDEN
        );
        page.cookie = Some(format!("{COOKIE}=guess"));
        assert_eq!(
            page.post("/api/review", json!({})).await.0,
            StatusCode::UNAUTHORIZED
        );
        page.cookie = None;
        page.open().await;
        assert_eq!(
            page.post("/api/review", serde_json::to_value(choices()).unwrap())
                .await
                .0,
            StatusCode::OK
        );
    }

    #[tokio::test]
    async fn another_site_cannot_ask_with_the_browsers_session() {
        let mut page = Page::new();
        page.open().await;
        for origin in [
            "",
            "https://evil.example",
            "http://203.0.113.10:2085",
            "null",
        ] {
            let (status, ..) = page
                .send(
                    "POST",
                    "/api/review",
                    Some(serde_json::to_value(choices()).unwrap()),
                    origin,
                )
                .await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{origin}");
        }
    }

    #[tokio::test]
    async fn the_page_serves_its_own_files_and_nothing_else_of_the_release() {
        let page = Page::new();
        let (status, headers, body) = page.send("GET", "/", None, "").await;
        assert_eq!(
            (status, body.as_str().unwrap().contains("Install xPanel")),
            (StatusCode::OK, true)
        );
        assert_eq!(headers["x-frame-options"], "DENY");
        assert!(
            headers["content-security-policy"]
                .to_str()
                .unwrap()
                .starts_with("default-src 'self'")
        );
        for path in [
            "/index.html",
            "/scripts/install.sh",
            "/assets/../../../../scripts/install.sh",
            "/assets/%2e%2e/index.html",
            "/assets",
            "/etc/passwd",
        ] {
            assert_eq!(
                page.send("GET", path, None, "").await.0,
                StatusCode::NOT_FOUND,
                "{path}"
            );
        }
    }

    #[tokio::test]
    async fn a_run_gets_the_checked_options_and_a_failed_one_can_be_tried_again() {
        let mut page = Page::new();
        page.open().await;
        let mut bad = serde_json::to_value(choices()).unwrap();
        bad["hostname"] = json!("panel.example.com;id");
        assert_eq!(
            page.post("/api/runs", json!({ "kind": "install", "choices": bad }))
                .await
                .0,
            StatusCode::UNPROCESSABLE_ENTITY
        );
        let ask = json!({ "kind": "install", "choices": choices() });
        assert_eq!(page.post("/api/runs", ask.clone()).await.0, StatusCode::OK);
        assert_eq!(
            page.post("/api/runs", ask.clone()).await.0,
            StatusCode::CONFLICT,
            "one at a time"
        );
        let run = page.ended().await;
        assert_eq!(
            (run.state, run.error.as_deref(), run.certificate_missing),
            (RunState::Failed, Some("ERROR: no route"), false)
        );
        let first = page.app.held().lines[0].text.clone();
        assert!(
            first.contains("--new-install --key-id=trial --php=8.5 --with-mail"),
            "{first}"
        );
        assert!(!page.app.glance().installed);
        assert_eq!(
            page.post(
                "/api/runs",
                json!({ "kind": "certificate", "choices": choices() })
            )
            .await
            .0,
            StatusCode::UNPROCESSABLE_ENTITY
        );
        assert_eq!(
            page.post("/api/password", json!({})).await.0,
            StatusCode::SERVICE_UNAVAILABLE
        );
        assert_eq!(page.post("/api/runs", ask).await.0, StatusCode::OK);
        page.ended().await;
    }

    #[tokio::test]
    async fn the_first_password_is_told_once_the_panel_is_installed_and_to_the_opened_page_alone() {
        let mut page = Page::new();
        page.open().await;
        assert_eq!(
            page.post("/api/password", json!({})).await.0,
            StatusCode::SERVICE_UNAVAILABLE
        );
        page.app.held().installed = true;
        let mut unowned_cert = serde_json::to_value(choices()).unwrap();
        unowned_cert["certificate"] = json!(false);
        unowned_cert["acceptTerms"] = json!(true);
        unowned_cert["addresses"] = json!(["8.8.8.8"]);
        assert_eq!(
            page.post(
                "/api/runs",
                json!({ "kind": "certificate", "choices": unowned_cert })
            )
            .await
            .0,
            StatusCode::UNPROCESSABLE_ENTITY,
            "certificate step must reject addresses not owned by this server"
        );
        let (status, headers, answer) = page
            .send(
                "POST",
                "/api/password",
                Some(json!({})),
                "https://203.0.113.10:2085",
            )
            .await;
        assert_eq!(
            (status, &answer["password"]),
            (StatusCode::OK, &json!("first-one"))
        );
        assert_eq!(headers["cache-control"], "no-store");
        page.cookie = None;
        assert_eq!(
            page.post("/api/password", json!({})).await.0,
            StatusCode::UNAUTHORIZED
        );
    }

    #[tokio::test]
    async fn a_server_that_cannot_take_xpanel_is_not_installed_on() {
        let mut page = Page::new();
        page.open().await;
        let mut small = facts();
        small.supported = false;
        page.app.held().survey = Some(judge(small));
        assert_eq!(
            page.post(
                "/api/runs",
                json!({ "kind": "install", "choices": choices() })
            )
            .await
            .0,
            StatusCode::UNPROCESSABLE_ENTITY
        );
    }

    #[test]
    fn the_address_the_browser_used_is_read_from_its_request() {
        let host = |text: &str| {
            reached(&HeaderMap::from_iter([(
                header::HOST,
                HeaderValue::from_str(text).unwrap(),
            )]))
        };
        assert_eq!(host("203.0.113.10:2085"), "203.0.113.10".parse().ok());
        assert_eq!(host("[2001:db8::10]:2085"), "2001:db8::10".parse().ok());
        assert_eq!(host("127.0.0.1:2085"), None);
        assert_eq!(host("panel.example.com:2085"), None);
    }
}
