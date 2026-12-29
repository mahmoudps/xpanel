//! Sign-in through an OpenID Connect provider, and the link between such an identity and a user.
//!
//! Authorization code flow with PKCE, state and nonce. A flow lives in memory for ten minutes
//! under a random value only the browser that started it holds, in a cookie. The agent makes the
//! two requests to the provider. The ID token comes straight from the token endpoint over a
//! verified TLS connection, which OpenID Connect Core 1.0 section 3.1.3.7 accepts in place of a
//! signature check; every claim is still checked here.
//!
//! An identity signs in only after its user linked it from a signed-in session, confirming the
//! current password, and the provider itself named the identity.

use std::collections::{BTreeMap, HashMap};
use std::sync::Mutex;

use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use url::Url;
use xpanel_core::{AuditOutcome, EntryPoint, ErrorCode};
use xpanel_db::NewAuditEntry;
use xpanel_db::client::Db;
use xpanel_db::repos::identity_factors::{
    ExternalIdentityFilter, find_external_identity, link_external_identity,
    list_external_identities, touch_external_identity, unlink_external_identity,
};
use xpanel_db::repos::principals::get_principal;
use xpanel_db::repos::sessions::{SessionRecord, list_sessions_for_principal};
use xpanel_state::monitoring_alerts::https_target;
use xpanel_state::validate::panel_config_revision;
use xpanel_state::{ExternalAuthFile, ExternalAuthProvider};

use crate::AppState;
use crate::auth::{
    check_login_lockout, check_panel_second_factor, client_ip_or_loopback, confirm_own_password,
    finish_panel_sign_in, panel_second_factor_enrolled, query_map, random_token_b64url,
};
use crate::routes::{ApiError, CallerContext, json_response, reject_unknown_keys};
use crate::session::{format_ms_iso, now_ms, parse_cookies, sha256_hex};

const FLOW_TTL_MS: i64 = 10 * 60_000;
const DISCOVERY_TTL_MS: i64 = 10 * 60_000;
const MAX_FLOWS: usize = 512;
const CLOCK_SKEW_SEC: i64 = 60;
const MAX_TOKEN_AGE_SEC: i64 = 10 * 60;

#[derive(Debug, Clone, PartialEq, Eq)]
struct Discovery {
    authorization_endpoint: String,
    token_endpoint: String,
    secret_in_body: bool,
    names_issuer_in_response: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Identity {
    subject: String,
    label: Option<String>,
}

#[derive(Debug, Clone)]
enum Purpose {
    SignIn,
    Link {
        principal_id: String,
        username: String,
        session_id: String,
    },
}

#[derive(Debug, Clone)]
struct Flow {
    entry_point: EntryPoint,
    purpose: Purpose,
    provider: ExternalAuthProvider,
    discovery: Discovery,
    redirect_uri: String,
    state: String,
    nonce: String,
    verifier: String,
    identity: Option<Identity>,
    expires_at_ms: i64,
}

/// The flows in progress by the hash of their browser's cookie, and the providers' endpoints.
#[derive(Debug, Default)]
pub struct Flows {
    open: Mutex<HashMap<String, Flow>>,
    discovered: Mutex<HashMap<String, (i64, Discovery)>>,
}

impl Flows {
    fn insert(&self, key: String, flow: Flow) {
        let mut open = self.open.lock().unwrap_or_else(|e| e.into_inner());
        open.retain(|_, f| f.expires_at_ms > now_ms());
        // A full table drops its oldest flow: one client cannot close external sign-in to others.
        if open.len() >= MAX_FLOWS
            && let Some(oldest) = open
                .iter()
                .min_by_key(|(_, f)| f.expires_at_ms)
                .map(|(k, _)| k.clone())
        {
            open.remove(&oldest);
        }
        open.insert(key, flow);
    }

    fn take(&self, key: &str) -> Option<Flow> {
        let mut open = self.open.lock().unwrap_or_else(|e| e.into_inner());
        open.remove(key).filter(|f| f.expires_at_ms > now_ms())
    }

    /// The identity the provider confirmed for this browser on this panel, if its flow got there.
    fn verified(&self, key: &str, entry_point: EntryPoint) -> Option<(Flow, Identity)> {
        let open = self.open.lock().unwrap_or_else(|e| e.into_inner());
        let flow = open
            .get(key)
            .filter(|f| f.expires_at_ms > now_ms() && f.entry_point == entry_point)?;
        Some((flow.clone(), flow.identity.clone()?))
    }
}

fn unavailable(message: &str) -> ApiError {
    ApiError::unchanged(ErrorCode::ServiceUnavailable, message)
}

fn expired() -> ApiError {
    ApiError::unchanged(
        ErrorCode::Unauthenticated,
        "external sign-in session not found or expired",
    )
}

async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> xpanel_core::Result<T> + Send + 'static,
) -> Result<T, ApiError> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|_| unavailable("external identity lookup failed"))?
        .map_err(ApiError::from_xpanel)
}

fn offered_on(provider: &ExternalAuthProvider, entry_point: EntryPoint) -> bool {
    match entry_point {
        EntryPoint::Xpanel => provider.entry_points.xpanel,
        EntryPoint::Xwhm => provider.entry_points.xwhm,
        EntryPoint::Xmail => false,
    }
}

/// The saved providers people may use on this panel.
async fn providers(state: &AppState) -> Result<Vec<ExternalAuthProvider>, ApiError> {
    let Some(entry_point) = state.entry_point() else {
        return Ok(Vec::new());
    };
    let store = state.store.clone();
    let mut saved = blocking(move || store.get_external_auth()).await?.providers;
    saved.retain(|p| offered_on(p, entry_point));
    Ok(saved)
}

/// The id and name of each provider, for the sign-in page and the user's own security page.
pub(crate) async fn public_providers(state: &AppState) -> Vec<Value> {
    providers(state)
        .await
        .unwrap_or_default()
        .iter()
        .map(|p| json!({ "id": p.id, "label": p.label }))
        .collect()
}

async fn provider(state: &AppState, id: &str) -> Result<ExternalAuthProvider, ApiError> {
    providers(state)
        .await?
        .into_iter()
        .find(|p| p.id == id)
        .ok_or_else(|| ApiError::unchanged(ErrorCode::NotFound, "external provider not found"))
}

fn cookie_name(secure: bool) -> &'static str {
    if secure {
        "__Host-xpanel_external"
    } else {
        "xpanel_external"
    }
}

fn flow_cookie(state: &AppState, headers: &HeaderMap, value: &str) -> String {
    let secure = state.use_secure_cookies(headers, false, false);
    // Lax, because the provider sends the browser back from another site.
    format!(
        "{}={value}; HttpOnly; SameSite=Lax; Path=/; Max-Age={}{}",
        cookie_name(secure),
        FLOW_TTL_MS / 1000,
        if secure { "; Secure" } else { "" }
    )
}

fn flow_key(state: &AppState, headers: &HeaderMap) -> Option<String> {
    let secure = state.use_secure_cookies(headers, false, false);
    parse_cookies(headers.get(header::COOKIE).and_then(|v| v.to_str().ok()))
        .get(cookie_name(secure))
        .filter(|v| !v.is_empty())
        .map(|v| sha256_hex(v))
}

/// One request to the provider through the agent: the status and body it answered.
async fn ask_provider(
    state: &AppState,
    url: &str,
    form: Option<String>,
    authorization: Option<String>,
) -> Result<Value, ApiError> {
    let reply = state
        .agent
        .call_json(
            Method::POST,
            "/host/identity-provider/request",
            None,
            Some(json!({ "url": url, "form": form, "authorization": authorization })),
        )
        .await
        .map_err(|_| unavailable("the identity provider could not be reached"))?;
    if reply["status"] != json!(200) {
        return Err(unavailable(
            "the identity provider did not answer as expected",
        ));
    }
    reply["text"]
        .as_str()
        .and_then(|t| serde_json::from_str::<Value>(t).ok())
        .filter(Value::is_object)
        .ok_or_else(|| unavailable("the identity provider did not answer as expected"))
}

fn parse_discovery(issuer: &str, doc: &Value) -> Option<Discovery> {
    let lists = |key: &str, wanted: &str| match doc.get(key) {
        None => None,
        Some(v) => Some(v.as_array()?.iter().any(|x| x == wanted)),
    };
    let endpoint = |key: &str| {
        let url = doc.get(key)?.as_str()?;
        https_target(url).map(|_| url.to_owned())
    };
    if doc.get("issuer")?.as_str()? != issuer
        || lists("response_types_supported", "code") == Some(false)
    {
        return None;
    }
    let key = "token_endpoint_auth_methods_supported";
    let secret_in_body = match lists(key, "client_secret_basic") {
        None | Some(true) => false,
        Some(false) => lists(key, "client_secret_post").filter(|offered| *offered)?,
    };
    Some(Discovery {
        authorization_endpoint: endpoint("authorization_endpoint")?,
        token_endpoint: endpoint("token_endpoint")?,
        secret_in_body,
        names_issuer_in_response: doc
            .get("authorization_response_iss_parameter_supported")
            .and_then(Value::as_bool)
            .unwrap_or(false),
    })
}

async fn discover(state: &AppState, issuer: &str) -> Result<Discovery, ApiError> {
    let flows = &state.auth_cache.external_flows;
    let cached = flows
        .discovered
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(issuer)
        .filter(|(at, _)| now_ms() - at < DISCOVERY_TTL_MS)
        .map(|(_, d)| d.clone());
    if let Some(found) = cached {
        return Ok(found);
    }
    let url = format!(
        "{}/.well-known/openid-configuration",
        issuer.trim_end_matches('/')
    );
    let doc = ask_provider(state, &url, None, None).await?;
    let found = parse_discovery(issuer, &doc)
        .ok_or_else(|| unavailable("the identity provider does not support this sign-in"))?;
    let mut discovered = flows.discovered.lock().unwrap_or_else(|e| e.into_inner());
    discovered.retain(|_, (at, _)| now_ms() - *at < DISCOVERY_TTL_MS);
    discovered.insert(issuer.to_owned(), (now_ms(), found.clone()));
    Ok(found)
}

/// Reads the description of every issuer a settings change adds, so a provider that cannot sign
/// anyone in is never saved.
pub(crate) async fn check_new_issuers(state: &AppState, body: &Value) -> Result<(), ApiError> {
    let store = state.store.clone();
    let saved = blocking(move || store.get_external_auth()).await?.providers;
    for provider in body["providers"].as_array().into_iter().flatten().take(32) {
        let Some(issuer) = provider["issuer"].as_str() else {
            continue;
        };
        if https_target(issuer).is_some() && !saved.iter().any(|p| p.issuer == issuer) {
            discover(state, issuer).await?;
        }
    }
    Ok(())
}

/// The provider settings without their secrets, and who linked which identity.
pub(crate) fn settings_view(
    auth: &ExternalAuthFile,
    db: Option<&Db>,
    redirects: Value,
) -> xpanel_core::Result<Value> {
    let mut identities = Vec::new();
    if let Some(db) = db {
        for linked in list_external_identities(db, &ExternalIdentityFilter::All)? {
            let user = get_principal(db, &linked.principal_id)?;
            identities.push(json!({
                "id": linked.id,
                "principal": user.map(|p| p.username),
                "providerId": linked.provider_id,
                "label": linked.label.unwrap_or(linked.subject),
                "lastUsedAt": linked.last_used_at,
            }));
        }
    }
    let providers: Vec<Value> = auth
        .providers
        .iter()
        .map(|p| {
            json!({
                "id": p.id,
                "label": p.label,
                "issuer": p.issuer,
                "clientId": p.client_id,
                "entryPoints": p.entry_points,
            })
        })
        .collect();
    let raw = serde_json::to_value(auth).unwrap_or(Value::Null);
    Ok(json!({
        "state": if auth.providers.is_empty() { "default" } else { "saved" },
        "revision": panel_config_revision("external-auth", &raw),
        "providers": providers,
        "redirectUris": redirects,
        "identities": identities,
    }))
}

/// Opens a flow and returns the provider's address to visit and the cookie that binds the flow.
async fn begin(
    state: &AppState,
    headers: &HeaderMap,
    provider_id: &str,
    purpose: Purpose,
) -> Result<(String, String), ApiError> {
    let entry_point = state
        .entry_point()
        .ok_or_else(|| ApiError::unchanged(ErrorCode::NotFound, "external provider not found"))?;
    let provider = provider(state, provider_id).await?;
    let discovery = discover(state, &provider.issuer).await?;
    let origin = state
        .public_origin()
        .ok_or_else(|| unavailable("panel publicOrigin is not configured"))?;
    let flow = Flow {
        entry_point,
        purpose,
        redirect_uri: format!("{origin}/api/auth/oidc/callback"),
        state: random_token_b64url(24),
        nonce: random_token_b64url(24),
        verifier: random_token_b64url(32),
        identity: None,
        expires_at_ms: now_ms() + FLOW_TTL_MS,
        provider,
        discovery,
    };
    let mut url = Url::parse(&flow.discovery.authorization_endpoint)
        .map_err(|_| unavailable("the identity provider does not support this sign-in"))?;
    url.query_pairs_mut()
        .append_pair("response_type", "code")
        .append_pair("client_id", &flow.provider.client_id)
        .append_pair("redirect_uri", &flow.redirect_uri)
        .append_pair("scope", "openid email profile")
        .append_pair("state", &flow.state)
        .append_pair("nonce", &flow.nonce)
        .append_pair(
            "code_challenge",
            &URL_SAFE_NO_PAD.encode(Sha256::digest(flow.verifier.as_bytes())),
        )
        .append_pair("code_challenge_method", "S256");
    let binding = random_token_b64url(32);
    let cookie = flow_cookie(state, headers, &binding);
    state
        .auth_cache
        .external_flows
        .insert(sha256_hex(&binding), flow);
    Ok((url.to_string(), cookie))
}

fn see_other(location: &str, cookie: Option<&str>) -> Response {
    let mut response = (
        StatusCode::SEE_OTHER,
        [
            (header::LOCATION, location.to_owned()),
            (header::CACHE_CONTROL, "no-store".to_owned()),
        ],
    )
        .into_response();
    if let Some(value) = cookie.and_then(|c| HeaderValue::from_str(c).ok()) {
        response.headers_mut().insert(header::SET_COOKIE, value);
    }
    response
}

/// `GET /api/auth/oidc/start?provider=<id>`: sends the browser to the provider.
pub(crate) async fn start_sign_in(
    state: &AppState,
    headers: &HeaderMap,
    query: &str,
) -> Result<Response, ApiError> {
    let ip = client_ip_or_loopback(state, headers);
    if !state.auth_cache.allow_context_request(&ip).await {
        return Ok(see_other("/login?external=failed", None));
    }
    let id = query_map(query).remove("provider").unwrap_or_default();
    Ok(match begin(state, headers, &id, Purpose::SignIn).await {
        Ok((url, cookie)) => see_other(&url, Some(&cookie)),
        // A browser navigation ends on a page, not on an error document.
        Err(_) => see_other("/login?external=failed", None),
    })
}

async fn own_session(
    state: &AppState,
    headers: &HeaderMap,
    method: &Method,
) -> Result<CallerContext, ApiError> {
    let caller = state
        .authenticate(headers, method, "/api/auth/external-identities")
        .await?;
    if caller.impersonator.is_some()
        || caller.team.is_some()
        || caller.is_mailbox
        || caller.session_id.is_none()
    {
        return Err(ApiError::unchanged(
            ErrorCode::Forbidden,
            "principal owner session required",
        ));
    }
    Ok(caller)
}

/// `POST /api/auth/external-identities/start`: exactly `providerId` and `currentPassword`.
pub(crate) async fn start_link(
    state: &AppState,
    headers: &HeaderMap,
    body: &Map<String, Value>,
) -> Result<Response, ApiError> {
    let caller = own_session(state, headers, &Method::POST).await?;
    reject_unknown_keys(body, &["providerId", "currentPassword"], "an identity link")?;
    let provider_id = body.get("providerId").and_then(Value::as_str);
    let provider_id = provider_id
        .ok_or_else(|| ApiError::unchanged(ErrorCode::Validation, "providerId is required"))?;
    let password = body.get("currentPassword").and_then(Value::as_str);
    confirm_own_password(state, &caller, password, "external_identity_link").await?;
    let purpose = Purpose::Link {
        principal_id: caller.principal_id().to_owned(),
        username: caller.username().to_owned(),
        session_id: caller.session_id.clone().unwrap_or_default(),
    };
    let (url, cookie) = begin(state, headers, provider_id, purpose).await?;
    let mut response = json_response(json!({ "authorizationUrl": url }));
    if let Ok(value) = HeaderValue::from_str(&cookie) {
        response.headers_mut().insert(header::SET_COOKIE, value);
    }
    Ok(response)
}

/// Checks every claim of an ID token the provider's token endpoint returned.
fn verified_identity(
    token: &str,
    issuer: &str,
    client_id: &str,
    nonce: &str,
    now_sec: i64,
) -> Option<Identity> {
    let part = |raw: &str| {
        let bytes = URL_SAFE_NO_PAD.decode(raw).ok()?;
        serde_json::from_slice::<Map<String, Value>>(&bytes).ok()
    };
    let mut parts = token.split('.');
    let (head, claims) = (part(parts.next()?)?, part(parts.next()?)?);
    if parts.next()?.is_empty() || parts.next().is_some() {
        return None;
    }
    if head.get("alg")?.as_str()?.eq_ignore_ascii_case("none") {
        return None;
    }
    let text = |key: &str| claims.get(key).and_then(Value::as_str);
    let audience: Vec<&str> = match claims.get("aud")? {
        Value::String(one) => vec![one],
        Value::Array(many) => many.iter().map(Value::as_str).collect::<Option<_>>()?,
        _ => return None,
    };
    let authorized = match claims.get("azp") {
        None => audience.len() == 1,
        Some(azp) => azp == client_id,
    };
    let issued = claims.get("iat")?.as_i64()?;
    let subject = text("sub").filter(|s| !s.is_empty() && s.len() <= 255 && s.is_ascii())?;
    let valid = text("iss") == Some(issuer)
        && audience.contains(&client_id)
        && authorized
        && text("nonce") == Some(nonce)
        && claims.get("exp")?.as_i64()? > now_sec - CLOCK_SKEW_SEC
        && issued <= now_sec + CLOCK_SKEW_SEC
        && issued >= now_sec - MAX_TOKEN_AGE_SEC;
    valid.then(|| Identity {
        subject: subject.to_owned(),
        label: ["email", "preferred_username", "name"]
            .into_iter()
            .find_map(text)
            .map(|l| l.chars().filter(|c| !c.is_control()).take(120).collect())
            .filter(|l: &String| !l.trim().is_empty()),
    })
}

/// The form and `Authorization` header that trade a code for tokens.
fn token_request(flow: &Flow, code: &str) -> (String, Option<String>) {
    let (id, secret) = (&flow.provider.client_id, &flow.provider.client_secret);
    let mut form = url::form_urlencoded::Serializer::new(String::new());
    form.append_pair("grant_type", "authorization_code")
        .append_pair("code", code)
        .append_pair("redirect_uri", &flow.redirect_uri)
        .append_pair("code_verifier", &flow.verifier);
    if flow.discovery.secret_in_body {
        form.append_pair("client_id", id)
            .append_pair("client_secret", secret);
        return (form.finish(), None);
    }
    let encode =
        |v: &str| -> String { url::form_urlencoded::byte_serialize(v.as_bytes()).collect() };
    let pair = STANDARD.encode(format!("{}:{}", encode(id), encode(secret)));
    (form.finish(), Some(format!("Basic {pair}")))
}

/// Trades the code for the ID token and checks it.
async fn exchange(state: &AppState, flow: &Flow, code: &str) -> Result<Identity, ApiError> {
    let (form, authorization) = token_request(flow, code);
    let url = &flow.discovery.token_endpoint;
    let reply = ask_provider(state, url, Some(form), authorization).await?;
    reply["id_token"]
        .as_str()
        .and_then(|token| {
            verified_identity(
                token,
                &flow.provider.issuer,
                &flow.provider.client_id,
                &flow.nonce,
                now_ms() / 1000,
            )
        })
        .ok_or_else(|| unavailable("the identity provider did not answer as expected"))
}

/// Saves the identity for the user who started the link, while that session is still open.
async fn complete_link(
    state: &AppState,
    headers: &HeaderMap,
    flow: &Flow,
    identity: Identity,
) -> Result<(), ApiError> {
    let Purpose::Link {
        principal_id,
        username,
        session_id,
    } = flow.purpose.clone()
    else {
        return Err(expired());
    };
    provider(state, &flow.provider.id).await?;
    let db = state.require_db()?;
    let (provider_id, issuer) = (flow.provider.id.clone(), flow.provider.issuer.clone());
    let owner = principal_id.clone();
    blocking(move || {
        let open = list_sessions_for_principal(&db, &owner)?;
        let now = format_ms_iso(now_ms());
        let live = |s: &&SessionRecord| s.revoked_at.is_none() && s.expires_at > now;
        if !open.iter().filter(live).any(|s| s.id == session_id) {
            return Err(xpanel_core::XpanelError::new(
                ErrorCode::Unauthenticated,
                "external sign-in session not found or expired",
            ));
        }
        link_external_identity(
            &db,
            &owner,
            &provider_id,
            &issuer,
            &identity.subject,
            identity.label.as_deref(),
            None,
        )
    })
    .await?;
    audit(
        state,
        headers,
        "auth.external_identity_linked",
        &username,
        &principal_id,
        &flow.provider.id,
    )
    .await;
    Ok(())
}

async fn audit(
    state: &AppState,
    headers: &HeaderMap,
    action: &str,
    username: &str,
    principal_id: &str,
    provider_id: &str,
) {
    let _ = state
        .emit_audit(
            NewAuditEntry {
                actor: username.to_owned(),
                action: action.to_owned(),
                target: format!("principal:{username}"),
                detail: BTreeMap::from([("providerId".to_owned(), json!(provider_id))]),
                outcome: AuditOutcome::Ok,
                principal_id: Some(principal_id.to_owned()),
                ip: Some(client_ip_or_loopback(state, headers)),
            },
            None,
        )
        .await;
}

/// `GET /api/auth/oidc/callback`: the provider sends the browser back here, once per flow.
pub(crate) async fn callback(
    state: &AppState,
    headers: &HeaderMap,
    query: &str,
) -> Result<Response, ApiError> {
    let flows = &state.auth_cache.external_flows;
    let query = query_map(query);
    let key = flow_key(state, headers);
    let flow = key
        .as_deref()
        .and_then(|k| flows.take(k))
        .filter(|f| f.identity.is_none() && Some(f.entry_point) == state.entry_point());
    let (Some(key), Some(mut flow)) = (key, flow) else {
        return Ok(see_other("/login?external=failed", None));
    };
    let page = match (&flow.purpose, flow.entry_point) {
        (Purpose::SignIn, _) => "/login",
        (Purpose::Link { .. }, EntryPoint::Xwhm) => "/whm/preferences",
        (Purpose::Link { .. }, _) => "/security/account",
    };
    let issuer_agrees = match query.get("iss") {
        Some(iss) => *iss == flow.provider.issuer,
        None => !flow.discovery.names_issuer_in_response,
    };
    let code = query
        .get("code")
        .filter(|c| !c.is_empty() && c.len() <= 4096);
    let outcome = match code {
        Some(code) if query.get("state") == Some(&flow.state) && issuer_agrees => {
            match exchange(state, &flow, code).await {
                Ok(identity) if matches!(flow.purpose, Purpose::SignIn) => {
                    flow.identity = Some(identity);
                    flows.insert(key, flow);
                    Ok("verified")
                }
                Ok(identity) => complete_link(state, headers, &flow, identity)
                    .await
                    .map(|()| "linked"),
                Err(e) => Err(e),
            }
        }
        _ => Err(expired()),
    };
    Ok(see_other(
        &format!("{page}?external={}", outcome.unwrap_or("failed")),
        None,
    ))
}

/// The confirmed identity of this browser and the user it is linked to, if any.
async fn confirmed(
    state: &AppState,
    headers: &HeaderMap,
) -> Result<
    Option<(
        String,
        Flow,
        Identity,
        Option<xpanel_db::repos::principals::PrincipalRecord>,
    )>,
    ApiError,
> {
    let (Some(key), Some(entry_point)) = (flow_key(state, headers), state.entry_point()) else {
        return Ok(None);
    };
    let Some((flow, identity)) = state.auth_cache.external_flows.verified(&key, entry_point) else {
        return Ok(None);
    };
    // A provider removed or closed for this panel meanwhile signs nobody in.
    provider(state, &flow.provider.id).await?;
    let db = state.require_db()?;
    let (issuer, subject) = (flow.provider.issuer.clone(), identity.subject.clone());
    let linked = blocking(
        move || match find_external_identity(&db, &issuer, &subject)? {
            Some(linked) => get_principal(&db, &linked.principal_id),
            None => Ok(None),
        },
    )
    .await?;
    let principal = match linked {
        Some(p) if !p.disabled => state.admitted(p).await?,
        _ => None,
    };
    Ok(Some((key, flow, identity, principal)))
}

/// `GET /api/auth/oidc/pending`: what the sign-in page needs to finish an external sign-in.
pub(crate) async fn pending(state: &AppState, headers: &HeaderMap) -> Result<Response, ApiError> {
    let Some((_, flow, identity, principal)) = confirmed(state, headers).await? else {
        return Ok(json_response(json!({ "pending": false })));
    };
    let second_factor = principal
        .as_ref()
        .is_some_and(|p| panel_second_factor_enrolled(state, p));
    Ok(json_response(json!({
        "pending": true,
        "provider": flow.provider.label,
        "identity": identity.label,
        "username": principal.map(|p| p.username),
        "secondFactor": if second_factor { "enrolled" } else { "none" },
    })))
}

/// `POST /api/auth/login` with `external: true`: opens the linked user's session.
pub(crate) async fn redeem(
    state: &AppState,
    headers: &HeaderMap,
    body: &Map<String, Value>,
) -> Result<Response, ApiError> {
    reject_unknown_keys(
        body,
        &["external", "totpCode", "recoveryCode", "securityAnswers"],
        "an external sign-in",
    )?;
    if body.get("external") != Some(&json!(true)) {
        return Err(expired());
    }
    let (key, flow, identity, principal) = confirmed(state, headers).await?.ok_or_else(expired)?;
    let principal = principal.ok_or_else(|| {
        ApiError::unchanged(
            ErrorCode::Unauthenticated,
            "this identity is not linked to a user here; sign in with your password, then link it in your security settings",
        )
    })?;
    let login = principal.username.to_lowercase();
    let ip = client_ip_or_loopback(state, headers);
    check_login_lockout(state, &login, &ip).await?;
    if !panel_second_factor_enrolled(state, &principal) {
        crate::security_questions::check_sign_in(state, headers, &principal, &login, body).await?;
    }
    check_panel_second_factor(state, &principal, &login, &ip, body).await?;
    if state.auth_cache.external_flows.take(&key).is_none() {
        return Err(expired());
    }
    let db = state.require_db()?;
    blocking(move || {
        if let Some(linked) = find_external_identity(&db, &flow.provider.issuer, &identity.subject)?
        {
            touch_external_identity(&db, &linked.id, None)?;
        }
        Ok(())
    })
    .await?;
    finish_panel_sign_in(state, headers, &principal, &login).await
}

/// `GET /api/auth/external-identities`: the caller's linked identities and the providers to link.
pub(crate) async fn list_own(state: &AppState, headers: &HeaderMap) -> Result<Response, ApiError> {
    let caller = own_session(state, headers, &Method::GET).await?;
    let db = state.require_db()?;
    let principal_id = caller.principal_id().to_owned();
    let identities = blocking(move || {
        list_external_identities(&db, &ExternalIdentityFilter::Principal(principal_id))
    })
    .await?;
    Ok(json_response(json!({
        "identities": identities,
        "providers": public_providers(state).await,
    })))
}

/// `DELETE /api/auth/external-identities/{id}`.
pub(crate) async fn unlink_own(
    state: &AppState,
    headers: &HeaderMap,
    id: &str,
) -> Result<Response, ApiError> {
    let caller = own_session(state, headers, &Method::DELETE).await?;
    let db = state.require_db()?;
    let (id, principal_id) = (id.to_owned(), caller.principal_id().to_owned());
    let removed = blocking(move || unlink_external_identity(&db, &id, Some(&principal_id)))
        .await?
        .ok_or_else(|| ApiError::unchanged(ErrorCode::NotFound, "external identity not found"))?;
    audit(
        state,
        headers,
        "auth.external_identity_unlinked",
        caller.username(),
        caller.principal_id(),
        &removed.provider_id,
    )
    .await;
    Ok(json_response(json!({ "ok": true })))
}

#[cfg(test)]
mod tests {
    use super::*;

    const ISSUER: &str = "https://id.example";

    fn token(change: impl FnOnce(&mut Value)) -> String {
        let mut claims = json!({
            "iss": ISSUER, "aud": "panel", "sub": "person-1", "nonce": "n", "iat": 1_000,
            "exp": 1_300, "email": "person@example.test",
        });
        change(&mut claims);
        let part = |v: &Value| URL_SAFE_NO_PAD.encode(v.to_string());
        format!(
            "{}.{}.c2ln",
            part(&json!({ "alg": "RS256" })),
            part(&claims)
        )
    }

    fn check(token: &str) -> Option<Identity> {
        verified_identity(token, ISSUER, "panel", "n", 1_010)
    }

    #[test]
    fn an_id_token_passes_only_with_every_claim_right() {
        let found = check(&token(|_| {})).unwrap();
        assert_eq!(found.subject, "person-1");
        assert_eq!(found.label.as_deref(), Some("person@example.test"));
        assert!(
            check(&token(|c| {
                c["aud"] = json!(["panel"]);
            }))
            .is_some()
        );
        for (what, bad) in [
            (
                "issuer",
                token(|c| c["iss"] = json!("https://other.example")),
            ),
            ("audience", token(|c| c["aud"] = json!("someone-else"))),
            (
                "second audience",
                token(|c| c["aud"] = json!(["panel", "x"])),
            ),
            ("authorized party", token(|c| c["azp"] = json!("x"))),
            ("nonce", token(|c| c["nonce"] = json!("other"))),
            ("expiry", token(|c| c["exp"] = json!(900))),
            ("age", token(|c| c["iat"] = json!(1))),
            ("future", token(|c| c["iat"] = json!(2_000))),
            ("subject", token(|c| c["sub"] = json!(""))),
            ("parts", "a.b".to_owned()),
        ] {
            assert!(check(&bad).is_none(), "{what}");
        }
        let unsigned = format!(
            "{}.{}.x",
            URL_SAFE_NO_PAD.encode(r#"{"alg":"none"}"#),
            token(|_| {}).split('.').nth(1).unwrap()
        );
        assert!(check(&unsigned).is_none());
    }

    #[test]
    fn discovery_needs_the_same_issuer_and_https_endpoints() {
        let doc = json!({
            "issuer": ISSUER,
            "authorization_endpoint": "https://id.example/authorize",
            "token_endpoint": "https://id.example/token",
            "token_endpoint_auth_methods_supported": ["client_secret_post"],
        });
        assert!(parse_discovery(ISSUER, &doc).unwrap().secret_in_body);
        assert!(parse_discovery("https://other.example", &doc).is_none());
        for (key, value) in [
            ("token_endpoint", json!("http://id.example/token")),
            ("response_types_supported", json!(["id_token"])),
            (
                "token_endpoint_auth_methods_supported",
                json!(["private_key_jwt"]),
            ),
        ] {
            let mut bad = doc.clone();
            bad[key] = value;
            assert!(parse_discovery(ISSUER, &bad).is_none(), "{key}");
        }
    }
}
