//! The contract tests answer agent calls from a stub, and many calls have no test at all. A call
//! the real agent does not serve answers 404 or 405 on a server only, so each call the API makes
//! and each one the stub answers must match a route of the agent's router, method included.

mod route_table;

use route_table::{METHODS, crate_sources, routes, serves};

/// The calls the stub matches with `head.starts_with("METHOD /path ")`; a trailing `/` is a
/// prefix.
fn stubbed_calls() -> Vec<(&'static str, String)> {
    let src = include_str!("phase4b_contract_rbac.rs");
    let mut calls = Vec::new();
    for (i, call) in src.match_indices("head.starts_with(\"") {
        let line = src[i + call.len()..].split('"').next().unwrap_or("");
        let Some((method, path)) = line.split_once(' ') else {
            continue;
        };
        if let Some(method) = METHODS.into_iter().find(|m| *m == method) {
            calls.push((method, path.split([' ', '?']).next().unwrap().to_owned()));
        }
    }
    calls
}

/// The agent calls of the API's own code: a method, then the path as text or in a `format!`.
fn api_calls() -> Vec<(&'static str, String)> {
    let src = crate_sources("xpanel-api");
    let mut calls = Vec::new();
    for method in METHODS {
        let named = format!("Method::{method},");
        for (i, _) in src.match_indices(&named) {
            let rest = src[i + named.len()..].trim_start();
            let rest = rest.strip_prefix('&').unwrap_or(rest);
            let rest = rest.strip_prefix("format!(").unwrap_or(rest).trim_start();
            let Some(path) = rest.strip_prefix('"').and_then(|r| r.split('"').next()) else {
                continue;
            };
            // A value set directly behind a word is the query string.
            let path = path.split('?').next().unwrap();
            let end = path.rfind('{').filter(|at| !path[..*at].ends_with('/'));
            let path = &path[..end.unwrap_or(path.len())];
            // The panel's own routes read the same way.
            if path.starts_with('/') && !path.starts_with("/api/") {
                calls.push((method, path.to_owned()));
            }
        }
    }
    calls
}

fn unserved(calls: &[(&str, String)]) -> Vec<String> {
    let routes = routes("xpanel-agent");
    assert!(routes.len() > 300, "the agent router was not read");
    let refused =
        |(method, path): &&(&str, String)| !routes.iter().any(|r| serves(r, method, path));
    let refused = calls.iter().filter(refused);
    refused
        .map(|(method, path)| format!("{method} {path}"))
        .collect()
}

#[test]
fn the_agent_serves_every_call_the_stub_answers() {
    let calls = stubbed_calls();
    assert!(calls.len() > 100, "the stub was not read");
    assert_eq!(unserved(&calls), Vec::<String>::new());
}

#[test]
fn the_agent_serves_every_call_the_api_makes() {
    let calls = api_calls();
    assert!(calls.len() > 300, "the API's calls were not read");
    assert_eq!(unserved(&calls), Vec::<String>::new());
    let wrong = [
        ("GET", "/backups/runs".to_owned()),
        ("DELETE", "/state/apply".to_owned()),
    ];
    assert_eq!(unserved(&wrong).len(), 2);
}
