//! OpenAPI 3.1 description of one surface, generated from [`crate::operations`].
//!
//! The document names the method, path, parameters, scope, roles and effect of every operation,
//! and the RFC 9457 problem every error answers with. The fields of a request are those the
//! interface itself sends ([`Operation::body`]); the handler validates them, so the document
//! states none as required. A reply describes the fields of the type the interface reads it as
//! ([`Operation::reply`]); the API tests check every reply they receive against it.

use std::collections::BTreeMap;

use serde_json::{Map, Value, json};

use crate::{Effect, Operation, Surface, operations};

fn title(surface: Surface) -> &'static str {
    match surface {
        Surface::Account => "xPanel account API",
        Surface::Server => "xWHM server API",
        Surface::Mailbox => "xMail mailbox API",
    }
}

const DESCRIPTION: &str = "Every function an API token may call on this listener. A token \
carries the role of the person who issued it (root, reseller, account owner, team member or mailbox) and can only \
narrow it: scopes, named accounts or domains, client addresses and an expiry. The server checks the same \
authorization for a token as for the signed-in interface and records each change with the \
token id. Send the token as `Authorization: Bearer xp_...`. Errors are RFC 9457 problems; \
`stateChanged: false` means nothing changed and the call may be retried, `unknownOutcome: \
true` means read the state before retrying.";

/// The path template with each parameter renamed to `names`, in order.
fn rename_params(path: &str, names: &[&str]) -> String {
    let mut out = String::with_capacity(path.len());
    let mut rest = path;
    let mut index = 0;
    while let Some(open) = rest.find('{') {
        out.push_str(&rest[..open]);
        let Some(close) = rest[open..].find('}') else {
            break;
        };
        out.push('{');
        out.push_str(names.get(index).copied().unwrap_or("param"));
        out.push('}');
        index += 1;
        rest = &rest[open + close + 1..];
    }
    out.push_str(rest);
    out
}

/// The path with every parameter shape collapsed, so `/a/{id}` and `/a/{name}` compare equal.
fn shape(path: &str) -> String {
    rename_params(path, &[])
}

fn operation_id(op: &Operation) -> String {
    format!("{}_{}", op.module.replace('-', "_"), op.fn_name)
}

fn operation_object(op: &Operation, names: &[&str]) -> Value {
    let wildcard = op.path.contains("{*");
    let parameters: Vec<Value> = names
        .iter()
        .map(|name| {
            let mut p = json!({
                "name": name, "in": "path", "required": true,
                "schema": { "type": "string", "minLength": 1 },
            });
            if wildcard && Some(name) == names.last() {
                p["description"] = json!("The rest of the path; it may contain `/`.");
                p["allowReserved"] = json!(true);
            }
            p
        })
        .collect();
    // The one reply a monitoring program reads, in its own format.
    let (media_type, reply) = if op.path == "/api/metrics" {
        ("application/openmetrics-text", json!({ "type": "string" }))
    } else {
        ("application/json", op.reply())
    };
    let mut object = json!({
        "operationId": operation_id(op),
        "summary": op.summary,
        "tags": [op.module],
        "parameters": parameters,
        "responses": {
            "200": { "description": "The result.", "content": { media_type: { "schema": reply } } },
            "default": { "$ref": "#/components/responses/Problem" },
        },
        "security": [{ "bearerToken": if op.needs_no_scope() { vec![] } else { vec![op.scope.as_str()] } }],
        "x-xpanel-function": { "module": op.module, "fn": op.fn_name },
        "x-xpanel-scope": op.scope,
        "x-xpanel-roles": op.roles,
        "x-xpanel-effect": op.effect,
        "x-xpanel-idempotent": op.idempotent,
    });
    if op.method != "GET" {
        object["requestBody"] = json!({
            "required": false,
            "content": { "application/json": { "schema": op.body() } },
        });
    }
    if let Some(acl) = op.reseller_acl {
        object["x-xpanel-reseller-acl"] = json!(acl);
    }
    if op.root_only {
        object["x-xpanel-root-only"] = json!(true);
    }
    if !op.features.is_empty() {
        object["x-xpanel-features"] = json!(op.features);
    }
    if op.effect == Effect::Destructive {
        object["description"] = json!("Destructive: it removes, replaces or stops something.");
    }
    object
}

/// The OpenAPI 3.1 document of one surface.
pub fn document(surface: Surface) -> Value {
    // One path key per shape: OpenAPI forbids two templates that differ only in names.
    let mut first_names: BTreeMap<String, Vec<&str>> = BTreeMap::new();
    let mut paths: BTreeMap<String, Map<String, Value>> = BTreeMap::new();
    for op in operations(surface) {
        let names = first_names
            .entry(shape(op.path))
            .or_insert_with(|| op.path_params.clone())
            .clone();
        let key = rename_params(op.path, &names);
        paths
            .entry(key)
            .or_default()
            .insert(op.method.to_ascii_lowercase(), operation_object(op, &names));
    }
    json!({
        "openapi": "3.1.1",
        "jsonSchemaDialect": "https://spec.openapis.org/oas/3.1/dialect/base",
        "info": {
            "title": title(surface),
            "version": env!("CARGO_PKG_VERSION"),
            "description": DESCRIPTION,
            "license": { "name": "AGPL-3.0-only", "identifier": "AGPL-3.0-only" },
        },
        "servers": [{
            "url": "https://{host}:{port}",
            "variables": {
                "host": { "default": "panel.example.com" },
                "port": { "default": surface.port().to_string(), "enum": [surface.port().to_string()] },
            },
        }],
        "security": [{ "bearerToken": [] }],
        "paths": paths,
        "components": {
            "securitySchemes": {
                "bearerToken": {
                    "type": "http", "scheme": "bearer", "bearerFormat": "xp_",
                    "description": "An API token from API & integrations. It cannot be combined with a session cookie.",
                },
            },
            "schemas": {
                "Problem": {
                    "type": "object",
                    "required": ["type", "title", "status", "code", "detail"],
                    "properties": {
                        "type": { "type": "string" },
                        "title": { "type": "string" },
                        "status": { "type": "integer" },
                        "code": { "type": "string", "description": "Stable machine code, such as FORBIDDEN or VALIDATION." },
                        "detail": { "type": "string" },
                        "message": { "type": "string" },
                        "stateChanged": { "type": "boolean" },
                        "unknownOutcome": { "type": "boolean" },
                        "fields": { "type": "object" },
                        "details": { "type": "object" },
                    },
                },
            },
            "responses": {
                "Problem": {
                    "description": "An RFC 9457 problem.",
                    "content": { "application/problem+json": { "schema": { "$ref": "#/components/schemas/Problem" } } },
                },
            },
        },
    })
}
