//! Server alert rules: one rule per health check, in the health report's order, with documented
//! threshold bounds and an optional UTC quiet window. The API saves them; the agent evaluates them.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use xpanel_core::{ErrorCode, Locale, Result, XpanelError};

/// Extended-state files, relative to `<state root>/server`.
pub const ALERT_RULES_FILE: &str = "monitoring/alerts.json";
pub const ALERT_STATE_FILE: &str = "monitoring/alerts-state.json";
pub const ALERT_DELIVERY_FILE: &str = "monitoring/alerts-delivery.json";
pub const NOTIFICATIONS_FILE: &str = "panel/notifications.json";
pub const NOTIFICATION_SIGNING_KEY_FILE: &str = "panel/notification-signing-key.json";
/// The notification event that selects alert delivery on the notifications page.
pub const ALERT_NOTIFICATION_EVENT: &str = "monitoring.alert";
/// Minutes between scheduled evaluations.
pub const ALERT_EVERY_MINUTES: u64 = 5;

pub const ALERT_CHECK_IDS: [&str; 10] = [
    "load",
    "memory",
    "swap",
    "disk-space",
    "disk-inodes",
    "services",
    "drift",
    "certificates",
    "reboot",
    "bandwidth",
];

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AlertBound {
    pub unit: &'static str,
    pub above: bool,
    pub min: f64,
    pub max: f64,
    pub decimals: u8,
    pub default: f64,
}

/// Defaults are the health warning levels. Certificates stop at 14 days because the health check
/// lists only certificates inside its 14-day window. Checks without a bound fire when the health
/// check reports a warning or a problem.
pub fn alert_bound(id: &str) -> Option<AlertBound> {
    let b = |unit, above, min, max, decimals, default| {
        Some(AlertBound {
            unit,
            above,
            min,
            max,
            decimals,
            default,
        })
    };
    match id {
        "load" => b("per-processor", true, 0.5, 10.0, 1, 1.0),
        "memory" => b("percent", false, 1.0, 50.0, 0, 15.0),
        "swap" => b("percent", true, 10.0, 99.0, 0, 50.0),
        "disk-space" | "disk-inodes" => b("percent", true, 50.0, 99.0, 0, 85.0),
        "certificates" => b("days", false, 1.0, 14.0, 0, 14.0),
        "bandwidth" => b("percent", true, 50.0, 100.0, 0, 80.0),
        _ => None,
    }
}

pub fn bounds_json() -> Value {
    let mut out = serde_json::Map::new();
    for id in ALERT_CHECK_IDS {
        out.insert(
            id.to_owned(),
            alert_bound(id).map_or(Value::Null, |b| {
                json!({
                    "unit": b.unit,
                    "direction": if b.above { "above" } else { "below" },
                    "min": b.min,
                    "max": b.max,
                    "decimals": b.decimals,
                    "default": b.default,
                })
            }),
        );
    }
    Value::Object(out)
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AlertRule {
    pub id: String,
    pub enabled: bool,
    pub threshold: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuietWindow {
    pub start: String,
    pub end: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AlertRuleSettings {
    pub rules: Vec<AlertRule>,
    pub quiet: Option<QuietWindow>,
    pub updated_at: String,
    pub updated_by: String,
}

pub fn default_rules() -> Vec<AlertRule> {
    ALERT_CHECK_IDS
        .iter()
        .map(|id| AlertRule {
            id: (*id).to_owned(),
            enabled: true,
            threshold: alert_bound(id).map(|b| b.default),
        })
        .collect()
}

fn invalid(message: impl Into<String>) -> XpanelError {
    XpanelError::new(ErrorCode::Validation, message)
}

fn keys_are(v: &serde_json::Map<String, Value>, keys: &[&str]) -> bool {
    v.len() == keys.len() && keys.iter().all(|k| v.contains_key(*k))
}

fn threshold_fits(bound: Option<AlertBound>, v: &Value) -> bool {
    match (bound, v) {
        (None, Value::Null) => true,
        (Some(b), Value::Number(n)) => n.as_f64().is_some_and(|x| {
            let scale = 10f64.powi(i32::from(b.decimals));
            x.is_finite() && x >= b.min && x <= b.max && (x * scale).round() / scale == x
        }),
        _ => false,
    }
}

/// Every check once, in order, with `enabled` and a threshold inside its bound.
pub fn parse_rules(value: &Value) -> Result<Vec<AlertRule>> {
    let list = value
        .as_array()
        .filter(|l| l.len() == ALERT_CHECK_IDS.len())
        .ok_or_else(|| invalid("rules must list every health check once, in order"))?;
    list.iter()
        .zip(ALERT_CHECK_IDS)
        .enumerate()
        .map(|(i, (raw, id))| {
            let obj = raw
                .as_object()
                .filter(|o| keys_are(o, &["enabled", "id", "threshold"]) && o["id"] == id)
                .ok_or_else(|| {
                    invalid(format!(
                        "rule {} must be the {id} check with enabled and threshold only",
                        i + 1
                    ))
                })?;
            let enabled = obj["enabled"].as_bool().ok_or_else(|| {
                invalid(format!(
                    "rule {} must be the {id} check with enabled and threshold only",
                    i + 1
                ))
            })?;
            let bound = alert_bound(id);
            if !threshold_fits(bound, &obj["threshold"]) {
                return Err(invalid(match bound {
                    Some(b) if b.decimals > 0 => format!(
                        "the {id} threshold must be from {} to {} with at most one decimal",
                        b.min, b.max
                    ),
                    Some(b) => format!(
                        "the {id} threshold must be from {} to {} as a whole number",
                        b.min, b.max
                    ),
                    None => format!("the {id} rule has no threshold"),
                }));
            }
            Ok(AlertRule {
                id: id.to_owned(),
                enabled,
                threshold: obj["threshold"].as_f64(),
            })
        })
        .collect()
}

fn is_hh_mm(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 5
        && b[2] == b':'
        && s[..2]
            .parse::<u8>()
            .is_ok_and(|h| h < 24 && b[0].is_ascii_digit() && b[1].is_ascii_digit())
        && s[3..]
            .parse::<u8>()
            .is_ok_and(|m| m < 60 && b[3].is_ascii_digit() && b[4].is_ascii_digit())
}

pub fn parse_quiet(value: &Value) -> Result<Option<QuietWindow>> {
    if value.is_null() {
        return Ok(None);
    }
    let msg = "the quiet window needs different HH:MM start and end times in UTC, or null";
    let obj = value
        .as_object()
        .filter(|o| keys_are(o, &["end", "start"]))
        .ok_or_else(|| invalid(msg))?;
    match (obj["start"].as_str(), obj["end"].as_str()) {
        (Some(s), Some(e)) if is_hh_mm(s) && is_hh_mm(e) && s != e => Ok(Some(QuietWindow {
            start: s.to_owned(),
            end: e.to_owned(),
        })),
        _ => Err(invalid(msg)),
    }
}

/// The saved rules file, or `None` when it cannot be verified (it is then reported invalid,
/// never used as saved rules).
pub fn read_saved_rules(raw: &Value) -> Option<AlertRuleSettings> {
    let obj = raw
        .as_object()
        .filter(|o| keys_are(o, &["quiet", "rules", "updatedAt", "updatedBy"]))?;
    let by = obj["updatedBy"].as_str().filter(|s| {
        (1..=64).contains(&s.len())
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_.@-".contains(&b))
    })?;
    Some(AlertRuleSettings {
        rules: parse_rules(&obj["rules"]).ok()?,
        quiet: parse_quiet(&obj["quiet"]).ok()?,
        updated_at: obj["updatedAt"].as_str()?.to_owned(),
        updated_by: by.to_owned(),
    })
}

/// Minutes since midnight UTC are inside the window; a window may wrap past midnight.
pub fn in_quiet_window(window: Option<&QuietWindow>, minute_of_day: u32) -> bool {
    let Some(w) = window else {
        return false;
    };
    let m = |t: &str| t[..2].parse::<u32>().unwrap_or(0) * 60 + t[3..].parse::<u32>().unwrap_or(0);
    let (start, end) = (m(&w.start), m(&w.end));
    if start < end {
        minute_of_day >= start && minute_of_day < end
    } else {
        minute_of_day >= start || minute_of_day < end
    }
}

/// Channels as saved on the notifications page; `alerts` is the alert event being selected.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Channels {
    pub alerts: bool,
    pub recipients: Vec<String>,
    /// URL and signing key; a webhook without a key fails every attempt.
    pub webhook: Option<(String, Option<String>)>,
    pub critical_only_email: bool,
    /// Bot token and chat id.
    pub telegram: Option<(Option<String>, String)>,
    /// The language of the messages, the default one of the panel.
    pub locale: Locale,
}

impl Channels {
    pub fn configured(&self, channel: &str, test: bool) -> bool {
        (test || self.alerts)
            && match channel {
                "email" => !self.recipients.is_empty(),
                "webhook" => self.webhook.is_some(),
                _ => self.telegram.is_some(),
            }
    }

    pub fn active(&self, test: bool) -> Vec<&'static str> {
        ["email", "webhook", "telegram"]
            .into_iter()
            .filter(|c| self.configured(c, test))
            .collect()
    }
}

/// The channels in a saved notifications file and its signing key file.
pub fn channels_of(raw: &Value, key: Option<&Value>) -> Channels {
    let enabled = |v: &Value| v.is_object() && v["enabled"] != false;
    let text = |v: &Value| v.as_str().filter(|s| !s.is_empty()).map(str::to_owned);
    Channels {
        alerts: raw["events"]
            .as_array()
            .is_some_and(|e| e.iter().any(|x| x == ALERT_NOTIFICATION_EVENT)),
        recipients: raw["recipients"]
            .as_array()
            .map(|r| {
                r.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default(),
        webhook: enabled(&raw["webhook"])
            .then(|| text(&raw["webhook"]["url"]).map(|u| (u, key.and_then(|k| text(&k["key"])))))
            .flatten(),
        critical_only_email: matches!(
            raw["emailMinimumSeverity"].as_str(),
            Some("critical" | "high")
        ),
        telegram: enabled(&raw["telegram"])
            .then(|| {
                text(&raw["telegram"]["chatId"]).map(|c| (text(&raw["telegram"]["botToken"]), c))
            })
            .flatten(),
        locale: Locale::En,
    }
}

/// `https://host[:port]/path`: no credentials, fragment, whitespace or control character.
pub fn https_target(url: &str) -> Option<(String, u16)> {
    if url.len() > 2048
        || url.contains('#')
        || url.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return None;
    }
    let rest = url.strip_prefix("https://")?;
    let authority = rest.split(['/', '?']).next()?;
    if authority.is_empty() || authority.contains('@') {
        return None;
    }
    let (host, port) = match authority.strip_prefix('[') {
        Some(v6) => {
            let (h, tail) = v6.split_once(']')?;
            (
                h.to_owned(),
                tail.strip_prefix(':')
                    .map_or(Some(443), |p| p.parse().ok())?,
            )
        }
        None => match authority.rsplit_once(':') {
            Some((h, p)) => (h.to_owned(), p.parse().ok()?),
            None => (authority.to_owned(), 443),
        },
    };
    let host_ok = host.parse::<std::net::IpAddr>().is_ok()
        || (host.len() <= 253
            && host.contains('.')
            && host
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-'));
    (host_ok && port > 0).then(|| (host.to_ascii_lowercase(), port))
}

/// An https URL on a public host that is not one of the panel's own ports: where a webhook may
/// post. Names are resolved and checked again when a message is sent.
pub fn is_webhook_url(url: &str) -> bool {
    let Some((host, port)) = https_target(url) else {
        return false;
    };
    let private = host == "localhost"
        || host.ends_with(".localhost")
        || host
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| !xpanel_core::validation::is_public_ip(&ip.to_string()));
    !private && ![2083, 2087, 2096, 12083, 12087, 12096].contains(&port)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rules_parse_only_every_check_in_order_inside_bounds() {
        let ok = serde_json::to_value(default_rules()).unwrap();
        assert_eq!(parse_rules(&ok).unwrap()[0].threshold, Some(1.0));
        let mut bad = ok.clone();
        bad[0]["threshold"] = json!(1.25);
        assert!(parse_rules(&bad).is_err());
        let mut bad = ok.clone();
        bad[5]["threshold"] = json!(3);
        assert!(parse_rules(&bad).is_err());
        let mut bad = ok.clone();
        bad[7]["threshold"] = json!(30);
        assert!(parse_rules(&bad).is_err());
        let mut swapped = ok.clone();
        swapped.as_array_mut().unwrap().swap(0, 1);
        assert!(parse_rules(&swapped).is_err());
        assert!(
            parse_quiet(&json!({ "start": "22:00", "end": "06:00" }))
                .unwrap()
                .is_some()
        );
        assert!(parse_quiet(&json!({ "start": "22:00", "end": "22:00" })).is_err());
        assert!(parse_quiet(&json!({ "start": "24:00", "end": "06:00" })).is_err());
        let w = QuietWindow {
            start: "22:00".into(),
            end: "06:00".into(),
        };
        assert!(
            in_quiet_window(Some(&w), 23 * 60)
                && in_quiet_window(Some(&w), 60)
                && !in_quiet_window(Some(&w), 12 * 60)
        );
    }
}
