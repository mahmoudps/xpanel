//! The xPanel API contract: every function an API token may call, computed from one source.
//!
//! The function catalog (`xpanel_cli::functions`, the table `xuapi` and `xwhmapi` read) names
//! each function's method and path; the route policy (`xpanel_core::authz::policy_for_request`)
//! that the API enforces on every token request names its scope, reseller ACL, root-only flag
//! and feature gates. This crate joins the two, so the OpenAPI document, the SDK and the MCP
//! tools describe exactly what the server enforces. A test fails when the router serves a token
//! route the catalog does not name.

pub mod openapi;
pub mod reply;

use std::collections::BTreeSet;
use std::sync::OnceLock;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use xpanel_cli::commands::XWHMAPI_COMMANDS;
use xpanel_cli::functions::{CliApiCommand, CliApiFunction, XMAIL_FUNCTIONS, functions_for};
use xpanel_core::authz::{self, RoutePolicy};
use xpanel_core::{EntryPoint, TeamRole};

/// The listener an operation is served on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Surface {
    /// xPanel, port 2083: one hosting account.
    Account,
    /// xWHM, port 2087: the server, for root and resellers.
    Server,
    /// xMail, port 2096: one mailbox.
    Mailbox,
}

impl Surface {
    pub const ALL: [Self; 3] = [Self::Account, Self::Server, Self::Mailbox];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Account => "account",
            Self::Server => "server",
            Self::Mailbox => "mailbox",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|s| s.as_str() == raw)
    }

    pub const fn entry_point(self) -> EntryPoint {
        match self {
            Self::Account => EntryPoint::Xpanel,
            Self::Server => EntryPoint::Xwhm,
            Self::Mailbox => EntryPoint::Xmail,
        }
    }

    pub const fn port(self) -> u16 {
        self.entry_point().meta().port
    }

    fn functions(self) -> &'static [CliApiFunction] {
        match self {
            Self::Account => functions_for(CliApiCommand::Xuapi),
            Self::Server => functions_for(CliApiCommand::Xwhmapi),
            Self::Mailbox => XMAIL_FUNCTIONS,
        }
    }

    pub const fn for_role(role: Role) -> Self {
        match role {
            Role::Root | Role::Reseller => Self::Server,
            Role::User | Role::Team => Self::Account,
            Role::Mailbox => Self::Mailbox,
        }
    }
}

/// The principal kind a token inherits from the person who issued it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    Root,
    Reseller,
    /// An account owner.
    User,
    Team,
    Mailbox,
}

impl Role {
    pub const ALL: [Self; 5] = [
        Self::Root,
        Self::Reseller,
        Self::User,
        Self::Team,
        Self::Mailbox,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Root => "root",
            Self::Reseller => "reseller",
            Self::User => "user",
            Self::Team => "team",
            Self::Mailbox => "mailbox",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|r| r.as_str() == raw)
    }
}

/// What a call does to the server's state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Effect {
    Read,
    Write,
    /// Removes, replaces or stops something; callers confirm it explicitly.
    Destructive,
}

/// One API function as the server enforces it.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Operation {
    /// `module.fn`, unique within a surface.
    pub id: String,
    pub surface: Surface,
    pub module: &'static str,
    #[serde(rename = "fn")]
    pub fn_name: &'static str,
    pub method: &'static str,
    pub path: &'static str,
    pub path_params: Vec<&'static str>,
    pub summary: String,
    /// The token scope the route policy requires, `resource:read` or `resource:write`.
    pub scope: String,
    pub reseller_acl: Option<&'static str>,
    pub root_only: bool,
    /// Plan feature (tool) ids the account must have; any one of them admits the call.
    pub features: Vec<String>,
    pub roles: Vec<Role>,
    pub effect: Effect,
    pub idempotent: bool,
}

/// What one caller may reach: the role it inherits and how its token narrows it.
#[derive(Debug, Clone, Copy)]
pub struct Access<'a> {
    pub role: Role,
    pub scopes: &'a [String],
    /// The reseller's ACL names; `None` for other roles.
    pub reseller_acl: Option<&'a [String]>,
    /// The token reaches only `/api/accounts/{account}/...` routes of its named accounts.
    pub account_limited: bool,
    pub domain_limited: bool,
    pub team_roles: &'a [TeamRole],
}

/// `GET /api/access`: who the caller is and how far its credential reaches.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AccessView {
    pub role: Role,
    pub username: String,
    pub surface: Surface,
    /// `token`, `session` or `shell` (the server's own command line).
    pub via: String,
    #[serde(default)]
    pub token_id: Option<String>,
    pub scopes: Vec<String>,
    /// Account ids a token is limited to; empty means the role's whole reach.
    #[serde(default)]
    pub accounts: Vec<String>,
    #[serde(default)]
    pub domains: Vec<String>,
    #[serde(default)]
    pub team_roles: Vec<TeamRole>,
    /// A reseller's ACL names.
    #[serde(default)]
    pub reseller_acl: Option<Vec<String>>,
}

impl AccessView {
    pub fn access(&self) -> Access<'_> {
        Access {
            role: self.role,
            scopes: &self.scopes,
            reseller_acl: self.reseller_acl.as_deref(),
            account_limited: !self.accounts.is_empty(),
            domain_limited: !self.domains.is_empty(),
            team_roles: &self.team_roles,
        }
    }

    /// The operations this caller may call, in catalog order.
    pub fn operations(&self) -> impl Iterator<Item = &'static Operation> + '_ {
        let access = self.access();
        operations(self.surface)
            .iter()
            .filter(move |op| op.permits(&access))
    }
}

impl Operation {
    /// Whether the caller may call this operation. The server decides each call again; this
    /// lists what is worth offering, never more than the server allows.
    pub fn permits(&self, access: &Access<'_>) -> bool {
        self.roles.contains(&access.role)
            && (self.needs_no_scope() || authz::has_api_scope(access.scopes, &self.scope))
            && match (access.role, self.reseller_acl, access.reseller_acl) {
                (Role::Reseller, Some(acl), Some(held)) => held.iter().any(|h| h == acl),
                (Role::Reseller, Some(_), None) => false,
                _ => true,
            }
            && (access.role != Role::Team
                || authz::team_route_allowed(access.team_roles, self.path, self.method))
            && (self.needs_no_scope()
                || if access.domain_limited {
                    authz::token_domain_target(self.path, self.method).is_some()
                } else {
                    !access.account_limited || self.is_account_route()
                })
    }

    /// A token's own route, such as `/api/access`: every token of the role may call it.
    pub fn needs_no_scope(&self) -> bool {
        self.scope.is_empty()
    }

    /// A route under one named account: `/api/accounts/{account}/...`.
    pub fn is_account_route(&self) -> bool {
        self.path
            .strip_prefix("/api/accounts/{")
            .is_some_and(|rest| rest.contains('}'))
    }

    /// JSON Schema of the request body: the fields the interface sends to this operation, and under
    /// `x-xpanel-always-sent` those it never leaves out. A plain object when the interface does not
    /// call it with a typed body.
    pub fn body(&self) -> Value {
        static BODIES: OnceLock<Map<String, Value>> = OnceLock::new();
        let bodies = BODIES.get_or_init(|| {
            serde_json::from_str(include_str!("request_bodies.json"))
                .expect("the embedded request bodies are valid JSON")
        });
        match bodies.get(&self.interface_key()) {
            Some(known) => json!({
                "type": "object",
                "properties": known["properties"],
                "x-xpanel-always-sent": known["always"],
            }),
            None => json!({ "type": "object" }),
        }
    }

    /// JSON Schema of the reply: the fields of the type the interface declares for it, and under
    /// `required` those any caller relies on. The reply may carry more fields. An empty schema
    /// when the interface does not read this operation with a typed reply.
    pub fn reply(&self) -> Value {
        let key = self.interface_key();
        reply::declared_on(self.surface)
            .find(|(method, path, _)| key.split_once(' ') == Some((*method, *path)))
            .map_or_else(|| json!({}), |(_, _, reply)| reply.clone())
    }

    /// `METHOD /path` with every parameter as `{param}`: the key of the interface's tables.
    fn interface_key(&self) -> String {
        let path: String = self
            .path
            .split('{')
            .enumerate()
            .map(|(i, part)| match part.split_once('}') {
                Some((_, rest)) if i > 0 => format!("{{param}}{rest}"),
                _ => part.to_owned(),
            })
            .collect();
        format!("{} {path}", self.method)
    }

    /// Whether a request path, without its query, names this operation: `{name}` takes one
    /// segment, `{*name}` the rest.
    fn serves(&self, path: &str) -> bool {
        let mut actual = path.trim_start_matches('/').split('/');
        for expected in self.path.trim_start_matches('/').split('/') {
            if expected.starts_with("{*") {
                return actual.next().is_some_and(|s| !s.is_empty());
            }
            match actual.next() {
                Some(s) if expected.starts_with('{') => {
                    if s.is_empty() {
                        return false;
                    }
                }
                Some(s) if s == expected => {}
                _ => return false,
            }
        }
        actual.next().is_none()
    }

    /// The scope resource, `domains` of `domains:write`.
    pub fn resource(&self) -> &str {
        self.scope.split(':').next().unwrap_or_default()
    }
}

/// Catalog functions an API token can never call: `/api/auth/*` refuses bearer credentials,
/// and the API shell runs only inside a signed-in session.
fn token_callable(f: &CliApiFunction) -> bool {
    !f.path.starts_with("/api/auth/") && !f.path.ends_with("/developer/call")
}

fn path_params(path: &str) -> Vec<&str> {
    path.split('{')
        .skip(1)
        .filter_map(|p| {
            p.split_once('}')
                .map(|(name, _)| name.trim_start_matches('*'))
        })
        .collect()
}

/// Values a listener's route patterns accept, tried for each path parameter in turn.
const SAMPLE_VALUES: [&str; 10] = [
    "00000000-0000-4000-8000-000000000000",
    "acct",
    "example.com",
    "0123456789abcdef0123456789abcdef",
    "1",
    "ddns_AAAAAAAAAAAAAAAAAAAAAA",
    "0123456789ABCDEF0123456789ABCDEF01234567",
    "access.log.gz",
    "https",
    "autoconfig.xml",
];

/// The path with its parameters replaced, in order, by `values`.
fn fill(path: &str, values: &[&str]) -> String {
    let mut out = String::with_capacity(path.len() + 32);
    let mut rest = path;
    let mut index = 0;
    while let Some(open) = rest.find('{') {
        out.push_str(&rest[..open]);
        let Some(close) = rest[open..].find('}') else {
            break;
        };
        out.push_str(values.get(index).copied().unwrap_or("x"));
        index += 1;
        rest = &rest[open + close + 1..];
    }
    out.push_str(rest);
    out
}

/// The route policy of a catalog path, read with sample parameter values the listener admits.
fn policy_of(surface: Surface, f: &CliApiFunction) -> Option<RoutePolicy> {
    let method = f.method.as_str();
    let params = path_params(f.path);
    let count = params.len() as u32;
    let total = SAMPLE_VALUES.len().pow(count);
    (0..total).find_map(|mut n| {
        let values: Vec<&str> = params
            .iter()
            .map(|name| {
                // A numeric message UID selects its own feature before the generic xMail policy.
                let v = if *name == "uid" {
                    "1"
                } else {
                    SAMPLE_VALUES[n % SAMPLE_VALUES.len()]
                };
                n /= SAMPLE_VALUES.len();
                v
            })
            .collect();
        let concrete = fill(f.path, &values);
        if authz::entry_point_allows_api_route(surface.entry_point(), &concrete, method) {
            authz::policy_for_request(&concrete, method).ok()
        } else {
            None
        }
    })
}

const DESTRUCTIVE_WORDS: &[&str] = &[
    "delete",
    "remove",
    "terminate",
    "revoke",
    "purge",
    "wipe",
    "destroy",
    "drop",
    "kill",
    "reset",
    "restore",
    "rollback",
    "suspend",
    "uninstall",
    "disable",
    "reboot",
    "shutdown",
    "restart",
    "stop",
    "flush",
    "clear",
    "prune",
    "truncate",
    "overwrite",
    "replace",
    "cancel",
    "block",
    "detach",
    "unlink",
    "expire",
    "cleanup",
    "rotate",
];

fn effect_of(f: &CliApiFunction) -> Effect {
    match f.method.as_str() {
        "GET" => Effect::Read,
        "DELETE" => Effect::Destructive,
        _ => {
            let words = f
                .fn_name
                .split('_')
                .chain(f.path.split(['/', '-', '{', '}']));
            if words
                .map(str::to_ascii_lowercase)
                .any(|w| DESTRUCTIVE_WORDS.contains(&w.as_str()))
            {
                Effect::Destructive
            } else {
                Effect::Write
            }
        }
    }
}

fn summary_of(f: &CliApiFunction) -> String {
    // A route several commands share, one for each of its actions, is named by none of them.
    let mut commands = XWHMAPI_COMMANDS
        .iter()
        .filter(|c| c.method == f.method && c.path == f.path);
    if let (Some(cmd), None) = (commands.next(), commands.next()) {
        return cmd.summary.to_owned();
    }
    let words = f.fn_name.replace('_', " ");
    let mut text = format!("{}: {words}", f.module.replace(['-', '_'], " "));
    if let Some(first) = text.get_mut(..1) {
        first.make_ascii_uppercase();
    }
    text
}

fn build(surface: Surface) -> Vec<Operation> {
    surface
        .functions()
        .iter()
        .filter(|f| token_callable(f))
        // A route with no declared policy refuses every token; it is not part of the contract. A
        // token's own routes (`/api/access`) need no scope and have no policy.
        .filter_map(|f| {
            let method = f.method.as_str();
            if authz::is_token_self_route(f.path, method) {
                return authz::entry_point_allows_api_route(surface.entry_point(), f.path, method)
                    .then(|| {
                        let open = RoutePolicy {
                            resource: String::new(),
                            scope_access: None,
                            acl: None,
                            root_only: false,
                            tool_ids: Vec::new(),
                        };
                        (f, open)
                    });
            }
            Some((f, policy_of(surface, f)?))
        })
        .map(|(f, policy)| {
            let roles = match surface {
                Surface::Account
                    if authz::team_route_allowed(&authz::TEAM_ROLES, f.path, f.method.as_str()) =>
                {
                    vec![Role::User, Role::Team]
                }
                Surface::Account => vec![Role::User],
                Surface::Mailbox => vec![Role::Mailbox],
                Surface::Server if policy.root_only => vec![Role::Root],
                Surface::Server => vec![Role::Root, Role::Reseller],
            };
            let method = f.method.as_str();
            Operation {
                id: format!("{}.{}", f.module, f.fn_name),
                surface,
                module: f.module,
                fn_name: f.fn_name,
                method,
                path: f.path,
                path_params: path_params(f.path),
                summary: summary_of(f),
                scope: if policy.resource.is_empty() {
                    String::new()
                } else {
                    authz::required_scope(&policy, method)
                },
                reseller_acl: policy.acl.map(|a| a.as_str()),
                root_only: policy.root_only,
                features: policy.tool_ids,
                roles,
                effect: effect_of(f),
                idempotent: matches!(method, "GET" | "PUT" | "DELETE"),
            }
        })
        .collect()
}

/// Every token-callable operation of a surface, in catalog order.
pub fn operations(surface: Surface) -> &'static [Operation] {
    static ACCOUNT: OnceLock<Vec<Operation>> = OnceLock::new();
    static SERVER: OnceLock<Vec<Operation>> = OnceLock::new();
    static MAILBOX: OnceLock<Vec<Operation>> = OnceLock::new();
    match surface {
        Surface::Account => ACCOUNT.get_or_init(|| build(surface)),
        Surface::Server => SERVER.get_or_init(|| build(surface)),
        Surface::Mailbox => MAILBOX.get_or_init(|| build(surface)),
    }
}

pub fn find(surface: Surface, id: &str) -> Option<&'static Operation> {
    operations(surface).iter().find(|op| op.id == id)
}

/// The operation a request reaches, the one with the fewest parameters when several match.
pub fn route(surface: Surface, method: &str, path: &str) -> Option<&'static Operation> {
    let path = path.split('?').next().unwrap_or_default();
    operations(surface)
        .iter()
        .filter(|op| op.method == method && op.serves(path))
        .min_by_key(|op| op.path_params.len())
}

/// The scope resources a role can use, sorted; a token may ask only for these.
pub fn role_resources(role: Role) -> Vec<&'static str> {
    issuer_resources(role, &authz::TEAM_ROLES)
}

pub fn issuer_resources(role: Role, team_roles: &[TeamRole]) -> Vec<&'static str> {
    let set: BTreeSet<&str> = operations(Surface::for_role(role))
        .iter()
        .filter(|op| op.roles.contains(&role) && !op.needs_no_scope())
        .filter(|op| {
            role != Role::Team || authz::team_route_allowed(team_roles, op.path, op.method)
        })
        .map(Operation::resource)
        .collect();
    set.into_iter().collect()
}

/// Whether `scope` is one a token of `role` may hold: `*`, or `resource:read|write|*` for a
/// resource the role can use.
pub fn scope_fits_role(scope: &str, role: Role) -> bool {
    scope_fits_resources(scope, &role_resources(role))
}

pub fn scope_fits_resources(scope: &str, resources: &[&str]) -> bool {
    if scope == "*" {
        return true;
    }
    let Some((resource, access)) = scope.split_once(':') else {
        return false;
    };
    matches!(access, "read" | "write" | "*") && resources.contains(&resource)
}

#[cfg(test)]
mod tests;
