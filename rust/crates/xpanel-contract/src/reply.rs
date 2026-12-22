//! Checks a reply against the schema of [`crate::Operation::reply`]. The schemas use a small part
//! of JSON Schema: `type` (one name or a list), `properties`, `required`, `items` and `anyOf`.
//! `examples` lists values the interface knows and constrains nothing; fields the schema does not
//! name are allowed.

use crate::Surface;
use serde_json::{Map, Value};
use std::sync::OnceLock;

/// The reply of every call the interface makes, by `METHOD /path` with `{param}` for each value it
/// fills in. A route with a view in its path, or in its query as `?view=allocation`, has one reply for
/// each view the interface names, and a path that answers each surface with its own fields one for
/// each, as `account GET /api/domains`.
fn table() -> &'static Map<String, Value> {
    static REPLIES: OnceLock<Map<String, Value>> = OnceLock::new();
    REPLIES.get_or_init(|| {
        serde_json::from_str(include_str!("reply_bodies.json"))
            .expect("the embedded replies are valid JSON")
    })
}

/// The replies declared for one surface, as `(METHOD, path, schema)`.
pub fn declared_on(
    surface: Surface,
) -> impl Iterator<Item = (&'static str, &'static str, &'static Value)> {
    table().iter().filter_map(move |(key, reply)| {
        let (call, path) = key.rsplit_once(' ')?;
        let method = match call.split_once(' ') {
            Some((named, method)) if named == surface.as_str() => method,
            Some(_) => return None,
            None => call,
        };
        Some((method, path, reply))
    })
}

/// The reply declared for one request: the path that names the most of it.
pub fn declared(surface: Surface, method: &str, path: &str) -> Option<&'static Value> {
    let (path, query) = path.split_once('?').unwrap_or((path, ""));
    declared_on(surface)
        .filter(|(m, pattern, _)| {
            let (pattern, view) = pattern.split_once('?').unwrap_or((pattern, ""));
            *m == method
                && (view.is_empty() || query.split('&').any(|part| part == view))
                && pattern.split('/').count() == path.split('/').count()
                && pattern
                    .split('/')
                    .zip(path.split('/'))
                    .all(|(named, given)| named == "{param}" || named == given)
        })
        .min_by_key(|(_, pattern, _)| (pattern.matches("{param}").count(), !pattern.contains('?')))
        .map(|(_, _, reply)| reply)
}

fn type_name(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

/// JavaScript reads every number as a double: above this it rounds a whole number.
const MAX_EXACT_INTEGER: u64 = (1 << 53) - 1;

/// The first place where `value` breaks `schema`, as `path: what`; `None` when it fits.
pub fn mismatch(schema: &Value, value: &Value) -> Option<String> {
    rounded(value, "reply").or_else(|| at(schema, value, "reply"))
}

/// The first whole number a browser would round, named by the schema or not.
fn rounded(value: &Value, path: &str) -> Option<String> {
    match value {
        Value::Number(n) => {
            let size = n
                .as_u64()
                .or_else(|| n.as_i64().map(i64::unsigned_abs))
                .unwrap_or(0);
            (size > MAX_EXACT_INTEGER).then(|| {
                format!("{path}: {n} is above 2^53, which a browser rounds; send it as text")
            })
        }
        Value::Array(items) => items
            .iter()
            .enumerate()
            .find_map(|(i, v)| rounded(v, &format!("{path}[{i}]"))),
        Value::Object(fields) => fields
            .iter()
            .find_map(|(name, v)| rounded(v, &format!("{path}.{name}"))),
        _ => None,
    }
}

fn at(schema: &Value, value: &Value, path: &str) -> Option<String> {
    if let Some(any) = schema.get("anyOf").and_then(Value::as_array) {
        let misses: Vec<String> = any.iter().filter_map(|s| at(s, value, path)).collect();
        return (misses.len() == any.len()).then(|| misses.join("; or "));
    }
    let actual = type_name(value);
    let fits = match schema.get("type") {
        None => true,
        Some(Value::String(t)) => t == actual,
        Some(Value::Array(ts)) => ts.iter().any(|t| t == actual),
        Some(_) => false,
    };
    if !fits {
        return Some(format!(
            "{path}: {actual}, the schema says {}",
            schema["type"]
        ));
    }
    match value {
        Value::Object(fields) => {
            for name in schema
                .get("required")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
            {
                if !fields.contains_key(name) {
                    return Some(format!("{path}.{name}: missing"));
                }
            }
            let properties = schema.get("properties").and_then(Value::as_object)?;
            fields.iter().find_map(|(name, field)| {
                properties
                    .get(name)
                    .and_then(|s| at(s, field, &format!("{path}.{name}")))
            })
        }
        Value::Array(items) => {
            let item = schema.get("items")?;
            items
                .iter()
                .enumerate()
                .find_map(|(i, v)| at(item, v, &format!("{path}[{i}]")))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::{declared, mismatch};
    use crate::Surface;
    use serde_json::json;

    #[test]
    fn a_request_is_checked_against_the_view_it_names() {
        let view = declared(Surface::Server, "GET", "/api/server/services/dns?page=1").unwrap();
        assert!(view["properties"]["zones"].is_object());
        assert!(declared(Surface::Server, "GET", "/api/not-a-route").is_none());
        let ips = |path| declared(Surface::Server, "GET", path).unwrap()["properties"].clone();
        assert!(ips("/api/ips?planId=1&view=allocation")["dedicated"].is_object());
        assert!(ips("/api/ips?planId=1")["dedicated"].is_null());
        // An account's own domains come with what its pages need; the server's list does not.
        let context = |surface| {
            let reply = declared(surface, "GET", "/api/domains").unwrap();
            reply["properties"].get("context").is_some()
        };
        assert!(context(Surface::Account) && !context(Surface::Server));
    }

    #[test]
    fn a_reply_fits_when_its_named_fields_have_the_stated_types() {
        let schema = json!({
            "type": "object",
            "properties": {
                "name": { "type": "string", "examples": ["a"] },
                "size": { "type": ["number", "null"] },
                "rows": { "type": "array", "items": { "type": "object", "properties": { "ok": { "type": "boolean" } } } },
                "either": { "anyOf": [{ "type": "string" }, { "type": "number" }] },
            },
            "required": ["name"],
        });
        assert_eq!(
            mismatch(
                &schema,
                &json!({ "name": "b", "size": null, "rows": [{ "ok": true }], "either": 1, "more": [] })
            ),
            None
        );
        assert_eq!(
            mismatch(&schema, &json!({ "size": 1 })),
            Some("reply.name: missing".into())
        );
        assert_eq!(
            mismatch(
                &schema,
                &json!({ "name": "b", "rows": [{ "ok": true }, { "ok": "yes" }] })
            ),
            Some("reply.rows[1].ok: string, the schema says \"boolean\"".into())
        );
        assert!(mismatch(&schema, &json!({ "name": "b", "either": false })).is_some());
        assert_eq!(mismatch(&json!({}), &json!([1, "x"])), None);
        assert_eq!(
            mismatch(
                &json!({}),
                &json!({ "a": [(1u64 << 53) - 1, { "b": u64::MAX }] })
            ),
            Some("reply.a[1].b: 18446744073709551615 is above 2^53, which a browser rounds; send it as text".into())
        );
    }
}
