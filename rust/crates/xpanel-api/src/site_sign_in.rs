//! One-click sign-in to a WordPress of an account, with nothing written into the site.
//!
//! The panel gives a link on the site's own address, good for one minute and one use. nginx hands
//! that address to this program on every site that runs PHP. The page there takes the secret from
//! the part of the link no server sees, clears it from the address bar and sends it back. The agent
//! then has WordPress itself make a session for the person, and the browser gets its cookies.
//!
//! The links are held in memory only. A link works in the browser of the person who asked, while
//! that person is still signed in to the panel.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use axum::Json;
use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, HeaderValue, Method, header};
use axum::response::{Html, IntoResponse, Response};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use xpanel_core::{Account, AuditOutcome, EntryPoint, ErrorCode, Locale};
use xpanel_db::NewAuditEntry;
use xpanel_db::repos::sessions::list_sessions_for_principal;
use xpanel_os::web::{SITE_SIGN_IN_CSP, SITE_SIGN_IN_PATH, SITE_SIGN_IN_ROUTE};

use crate::AppState;
use crate::routes::{ApiError, CallerContext, reader_locale};

pub const ROUTE: &str = SITE_SIGN_IN_ROUTE;
const LIFE: Duration = Duration::from_secs(60);

#[derive(Debug, Clone, PartialEq, Eq)]
struct Grant {
    account: String,
    domain_id: String,
    path: String,
    login: String,
    /// The site's address the link was made for.
    host: String,
    https: bool,
    principal_id: String,
    session_id: String,
    actor: String,
    browser: Vec<u8>,
}

/// The links given and not used yet, by the digest of their secret.
#[derive(Default)]
pub struct SiteSignIns(Mutex<HashMap<[u8; 32], (Grant, Instant)>>);

impl SiteSignIns {
    /// A new secret; an earlier one of the same session stops working.
    fn issue(&self, grant: Grant, now: Instant) -> String {
        let secret = URL_SAFE_NO_PAD.encode(rand::random::<[u8; 32]>());
        let mut all = self.0.lock().unwrap_or_else(|p| p.into_inner());
        all.retain(|_, (g, at)| now < *at + LIFE && g.session_id != grant.session_id);
        all.insert(Sha256::digest(&secret).into(), (grant, now));
        secret
    }

    /// Takes the grant away, whether or not it fits: a link tried in the wrong place is used up.
    fn take(&self, secret: &str, host: &str, browser: &[u8], now: Instant) -> Option<Grant> {
        let mut all = self.0.lock().unwrap_or_else(|p| p.into_inner());
        let digest: [u8; 32] = Sha256::digest(secret).into();
        let (grant, at) = all.remove(&digest)?;
        (now < at + LIFE && grant.host.eq_ignore_ascii_case(host) && grant.browser == browser)
            .then_some(grant)
    }
}

fn browser(headers: &HeaderMap) -> &[u8] {
    headers
        .get(header::USER_AGENT)
        .map_or(&[], HeaderValue::as_bytes)
}

fn no_link() -> ApiError {
    ApiError::unchanged(
        ErrorCode::NotFound,
        "this sign-in link was used or is too old; open WordPress from the panel again",
    )
}

/// The scheme and host of an address WordPress gave.
fn address(url: &str) -> Option<(String, String)> {
    let url = url::Url::parse(url).ok()?;
    let plain = matches!(url.scheme(), "http" | "https") && url.port().is_none();
    let host = url.host_str().filter(|_| plain)?;
    Some((url.scheme().to_owned(), host.to_ascii_lowercase()))
}

fn entry(grant: &Grant, action: &str, ip: Option<String>) -> NewAuditEntry {
    NewAuditEntry {
        actor: grant.actor.clone(),
        action: action.to_owned(),
        target: format!("account:{}", grant.account),
        detail: [
            ("site".to_owned(), json!(grant.host)),
            ("path".to_owned(), json!(grant.path)),
            ("login".to_owned(), json!(grant.login)),
        ]
        .into(),
        outcome: AuditOutcome::Ok,
        principal_id: Some(grant.principal_id.clone()),
        ip,
    }
}

/// Gives a link that signs the asking person in to a WordPress of the account as `login`, or as its
/// first administrator. The intent is audited first; an unaudited link is never given.
pub(crate) async fn issue(
    state: &AppState,
    caller: &CallerContext,
    account: &Account,
    headers: &HeaderMap,
    domain_id: &str,
    path: &str,
    login: Option<&str>,
) -> Result<Value, ApiError> {
    let session_id = caller
        .session_id
        .clone()
        .filter(|_| caller.api_token_id.is_none())
        .ok_or_else(|| {
            ApiError::unchanged(
                ErrorCode::Forbidden,
                "only a person signed in to the panel can open WordPress this way",
            )
        })?;
    let found = state
        .forward_agent_json(
            Some(caller),
            Method::POST,
            &format!(
                "/accounts/{}/wordpress/{domain_id}/person",
                account.username
            ),
            Some(json!({ "path": path, "login": login })),
        )
        .await?;
    let (Some(login), Some((scheme, host))) = (
        found["login"].as_str(),
        found["to"].as_str().and_then(address),
    ) else {
        return Err(ApiError::unchanged(
            ErrorCode::PreconditionFailed,
            "WordPress did not say where its dashboard is",
        ));
    };
    let grant = Grant {
        account: account.username.clone(),
        domain_id: domain_id.to_owned(),
        path: path.to_owned(),
        login: login.to_owned(),
        host: host.clone(),
        https: scheme == "https",
        principal_id: caller.principal_id().to_owned(),
        session_id,
        actor: caller.username().to_owned(),
        browser: browser(headers).to_vec(),
    };
    state
        .emit_audit(entry(&grant, "wordpress.sign_in", caller.ip.clone()), None)
        .await
        .map_err(|_| {
            ApiError::unchanged(
                ErrorCode::PreconditionFailed,
                "the sign-on could not be audited; nothing was created",
            )
        })?;
    let secret = state.site_sign_ins.issue(grant, Instant::now());
    let language = reader_locale(headers).as_str();
    Ok(json!({ "url": format!("{scheme}://{host}{SITE_SIGN_IN_PATH}#{language}.{secret}") }))
}

/// `Set-Cookie` lines of a session WordPress made, or `None` when one of them could not be meant
/// for this site: the account's code chose their names and places.
fn cookies(session: &Value, host: &str) -> Option<Vec<HeaderValue>> {
    let domain = session["domain"]
        .as_str()?
        .trim_start_matches('.')
        .to_ascii_lowercase();
    if !domain.is_empty() && host != domain && !host.ends_with(&format!(".{domain}")) {
        return None;
    }
    let domain = if domain.is_empty() {
        String::new()
    } else {
        format!("; Domain={domain}")
    };
    let list = session["cookies"]
        .as_array()
        .filter(|l| (2..=8).contains(&l.len()))?;
    list.iter()
        .map(|cookie| {
            let text = |key: &str| cookie[key].as_str();
            let (name, value, path) = (text("name")?, text("value")?, text("path")?);
            let named = (1..=120).contains(&name.len())
                && name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b));
            let placed = path.starts_with('/')
                && path.len() <= 300
                && path.bytes().all(|b| b.is_ascii_graphic() && b != b';');
            if !named || !placed || value.is_empty() || value.len() > 2000 {
                return None;
            }
            // As PHP writes it: `|` and other signs are escaped.
            let value: String = url::form_urlencoded::byte_serialize(value.as_bytes()).collect();
            let secure = if cookie["secure"] == true {
                "; Secure"
            } else {
                ""
            };
            HeaderValue::from_str(&format!(
                "{name}={value}; Path={path}{domain}; HttpOnly; SameSite=Lax{secure}"
            ))
            .ok()
        })
        .collect()
}

/// Whether nginx sent the request from a site, on the listener of the accounts.
fn from_a_site(state: &AppState, headers: &HeaderMap) -> Result<(), ApiError> {
    crate::routes::require_entry_point(state, EntryPoint::Xpanel)?;
    if state.is_valid_ingress_secret(headers) {
        Ok(())
    } else {
        Err(no_link())
    }
}

/// The page of the link. It holds no secret and is the same for every site.
pub async fn show(State(state): State<AppState>, headers: HeaderMap) -> Result<Response, ApiError> {
    from_a_site(&state, &headers)?;
    let other = |l| {
        if l == Locale::Ar {
            Locale::En
        } else {
            Locale::Ar
        }
    };
    let first = reader_locale(&headers);
    let page = xpanel_os::pages::site_sign_in_page([first, other(first)]);
    let mut response = Html(page).into_response();
    let set = response.headers_mut();
    set.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(SITE_SIGN_IN_CSP),
    );
    set.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    set.insert(header::VARY, HeaderValue::from_static("Accept-Language"));
    Ok(response)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Shown {
    secret: String,
}

/// Takes the secret of a link and answers the session's cookies and the address of the dashboard.
pub async fn enter(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, ApiError> {
    from_a_site(&state, &headers)?;
    let shown: Shown = serde_json::from_slice(&body).map_err(|_| no_link())?;
    let host = headers
        .get(header::HOST)
        .and_then(|h| h.to_str().ok())
        .unwrap_or_default()
        .to_ascii_lowercase();
    let browser = browser(&headers);
    let grant = state
        .site_sign_ins
        .take(&shown.secret, &host, browser, Instant::now())
        .ok_or_else(no_link)?;
    let ip = state.extract_client_ip_with_meta(&headers, None);
    let made = session(&state, &grant, &headers, ip.as_deref()).await;
    let audit = match &made {
        Ok(_) => entry(&grant, "wordpress.signed_in", ip),
        Err(e) => {
            let mut failed = entry(&grant, "wordpress.sign_in_failed", ip);
            failed.outcome = AuditOutcome::Failed;
            failed
                .detail
                .insert("error".to_owned(), crate::audit_error(e));
            failed
        }
    };
    let _ = state.emit_audit(audit, None).await;
    made
}

async fn session(
    state: &AppState,
    grant: &Grant,
    headers: &HeaderMap,
    ip: Option<&str>,
) -> Result<Response, ApiError> {
    let db = state.db.clone().ok_or_else(no_link)?;
    let (principal, asked) = (grant.principal_id.clone(), grant.session_id.clone());
    let signed_in = tokio::task::spawn_blocking(move || {
        let now = xpanel_state::now_iso_utc();
        list_sessions_for_principal(&db, &principal).map(|all| {
            all.iter()
                .any(|s| s.id == asked && s.revoked_at.is_none() && s.expires_at > now)
        })
    })
    .await
    .map_err(|_| no_link())??;
    if !signed_in {
        return Err(no_link());
    }
    // A service in front of the server may speak plain HTTP to it while the browser uses HTTPS; the
    // dashboard's own address then says so.
    let https = headers
        .get("x-forwarded-proto")
        .is_some_and(|proto| proto == "https");
    let body = json!({
        "path": grant.path,
        "login": grant.login,
        "address": ip.unwrap_or("127.0.0.1"),
        "browser": String::from_utf8_lossy(&grant.browser),
        "secure": https || grant.https,
    });
    let path = format!(
        "/accounts/{}/wordpress/{}/session",
        grant.account, grant.domain_id
    );
    let made = state
        .agent
        .call_json(Method::POST, &path, Some(&grant.principal_id), Some(body))
        .await
        .map_err(ApiError::from_xpanel)?;
    let strange = || {
        ApiError::unchanged(
            ErrorCode::PreconditionFailed,
            "WordPress made a session for another address than this site",
        )
    };
    let to = made["to"].as_str().ok_or_else(strange)?;
    let (_, there) = address(to).ok_or_else(strange)?;
    if there != grant.host || made["login"] != grant.login.as_str() {
        return Err(strange());
    }
    let cookies = cookies(&made, &grant.host).ok_or_else(strange)?;
    let mut response = Json(json!({ "to": to })).into_response();
    for cookie in cookies {
        response.headers_mut().append(header::SET_COOKIE, cookie);
    }
    Ok(response)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn grant(session: &str) -> Grant {
        Grant {
            account: "alice".into(),
            domain_id: "d1".into(),
            path: String::new(),
            login: "owner".into(),
            host: "shop.example".into(),
            https: true,
            principal_id: "p1".into(),
            session_id: session.into(),
            actor: "alice".into(),
            browser: b"Browser/1".to_vec(),
        }
    }

    #[test]
    fn a_link_works_once_for_a_minute_in_the_browser_and_on_the_site_it_was_made_for() {
        let links = SiteSignIns::default();
        let now = Instant::now();
        let take = |secret: &str, host: &str, browser: &[u8], after: u64| {
            links
                .take(secret, host, browser, now + Duration::from_secs(after))
                .is_some()
        };
        let one = links.issue(grant("s1"), now);
        assert!(take(&one, "SHOP.example", b"Browser/1", 59));
        assert!(!take(&one, "shop.example", b"Browser/1", 59), "used");

        for (host, browser, after) in [
            ("other.example", &b"Browser/1"[..], 1),
            ("shop.example", b"Browser/2", 1),
            ("shop.example", b"Browser/1", 60),
        ] {
            let secret = links.issue(grant("s1"), now);
            assert!(!take(&secret, host, browser, after));
            assert!(!take(&secret, "shop.example", b"Browser/1", 1), "used up");
        }

        let (first, other) = (links.issue(grant("s1"), now), links.issue(grant("s2"), now));
        let again = links.issue(grant("s1"), now);
        assert!(!take(&first, "shop.example", b"Browser/1", 1), "replaced");
        assert!(take(&other, "shop.example", b"Browser/1", 1));
        assert!(take(&again, "shop.example", b"Browser/1", 1));
    }

    #[test]
    fn a_session_reaches_only_the_site_it_was_made_for() {
        let made = |domain: &str, name: &str, path: &str| {
            json!({ "domain": domain, "cookies": [
                { "name": name, "value": "owner|179|a b", "path": path, "secure": true },
                { "name": "wordpress_logged_in_x", "value": "v", "path": "/", "secure": false },
            ] })
        };
        let good = cookies(&made("", "wordpress_sec_x", "/wp-admin"), "shop.example").unwrap();
        assert_eq!(
            good[0],
            "wordpress_sec_x=owner%7C179%7Ca+b; Path=/wp-admin; HttpOnly; SameSite=Lax; Secure"
        );
        assert_eq!(
            good[1],
            "wordpress_logged_in_x=v; Path=/; HttpOnly; SameSite=Lax"
        );
        let good = cookies(&made(".Shop.example", "x", "/"), "www.shop.example").unwrap();
        assert!(good[0].to_str().unwrap().contains("; Domain=shop.example;"));
        for bad in [
            made("other.example", "x", "/"),
            made("p.example", "x", "/"),
            made("", "x=1; y", "/"),
            made("", "x", "/; Domain=example"),
            made("", "x", "wp-admin"),
            json!({ "domain": "", "cookies": [] }),
        ] {
            assert!(cookies(&bad, "shop.example").is_none(), "{bad}");
        }
    }

    #[test]
    fn only_a_plain_web_address_is_a_dashboard() {
        assert_eq!(
            address("https://Shop.example/wp-admin/"),
            Some(("https".into(), "shop.example".into()))
        );
        for bad in [
            "javascript:alert(1)",
            "https://shop.example:8443/",
            "/wp-admin/",
            "ftp://a/",
        ] {
            assert_eq!(address(bad), None, "{bad}");
        }
    }
}
