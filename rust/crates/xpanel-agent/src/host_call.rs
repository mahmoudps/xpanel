//! Root operations of the host: one wrapper that checks the caller and the body, so each module
//! names only its paths and what they do. A change runs in its own task, so a caller that stops
//! waiting never stops a half-done host change.

use std::collections::HashMap;
use std::future::Future;
use std::sync::Arc;

use axum::Router;
use axum::extract::{Extension, Query, RawPathParams, State};
use axum::http::{HeaderMap, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::routing::{MethodFilter, MethodRouter, on};
use bytes::Bytes;
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use xpanel_core::{ErrorCode, Result, XpanelError};
use xpanel_state::paths::server_file;

use crate::crypto_util::sha256_hex;
use crate::error::{json_no_store, xpanel_err_detail};
use crate::peer_auth::{
    AgentCallerIdentity, CallerRole, VerifiedRequestPeer, assert_account_caller,
};
use crate::ports::{LiveEventScope, StateSnapshot};
use crate::routes::{
    AgentAppState, RECONCILE_ROUTE_TIMEOUT_MS, RouteError, acquire_inflight, long_work_permit,
    parse_json_value, require_caller, require_root, require_root_or_api, with_route_timeout,
};
use crate::state_store::{read_json_if_exists, write_state_setting};

pub(crate) struct HostCall {
    pub state: Arc<AgentAppState>,
    pub caller: AgentCallerIdentity,
    pub params: HashMap<String, String>,
    pub query: HashMap<String, String>,
    pub body: Value,
}

/// Whose work it is when no user asked for it.
fn the_panel_itself() -> AgentCallerIdentity {
    AgentCallerIdentity {
        principal_id: "system".into(),
        actor: "system".to_owned(),
        role: CallerRole::Root,
        account_id: None,
        reseller_id: None,
    }
}

impl HostCall {
    /// Work the agent starts by itself, with no request behind it.
    pub fn internal(state: Arc<AgentAppState>) -> Self {
        Self {
            state,
            caller: the_panel_itself(),
            params: HashMap::new(),
            query: HashMap::new(),
            body: Value::Null,
        }
    }

    /// The account with this id, where the caller is its owner, their reseller or root.
    pub async fn assert_account(&self, id: &str, op_name: &str) -> Result<StateSnapshot> {
        let snapshot = self.state.store.read_snapshot()?;
        let account = snapshot.accounts.iter().find(|a| a.account.id == id);
        let account = account
            .ok_or_else(|| refused(ErrorCode::NotFound, "unknown_account", "account not found"))?;
        assert_account_caller(&self.caller, account, self.state.db.as_ref(), op_name).await?;
        Ok(snapshot)
    }

    /// A path parameter; the router only matches when it is there.
    pub fn param(&self, name: &str) -> &str {
        self.params.get(name).map(String::as_str).unwrap_or("")
    }

    /// Refuses a change that was made from an older view than the saved one.
    pub fn require_revision(&self, current: &str) -> Result<()> {
        match self.body["expectedRevision"].as_str() {
            Some(expected) if expected == current => Ok(()),
            Some(_) => Err(refused(
                ErrorCode::Conflict,
                "revision_changed",
                "these settings changed since they were read; reload before saving",
            )),
            None => Err(invalid(
                "revision_required",
                "the observed revision is required",
            )),
        }
    }

    /// The settings a save carries in `policy`, made from the `previous` ones.
    pub fn policy<T: Serialize + DeserializeOwned>(&self, previous: &T) -> Result<T> {
        self.require_revision(&revision(previous))?;
        serde_json::from_value(self.body["policy"].clone()).map_err(|_| {
            invalid(
                "settings_invalid",
                "these settings are not complete or not valid",
            )
        })
    }

    /// Applies what is saved to the host.
    pub async fn apply(&self) -> Result<()> {
        self.state
            .reconciler
            .reconcile_async(false, &self.caller.actor, LiveEventScope::default())
            .await?;
        Ok(())
    }

    /// Saves one settings file and applies it. The host keeps the previous configuration when the
    /// new one does not hold, so the file then says so too.
    pub async fn save_and_apply<T: Serialize>(
        &self,
        file: &str,
        previous: &T,
        next: &T,
    ) -> Result<()> {
        let reconciler = &self.state.reconciler;
        let held = reconciler.hold_applies().await;
        save(&self.state, file, next)?;
        let applied = reconciler
            .reconcile_held(&held, &self.caller.actor, LiveEventScope::default())
            .await;
        if let Err(mut e) = applied {
            save(&self.state, file, previous)?;
            e.detail.insert("stateChanged".to_owned(), json!(false));
            return Err(e);
        }
        Ok(())
    }
}

/// One settings file of the server tree; `None` when it was never saved.
pub(crate) fn saved<T: DeserializeOwned>(state: &AgentAppState, file: &str) -> Result<Option<T>> {
    read_json_if_exists(&state.store.root_dir().join(server_file(file)))
}

pub(crate) fn save<T: Serialize>(state: &AgentAppState, file: &str, value: &T) -> Result<()> {
    write_state_setting(state.store.root_dir(), &server_file(file), value, 0o600)
}

/// An id of the host tools: twelve lower-case letters and digits, as file and unit names use it.
pub(crate) fn new_id() -> String {
    uuid::Uuid::new_v4().simple().to_string()[..12].to_owned()
}

/// A folder of root's own for the time of one job; it goes with all it holds when dropped.
pub(crate) struct Scratch(pub(crate) std::path::PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

pub(crate) fn scratch(name: &str) -> Result<Scratch> {
    use std::os::unix::fs::DirBuilderExt;
    let path = std::path::Path::new("/var/lib/xpanel").join(format!("{name}-{}", new_id()));
    std::fs::DirBuilder::new()
        .mode(0o700)
        .create(&path)
        .map_err(|e| XpanelError::new(ErrorCode::ServiceUnavailable, e.to_string()))?;
    Ok(Scratch(path))
}

/// An optional one-line text field without control characters.
pub(crate) fn plain_text(body: &Value, field: &str, max: usize) -> Result<String> {
    let text = body[field].as_str().unwrap_or("").trim();
    if text.chars().count() > max || text.chars().any(char::is_control) {
        return Err(xpanel_err_detail(
            ErrorCode::Validation,
            "this text is too long or has characters that cannot be used",
            &[
                ("reason", json!("text_invalid")),
                ("field", json!(field)),
                ("stateChanged", json!(false)),
            ],
        ));
    }
    Ok(text.to_owned())
}

pub(crate) fn revision<T: Serialize>(value: &T) -> String {
    sha256_hex(json!(value).to_string().as_bytes())
}

/// What an operation answers: a JSON view, or a stream such as a log download.
pub(crate) enum HostReply {
    Json(Value),
    Stream(Response),
}

impl From<Value> for HostReply {
    fn from(view: Value) -> Self {
        Self::Json(view)
    }
}

impl From<Response> for HostReply {
    fn from(stream: Response) -> Self {
        Self::Stream(stream)
    }
}

/// Whom an operation admits.
#[derive(Clone, Copy)]
enum Admits {
    Root,
    /// Root, or the API itself in a call that names no caller.
    Panel,
    /// Every signed-in caller: the operation asks itself whose account it is.
    Caller,
}

fn operation<F, Fut, R>(
    method: MethodFilter,
    admits: Admits,
    run: F,
) -> MethodRouter<Arc<AgentAppState>>
where
    F: Fn(HostCall) -> Fut + Clone + Send + Sync + 'static,
    Fut: Future<Output = Result<R>> + Send + 'static,
    R: Into<HostReply>,
{
    let reads = method == MethodFilter::GET;
    on(
        method,
        move |State(state): State<Arc<AgentAppState>>,
              peer: Option<Extension<VerifiedRequestPeer>>,
              headers: HeaderMap,
              uri: Uri,
              params: RawPathParams,
              Query(query): Query<HashMap<String, String>>,
              body: Bytes| async move {
            let mut permit = acquire_inflight(&state, &uri).await?;
            let peer = peer.as_deref();
            let caller = match admits {
                Admits::Root => require_root(&state, peer, &headers, &uri).await?,
                Admits::Panel => require_root_or_api(&state, peer, &headers, &uri)
                    .await?
                    .unwrap_or_else(the_panel_itself),
                Admits::Caller => require_caller(&state, peer, &headers, &uri).await?,
            };
            let call = HostCall {
                caller,
                params: params
                    .iter()
                    .map(|(name, value)| (name.to_owned(), value.to_owned()))
                    .collect(),
                query,
                body: parse_json_value(&body, &uri)?,
                state: state.clone(),
            };
            let wait = if reads {
                state.route_timeout_ms
            } else {
                permit = long_work_permit(&state, permit, &uri)?;
                state.route_timeout_ms.max(RECONCILE_ROUTE_TIMEOUT_MS)
            };
            with_route_timeout(wait, uri.path().to_owned(), async move {
                let _permit = permit;
                let reply = run(call).await.map_err(|e| RouteError::from_err(e, &uri))?;
                Ok(match reply.into() {
                    HostReply::Json(view) => json_no_store(StatusCode::OK, &view).into_response(),
                    HostReply::Stream(stream) => stream,
                })
            })
            .await
        },
    )
}

macro_rules! methods {
    ($($name:ident => $filter:ident),+) => {$(
        pub(crate) fn $name<F, Fut, R>(run: F) -> MethodRouter<Arc<AgentAppState>>
        where
            F: Fn(HostCall) -> Fut + Clone + Send + Sync + 'static,
            Fut: Future<Output = Result<R>> + Send + 'static,
            R: Into<HostReply>,
        {
            operation(MethodFilter::$filter, Admits::Root, run)
        }
    )+};
}
methods!(get => GET, post => POST, put => PUT, delete => DELETE);

/// An operation that the API also asks for by itself, with no user behind it.
pub(crate) fn of_panel<F, Fut, R>(method: MethodFilter, run: F) -> MethodRouter<Arc<AgentAppState>>
where
    F: Fn(HostCall) -> Fut + Clone + Send + Sync + 'static,
    Fut: Future<Output = Result<R>> + Send + 'static,
    R: Into<HostReply>,
{
    operation(method, Admits::Panel, run)
}

/// An operation for an account and those who manage it. It has to call
/// [`HostCall::assert_account`] before it does anything.
pub(crate) fn of_account<F, Fut, R>(
    method: MethodFilter,
    run: F,
) -> MethodRouter<Arc<AgentAppState>>
where
    F: Fn(HostCall) -> Fut + Clone + Send + Sync + 'static,
    Fut: Future<Output = Result<R>> + Send + 'static,
    R: Into<HostReply>,
{
    operation(method, Admits::Caller, run)
}

/// Every host operation that has its own module.
pub(crate) fn routes() -> Router<Arc<AgentAppState>> {
    Router::new()
        .merge(crate::bad_addresses::routes())
        .merge(crate::dns_providers::routes())
        .merge(crate::domain_proof::routes())
        .merge(crate::frp::routes())
        .merge(crate::host_access::routes())
        .merge(crate::host_daemons::routes())
        .merge(crate::host_directories::routes())
        .merge(crate::host_scheduler::routes())
        .merge(crate::inplace_migration::routes())
        .merge(crate::language_runtimes::routes())
        .merge(crate::lifecycle_hooks::routes())
        .merge(crate::linux_tools::routes())
        .merge(crate::log_cleanup::routes())
        .merge(crate::mta_sts::routes())
        .merge(crate::nightly::routes())
        .merge(crate::outgoing::routes())
        .merge(crate::pear::routes())
        .merge(crate::portable_archive::routes())
        .merge(crate::server_restore::routes())
        .merge(crate::process_killer::routes())
        .merge(crate::process_log::routes())
        .merge(crate::recovery_key::routes())
        .merge(crate::secondary_dns::routes())
        .merge(crate::security_updates::routes())
        .merge(crate::system_files::routes())
        .merge(crate::server_logs::routes())
        .merge(crate::source_builds::routes())
        .merge(crate::cloudflare_waf::routes())
        .merge(crate::db_use::routes())
        .merge(crate::repair_areas::routes())
        .merge(crate::reputation::routes())
        .merge(crate::site_cleaner::routes())
        .merge(crate::site_cookies::routes())
        .merge(crate::waf_sensor::routes())
        .merge(crate::waf_vendors::routes())
}

pub(crate) fn argv<const N: usize>(items: [&str; N]) -> Vec<String> {
    items.map(str::to_owned).to_vec()
}

/// Runs one command that has to succeed, or says which change failed.
pub(crate) async fn run(state: &AgentAppState, argv: Vec<String>, failed: &str) -> Result<String> {
    let done = state.executor.for_unit_job().run_command(&argv).await?;
    if !done.ok {
        return Err(xpanel_err_detail(
            ErrorCode::ServiceUnavailable,
            failed,
            &[("output", json!(done.stderr.trim()))],
        ));
    }
    Ok(done.stdout)
}

/// What systemd reports of a unit of the host tools.
pub(crate) async fn unit_view(state: &AgentAppState, unit: &str) -> Result<Value> {
    let show = format!(
        "--property={}",
        "LoadState,ActiveState,SubState,UnitFileState,NRestarts,ExecMainStartTimestamp"
    );
    let asked = argv([
        "/usr/bin/env",
        "TZ=UTC",
        "/usr/bin/systemctl",
        "show",
        &show,
        unit,
    ]);
    let text = run(state, asked, "the service manager did not answer").await?;
    let read = |name: &str| {
        text.lines()
            .find_map(|line| line.strip_prefix(name)?.strip_prefix('='))
            .filter(|value| !value.is_empty())
    };
    Ok(json!({
        "unit": unit,
        "loadState": read("LoadState"),
        "activeState": read("ActiveState"),
        "subState": read("SubState"),
        "enabledState": read("UnitFileState"),
        "restarts": read("NRestarts").and_then(|n| n.parse::<u64>().ok()),
        "startedAt": read("ExecMainStartTimestamp"),
    }))
}

/// The last lines a unit of the host tools wrote.
pub(crate) async fn unit_log(state: &AgentAppState, unit: &str) -> Result<Value> {
    let asked = argv([
        "/usr/bin/journalctl",
        "--no-pager",
        "--output=short-iso",
        "--lines=200",
        &format!("--unit={unit}"),
    ]);
    let log = run(state, asked, "the log of this service could not be read").await?;
    Ok(json!({ "unit": unit, "log": log }))
}

/// A refused request that changed nothing, with the reason the page translates.
pub(crate) fn refused(code: ErrorCode, reason: &str, message: &str) -> XpanelError {
    xpanel_err_detail(
        code,
        message,
        &[("reason", json!(reason)), ("stateChanged", json!(false))],
    )
}

pub(crate) fn invalid(reason: &str, message: &str) -> XpanelError {
    refused(ErrorCode::Validation, reason, message)
}

#[cfg(test)]
mod tests {
    use super::routes;
    use crate::routes::{build_router, tests::test_state};
    use axum::Router;
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use tower::ServiceExt;

    /// Where the API forwards each family of published server paths, with the dispatcher that
    /// reads the rest of a wildcard path.
    const FAMILIES: [(&str, &str, &str); 7] = [
        ("/api/server/host-tools/", "/host/", ""),
        (
            "/api/server/sec/",
            "/host/security-tools/",
            include_str!("host_security_tools.rs"),
        ),
        (
            "/api/server/security-tools/",
            "/host/security-tools/",
            include_str!("host_security_tools.rs"),
        ),
        (
            "/api/server/services/",
            "/host/services/",
            include_str!("routes.rs"),
        ),
        (
            "/api/server/logs/",
            "/host/logs/",
            include_str!("routes.rs"),
        ),
        (
            "/api/server/databases/",
            "/host/databases/",
            include_str!("host_databases.rs"),
        ),
        (
            "/api/server/software/",
            "/host/software/",
            include_str!("host_php_software.rs"),
        ),
    ];

    /// Paths of those families that the API answers from its own state, read from its source.
    fn answered_by_the_api(rest: &str) -> bool {
        let api = include_str!("../../xpanel-api/src/routes/xwhm.rs");
        let body = |name: &str| {
            let from = api.find(name).unwrap_or_else(|| panic!("{name} moved"));
            &api[from..from + api[from..].find("\n}\n").unwrap()]
        };
        let literal = format!("\"{rest}\"");
        body("fn is_store_sec_path(").contains(&literal)
            || rest.starts_with("external-auth/links/")
            || body("async fn server_databases_state(").contains(&literal)
            // The engine name is a variable there: every service path has a handler.
            || rest.starts_with("services/")
            || body("async fn server_sec_post(").contains(&literal)
            || body("async fn server_software_post(").contains(&literal)
            || rest.starts_with("passkeys/")
            || rest == "flood"
            || rest == "flood/reset"
    }

    /// Sends an unsigned request: a handler refuses it before it does anything, and a path or
    /// method without a handler answers 404 or 405.
    async fn is_routed(app: &Router, method: &str, uri: &str) -> bool {
        let request = Request::builder()
            .method(method)
            .uri(uri)
            .body(Body::empty())
            .unwrap();
        let status = app.clone().oneshot(request).await.unwrap().status();
        !matches!(
            status,
            StatusCode::NOT_FOUND | StatusCode::METHOD_NOT_ALLOWED
        )
    }

    /// Whether a dispatcher has a branch for a path, written as a literal or as its prefix.
    fn has_arm(source: &str, method: &str, rest: &str) -> bool {
        if let Some((_, action)) = rest.strip_prefix('{').and_then(|r| r.split_once('}')) {
            return source.contains(&format!("strip_suffix(\"{action}\")"));
        }
        let path = regex::escape(rest.split("/{").next().unwrap());
        let arm = regex::Regex::new(&format!(
            r#"(?s)"{path}/?"\)?(?:\s*\|\s*\(?(?:"[A-Z]+", )?"[^"]+"\)?)*\s*(?:if method == "(\w+)"\s*)?=>|strip_prefix\("{path}/"\)|(?:sub|rest) == "{path}" \{{"#
        ))
        .unwrap();
        arm.captures_iter(source)
            .any(|hit| hit.get(1).is_none_or(|only| only.as_str() == method))
    }

    #[tokio::test]
    async fn every_published_server_operation_reaches_a_handler() {
        let temp = crate::test_dir::TestDir::new("published-routes");
        let (state, _db) = test_state(&temp);
        let own = routes().with_state(state.clone());
        let app = build_router(state);
        let spec: serde_json::Value =
            serde_json::from_str(include_str!("../../../../packages/sdk/openapi/server.json"))
                .unwrap();
        let (mut checked, mut lost) = (0, Vec::new());
        for (path, operations) in spec["paths"].as_object().unwrap() {
            let Some((api, agent, dispatcher)) =
                FAMILIES.iter().find(|(api, _, _)| path.starts_with(api))
            else {
                continue;
            };
            let rest = &path[api.len()..];
            if answered_by_the_api(rest) {
                continue;
            }
            for method in ["GET", "POST", "PUT", "PATCH", "DELETE"] {
                if operations.get(method.to_ascii_lowercase()).is_none() {
                    continue;
                }
                checked += 1;
                let uri = format!("{agent}{}", rest.replace(['{', '}'], ""));
                let handled = is_routed(&app, method, &uri).await
                    && (dispatcher.is_empty()
                        || is_routed(&own, method, &uri).await
                        || has_arm(dispatcher, method, rest));
                if !handled {
                    lost.push(format!("{method} {path}"));
                }
            }
        }
        assert!(checked > 150, "only {checked} operations were checked");
        assert!(
            lost.is_empty(),
            "{} published operations have no handler on the host:\n{}",
            lost.len(),
            lost.join("\n")
        );
    }
}
