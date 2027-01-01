use super::*;
use regex::Regex;
use xpanel_cli::commands::XUAPI_COMMANDS;
use xpanel_cli::functions::{XUAPI_FUNCTIONS, XWHMAPI_FUNCTIONS};

const ROUTE_SOURCES: [(&str, &str); 4] = [
    (
        "xpanel.rs",
        include_str!("../../xpanel-api/src/routes/xpanel.rs"),
    ),
    (
        "xwhm.rs",
        include_str!("../../xpanel-api/src/routes/xwhm.rs"),
    ),
    (
        "xmail.rs",
        include_str!("../../xpanel-api/src/routes/xmail.rs"),
    ),
    (
        "hooks.rs",
        include_str!("../../xpanel-api/src/routes/hooks.rs"),
    ),
];

/// `(file, METHOD, path)` of every `.route(path, method(handler)...)` the API router declares.
fn router_routes() -> Vec<(&'static str, String, String)> {
    let start = Regex::new(r#"\.route\(\s*"([^"]+)"\s*,"#).unwrap();
    let verb = Regex::new(r"(?:^|[.:\s])(get|post|put|patch|delete)\(").unwrap();
    let mut out = Vec::new();
    for (file, source) in ROUTE_SOURCES {
        for m in start.captures_iter(source) {
            let body_start = m.get(0).unwrap().end();
            let mut depth = 1;
            let mut end = body_start;
            for (i, c) in source[body_start..].char_indices() {
                depth += match c {
                    '(' => 1,
                    ')' => -1,
                    _ => 0,
                };
                if depth == 0 {
                    end = body_start + i;
                    break;
                }
            }
            for v in verb.captures_iter(&source[body_start..end]) {
                out.push((file, v[1].to_ascii_uppercase(), m[1].to_owned()));
            }
        }
    }
    out
}

fn pattern(path: &str) -> Regex {
    let mut re = String::from("^");
    let mut rest = path;
    while let Some(open) = rest.find('{') {
        re.push_str(&regex::escape(&rest[..open]));
        let close = rest[open..].find('}').unwrap();
        re.push_str(if rest[open + 1..].starts_with('*') {
            ".+"
        } else {
            "[^/]+"
        });
        rest = &rest[open + close + 1..];
    }
    re.push_str(&regex::escape(rest));
    re.push('$');
    Regex::new(&re).unwrap()
}

fn concrete(path: &str) -> String {
    fill(path, &[])
}

/// Routes outside the contract: mailbox credentials and interactive security, `/api/auth/*`
/// refuses bearer credentials, the public hooks (health, branding, webhooks, DDNS, handoffs,
/// shares) authenticate with their own secrets or none, and `/api/mcp` is the MCP endpoint
/// that serves this contract. Assistant management requires an interactive root session.
/// A sign-in to WordPress is a link bound to the browser session that asked for it.
/// Account retention accepts direct root sessions and the local root CLI only, and an in-place
/// run's account state only the local root CLI its engine runs.
fn excluded(file: &str, path: &str) -> bool {
    file == "hooks.rs"
        || (file == "xmail.rs" && !authz::mailbox_token_route(path))
        || path.starts_with("/api/auth/")
        || path == "/api/mcp"
        || matches!(
            path,
            "/api/account/wordpress/{site}/sign-in"
                | "/api/server/account-trash"
                | "/api/server/inplace/runs/{id}/accounts"
                | "/api/server/inplace/runs/{id}/accounts/{user}"
                | "/api/server/assistant"
                | "/api/server/assistant/{action}"
                | "/api/server/ops-assistant"
                | "/api/server/ops-assistant/{command}"
        )
}

#[test]
fn account_trash_is_absent_from_every_token_surface() {
    for surface in Surface::ALL {
        assert!(
            operations(surface)
                .iter()
                .all(|op| op.path != "/api/server/account-trash")
        );
    }
}

#[test]
fn the_server_backup_workspace_is_only_on_the_server_surface() {
    let on = |surface| {
        operations(surface)
            .iter()
            .any(|op| op.path.starts_with("/api/backups/workspace"))
    };
    assert!(on(Surface::Server));
    assert!(!on(Surface::Account));
    assert!(!on(Surface::Mailbox));
}

#[test]
fn every_token_route_of_the_router_is_in_the_contract() {
    let catalog: Vec<_> = XUAPI_FUNCTIONS
        .iter()
        .chain(XWHMAPI_FUNCTIONS)
        .chain(XMAIL_FUNCTIONS)
        .collect();
    let routes = router_routes();
    assert!(
        routes.len() > 900,
        "the route parser found only {}",
        routes.len()
    );
    let missing: Vec<String> = routes
        .iter()
        .filter(|(file, _, path)| !excluded(file, path))
        .filter(|(_, method, path)| {
            let re = pattern(path);
            !catalog
                .iter()
                .any(|f| f.method.as_str() == method && re.is_match(&concrete(f.path)))
        })
        .map(|(file, method, path)| format!("{method} {path} ({file})"))
        .collect();
    assert!(
        missing.is_empty(),
        "add these routes to xpanel-cli/src/functions.rs:\n{}",
        missing.join("\n")
    );
    let patterns: Vec<(String, Regex)> = routes
        .iter()
        .map(|(_, m, p)| (m.clone(), pattern(p)))
        .collect();
    let commands = XWHMAPI_COMMANDS.iter().chain(XUAPI_COMMANDS);
    let phantom: Vec<String> = catalog
        .iter()
        .map(|f| (f.method.as_str(), f.path))
        .chain(commands.map(|c| (c.method.as_str(), c.path)))
        .filter(|(method, path)| {
            !patterns
                .iter()
                .any(|(m, re)| m == method && re.is_match(&concrete(path)))
        })
        .map(|(method, path)| format!("{method} {path}"))
        .collect();
    assert!(
        phantom.is_empty(),
        "functions and commands no route serves: {phantom:?}"
    );
}

/// A message that sends its reader to the command line names a command that is there.
#[test]
fn every_command_a_message_names_exists() {
    let named = Regex::new(r"xwhmapi ([a-z-]+) ([a-z_-]+)").unwrap();
    // The sources of the programs whose messages people read; the command line's own hold examples.
    let mut folders: Vec<std::path::PathBuf> = ["agent", "api", "core", "lifecycle", "os"]
        .map(|name| format!("{}/../xpanel-{name}/src", env!("CARGO_MANIFEST_DIR")).into())
        .into();
    let mut seen = BTreeSet::new();
    while let Some(folder) = folders.pop() {
        for entry in std::fs::read_dir(folder).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                folders.push(path);
                continue;
            }
            let text = std::fs::read_to_string(&path).unwrap_or_default();
            for words in named.captures_iter(&text) {
                let (noun, verb) = (words[1].to_owned(), words[2].to_owned());
                // The first two speak of the program, the others are lines of the completion's test.
                if !["is", "acts", "acc", "x"].contains(&noun.as_str()) {
                    seen.insert((noun, verb));
                }
            }
        }
    }
    let there = |noun: &str, verb: &str| {
        let command = XWHMAPI_COMMANDS
            .iter()
            .any(|c| (c.noun, c.verb) == (noun, verb));
        let function = XWHMAPI_FUNCTIONS
            .iter()
            .any(|f| (f.module, f.fn_name) == (noun, verb));
        command || function
    };
    assert!(seen.contains(&("mailbox".to_owned(), "set-password".to_owned())));
    let missing: Vec<_> = seen
        .iter()
        .filter(|(noun, verb)| !there(noun, verb))
        .collect();
    assert!(missing.is_empty(), "no such command: {missing:?}");
}

#[test]
fn every_operation_has_a_policy_and_a_role_on_its_surface() {
    for surface in Surface::ALL {
        let unresolved: Vec<String> = operations(surface)
            .iter()
            .filter(|op| op.roles.is_empty() || (op.needs_no_scope() && op.path != "/api/access"))
            .map(|op| format!("{} {} {}", op.id, op.method, op.path))
            .collect();
        assert!(
            unresolved.is_empty(),
            "{} operations without a route policy on {}:\n{}",
            unresolved.len(),
            surface.as_str(),
            unresolved.join("\n")
        );
        let mut ids = BTreeSet::new();
        for op in operations(surface) {
            assert!(ids.insert(&op.id), "duplicate id {}", op.id);
        }
    }
}

#[test]
fn effects_follow_the_method_and_the_verb() {
    let ops = operations(Surface::Server);
    assert!(
        ops.iter()
            .filter(|o| o.method == "GET")
            .all(|o| o.effect == Effect::Read)
    );
    assert!(
        ops.iter()
            .filter(|o| o.method == "DELETE")
            .all(|o| o.effect == Effect::Destructive)
    );
    let suspend = ops
        .iter()
        .find(|o| o.path == "/api/accounts/{id}/suspend" && o.method == "POST")
        .expect("account suspend");
    assert_eq!(suspend.effect, Effect::Destructive);
    assert!(!suspend.idempotent);
}

#[test]
fn a_token_reaches_only_what_its_role_and_scopes_allow() {
    let all = ["*".to_owned()];
    let root = Access {
        role: Role::Root,
        scopes: &all,
        reseller_acl: None,
        account_limited: false,
        domain_limited: false,
        team_roles: &[],
    };
    let server = operations(Surface::Server);
    assert_eq!(
        server.iter().filter(|o| o.permits(&root)).count(),
        server.len()
    );

    let reseller = Access {
        role: Role::Reseller,
        reseller_acl: Some(&[]),
        ..root
    };
    let reseller_ops = server.iter().filter(|o| o.permits(&reseller)).count();
    assert!(reseller_ops < server.len());
    assert!(
        server
            .iter()
            .filter(|o| o.root_only)
            .all(|o| !o.permits(&reseller))
    );

    let user = Access {
        role: Role::User,
        reseller_acl: None,
        ..root
    };
    assert!(server.iter().all(|o| !o.permits(&user)));
    let account = operations(Surface::Account);
    assert!(account.iter().all(|o| o.permits(&user)));
    assert!(account.iter().all(|o| !o.permits(&root)));

    let read_only = ["domains:read".to_owned()];
    let narrowed = Access {
        scopes: &read_only,
        ..user
    };
    let reachable: Vec<_> = account.iter().filter(|o| o.permits(&narrowed)).collect();
    assert!(!reachable.is_empty());
    assert!(
        reachable
            .iter()
            .all(|o| o.needs_no_scope() || (o.scope == "domains:read" && o.effect == Effect::Read))
    );

    let limited = Access {
        account_limited: true,
        ..root
    };
    assert!(
        server
            .iter()
            .filter(|o| o.permits(&limited))
            .all(|o| o.needs_no_scope() || o.path.starts_with("/api/accounts/{"))
    );
}

#[test]
fn a_token_may_ask_only_for_scopes_of_its_role() {
    assert!(scope_fits_resources("*", &role_resources(Role::User)));
    assert!(scope_fits_resources(
        "domains:read",
        &role_resources(Role::User)
    ));
    assert!(!scope_fits_resources(
        "server:write",
        &role_resources(Role::User)
    ));
    assert!(scope_fits_resources(
        "server:write",
        &role_resources(Role::Root)
    ));
    assert!(!scope_fits_resources(
        "domains:admin",
        &role_resources(Role::Root)
    ));
    assert!(!scope_fits_resources(
        "nonsense",
        &role_resources(Role::Root)
    ));
}

fn published(surface: Surface) -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../../packages/sdk/openapi")
        .join(format!("{}.json", surface.as_str()))
}

#[test]
fn a_change_names_the_fields_the_interface_sends() {
    let op = |path: &str, method: &str| {
        operations(Surface::Server)
            .iter()
            .find(|o| o.path == path && o.method == method)
            .unwrap()
    };
    let waf = op("/api/server/sec/waf", "PUT").body();
    assert_eq!(
        waf["properties"]["policy"]["properties"]["modsecurity"]["type"],
        "boolean"
    );
    assert_eq!(
        waf["x-xpanel-always-sent"],
        serde_json::json!(["expectedRevision", "policy"])
    );
    // The path parameter keeps its own name in the contract.
    let hook = op("/api/plans/{id}", "PATCH").body();
    assert!(
        hook["properties"]
            .as_object()
            .is_some_and(|p| !p.is_empty())
    );
    let described = Surface::ALL
        .iter()
        .flat_map(|s| operations(*s))
        .filter(|o| o.body()["properties"].is_object())
        .count();
    assert!(described >= 440, "{described}");
}

/// The SDK is generated from these files; `XPANEL_WRITE_OPENAPI=1` rewrites them.
#[test]
fn the_published_openapi_documents_are_current() {
    for surface in Surface::ALL {
        let doc = openapi::document(surface);
        let text = serde_json::to_string_pretty(&doc).unwrap() + "\n";
        let path = published(surface);
        if std::env::var_os("XPANEL_WRITE_OPENAPI").is_some() {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, &text).unwrap();
        }
        let on_disk = std::fs::read_to_string(&path).unwrap_or_default();
        assert!(
            on_disk == text,
            "{} is stale: run XPANEL_WRITE_OPENAPI=1 cargo nextest run -p xpanel-contract",
            path.display()
        );
        let ops = doc["paths"]
            .as_object()
            .unwrap()
            .values()
            .map(|p| p.as_object().unwrap().len())
            .sum::<usize>();
        assert_eq!(ops, operations(surface).len());
    }
}

#[test]
fn team_mailbox_and_domain_access_are_narrowed_before_discovery() {
    let scopes = ["*".to_owned()];
    let member = Access {
        role: Role::Team,
        scopes: &scopes,
        reseller_acl: None,
        account_limited: false,
        domain_limited: false,
        team_roles: &[TeamRole::Database],
    };
    let allowed = |path, access: &Access<'_>| {
        operations(Surface::Account)
            .iter()
            .any(|o| o.path == path && o.permits(access))
    };
    assert!(allowed("/api/databases", &member));
    assert!(!allowed("/api/domains", &member));
    assert!(!allowed("/api/account/team", &member));
    assert!(issuer_resources(Role::Team, member.team_roles).contains(&"databases"));
    assert!(!issuer_resources(Role::Team, member.team_roles).contains(&"domains"));

    let domain = Access {
        role: Role::User,
        domain_limited: true,
        ..member
    };
    assert!(allowed("/api/domains/{id}/site-settings", &domain));
    assert!(!allowed("/api/domains", &domain));
    assert!(!allowed("/api/account/domains/proxy-rules", &domain));
    assert!(!allowed("/api/databases", &domain));

    let mailbox = Access {
        role: Role::Mailbox,
        ..member
    };
    assert!(
        operations(Surface::Account)
            .iter()
            .all(|op| !op.permits(&mailbox))
    );
    assert!(
        operations(Surface::Server)
            .iter()
            .all(|op| !op.permits(&mailbox))
    );
    assert!(
        operations(Surface::Mailbox)
            .iter()
            .all(|op| op.permits(&mailbox)
                && (op.path == "/api/access" || authz::mailbox_token_route(op.path)))
    );
    let message = find(Surface::Mailbox, "webmail.inbox_read_get").unwrap();
    assert_eq!(message.features, ["webmail-message-read"]);
    for surface in Surface::ALL {
        let own = find(surface, "access.get").expect("access is on every token listener");
        assert_eq!(own.path, "/api/access");
        assert!(own.needs_no_scope());
    }
}

#[test]
fn a_request_path_reaches_its_operation_and_the_most_specific_one() {
    let op = crate::route(Surface::Server, "GET", "/api/access?x=1").expect("access is published");
    assert_eq!(op.path, "/api/access");
    for op in operations(Surface::Server)
        .iter()
        .filter(|op| !op.path.contains("{*"))
    {
        let filled = op
            .path
            .split('/')
            .map(|s| if s.starts_with('{') { "x1" } else { s })
            .collect::<Vec<_>>()
            .join("/");
        let reached = crate::route(Surface::Server, op.method, &filled)
            .expect("every path reaches an operation");
        assert!(
            reached.path_params.len() <= op.path_params.len(),
            "{} reached {}",
            op.path,
            reached.path
        );
    }
    assert!(crate::route(Surface::Server, "GET", "/api/not-a-route").is_none());
}

#[test]
fn replies_describe_the_operations_the_interface_reads() {
    let described = Surface::ALL
        .iter()
        .flat_map(|s| operations(*s))
        .filter(|op| op.reply().as_object().is_some_and(|o| !o.is_empty()))
        .count();
    assert!(
        described > 500,
        "only {described} operations describe their reply"
    );
}
