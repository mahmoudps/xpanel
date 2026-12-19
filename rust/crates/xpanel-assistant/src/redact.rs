//! Secrets never leave the server through the assistant: tool output is redacted before a
//! provider reads it, and arguments and results before the audit log and the transcript keep them.

use std::sync::OnceLock;

use regex::Regex;
use serde_json::Value;

pub const MARK: &str = "[redacted]";

/// Field names whose text values are secrets, compared lowercased without `-` and `_`.
const SECRET_KEYS: &[&str] = &[
    "password",
    "passwd",
    "passphrase",
    "secret",
    "token",
    "apikey",
    "accesskey",
    "privatekey",
    "credential",
    "cookie",
    "authorization",
    "otp",
    "totp",
    "seed",
    "sealed",
    "recoverycode",
];

fn secret_key(key: &str) -> bool {
    let k: String = key
        .chars()
        .filter(|c| *c != '-' && *c != '_')
        .flat_map(char::to_lowercase)
        .collect();
    k == "key" || k == "pass" || SECRET_KEYS.iter().any(|s| k.contains(s))
}

fn patterns() -> &'static [(Regex, &'static str)] {
    static SET: OnceLock<Vec<(Regex, &'static str)>> = OnceLock::new();
    SET.get_or_init(|| {
        [
            (
                r"-----BEGIN [A-Z0-9 ]*PRIVATE KEY-----[\s\S]*?(-----END [A-Z0-9 ]*PRIVATE KEY-----|$)",
                MARK,
            ),
            (r"(?i)\b(bearer|basic)\s+[A-Za-z0-9._~+/=-]{8,}", "$1 [redacted]"),
            (r"\b(xp|sk|sk-ant|ghp|gho|xox[abp])[-_][A-Za-z0-9_-]{16,}", MARK),
            (r"\bAIza[0-9A-Za-z_-]{30,}", MARK),
            (r"\bAKIA[0-9A-Z]{16}\b", MARK),
            (r"(://[^/\s:@]+):[^@\s/]+@", "$1:[redacted]@"),
            (
                r#"(?i)("[A-Za-z0-9_-]*(?:password|passwd|passphrase|secret|token|api[_-]?key|private[_-]?key|credential|cookie)[A-Za-z0-9_-]*"\s*:\s*)"(?:[^"\\]|\\.)+""#,
                "$1\"[redacted]\"",
            ),
            (
                r#"(?i)\b([A-Za-z0-9_.-]*(?:password|passwd|secret|token|api[_-]?key))(\s*[=:]\s*)("[^"]*"|'[^']*'|[^\s"',;&]+)"#,
                "$1$2[redacted]",
            ),
            (r"\$(2[aby]|5|6|y|argon2id?)\$[^\s:\x22']{16,}", MARK),
        ]
        .into_iter()
        .filter_map(|(p, r)| Regex::new(p).ok().map(|re| (re, r)))
        .collect()
    })
}

/// `text` with private keys, bearer and API tokens, URL passwords, `password=` values and
/// password hashes replaced.
pub fn text(text: &str) -> String {
    let mut out = text.to_owned();
    for (re, with) in patterns() {
        if re.is_match(&out) {
            out = re.replace_all(&out, *with).into_owned();
        }
    }
    out
}

/// `value` with every text under a secret-named field replaced and every other text redacted.
pub fn value(value: &Value) -> Value {
    match value {
        Value::String(s) => Value::String(text(s)),
        Value::Array(items) => Value::Array(items.iter().map(self::value).collect()),
        Value::Object(map) => Value::Object(
            map.iter()
                .map(|(k, v)| {
                    let hidden = secret_key(k) && matches!(v, Value::String(s) if !s.is_empty());
                    (
                        k.clone(),
                        if hidden {
                            Value::String(MARK.to_owned())
                        } else {
                            self::value(v)
                        },
                    )
                })
                .collect(),
        ),
        other => other.clone(),
    }
}

/// At most `max` bytes of `text`, cut on a character boundary, with a note when cut.
pub fn clip(text: &str, max: usize) -> String {
    if text.len() <= max {
        return text.to_owned();
    }
    let cut = (0..=max)
        .rev()
        .find(|i| text.is_char_boundary(*i))
        .unwrap_or(0);
    format!(
        "{}\n... [cut: {} of {} bytes shown]",
        &text[..cut],
        cut,
        text.len()
    )
}
