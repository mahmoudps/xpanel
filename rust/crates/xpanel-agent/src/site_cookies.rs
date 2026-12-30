//! The cookies a site sets on its start page and how each is guarded, asked of the site itself. Only
//! names and flags are read: the value of a cookie may be somebody's sign-in.

use std::collections::BTreeMap;
use std::sync::Arc;

use axum::Router;
use serde_json::{Value, json};
use xpanel_core::{ErrorCode, Result};

use crate::executor::LinuxHostExecutor;
use crate::host_call::{self as call, HostCall, refused};
use crate::routes::AgentAppState;

const COOKIES: usize = 50;

pub(crate) fn routes() -> Router<Arc<AgentAppState>> {
    Router::new().route("/host/security-tools/site-cookies", call::get(view))
}

async fn view(op: HostCall) -> Result<Value> {
    let site = op.query.get("site").map_or("", String::as_str);
    if !op
        .state
        .store
        .list_domains(None)?
        .iter()
        .any(|d| d.name == site)
    {
        return Err(refused(
            ErrorCode::NotFound,
            "domain_unknown",
            "this domain is not hosted on this server",
        ));
    }
    let output = ["-D", "-", "-o", "/dev/null"];
    let (argv, _) = crate::transfer_source::pinned_request(site, "127.0.0.1", &output);
    let executor = LinuxHostExecutor::with_limits(20_000, 300_000);
    let answer = executor.run_command(&argv).await.ok().filter(|o| o.ok);
    Ok(match answer {
        Some(o) => json!({ "site": site, "state": "read", "cookies": cookies(&o.stdout) }),
        None => json!({ "site": site, "state": "unavailable", "cookies": [] }),
    })
}

/// The cookies in the headers of every answer; the last word on a name counts.
fn cookies(headers: &str) -> Vec<Value> {
    let mut found = BTreeMap::new();
    for line in headers.lines() {
        let Some((header, rest)) = line.split_once(':') else {
            continue;
        };
        if !header.eq_ignore_ascii_case("set-cookie") {
            continue;
        }
        let mut parts = rest.split(';').map(str::trim);
        let name = parts.next().and_then(|pair| pair.split_once('='));
        let Some(name) = name.map(|(name, _)| name.trim()).filter(|n| !n.is_empty()) else {
            continue;
        };
        let flags: Vec<String> = parts.map(str::to_ascii_lowercase).collect();
        let has = |flag: &str| flags.iter().any(|f| f == flag);
        let same_site = flags.iter().find_map(|f| f.strip_prefix("samesite="));
        if found.len() < COOKIES || found.contains_key(name) {
            found.insert(
                name.to_owned(),
                json!({
                    "name": name.chars().take(80).collect::<String>(),
                    "httpOnly": has("httponly"), "secure": has("secure"),
                    "sameSite": same_site.filter(|s| ["lax", "strict", "none"].contains(s)),
                }),
            );
        }
    }
    found.into_values().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_names_and_flags_are_read() {
        let headers = "HTTP/1.1 301 Moved\r\nSet-Cookie: cart=private\r\n\r\nHTTP/2 200\r\n\
            set-cookie: PHPSESSID=private; path=/; Secure; HttpOnly; SameSite=Lax\r\n\
            set-cookie: cart=private; secure\r\nset-cookie: broken\r\nx-other: a=b\r\n\r\n";
        let found = cookies(headers);
        assert_eq!(
            json!(found),
            json!([
                { "name": "PHPSESSID", "httpOnly": true, "secure": true, "sameSite": "lax" },
                { "name": "cart", "httpOnly": false, "secure": true, "sameSite": null },
            ])
        );
        assert!(!json!(found).to_string().contains("private"));
    }
}
