//! Checks a reply against the schema of [`crate::Operation::reply`]. The schemas use a small part
//! of JSON Schema: `type` (one name or a list), `properties`, `required`, `items` and `anyOf`.
//! `examples` lists values the interface knows and constrains nothing; fields the schema does not
//! name are allowed.

use serde_json::Value;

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
    use super::mismatch;
    use serde_json::json;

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
