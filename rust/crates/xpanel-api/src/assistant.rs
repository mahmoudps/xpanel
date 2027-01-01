//! Root's opt-in server assistant. The model never owns an operator session.
use std::collections::{BTreeMap, BTreeSet};

use axum::http::{HeaderMap, Method, StatusCode, header};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};
use tokio::sync::Mutex;
use xpanel_assistant::{
    consult,
    gate::{self, Mode, Risk},
    prompt,
    provider::{self, Provider, ProviderError, ToolSpec, Usage},
    redact,
    review::Report,
    run::{self, Control, Host, Output, ProposalState, Run, Status, Target},
    settings::{Owner, Settings, Spend},
};
use xpanel_contract::{AccessView, Effect, Operation, Role, Surface};
use xpanel_core::{AuditOutcome, EntryPoint, ErrorCode};
use xpanel_db::repos::{api_tokens, principals};
use xpanel_state::{now_iso_utc as now, validate::panel_config_revision};

use crate::{
    AppState,
    api_platform::RouterDispatch,
    routes::{ApiError, CallerContext},
    session::{self, RequestMeta},
};

type Result<T> = std::result::Result<T, ApiError>;
const FILE: &str = "panel/server-assistant.json";
const PURPOSE: &str = "server-assistant-key";
const HISTORY: usize = 20;
const BUDGET_SPENT: &str = "the daily budget is spent";
const CONSULT_WAIT: std::time::Duration = std::time::Duration::from_secs(45);
static WRITE: Mutex<()> = Mutex::const_new(());
static RUN: Mutex<()> = Mutex::const_new(());

fn invalid(message: impl Into<String>) -> ApiError {
    ApiError::unchanged(ErrorCode::Validation, message)
}
fn unavailable() -> ApiError {
    ApiError::unchanged(
        ErrorCode::ServiceUnavailable,
        "server assistant is unavailable",
    )
}
fn conflict() -> ApiError {
    ApiError::unchanged(
        ErrorCode::Conflict,
        "the assistant changed; review it again",
    )
}
fn day() -> String {
    now()[..10].to_owned()
}

#[derive(Serialize, Deserialize)]
struct Record {
    id: String,
    at: String,
    actor: String,
    run: Run,
}

#[derive(Serialize, Deserialize)]
struct Review {
    at: String,
    scheduled: bool,
    report: Option<Report>,
}

#[derive(Default, Serialize, Deserialize)]
struct Data {
    settings: Settings,
    spend: Spend,
    history: Vec<Record>,
    #[serde(default)]
    reviews: Vec<Review>,
    #[serde(default)]
    review_owner: Option<Owner>,
}

impl Data {
    fn revision(&self) -> String {
        panel_config_revision(FILE, &json!(self))
    }

    fn review_due(&self, at: OffsetDateTime) -> bool {
        let config = &self.settings.review;
        config.enabled
            && self.review_owner.is_some()
            && self.reviews.first().is_none_or(|review| {
                OffsetDateTime::parse(&review.at, &Rfc3339).is_ok_and(|last| {
                    at - last >= time::Duration::hours(i64::from(config.every_hours))
                })
            })
    }

    // Only the typed numeric summary crosses this boundary. Do not copy timestamps,
    // a schedule owner, operator text, historical data or any field from the request.
    fn shared_review(&self, at: OffsetDateTime) -> Option<Value> {
        if !self.settings.can_share_review() {
            return None;
        }
        let latest = self.reviews.first()?;
        let report = latest.report.as_ref().filter(|r| r.available())?;
        let age = at - OffsetDateTime::parse(&latest.at, &Rfc3339).ok()?;
        (time::Duration::ZERO..time::Duration::hours(1))
            .contains(&age)
            .then(|| json!({"ageSeconds":age.whole_seconds(),"summary":report}))
    }

    fn view(&self) -> Value {
        let mut settings = json!(self.settings);
        settings.as_object_mut().unwrap().remove("keySealed");
        settings["autorun"].as_object_mut().unwrap().remove("owner");
        let history: Vec<_> = self
            .history
            .iter()
            .map(|record| {
                let mut item = json!(record);
                item["run"].as_object_mut().unwrap().remove("messages");
                item["run"]["proposals"] = json!(
                    record
                        .run
                        .proposals
                        .iter()
                        .map(|p| p.view())
                        .collect::<Vec<_>>()
                );
                item
            })
            .collect();
        let providers: Vec<_> = Provider::ALL.iter().map(|p| {
            let models: Vec<_> = p.models().iter().map(|m|json!({
                "id":m.id, "label":m.label, "inputPrice":m.input_price, "outputPrice":m.output_price, "maxOutput":m.max_output
            })).collect();
            json!({"id": p, "label": p.label(), "models": models})
        }).collect();
        let scopes = operations().map(|op| &op.scope).collect::<BTreeSet<_>>();
        let allow = operations()
            .filter(|op| automatic(op))
            .map(|op| json!({"id":op.id,"summary":AUTOMATIC_SUMMARY,"scope":op.scope}))
            .collect::<Vec<_>>();
        json!({"settings":settings, "providers":providers, "keyConfigured":self.settings.key_sealed.is_some(),
            "spend":self.spend.clone().on(&day()), "history":history, "reviews":self.reviews, "revision":self.revision(), "scopes":scopes,"allowList":allow})
    }
}

async fn load(state: &AppState) -> Result<Data> {
    let store = state.store.clone();
    tokio::task::spawn_blocking(move || {
        match store
            .server_settings()
            .read_value_if_exists(FILE)
            .map_err(ApiError::from_xpanel)?
        {
            None => Ok(Data::default()),
            Some(v) => serde_json::from_value(v).map_err(|_| unavailable()),
        }
    })
    .await
    .map_err(|_| unavailable())?
}

async fn save(state: &AppState, data: &Data) -> Result<()> {
    let store = state.store.clone();
    let value = json!(data);
    tokio::task::spawn_blocking(move || {
        store
            .server_settings()
            .write_json_with_mode(FILE, &value, 0o600)
    })
    .await
    .map_err(|_| unavailable())?
    .map_err(ApiError::from_xpanel)
}

async fn audit(
    state: &AppState,
    owner: &Owner,
    action: &str,
    target: &str,
    outcome: AuditOutcome,
    detail: Value,
) -> Result<()> {
    state
        .emit_audit(
            xpanel_db::NewAuditEntry {
                actor: owner.username.clone(),
                action: format!("server.assistant.{action}"),
                target: target.to_owned(),
                principal_id: Some(owner.principal_id.clone()),
                ip: None,
                outcome,
                detail: serde_json::from_value::<BTreeMap<_, _>>(detail).unwrap_or_default(),
            },
            None,
        )
        .await
}

pub(crate) async fn view(state: &AppState) -> Result<Value> {
    let _guard = WRITE.lock().await;
    let mut data = load(state).await?;
    let saved_revision = data.revision();
    if let Ok(_guard) = RUN.try_lock() {
        for record in &mut data.history {
            if record.run.status == Status::Running {
                record.run.status = Status::Stopped;
                record.run.stop_reason =
                    Some("the service stopped before this run finished".into());
            }
        }
    }
    let mut view = data.view();
    // Display interruption without changing the saved revision from a GET.
    view["revision"] = json!(saved_revision);
    Ok(view)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct SaveSettings {
    settings: Settings,
    expected_revision: String,
    key: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Start {
    mode: Mode,
    task: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Decision {
    run_id: String,
    proposal_id: String,
    approve: bool,
    expected_revision: String,
}

fn parse<T: serde::de::DeserializeOwned>(v: Value) -> Result<T> {
    serde_json::from_value(v).map_err(|_| invalid("invalid assistant request"))
}

pub(crate) async fn post(
    state: &AppState,
    caller: &CallerContext,
    action: &str,
    body: Value,
) -> Result<Value> {
    let owner = Owner {
        principal_id: caller.principal_id().into(),
        username: caller.username().into(),
        role: "root".into(),
    };
    match action {
        "settings" => {
            let request: SaveSettings = parse(body)?;
            let _guard = WRITE.lock().await;
            let mut data = load(state).await?;
            if data.revision() != request.expected_revision {
                return Err(conflict());
            }
            let mut s = request.settings;
            if s.key_sealed.is_some()
                || s.autorun.owner.is_some()
                || s.autorun.last_run_at.is_some()
                || s.updated_by.is_some()
                || s.updated_at.is_some()
            {
                return Err(invalid("assistant ownership is managed by the server"));
            }
            s.validate().map_err(invalid)?;
            if s.scopes
                .iter()
                .any(|scope| !operations().any(|op| &op.scope == scope))
                || s.allow_list.iter().any(|id| {
                    !operations()
                        .any(|op| &op.id == id && automatic(op) && s.scopes.contains(&op.scope))
                })
            {
                return Err(invalid("invalid assistant permissions"));
            }
            s.key_sealed = match request.key {
                None if data.settings.provider == s.provider => data.settings.key_sealed.clone(),
                None => None,
                Some(key) if key.is_empty() => None,
                Some(key) if provider::is_key(&key) => Some(hex::encode(
                    session::seal_secret_blob(PURPOSE, key.as_bytes(), state.server_secret())?,
                )),
                _ => return Err(invalid("invalid provider key")),
            };
            if s.enabled && s.key_sealed.is_none() {
                return Err(invalid("a provider key is required"));
            }
            s.updated_by = Some(owner.username.clone());
            s.updated_at = Some(now());
            s.autorun.task = redact::text(&s.autorun.task);
            s.autorun.last_run_at = data.settings.autorun.last_run_at.clone();
            s.autorun.owner = s.autorun.enabled.then(|| owner.clone());
            audit(
                state,
                &owner,
                "configure",
                "server",
                AuditOutcome::Ok,
                json!({
                    "enabled":s.enabled, "scheduled":s.autorun.enabled,
                    "localReview":s.review.enabled, "shareReview":s.review.share,
                    "provider":s.provider,"model":s.model,"scopes":s.scopes,"automatic":s.allow_list
                }),
            )
            .await?;
            data.review_owner = s.review.enabled.then(|| owner.clone());
            data.settings = s;
            save(state, &data).await?;
            Ok(json!({"revision":data.revision()}))
        }
        "review" => {
            if body != json!({}) {
                return Err(invalid("invalid assistant request"));
            }
            review(state, owner, false).await
        }
        "run" => {
            let req: Start = parse(body)?;
            if req.mode == Mode::Autorun
                || req.task.trim().is_empty()
                || req.task.chars().count() > 4000
            {
                return Err(invalid("invalid assistant task"));
            }
            start(state, owner, req).await
        }
        "decision" => decide(state, owner, parse(body)?).await,
        _ => Err(ApiError::unchanged(
            ErrorCode::NotFound,
            "unknown assistant action",
        )),
    }
}

// Narrow the contract before exposing it to a provider. No wildcard routes,
// file contents, terminal, login actions, logs or arbitrary network destinations.
fn operations() -> impl Iterator<Item = &'static Operation> {
    xpanel_contract::operations(Surface::Server)
        .iter()
        .filter(|op| {
            op.roles.contains(&Role::Root)
                && !op.scope.is_empty()
                && !gate::forbidden(op.path)
                && matches!(
                    (op.method, op.path),
                    (
                        "GET",
                        "/api/server/overview"
                            | "/api/server/services"
                            | "/api/server/security/access-summary"
                            | "/api/server/configuration-health"
                            | "/api/server/tuning"
                            | "/api/server/services/package-check"
                            | "/api/server/services/system-files"
                    ) | (
                        "POST",
                        "/api/server/search-index/rebuild"
                            | "/api/server/tuning/apply"
                            | "/api/server/tuning/revert"
                    )
                )
        })
}

/// What the one operation [`automatic`] admits does, for the page where it is allowed.
const AUTOMATIC_SUMMARY: &str = xpanel_core::msgid("Rebuild the panel search index");

fn automatic(op: &Operation) -> bool {
    op.path == "/api/server/search-index/rebuild"
        && op.effect == Effect::Write
        && gate::allow_listable(Risk::Write, op.path)
}

struct Session {
    state: AppState,
    id: String,
    owner: Owner,
    settings: Settings,
    headers: HeaderMap,
    access: AccessView,
}

fn require_owner(db: &xpanel_db::Db, id: &str, name: &str) -> Result<()> {
    let principal = principals::get_principal(db, id).map_err(ApiError::from_xpanel)?;
    if !principal.is_some_and(|p| {
        p.kind == principals::PrincipalKind::Root && !p.disabled && p.username == name
    }) {
        return Err(ApiError::unchanged(
            ErrorCode::Forbidden,
            "assistant owner is unavailable",
        ));
    }
    Ok(())
}

impl Session {
    async fn open(state: &AppState, id: &str, owner: Owner, settings: Settings) -> Result<Self> {
        let db = state.require_db()?;
        let raw = crate::auth::random_token_b64url(32);
        let token = api_tokens::NewApiToken {
            principal_id: owner.principal_id.clone(),
            name: format!("Server assistant {id}"),
            token_hash: session::sha256_hex(&raw),
            scopes: settings.scopes.clone(),
            allowed_ips: vec![],
            accounts: vec![],
            domains: vec![],
            subject: api_tokens::TokenSubject::Principal { reseller: false },
            expires_at: (OffsetDateTime::now_utc() + time::Duration::minutes(20))
                .format(&Rfc3339)
                .map_err(|_| unavailable())?,
        };
        let mut headers = HeaderMap::new();
        headers.insert(
            header::AUTHORIZATION,
            format!("Bearer {raw}").parse().map_err(|_| unavailable())?,
        );
        let name = owner.username.clone();
        let token_id = tokio::task::spawn_blocking(move || {
            require_owner(&db, &token.principal_id, &name)?;
            api_tokens::create_api_token(&db, &token)
                .map(|t| t.id)
                .map_err(ApiError::from_xpanel)
        })
        .await
        .map_err(|_| unavailable())??;
        let access = AccessView {
            role: Role::Root,
            username: owner.username.clone(),
            surface: Surface::Server,
            via: "token".into(),
            token_id: Some(token_id),
            scopes: settings.scopes.clone(),
            accounts: vec![],
            domains: vec![],
            team_roles: vec![],
            reseller_acl: None,
        };
        Ok(Self {
            state: state.clone(),
            id: id.into(),
            owner,
            settings,
            headers,
            access,
        })
    }

    async fn close(&self) -> Result<()> {
        let db = self.state.require_db()?;
        let token = self.access.token_id.clone().ok_or_else(unavailable)?;
        let owner = self.owner.principal_id.clone();
        tokio::task::spawn_blocking(move || api_tokens::revoke_api_token(&db, &token, Some(&owner)))
            .await
            .map_err(|_| unavailable())?
            .map_err(ApiError::from_xpanel)
    }

    fn permitted(&self, id: &str) -> Option<&'static Operation> {
        operations().find(|op| op.id == id && op.permits(&self.access.access()))
    }

    async fn active(&self) -> bool {
        !self.state.lifecycle_public_status().active
            && self.settings.enabled
            && load(&self.state)
                .await
                .is_ok_and(|d| d.settings == self.settings)
    }
}

fn refused(message: &str) -> Output {
    Output {
        text: message.into(),
        status: None,
        is_error: true,
    }
}

// Send only status words and measurements. Hostnames, account names, addresses,
// free text, URLs, paths and individual objects from the service stay local.
fn facts(v: &Value) -> Value {
    match v {
        Value::Array(values) => Value::Array(values.iter().take(100).map(facts).collect()),
        Value::Object(object) => Value::Object(
            object
                .iter()
                .filter_map(|(k, v)| {
                    if k.len() > 48
                        || !k.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_')
                        || matches!(
                            k.to_ascii_lowercase().as_str(),
                            "users"
                                | "accounts"
                                | "domains"
                                | "history"
                                | "clients"
                                | "requests"
                                | "logs"
                                | "addresses"
                                | "mailboxes"
                                | "sites"
                                | "lastrun"
                                | "paths"
                        )
                    {
                        return None;
                    }
                    let copy = facts(v);
                    (!copy.is_null()).then(|| (k.clone(), copy))
                })
                .collect(),
        ),
        Value::String(s)
            if matches!(
                s.as_str(),
                "active"
                    | "inactive"
                    | "unused"
                    | "disabled"
                    | "running"
                    | "stopped"
                    | "unknown"
                    | "ready"
                    | "ok"
                    | "failed"
                    | "error"
                    | "warning"
                    | "healthy"
                    | "unavailable"
                    | "not-installed"
                    | "enabled"
                    | "nginx"
                    | "apache"
                    | "mariadb"
                    | "redis"
                    | "mysql"
                    | "php"
                    | "change"
                    | "advisory"
                    | "same"
                    | "ssd"
                    | "hdd"
            ) =>
        {
            v.clone()
        }
        Value::Bool(_) | Value::Number(_) => v.clone(),
        _ => Value::Null,
    }
}

// The planning service generates these identifiers from a fixed catalog.
// A reviewed apply uses its exact revision, rechecked by the tuning service.
fn tuning_facts(body: &Value) -> Value {
    let plan = &body["plan"];
    let rows=plan["items"].as_array().into_iter().flatten()
        .filter(|item| item["state"]=="change" && item["managed"]==true)
        .map(|item|json!({"id":item["id"], "current":item["current"],"recommended":item["recommended"]}))
        .collect::<Vec<_>>();
    json!({"profile":facts(&body["profile"]),"plan":{"revision":plan["revision"],"goals":plan["goals"],"items":rows},
           "lastRunRevision":body["lastRun"]["revision"]})
}

fn provider_failure(message: &str) -> ProviderError {
    ProviderError {
        status: None,
        retryable: false,
        message: message.into(),
    }
}

// Charge a conservative reservation first. A transport failure may still
// have incurred costs and therefore never releases a reservation.
async fn reserve(state: &AppState, settings: &Settings, estimate: &Usage) -> Result<()> {
    let _guard = WRITE.lock().await;
    let mut d = load(state).await?;
    if d.settings != *settings || !settings.enabled || state.lifecycle_public_status().active {
        return Err(conflict());
    }
    let budget = &d.settings.budget;
    d.spend = d.spend.on(&day());
    d.spend
        .add(estimate, d.settings.model_info().ok_or_else(unavailable)?);
    if d.spend.tokens > budget.daily_tokens || d.spend.cost > budget.daily_cost {
        return Err(invalid("daily assistant budget exhausted"));
    }
    save(state, &d).await
}

async fn settle(
    state: &AppState,
    settings: &Settings,
    estimate: &Usage,
    actual: &Usage,
    today: &str,
) -> Result<()> {
    let _guard = WRITE.lock().await;
    let mut d = load(state).await?;
    let model = settings.model_info().ok_or_else(unavailable)?;
    if d.spend.day == today && actual.total() > 0 {
        d.spend.tokens = d.spend.tokens.saturating_sub(estimate.total()) + actual.total();
        d.spend.cost = d.spend.cost.saturating_sub(estimate.cost(model)) + actual.cost(model);
        save(state, &d).await?;
    }
    Ok(())
}

/// Sends one request of at most `max_output` output tokens within the daily budget.
async fn complete(
    state: &AppState,
    settings: &Settings,
    principal: &str,
    max_output: u32,
    body: Value,
) -> std::result::Result<Value, ProviderError> {
    let key = settings
        .key_sealed
        .as_deref()
        .and_then(|s| hex::decode(s).ok())
        .and_then(|b| {
            session::unseal_secret_blob(
                PURPOSE,
                &b,
                state.server_secret(),
                ("invalid provider key", ErrorCode::Validation),
            )
            .ok()
        })
        .and_then(|b| String::from_utf8(b).ok())
        .ok_or_else(|| provider_failure("provider key unavailable"))?;
    let size = body.to_string().len();
    if size > 80_000 {
        return Err(provider_failure("request reached the context limit"));
    }
    let estimate = Usage {
        input: size as u64 + 4096,
        output: u64::from(max_output),
    };
    let request =
        json!({"provider":settings.provider,"model":settings.model,"key":key,"request":body});
    for attempt in 0..=1 {
        let today = day();
        reserve(state, settings, &estimate).await.map_err(|e| {
            provider_failure(if e.status == StatusCode::BAD_REQUEST {
                BUDGET_SPENT
            } else {
                "the assistant's settings changed"
            })
        })?;
        let reply = state
            .agent
            .call_json(
                Method::POST,
                "/host/assistant/complete",
                Some(principal),
                Some(request.clone()),
            )
            .await
            .map_err(|_| provider_failure("provider transport unavailable"))?;
        let status = reply["status"]
            .as_u64()
            .and_then(|s| u16::try_from(s).ok())
            .unwrap_or_default();
        let text = reply["text"].as_str().unwrap_or_default();
        if status == 200 {
            let v: Value = serde_json::from_str(text)
                .map_err(|_| provider_failure("invalid provider reply"))?;
            let parsed = provider::parse(settings.provider, &v)
                .map_err(|_| provider_failure("invalid provider reply"))?;
            if parsed.usage.input > 2_000_000
                || parsed.usage.output > 1_000_000
                || parsed.calls.len() > 32
            {
                return Err(provider_failure("invalid provider counts"));
            }
            settle(state, settings, &estimate, &parsed.usage, &today)
                .await
                .map_err(|_| provider_failure("usage could not be recorded"))?;
            return Ok(v);
        }
        let mut err = provider::error_of(status, text);
        err.message = "the provider declined the request".into();
        if !err.retryable || attempt > 0 {
            return Err(err);
        }
        tokio::time::sleep(std::time::Duration::from_secs(2)).await;
    }
    Err(provider_failure("provider unavailable"))
}

/// What the provider said to Hermes: the review and the name of its action.
pub(crate) struct Consulted {
    pub provider: Provider,
    /// Why there is no answer, as a code the console explains.
    pub answer: std::result::Result<(String, Option<String>), &'static str>,
}

/// The connected provider, which Hermes reviews use.
pub(crate) async fn hermes_provider(state: &AppState) -> Option<(&'static str, &'static str)> {
    let settings = load(state).await.ok()?.settings;
    let model = settings.hermes_model()?;
    Some((settings.provider.as_str(), model.label))
}

/// Asks the connected provider for one review of `facts`. `None` without a provider.
pub(crate) async fn consult(
    state: &AppState,
    principal: &str,
    facts: &Value,
    actions: &[&str],
) -> Option<Consulted> {
    let settings = load(state).await.ok()?.settings;
    settings.hermes_model()?;
    let provider = settings.provider;
    let ask = async {
        let body = consult::body(provider, &settings.model, facts, actions);
        let reply = tokio::time::timeout(
            CONSULT_WAIT,
            complete(state, &settings, principal, consult::MAX_TOKENS, body),
        )
        .await
        .map_err(|_| "unreachable")?
        .map_err(|e| match e.status {
            Some(status) if status >= 400 => "declined",
            _ if e.message == BUDGET_SPENT => "budget",
            _ => "unreachable",
        })?;
        consult::answer(provider, &reply, actions).ok_or("invalid")
    };
    let answer = ask.await;
    Some(Consulted { provider, answer })
}

impl Session {
    async fn dispatch(&self, name: &str, args: &Map<String, Value>) -> Output {
        if !self.active().await {
            return refused("the assistant is stopped");
        }
        let id = args
            .get("operation")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if name == "find_operations" {
            let catalog = xpanel_mcp::search(
                operations().filter(|op| op.permits(&self.access.access())),
                args,
            );
            return Output {
                status: None,
                is_error: false,
                text: catalog.to_string(),
            };
        }
        let Some(operation) = self.permitted(id) else {
            return refused("operation outside the assistant's permissions");
        };
        if name == "read"
            && ["body", "params", "query"].iter().any(|k| {
                args.get(*k)
                    .is_some_and(|v| !v.as_object().is_some_and(Map::is_empty))
            })
        {
            return refused("read operations take no parameters");
        }
        let meta = RequestMeta::default();
        let dispatch = RouterDispatch {
            state: &self.state,
            headers: &self.headers,
            meta: Some(&meta),
        };
        let server = xpanel_mcp::Server {
            access: &self.access,
            mode: xpanel_mcp::ToolMode::Catalog,
            dispatch: &dispatch,
        };
        let answer=server.handle(&json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":name,"arguments":args}})).await.unwrap_or_default();
        let result = &answer["result"];
        let mut content = result["structuredContent"].clone();
        if content.is_null() {
            return refused("the operation was refused");
        }
        let status = content["status"]
            .as_u64()
            .and_then(|s| u16::try_from(s).ok());
        let is_error = result["isError"] != false
            || (matches!(name, "read" | "change") && !matches!(status, Some(200 | 201 | 204)))
            || content["body"]["unknownOutcome"] == true;
        if let Some(body) = content.get_mut("body") {
            *body = if operation.path == "/api/server/tuning" && !is_error {
                tuning_facts(body)
            } else {
                facts(body)
            };
        }
        Output {
            status,
            is_error,
            text: redact::clip(&redact::value(&content).to_string(), prompt::MAX_TOOL_TEXT),
        }
    }
}

impl Host for Session {
    fn now(&self) -> String {
        now()
    }

    async fn complete(&self, body: Value) -> std::result::Result<Value, ProviderError> {
        complete(
            &self.state,
            &self.settings,
            &self.owner.principal_id,
            self.settings.budget.max_output_tokens,
            body,
        )
        .await
    }

    fn target(&self, args: &Map<String, Value>) -> std::result::Result<Target, String> {
        let id = args
            .get("operation")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let op = self
            .permitted(id)
            .filter(|op| op.effect != Effect::Read)
            .ok_or("operation is not an allowed change")?;
        if args.keys().any(|k| {
            !matches!(
                k.as_str(),
                "operation" | "body" | "reason" | "params" | "query" | "confirm"
            )
        }) || ["params", "query"].iter().any(|k| {
            args.get(*k)
                .is_some_and(|v| !v.as_object().is_some_and(Map::is_empty))
        }) {
            return Err("unsupported change parameters".into());
        }
        if let Some(body) = args.get("body")
            && (!body.is_object()
                || (automatic(op) && body != &json!({}))
                || redact::value(body) != *body)
        {
            return Err("unsupported or private change fields".into());
        }
        let risk = match op.effect {
            Effect::Destructive => Risk::Destructive,
            _ if automatic(op) => Risk::Write,
            _ => Risk::Sensitive,
        };
        Ok(Target {
            operation: id.into(),
            method: op.method.into(),
            path: op.path.into(),
            risk,
            allow_listed: automatic(op) && self.settings.allow_list.contains(&op.id),
        })
    }

    async fn call(&self, name: &str, args: &Map<String, Value>) -> Output {
        if name == run::CHANGE && !self.target(args).is_ok_and(|t| t.allow_listed) {
            return refused("operator approval required");
        }
        self.dispatch(name, args).await
    }

    async fn checkpoint(&self, run: &Run) -> Control {
        // The task publishes a final state only after revoking its temporary grant.
        if run.status != Status::Running {
            return Control::Continue;
        }
        let _guard = WRITE.lock().await;
        match self.record_locked(run).await {
            Ok(true) => Control::Continue,
            Ok(false) => Control::Stop("assistant disabled or settings changed".into()),
            Err(_) => Control::Stop("run could not be saved".into()),
        }
    }
}

impl Session {
    async fn record_locked(&self, run: &Run) -> Result<bool> {
        let mut data = load(&self.state).await?;
        let record = data
            .history
            .iter_mut()
            .find(|r| r.id == self.id)
            .ok_or_else(conflict)?;
        let previous = record.run.events.len();
        let mut copy = run.clone();
        copy.messages.clear();
        // Keep only the redacted public transcript. Reject sensitive tool input
        // before making proposals so stored arguments are the approved arguments.
        record.run =
            serde_json::from_value(redact::value(&json!(copy))).map_err(|_| unavailable())?;
        for (index, event) in record.run.events.iter().enumerate().skip(previous) {
            // The transcript is the bounded source for message text, arguments and
            // output. Audit its reference and outcome without duplicating this data.
            let (action, outcome, detail) = match &event.call {
                Some(call) => (
                    "tool",
                    if matches!(call.outcome.as_str(), "failed" | "refused") {
                        AuditOutcome::Denied
                    } else {
                        AuditOutcome::Ok
                    },
                    json!({"event":index,"provider":run.provider,"model":run.model,"operation":call.operation,
                        "tool":call.tool,"status":call.status,"result":call.outcome,"grantId":self.access.token_id}),
                ),
                None => (
                    "message",
                    AuditOutcome::Ok,
                    json!({"event":index,"provider":run.provider,"model":run.model,"kind":event.kind,"usage":run.usage}),
                ),
            };
            audit(&self.state, &self.owner, action, &self.id, outcome, detail).await?;
        }
        save(&self.state, &data).await?;
        Ok(data.settings == self.settings
            && data.settings.enabled
            && !self.state.lifecycle_public_status().active)
    }
}

fn tools() -> Vec<ToolSpec> {
    xpanel_mcp::catalog_tools()
        .into_iter()
        .map(|t| ToolSpec {
            name: t["name"].as_str().unwrap_or_default().into(),
            description: t["description"].as_str().unwrap_or_default().into(),
            schema: t["inputSchema"].clone(),
        })
        .collect()
}

fn launch_guard() -> Result<tokio::sync::MutexGuard<'static, ()>> {
    RUN.try_lock().map_err(|_| conflict())
}

async fn review(state: &AppState, owner: Owner, scheduled: bool) -> Result<Value> {
    let _running = launch_guard()?;
    if state.lifecycle_public_status().active {
        return Err(unavailable());
    }
    if scheduled {
        let data = load(state).await?;
        if data.review_owner.as_ref() != Some(&owner) || !data.review_due(OffsetDateTime::now_utc())
        {
            return Err(conflict());
        }
    }
    let db = state.require_db()?;
    let actor = owner.clone();
    tokio::task::spawn_blocking(move || require_owner(&db, &actor.principal_id, &actor.username))
        .await
        .map_err(|_| unavailable())??;
    let at = now();
    let report = state
        .agent
        .call_json(
            Method::GET,
            "/host/assistant/review",
            Some(&owner.principal_id),
            None,
        )
        .await
        .ok()
        .and_then(|v| serde_json::from_value::<Report>(v).ok())
        .filter(Report::available);
    let _guard = WRITE.lock().await;
    let mut data = load(state).await?;
    if state.lifecycle_public_status().active
        || (scheduled && data.review_owner.as_ref() != Some(&owner))
    {
        return Err(conflict());
    }
    let available = report.is_some();
    let outcome = if available {
        AuditOutcome::Ok
    } else {
        AuditOutcome::Failed
    };
    audit(
        state,
        &owner,
        "review",
        "server",
        outcome,
        json!({"scheduled":scheduled,
        "journal":report.as_ref().is_some_and(|r|r.journal.is_some()),
        "checks":report.as_ref().map(|r|r.checks.len())}),
    )
    .await?;
    data.reviews.insert(
        0,
        Review {
            at,
            scheduled,
            report,
        },
    );
    data.reviews.truncate(HISTORY);
    save(state, &data).await?;
    if !available {
        return Err(ApiError::with_detail(
            ErrorCode::ServiceUnavailable,
            "server assistant is unavailable",
            BTreeMap::from([("stateChanged".into(), json!(true))]),
        ));
    }
    Ok(json!({"review":data.reviews.first(),"revision":data.revision()}))
}

async fn start(state: &AppState, owner: Owner, request: Start) -> Result<Value> {
    let running = launch_guard()?;
    let guard = WRITE.lock().await;
    let mut data = load(state).await?;
    if !data.settings.enabled
        || data.settings.key_sealed.is_none()
        || state.lifecycle_public_status().active
    {
        return Err(ApiError::unchanged(
            ErrorCode::ServiceDisabled,
            "server assistant is disabled",
        ));
    }
    data.settings.validate().map_err(invalid)?;
    data.spend = data.spend.on(&day());
    if let Some(reason) = data.spend.exhausted(&data.settings.budget) {
        return Err(ApiError::unchanged(ErrorCode::LimitExceeded, reason));
    }
    let at = now();
    let scheduled = request.mode == Mode::Autorun;
    if scheduled {
        if data.settings.autorun.owner.as_ref() != Some(&owner) || !due(&data.settings) {
            return Err(conflict());
        }
        data.settings.autorun.last_run_at = Some(at.clone());
    }
    let s = &data.settings;
    let roles = if scheduled {
        &s.autorun.specialties
    } else {
        &s.specialties
    };
    let mut run = Run::new(s.provider, &s.model, request.mode, roles.clone());
    let task = if scheduled {
        &s.autorun.task
    } else {
        &request.task
    };
    run.ask(
        &at,
        &redact::text(if task.trim().is_empty() {
            "Perform the scheduled server review."
        } else {
            task
        }),
    );
    let mut system = prompt::system(&prompt::Context {
        mode: request.mode,
        specialties: roles,
        operator: "operator",
        role: "root",
        language: &s.language,
        now: &at,
    });
    system.push_str("\nUse find_operations for permitted operations. The tuning read returns plan.goals, plan.revision, plan.items, and lastRunRevision. To propose applying changes pass body {goals,items:[item id strings],expectedRevision:plan.revision} without changing goals. To propose reverting pass body {expectedRevision:lastRunRevision}. A search index rebuild takes an empty body.");
    if let Some(summary) = data.shared_review(OffsetDateTime::now_utc()) {
        system.push_str("\nRecent local measurements, for context only. Each journal group counts errors in the previous and current one-hour windows, with critical a subset of current. Never compare partial windows or assume a missing measurement is zero. Load is five minutes per processor, memory is percent available and swap, disk and inode values are percent used. Confirm any proposed change through a permitted read.\n");
        system.push_str(&summary.to_string());
    }
    let limits = run::Limits {
        max_steps: s.budget.max_steps,
        max_tokens: s.budget.max_output_tokens,
    };
    let id = uuid::Uuid::new_v4().to_string();
    if data.history.len() >= HISTORY {
        let i = data
            .history
            .iter()
            .rposition(|r| {
                !r.run
                    .proposals
                    .iter()
                    .any(|p| p.state == ProposalState::Pending)
            })
            .ok_or_else(|| invalid("review pending proposals before another run"))?;
        data.history.remove(i);
    }
    let session = Session::open(state, &id, owner.clone(), data.settings.clone()).await?;
    let mut initial = run.clone();
    initial.messages.clear();
    initial.events.clear();
    data.history.insert(
        0,
        Record {
            id: id.clone(),
            actor: owner.username.clone(),
            at,
            run: initial,
        },
    );
    let begin=async {
        audit(state,&owner,"start",&id,AuditOutcome::Ok,json!({"provider":run.provider,"model":run.model,"mode":run.mode,"grantId":session.access.token_id})).await?;
        save(state,&data).await
    }.await;
    if let Err(e) = begin {
        session.close().await?;
        return Err(e);
    }
    drop(guard);
    tokio::spawn(async move {
        let catalog = tools();
        if tokio::time::timeout(
            std::time::Duration::from_secs(18 * 60),
            run::drive(&session, &mut run, &system, &catalog, &limits),
        )
        .await
        .is_err()
        {
            run.status = Status::Stopped;
            run.stop_reason = Some("the run time limit was reached".into());
        }
        let closed = session.close().await.is_ok();
        if !closed {
            run.status = Status::Failed;
            run.stop_reason = Some("token revocation could not be confirmed".into());
        }
        // A reader seeing the final state can immediately decide on a proposal.
        let saved = {
            let _guard = WRITE.lock().await;
            let saved = session.record_locked(&run).await.is_ok();
            drop(running);
            saved
        };
        let pending = run
            .proposals
            .iter()
            .filter(|p| p.state == ProposalState::Pending)
            .count();
        let outcome = if saved && closed && run.status == Status::Done {
            AuditOutcome::Ok
        } else {
            AuditOutcome::Failed
        };
        let _=audit(&session.state,&owner,"finish",&session.id,outcome,json!({"status":run.status,"usage":run.usage,
            "steps":run.steps,"pending":pending,"findings":run.findings.len(),"revoked":closed,"saved":saved})).await;
    });
    Ok(json!({"id":id,"status":"running"}))
}

fn outcome(output: &Output) -> ProposalState {
    match output.status {
        Some(200 | 201 | 204) if !output.is_error => ProposalState::Applied,
        Some(400..=499) if output.status != Some(408) => ProposalState::Failed,
        _ => ProposalState::Unknown,
    }
}

async fn decide(state: &AppState, owner: Owner, request: Decision) -> Result<Value> {
    let _run = launch_guard()?;
    let guard = WRITE.lock().await;
    let mut data = load(state).await?;
    if data.revision() != request.expected_revision {
        return Err(conflict());
    }
    let id = &request.run_id;
    let proposal = data
        .history
        .iter_mut()
        .find(|r| &r.id == id)
        .and_then(|r| {
            r.run
                .proposals
                .iter_mut()
                .find(|p| p.id == request.proposal_id)
        })
        .filter(|p| p.state == ProposalState::Pending)
        .ok_or_else(conflict)?;
    if request.approve && (!data.settings.enabled || state.lifecycle_public_status().active) {
        return Err(conflict());
    }
    let mut args = proposal.arguments.clone();
    proposal.decided_by = Some(owner.username.clone());
    proposal.decided_at = Some(now());
    // Consume the proposal before dispatch. A disconnect cannot replay a write.
    proposal.state = if request.approve {
        ProposalState::Unknown
    } else {
        ProposalState::Rejected
    };
    let operation = proposal.operation.clone();
    let path = proposal.path.clone();
    audit(
        state,
        &owner,
        "decision",
        id,
        AuditOutcome::Ok,
        json!({"proposal":request.proposal_id,"operation":operation,"approved":request.approve}),
    )
    .await?;
    save(state, &data).await?;
    if !request.approve {
        return Ok(json!({"state":ProposalState::Rejected}));
    }
    drop(guard);
    let session = Session::open(state, id, owner.clone(), data.settings).await?;
    let target = session.target(&args);
    let output = if target.is_ok_and(|t| t.operation == operation && t.path == path) {
        args.insert("confirm".into(), json!(operation));
        session.dispatch("change", &args).await
    } else {
        Output {
            status: Some(403),
            is_error: true,
            text: "the change is no longer permitted".into(),
        }
    };
    let verify = if path.starts_with("/api/server/tuning/") {
        "/api/server/tuning"
    } else {
        "/api/server/overview"
    };
    let recheck = if let Some(op) = operations()
        .find(|op| op.method == "GET" && op.path == verify && session.permitted(&op.id).is_some())
    {
        let answer = session
            .dispatch(
                "read",
                &Map::from_iter([("operation".into(), json!(op.id))]),
            )
            .await;
        Some(json!({"status":answer.status,"output":answer.text}))
    } else {
        None
    };
    session.close().await?;
    let _guard = WRITE.lock().await;
    let mut data = load(state).await?;
    let proposal = data
        .history
        .iter_mut()
        .find(|r| &r.id == id)
        .and_then(|r| {
            r.run
                .proposals
                .iter_mut()
                .find(|p| p.id == request.proposal_id)
        })
        .ok_or_else(conflict)?;
    let result = outcome(&output);
    proposal.state = result;
    proposal.result = Some(json!({"status":output.status,"output":output.text}));
    proposal.recheck = recheck;
    save(state, &data).await?;
    audit(state,&owner,"result",id,if result==ProposalState::Applied {AuditOutcome::Ok} else {AuditOutcome::Failed},
        json!({"operation":operation,"proposal":request.proposal_id,"result":result,"status":output.status})).await?;
    Ok(json!({"state":result}))
}

fn due(s: &Settings) -> bool {
    let last = match &s.autorun.last_run_at {
        Some(at) => match OffsetDateTime::parse(at, &Rfc3339) {
            Ok(t) => Some(t.unix_timestamp() * 1000),
            Err(_) => return false,
        },
        None => None,
    };
    s.autorun_due(last, OffsetDateTime::now_utc().unix_timestamp() * 1000)
}

pub(crate) fn schedule(base: &AppState, mut shutdown: tokio::sync::watch::Receiver<bool>) {
    let state = base.with_entry_point(EntryPoint::Xwhm);
    tokio::spawn(async move {
        loop {
            tokio::select! {
                _=shutdown.changed()=>break,
                _=tokio::time::sleep(std::time::Duration::from_secs(60))=>{}
            }
            if state.lifecycle_public_status().active {
                continue;
            }
            let Ok(data) = load(&state).await else {
                continue;
            };
            if data.review_due(OffsetDateTime::now_utc())
                && let Some(owner) = data.review_owner
            {
                let _ = review(&state, owner, true).await;
            }
            // start reloads the settings and checks that the original schedule remains due.
            if due(&data.settings)
                && let Some(owner) = data.settings.autorun.owner
            {
                let _ = start(
                    &state,
                    owner,
                    Start {
                        mode: Mode::Autorun,
                        task: String::new(),
                    },
                )
                .await;
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn review_schedule_needs_no_provider_and_sharing_requires_fresh_scoped_consent() {
        let time = OffsetDateTime::parse("2026-12-19T13:00:00Z", &Rfc3339).unwrap();
        let mut d = Data::default();
        d.settings.review.enabled = true;
        assert!(!d.review_due(time));
        d.review_owner = Some(Owner {
            principal_id: "hidden".into(),
            username: "hidden".into(),
            role: "root".into(),
        });
        assert!(d.review_due(time));
        d.reviews.push(Review {
            at: time.format(&Rfc3339).unwrap(),
            scheduled: true,
            report: Some(Report {
                journal: Some(Default::default()),
                ..Default::default()
            }),
        });
        assert!(!d.review_due(time));
        assert!(d.review_due(time + time::Duration::hours(1)));
        assert!(!d.view().to_string().contains("hidden"));
        assert!(d.shared_review(time).is_none());
        d.settings.review.share = true;
        assert!(d.settings.validate().is_err());
        d.settings.enabled = true;
        assert!(d.shared_review(time).is_none());
        d.settings.scopes.push("server:read".into());
        assert!(d.settings.validate().is_ok());
        let share = d.shared_review(time).unwrap();
        assert_eq!(share["ageSeconds"], 0);
        assert!(share.get("at").is_none());
        assert!(!share.to_string().contains("hidden"));
        assert!(d.shared_review(time + time::Duration::hours(1)).is_none());
        assert!(d.shared_review(time - time::Duration::seconds(1)).is_none());
        d.reviews[0].report = None;
        assert!(d.shared_review(time).is_none());
        d.settings.review.every_hours = 0;
        assert!(d.settings.validate().is_err());
    }
    #[test]
    fn public_view_excludes_sealed_key_and_schedule_owner() {
        let mut d = Data::default();
        d.settings.key_sealed = Some("fixture".into());
        d.settings.autorun.owner = Some(Owner {
            principal_id: "fixture".into(),
            username: "fixture".into(),
            role: "root".into(),
        });
        let view = d.view();
        assert_eq!(view["settings"]["enabled"], false);
        assert!(view["settings"].get("keySealed").is_none());
        assert!(view["settings"]["autorun"].get("owner").is_none());
        assert_eq!(view["keyConfigured"], true);
        assert!(!view.to_string().contains("fixture"));
        assert!(!view["scopes"].as_array().unwrap().is_empty());
        assert_eq!(view["allowList"].as_array().unwrap().len(), 1);
        let ar = xpanel_core::translator(xpanel_core::Locale::Ar);
        let summary = view["allowList"][0]["summary"].as_str().unwrap();
        assert!(ar.translation(summary).is_some());
        assert_eq!(view["allowList"].as_array().unwrap().len(), 1);
    }
    #[test]
    fn provider_receives_measurements_without_private_text_or_permissions() {
        let input = json!({"name":"example.invalid","cpu":2,"privateKey":"opaque","clients":[{"id":123}],"status":"active"});
        assert_eq!(facts(&input), json!({"cpu":2,"status":"active"}));
        assert!(operations().all(|op| !op.path.contains('{') && !gate::forbidden(op.path)));
        assert!(
            operations().all(|op| !automatic(op) || op.path == "/api/server/search-index/rebuild")
        );
    }
    #[test]
    fn tuning_keeps_review_fields_and_excludes_the_actor_and_advisory_rows() {
        let v = tuning_facts(
            &json!({"plan":{"revision":"current","goals":{"siteCount":3},"items":[
            {"id":"php.mode","managed":true,"state":"change","recommended":"dynamic"},
            {"id":"kernel.swap","managed":false,"state":"advisory"}
        ]},"lastRun":{"actor":"hidden","revision":"previous"}}),
        );
        assert_eq!(v["plan"]["revision"], "current");
        assert_eq!(v["plan"]["items"].as_array().unwrap().len(), 1);
        assert_eq!(v["plan"]["items"][0]["id"], "php.mode");
        assert_eq!(v["lastRunRevision"], "previous");
        assert!(!v.to_string().contains("hidden"));
    }
    #[test]
    fn inconclusive_decisions_never_report_success() {
        for status in [None, Some(202), Some(503), Some(408)] {
            assert_eq!(
                outcome(&Output {
                    status,
                    is_error: false,
                    text: String::new()
                }),
                ProposalState::Unknown
            );
        }
        assert_eq!(
            outcome(&Output {
                status: Some(200),
                is_error: true,
                text: String::new()
            }),
            ProposalState::Unknown
        );
    }
}
