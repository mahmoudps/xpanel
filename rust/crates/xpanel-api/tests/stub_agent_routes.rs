//! The contract tests answer agent calls from a stub. A stub path the real agent does not serve
//! lets a wrong API call pass every test while the live agent answers 404, so each stubbed path
//! must match a route of the agent's router.

const AGENT_SOURCES: [&str; 6] = [
    include_str!("../../xpanel-agent/src/routes.rs"),
    include_str!("../../xpanel-agent/src/listener.rs"),
    include_str!("../../xpanel-agent/src/host_access.rs"),
    include_str!("../../xpanel-agent/src/host_daemons.rs"),
    include_str!("../../xpanel-agent/src/host_scheduler.rs"),
    include_str!("../../xpanel-agent/src/process_killer.rs"),
];
const STUB_SOURCE: &str = include_str!("phase4b_contract_rbac.rs");
const METHODS: [&str; 5] = ["GET ", "POST ", "PUT ", "DELETE ", "PATCH "];

fn agent_routes() -> Vec<String> {
    let mut routes = Vec::new();
    for src in AGENT_SOURCES {
        for (i, _) in src.match_indices(".route(") {
            let rest = src[i + ".route(".len()..].trim_start();
            if let Some(path) = rest.strip_prefix('"').and_then(|r| r.split('"').next()) {
                routes.push(path.to_owned());
            }
        }
    }
    routes
}

/// Paths the stub matches with `head.starts_with("METHOD /path ")`; a trailing `/` is a prefix.
fn stub_paths() -> Vec<String> {
    let mut paths = Vec::new();
    for (i, _) in STUB_SOURCE.match_indices("head.starts_with(\"") {
        let quoted = &STUB_SOURCE[i + "head.starts_with(\"".len()..];
        let Some(line) = quoted.split('"').next() else {
            continue;
        };
        if let Some(path) = METHODS.iter().find_map(|m| line.strip_prefix(m)) {
            let path = path.split([' ', '?']).next().unwrap_or(path);
            paths.push(path.to_owned());
        }
    }
    paths
}

fn served(route: &str, path: &str) -> bool {
    let prefix = path.ends_with('/');
    let wanted: Vec<&str> = path.trim_matches('/').split('/').collect();
    let pattern: Vec<&str> = route.trim_matches('/').split('/').collect();
    for (i, seg) in pattern.iter().enumerate() {
        if seg.starts_with("{*") {
            return true;
        }
        let Some(have) = wanted.get(i) else {
            return prefix;
        };
        if !(seg.starts_with('{') || seg == have) {
            return false;
        }
    }
    pattern.len() == wanted.len() || prefix && pattern.len() > wanted.len()
}

#[test]
fn every_stubbed_agent_path_is_a_route_of_the_real_agent() {
    let routes = agent_routes();
    assert!(routes.len() > 100, "the agent router was not read");
    let stubbed = stub_paths();
    assert!(stubbed.len() > 100, "the stub paths were not read");
    let missing: Vec<&String> = stubbed
        .iter()
        .filter(|p| !routes.iter().any(|r| served(r, p)))
        .collect();
    assert!(missing.is_empty(), "the agent serves none of {missing:?}");
    assert!(!routes.iter().any(|r| served(r, "/backups/runs")));
}
