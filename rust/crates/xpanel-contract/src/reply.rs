//! Checks a reply against the schema of [`crate::Operation::reply`]. The schemas use a small part
//! of JSON Schema: `type` (one name or a list), `properties`, `required`, `items` and `anyOf`.
//! `examples` lists values the interface knows and constrains nothing; fields the schema does not
//! name are allowed.

use serde_json::{Map, Value};
use std::sync::OnceLock;

/// The reply of every call the interface makes, by `METHOD /path` with `{param}` for each value it
/// fills in. A route with a view in its path has one reply for each view the interface names.
pub fn declared_replies() -> &'static Map<String, Value> {
    static REPLIES: OnceLock<Map<String, Value>> = OnceLock::new();
    REPLIES.get_or_init(|| {
        serde_json::from_str(include_str!("reply_bodies.json"))
            .expect("the embedded replies are valid JSON")
    })
}

/// The reply the interface declares for one request: the key that names the most of its path.
pub fn declared(method: &str, path: &str) -> Option<&'static Value> {
    let path = path.split('?').next().unwrap_or_default();
    declared_replies()
        .iter()
        .filter(|(key, _)| {
            key.split_once(' ').is_some_and(|(m, pattern)| {
                m == method
                    && pattern.split('/').count() == path.split('/').count()
                    && pattern
                        .split('/')
                        .zip(path.split('/'))
                        .all(|(named, given)| named == "{param}" || named == given)
            })
        })
        .min_by_key(|(key, _)| key.matches("{param}").count())
        .map(|(_, reply)| reply)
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

/// The first place where `value` breaks `schema`, as `path: what`; `None` when it fits.
pub fn mismatch(schema: &Value, value: &Value) -> Option<String> {
    at(schema, value, "reply")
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
    use serde_json::json;

    #[test]
    fn a_request_is_checked_against_the_view_it_names() {
        let view = declared("GET", "/api/server/services/dns?page=1").unwrap();
        assert!(view["properties"]["zones"].is_object());
        assert!(declared("GET", "/api/accounts/0123/ssl").is_some());
        assert!(declared("GET", "/api/not-a-route").is_none());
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
    }
}
