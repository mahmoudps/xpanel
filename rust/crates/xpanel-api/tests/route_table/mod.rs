//! The routes a router declares, read from its source with their methods.

use std::fs;
use std::path::Path;

pub const METHODS: [&str; 5] = ["GET", "POST", "PUT", "DELETE", "PATCH"];

pub struct Route {
    pub methods: Vec<&'static str>,
    pub path: String,
}

/// Every source file under `dir`, in one text.
fn sources(dir: &Path) -> String {
    let mut out = String::new();
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            out.push_str(&sources(&path));
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push_str(&fs::read_to_string(&path).unwrap());
        }
    }
    out
}

pub fn crate_sources(name: &str) -> String {
    let crates = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    sources(&crates.join(name).join("src"))
}

/// The arguments of a call up to the parenthesis that closes it.
fn arguments(code: &str) -> &str {
    let mut depth = 1;
    for (i, c) in code.char_indices() {
        match c {
            '(' => depth += 1,
            ')' => depth -= 1,
            _ => {}
        }
        if depth == 0 {
            return &code[..i];
        }
    }
    code
}

/// The routes the code of `crate_name` declares.
pub fn routes(crate_name: &str) -> Vec<Route> {
    let src = crate_sources(crate_name);
    let mut routes = Vec::new();
    for (i, call) in src.match_indices(".route(") {
        let args = arguments(&src[i + call.len()..]).trim_start();
        let Some((path, handlers)) = args.strip_prefix('"').and_then(|r| r.split_once('"')) else {
            continue;
        };
        let called = |name: &str| {
            handlers.match_indices(&format!("{name}(")).any(|(at, _)| {
                !handlers[..at].ends_with(|c: char| c.is_ascii_alphanumeric() || c == '_')
            })
        };
        let handled = |m: &&str| {
            called(&m.to_ascii_lowercase())
                || called("any")
                || handlers.contains(&format!("MethodFilter::{m}"))
        };
        routes.push(Route {
            methods: METHODS.into_iter().filter(handled).collect(),
            path: path.to_owned(),
        });
    }
    routes
}

/// Whether `route` answers `path`: a name in braces, on either side, stands for any segment, and
/// a `path` ending in `/` or in `{rest}` for every longer one.
pub fn serves(route: &Route, method: &str, path: &str) -> bool {
    let path = path.strip_suffix("{rest}").unwrap_or(path);
    let prefix = path.ends_with('/');
    let wanted: Vec<&str> = path.trim_matches('/').split('/').collect();
    let pattern: Vec<&str> = route.path.trim_matches('/').split('/').collect();
    let any = |segment: &str| segment.starts_with('{');
    let same = |(a, b): (&&str, &&str)| any(a) || any(b) || a == b;
    let open = pattern.last().is_some_and(|last| last.starts_with("{*"));
    route.methods.contains(&method)
        && pattern.iter().zip(&wanted).all(same)
        && (pattern.len() == wanted.len()
            || prefix && pattern.len() > wanted.len()
            || open && pattern.len() < wanted.len())
}
