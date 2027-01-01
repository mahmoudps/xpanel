//! The alerting model: the rule catalog, severities and categories, and the strict parsers of
//! what an owner saves (detection rules, policy, channels and their secrets). The agent is the
//! only writer of alerting files and evaluates, keeps and delivers alerts
//! (`xpanel_agent::alerts`); the API authorizes and forwards. `docs/planning/ALERTING.md`
//! describes the design.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use xpanel_core::{ErrorCode, Result, XpanelError};

/// Seconds between pipeline runs; condition rules are evaluated every `CONDITION_EVERY_MINUTES`,
/// but for the services, which are read at each run.
pub const PIPELINE_EVERY_SECS: u64 = 60;
pub const CONDITION_EVERY_MINUTES: u64 = 5;
/// At most this many channels per owner.
pub const MAX_CHANNELS: usize = 10;
/// Browsers one channel notifies.
pub const MAX_BROWSERS: usize = 10;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Severity {
    Info,
    Warning,
    Critical,
}

impl Severity {
    pub const ALL: [Self; 3] = [Self::Info, Self::Warning, Self::Critical];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Info => "info",
            Self::Warning => "warning",
            Self::Critical => "critical",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|s| s.as_str() == raw)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Category {
    Security,
    Monitoring,
}

impl Category {
    pub const ALL: [Self; 2] = [Self::Security, Self::Monitoring];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Security => "security",
            Self::Monitoring => "monitoring",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|c| c.as_str() == raw)
    }
}

/// A condition fires while it holds and resolves once it has been clear; an event fires on an
/// occurrence and closes itself when its window passes without another.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RuleKind {
    Condition,
    Event,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AlertBound {
    pub unit: &'static str,
    pub above: bool,
    pub min: f64,
    pub max: f64,
    pub decimals: u8,
    pub default: f64,
}

/// One rule of the catalog.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RuleSpec {
    pub id: &'static str,
    pub category: Category,
    pub kind: RuleKind,
    /// The severity of its alerts; `None` takes it from the health check (problem is critical).
    pub severity: Option<Severity>,
    pub bound: Option<AlertBound>,
    /// Event rules: repeats inside this window join the open alert.
    pub window_minutes: u32,
    /// Whether it makes alerts about accounts, which their owners and resellers receive.
    pub accounts: bool,
    /// The SSH page's login alarm switches this rule, not the rules file.
    pub ssh_switch: bool,
}

const fn bound(unit: &'static str, above: bool, min: f64, max: f64, default: f64) -> AlertBound {
    AlertBound {
        unit,
        above,
        min,
        max,
        decimals: 0,
        default,
    }
}

const fn rule(
    id: &'static str,
    category: Category,
    kind: RuleKind,
    severity: Option<Severity>,
    bound: Option<AlertBound>,
    window_minutes: u32,
    accounts: bool,
) -> RuleSpec {
    RuleSpec {
        id,
        category,
        kind,
        severity,
        bound,
        window_minutes,
        accounts,
        ssh_switch: false,
    }
}

use Category::{Monitoring, Security};
use RuleKind::{Condition, Event};
use Severity::{Critical, Info, Warning};

/// The health checks, in the health report's order. Defaults are the health warning levels;
/// certificates stop at 14 days because the health check lists only that window.
pub const HEALTH_RULE_IDS: [&str; 10] = [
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

pub const RULES: [RuleSpec; 31] = [
    rule(
        "load",
        Monitoring,
        Condition,
        None,
        Some(AlertBound {
            unit: "per-processor",
            above: true,
            min: 0.5,
            max: 10.0,
            decimals: 1,
            default: 1.0,
        }),
        0,
        false,
    ),
    rule(
        "memory",
        Monitoring,
        Condition,
        None,
        Some(bound("percent", false, 1.0, 50.0, 15.0)),
        0,
        false,
    ),
    rule(
        "swap",
        Monitoring,
        Condition,
        None,
        Some(bound("percent", true, 10.0, 99.0, 50.0)),
        0,
        false,
    ),
    rule(
        "disk-space",
        Monitoring,
        Condition,
        None,
        Some(bound("percent", true, 50.0, 99.0, 85.0)),
        0,
        false,
    ),
    rule(
        "disk-inodes",
        Monitoring,
        Condition,
        None,
        Some(bound("percent", true, 50.0, 99.0, 85.0)),
        0,
        false,
    ),
    rule("services", Monitoring, Condition, None, None, 0, false),
    rule("drift", Monitoring, Condition, None, None, 0, false),
    rule(
        "certificates",
        Monitoring,
        Condition,
        None,
        Some(bound("days", false, 1.0, 14.0, 14.0)),
        0,
        false,
    ),
    rule("reboot", Monitoring, Condition, None, None, 0, false),
    rule(
        "bandwidth",
        Monitoring,
        Condition,
        None,
        Some(bound("percent", true, 50.0, 100.0, 80.0)),
        0,
        false,
    ),
    RuleSpec {
        ssh_switch: true,
        ..rule("ssh-login", Security, Event, Some(Warning), None, 60, false)
    },
    rule(
        "panel-login-failures",
        Security,
        Condition,
        Some(Warning),
        Some(bound("count", true, 5.0, 1000.0, 20.0)),
        0,
        false,
    ),
    rule(
        "panel-lockout",
        Security,
        Event,
        Some(Warning),
        None,
        60,
        false,
    ),
    rule(
        "two-factor-disabled",
        Security,
        Event,
        Some(Warning),
        None,
        60,
        false,
    ),
    rule("ssh-ban", Security, Event, Some(Info), None, 60, false),
    rule(
        "malware-found",
        Security,
        Event,
        Some(Critical),
        None,
        1440,
        true,
    ),
    rule(
        "backup-failed",
        Monitoring,
        Event,
        Some(Critical),
        None,
        1440,
        false,
    ),
    rule(
        "config-apply-failed",
        Monitoring,
        Event,
        Some(Critical),
        None,
        60,
        false,
    ),
    rule(
        "upgrade-failed",
        Monitoring,
        Event,
        Some(Critical),
        None,
        1440,
        false,
    ),
    rule(
        "job-failed",
        Monitoring,
        Event,
        Some(Warning),
        None,
        60,
        false,
    ),
    rule(
        "mail-queue",
        Monitoring,
        Condition,
        Some(Warning),
        Some(bound("count", true, 10.0, 100_000.0, 200.0)),
        0,
        false,
    ),
    rule(
        "security-update",
        Security,
        Condition,
        Some(Warning),
        None,
        0,
        false,
    ),
    rule(
        "update-available",
        Monitoring,
        Condition,
        Some(Info),
        None,
        0,
        false,
    ),
    rule(
        "repair-needed",
        Monitoring,
        Condition,
        Some(Warning),
        None,
        0,
        false,
    ),
    rule(
        "address-listed",
        Monitoring,
        Condition,
        Some(Warning),
        None,
        0,
        false,
    ),
    rule(
        "mail-tls-policy",
        Monitoring,
        Condition,
        Some(Warning),
        None,
        0,
        false,
    ),
    rule(
        "account-disk",
        Monitoring,
        Condition,
        Some(Warning),
        Some(bound("percent", true, 50.0, 100.0, 90.0)),
        0,
        true,
    ),
    rule(
        "account-bandwidth",
        Monitoring,
        Condition,
        Some(Critical),
        None,
        0,
        true,
    ),
    rule(
        "account-certificate",
        Monitoring,
        Condition,
        Some(Warning),
        Some(bound("days", false, 1.0, 30.0, 14.0)),
        0,
        true,
    ),
    rule(
        "account-domain",
        Monitoring,
        Condition,
        Some(Warning),
        Some(bound("days", false, 1.0, 90.0, 30.0)),
        0,
        true,
    ),
    rule(
        "account-app",
        Monitoring,
        Condition,
        Some(Warning),
        None,
        0,
        true,
    ),
];

pub fn rule_spec(id: &str) -> Option<&'static RuleSpec> {
    RULES.iter().find(|r| r.id == id)
}

pub fn alert_bound(id: &str) -> Option<AlertBound> {
    rule_spec(id).and_then(|r| r.bound)
}

/// The rules the rules file switches, in catalog order.
pub fn saved_rule_specs() -> impl Iterator<Item = &'static RuleSpec> {
    RULES.iter().filter(|r| !r.ssh_switch)
}

fn invalid(message: impl Into<String>) -> XpanelError {
    let mut err = XpanelError::new(ErrorCode::Validation, message);
    err.detail.insert("stateChanged".to_owned(), json!(false));
    err
}

fn keys_within(o: &Map<String, Value>, required: &[&str], optional: &[&str]) -> bool {
    required.iter().all(|k| o.contains_key(*k))
        && o.keys()
            .all(|k| required.contains(&k.as_str()) || optional.contains(&k.as_str()))
}

fn bound_json(b: Option<AlertBound>) -> Value {
    b.map_or(Value::Null, |b| {
        json!({
            "unit": b.unit,
            "direction": if b.above { "above" } else { "below" },
            "min": b.min,
            "max": b.max,
            "decimals": b.decimals,
            "default": b.default,
        })
    })
}

/// The catalog as the API shows it.
pub fn catalog_json() -> Value {
    Value::Array(
        RULES
            .iter()
            .map(|r| {
                json!({
                    "id": r.id,
                    "category": r.category,
                    "kind": r.kind,
                    "severity": r.severity,
                    "bound": bound_json(r.bound),
                    "windowMinutes": (r.kind == RuleKind::Event).then_some(r.window_minutes),
                    "accounts": r.accounts,
                    "switch": if r.ssh_switch { "ssh-login-alarm" } else { "rules" },
                })
            })
            .collect(),
    )
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AlertRule {
    pub id: String,
    pub enabled: bool,
    pub threshold: Option<f64>,
    /// `None` keeps the catalog severity (or the health check's).
    pub severity: Option<Severity>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RuleSettings {
    pub rules: Vec<AlertRule>,
    pub updated_at: String,
    pub updated_by: String,
}

pub fn default_rules() -> Vec<AlertRule> {
    saved_rule_specs()
        .map(|r| AlertRule {
            id: r.id.to_owned(),
            enabled: true,
            threshold: r.bound.map(|b| b.default),
            severity: None,
        })
        .collect()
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

/// Every saved rule once, in catalog order, with `enabled`, a threshold inside its bound and an
/// optional severity.
pub fn parse_rules(value: &Value) -> Result<Vec<AlertRule>> {
    let specs: Vec<&RuleSpec> = saved_rule_specs().collect();
    let list = value
        .as_array()
        .filter(|l| l.len() == specs.len())
        .ok_or_else(|| invalid("rules must list every alert rule once, in order"))?;
    list.iter()
        .zip(specs)
        .enumerate()
        .map(|(i, (raw, spec))| {
            let id = spec.id;
            let shape = || {
                invalid(format!(
                    "rule {} must be the {id} rule with enabled, threshold and severity only",
                    i + 1
                ))
            };
            let obj = raw
                .as_object()
                .filter(|o| {
                    keys_within(o, &["enabled", "id", "threshold"], &["severity"]) && o["id"] == id
                })
                .ok_or_else(shape)?;
            let enabled = obj["enabled"].as_bool().ok_or_else(shape)?;
            if !threshold_fits(spec.bound, &obj["threshold"]) {
                return Err(invalid(match spec.bound {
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
            let severity = match obj.get("severity") {
                None | Some(Value::Null) => None,
                Some(v) => Some(
                    v.as_str()
                        .and_then(Severity::parse)
                        .ok_or_else(|| invalid("severity must be info, warning or critical"))?,
                ),
            };
            Ok(AlertRule {
                id: id.to_owned(),
                enabled,
                threshold: obj["threshold"].as_f64(),
                severity,
            })
        })
        .collect()
}

fn actor_ok(s: &str) -> bool {
    (1..=64).contains(&s.len())
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_.@-".contains(&b))
}

/// The actor recorded with a saved file: the caller's name in the recorded character set.
pub fn actor_of(username: &str) -> String {
    let by: String = username
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || "_.@-".contains(*c))
        .take(64)
        .collect();
    if by.is_empty() { "root".to_owned() } else { by }
}

/// The saved rules file, or `None` when it cannot be verified (it is then reported invalid,
/// never used as saved rules).
pub fn read_saved_rules(raw: &Value) -> Option<RuleSettings> {
    let obj = raw
        .as_object()
        .filter(|o| keys_within(o, &["rules", "updatedAt", "updatedBy"], &[]))?;
    // A rule the file was saved without runs as it comes.
    let mut rules = obj["rules"].as_array()?.clone();
    for (i, rule) in default_rules().into_iter().enumerate() {
        if i <= rules.len() && !rules.iter().any(|r| r["id"] == rule.id) {
            rules.insert(i, serde_json::to_value(rule).ok()?);
        }
    }
    Some(RuleSettings {
        rules: parse_rules(&Value::Array(rules)).ok()?,
        updated_at: obj["updatedAt"].as_str()?.to_owned(),
        updated_by: obj["updatedBy"]
            .as_str()
            .filter(|s| actor_ok(s))?
            .to_owned(),
    })
}

/// Quiet hours in UTC; critical notices pass when `allow_critical`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QuietHours {
    pub start: String,
    pub end: String,
    pub allow_critical: bool,
}

fn is_hh_mm(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 5
        && b[2] == b':'
        && b.iter()
            .enumerate()
            .all(|(i, c)| i == 2 || c.is_ascii_digit())
        && s[..2].parse::<u8>().is_ok_and(|h| h < 24)
        && s[3..].parse::<u8>().is_ok_and(|m| m < 60)
}

fn minute_of(t: &str) -> u32 {
    t[..2].parse::<u32>().unwrap_or(0) * 60 + t[3..].parse::<u32>().unwrap_or(0)
}

/// Minutes since midnight UTC are inside the window; a window may wrap past midnight.
pub fn in_quiet_window(window: Option<&QuietHours>, minute_of_day: u32) -> bool {
    let Some(w) = window else {
        return false;
    };
    let (start, end) = (minute_of(&w.start), minute_of(&w.end));
    if start < end {
        minute_of_day >= start && minute_of_day < end
    } else {
        minute_of_day >= start || minute_of_day < end
    }
}

pub const ESCALATE_MIN_MINUTES: u32 = 5;
pub const ESCALATE_MAX_MINUTES: u32 = 1440;

/// What an owner chose about its notices.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Policy {
    pub quiet: Option<QuietHours>,
    /// A critical alert not acknowledged in this many minutes goes to the escalation channels.
    pub escalate_after_minutes: Option<u32>,
    /// Rules whose alerts the owner does not want to be notified about.
    pub muted: Vec<String>,
}

fn parse_quiet(value: &Value) -> Result<Option<QuietHours>> {
    if value.is_null() {
        return Ok(None);
    }
    let msg =
        "quiet hours need different HH:MM start and end times in UTC and allowCritical, or null";
    let obj = value
        .as_object()
        .filter(|o| keys_within(o, &["allowCritical", "end", "start"], &[]))
        .ok_or_else(|| invalid(msg))?;
    match (
        obj["start"].as_str(),
        obj["end"].as_str(),
        obj["allowCritical"].as_bool(),
    ) {
        (Some(s), Some(e), Some(allow)) if is_hh_mm(s) && is_hh_mm(e) && s != e => {
            Ok(Some(QuietHours {
                start: s.to_owned(),
                end: e.to_owned(),
                allow_critical: allow,
            }))
        }
        _ => Err(invalid(msg)),
    }
}

/// `quiet`, `escalateAfterMinutes` and `muted`; `account_scope` admits only account rules.
pub fn parse_policy(value: &Value, account_scope: bool) -> Result<Policy> {
    let obj = value
        .as_object()
        .filter(|o| keys_within(o, &["escalateAfterMinutes", "muted", "quiet"], &[]))
        .ok_or_else(|| invalid("quiet, escalateAfterMinutes and muted are required"))?;
    let escalate = match &obj["escalateAfterMinutes"] {
        Value::Null => None,
        v => Some(
            v.as_u64()
                .and_then(|m| u32::try_from(m).ok())
                .filter(|m| (ESCALATE_MIN_MINUTES..=ESCALATE_MAX_MINUTES).contains(m))
                .ok_or_else(|| {
                    invalid(format!(
                        "escalateAfterMinutes must be from {ESCALATE_MIN_MINUTES} to {ESCALATE_MAX_MINUTES}, or null"
                    ))
                })?,
        ),
    };
    let msg = "muted must list known alert rules once each";
    let list = obj["muted"].as_array().ok_or_else(|| invalid(msg))?;
    let mut muted: Vec<String> = Vec::with_capacity(list.len());
    for item in list {
        match item.as_str().and_then(rule_spec) {
            Some(spec) if !muted.iter().any(|m| m == spec.id) => {
                if account_scope && !spec.accounts {
                    return Err(invalid(format!(
                        "the {} rule makes no alerts about an account",
                        spec.id
                    )));
                }
                muted.push(spec.id.to_owned());
            }
            _ => return Err(invalid(msg)),
        }
    }
    Ok(Policy {
        quiet: parse_quiet(&obj["quiet"])?,
        escalate_after_minutes: escalate,
        muted,
    })
}

/// The type of a channel and its settings; secrets are kept apart (`Secret`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", content = "settings", rename_all = "lowercase")]
pub enum ChannelKind {
    Email {
        addresses: Vec<String>,
    },
    #[serde(rename_all = "camelCase")]
    Telegram {
        chat_id: String,
    },
    Sms {
        provider: SmsProvider,
        to: Vec<String>,
    },
    Webhook {
        url: String,
    },
    /// A Slack incoming webhook; its URL is the secret.
    Slack {},
    /// A Discord channel webhook; its URL is the secret.
    Discord {},
    /// A topic of an ntfy server; the access token is needed only where the topic asks for one.
    Ntfy {
        server: String,
        topic: String,
    },
    /// Notifications of the browsers people added; how each is reached is kept with the secrets,
    /// under the browser's id.
    Browser {
        browsers: Vec<Browser>,
    },
}

/// A browser that asked for a channel's alerts, as the lists show it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Browser {
    pub id: String,
    /// The browser and its system, as the browser named itself.
    pub label: String,
    /// Who added it.
    pub added_by: String,
    pub added_at: String,
}

/// Where one browser receives pushes and the keys that encrypt them (RFC 8291), as its
/// `PushSubscription` states them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PushSubscription {
    pub endpoint: String,
    pub p256dh: String,
    pub auth: String,
}

/// SMS providers: Twilio's Messages API, or any HTTPS gateway that takes `{ "to", "text" }`
/// with a bearer token.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "name", rename_all = "lowercase")]
pub enum SmsProvider {
    #[serde(rename_all = "camelCase")]
    Twilio {
        account_sid: String,
        from: String,
    },
    Http {
        url: String,
    },
}

impl ChannelKind {
    pub fn type_name(&self) -> &'static str {
        match self {
            Self::Email { .. } => "email",
            Self::Telegram { .. } => "telegram",
            Self::Sms { .. } => "sms",
            Self::Webhook { .. } => "webhook",
            Self::Slack {} => "slack",
            Self::Discord {} => "discord",
            Self::Ntfy { .. } => "ntfy",
            Self::Browser { .. } => "browser",
        }
    }

    /// The secret field this channel takes, `None` when it takes none.
    pub fn secret_field(&self) -> Option<&'static str> {
        match self {
            Self::Email { .. } | Self::Browser { .. } => None,
            Self::Telegram { .. } => Some("botToken"),
            Self::Sms {
                provider: SmsProvider::Twilio { .. },
                ..
            } => Some("authToken"),
            Self::Sms {
                provider: SmsProvider::Http { .. },
                ..
            } => Some("token"),
            Self::Webhook { .. } => Some("signingKey"),
            Self::Slack {} | Self::Discord {} => Some("webhookUrl"),
            Self::Ntfy { .. } => Some("accessToken"),
        }
    }

    /// Whether the channel can send, given whether its secret is saved.
    pub fn configured(&self, secret_set: bool) -> bool {
        match self {
            Self::Ntfy { .. } => true,
            Self::Browser { browsers } => !browsers.is_empty(),
            _ => secret_set || self.secret_field().is_none(),
        }
    }

    /// What a saved secret belongs to: its field and the receiver it is sent to or signed for.
    /// When an update changes this, the saved secret means nothing there or would reach a new
    /// receiver, so it is not kept.
    pub fn secret_binding(&self) -> Option<String> {
        let host = |url: &str| https_target(url).map(|(h, p)| format!("{h}:{p}"));
        let field = self.secret_field()?;
        let receiver = match self {
            Self::Sms {
                provider: SmsProvider::Twilio { account_sid, .. },
                ..
            } => Some(account_sid.clone()),
            Self::Sms {
                provider: SmsProvider::Http { url },
                ..
            }
            | Self::Webhook { url }
            | Self::Ntfy { server: url, .. } => host(url),
            _ => None,
        };
        Some(match receiver {
            Some(r) => format!("{field}|{r}"),
            None => field.to_owned(),
        })
    }

    /// Messages an hour, one for each recipient, before the rest are held for a digest.
    pub fn hourly_limit(&self) -> usize {
        if matches!(self, Self::Sms { .. }) {
            5
        } else {
            20
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Channel {
    pub id: String,
    pub name: String,
    pub enabled: bool,
    pub min_severity: Severity,
    pub categories: Vec<Category>,
    /// Receives only critical alerts left unacknowledged past the escalation delay.
    pub escalation: bool,
    /// Root and resellers: also alerts about the accounts they manage.
    pub accounts: bool,
    #[serde(flatten)]
    pub kind: ChannelKind,
    pub created_at: String,
    pub updated_at: String,
    pub updated_by: String,
}

impl Channel {
    /// Whether a notice of this severity and category is for this channel at all.
    pub fn wants(&self, severity: Severity, category: Category, about_account: bool) -> bool {
        self.enabled
            && severity >= self.min_severity
            && self.categories.contains(&category)
            && (!about_account || self.accounts)
    }
}

/// The secret part of a channel, in the root-only secrets file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Secret {
    pub value: String,
    pub updated_at: String,
}

fn text_ok(s: &str, max: usize) -> bool {
    !s.trim().is_empty() && s.chars().count() <= max && !s.chars().any(char::is_control)
}

/// `+` and 7 to 15 digits, the first not zero.
pub fn is_e164(s: &str) -> bool {
    let Some(digits) = s.strip_prefix('+') else {
        return false;
    };
    (7..=15).contains(&digits.len())
        && digits.bytes().all(|b| b.is_ascii_digit())
        && !digits.starts_with('0')
}

/// A Telegram chat: a numeric id (groups are negative) or a public `@channel` name.
pub fn is_telegram_chat(s: &str) -> bool {
    let numeric = s.strip_prefix('-').unwrap_or(s);
    if !numeric.is_empty() && numeric.len() <= 20 && numeric.bytes().all(|b| b.is_ascii_digit()) {
        return true;
    }
    s.strip_prefix('@').is_some_and(|n| {
        (5..=32).contains(&n.len())
            && n.as_bytes()[0].is_ascii_alphabetic()
            && n.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
    })
}

/// `<bot id>:<key>` as BotFather issues it.
pub fn is_telegram_token(s: &str) -> bool {
    s.split_once(':').is_some_and(|(id, key)| {
        (5..=12).contains(&id.len())
            && id.bytes().all(|b| b.is_ascii_digit())
            && (30..=64).contains(&key.len())
            && key
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    })
}

fn is_hex_id(s: &str, prefix: &str) -> bool {
    s.strip_prefix(prefix).is_some_and(|h| {
        h.len() == 32
            && h.bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    })
}

fn webhook_under(url: &str, prefixes: &[&str]) -> bool {
    https_target(url).is_some()
        && prefixes
            .iter()
            .any(|p| url.strip_prefix(p).is_some_and(|rest| !rest.is_empty()))
}

/// A Slack incoming webhook: `https://hooks.slack.com/services/…`.
pub fn is_slack_webhook(url: &str) -> bool {
    webhook_under(url, &["https://hooks.slack.com/services/"])
}

/// A Discord channel webhook: `https://discord.com/api/webhooks/<id>/<token>`.
pub fn is_discord_webhook(url: &str) -> bool {
    webhook_under(
        url,
        &[
            "https://discord.com/api/webhooks/",
            "https://discordapp.com/api/webhooks/",
        ],
    )
}

/// An ntfy topic name.
pub fn is_ntfy_topic(s: &str) -> bool {
    (1..=64).contains(&s.len())
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// `{ endpoint, p256dh, auth, label }` as a browser sends it: the push service's address, the
/// browser's public key and secret in URL-safe base64, and a name for the lists.
pub fn parse_subscription(body: &Value) -> Result<(PushSubscription, String)> {
    let fields = ["auth", "endpoint", "label", "p256dh"];
    let o = body
        .as_object()
        .filter(|o| keys_within(o, &fields, &[]))
        .ok_or_else(|| invalid("a browser needs endpoint, p256dh, auth and label"))?;
    let key = |name: &str, length: usize| {
        o[name].as_str().filter(|k| {
            k.len() == length
                && k.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        })
    };
    let endpoint = o["endpoint"]
        .as_str()
        .filter(|u| is_webhook_url(u))
        .ok_or_else(|| {
            invalid("the browser's push address must be an https URL on a public host")
        })?;
    // 65 bytes of an uncompressed P-256 point and 16 random bytes, without padding.
    let (Some(p256dh), Some(auth)) = (key("p256dh", 87), key("auth", 22)) else {
        return Err(invalid("the browser's push keys are not valid"));
    };
    let label = o["label"]
        .as_str()
        .map(str::trim)
        .filter(|l| text_ok(l, 64))
        .ok_or_else(|| invalid("label must be 1 to 64 characters"))?;
    let subscription = PushSubscription {
        endpoint: endpoint.to_owned(),
        p256dh: p256dh.to_owned(),
        auth: auth.to_owned(),
    };
    Ok((subscription, label.to_owned()))
}

/// A provider credential: printable ASCII without spaces.
fn token_ok(s: &str) -> bool {
    (8..=512).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_graphic())
}

fn list_of(
    v: &Value,
    max: usize,
    what: &str,
    check: impl Fn(&str) -> Option<String>,
) -> Result<Vec<String>> {
    let msg = format!("{what} must list 1 to {max} distinct entries");
    let list = v
        .as_array()
        .filter(|l| (1..=max).contains(&l.len()))
        .ok_or_else(|| invalid(msg.clone()))?;
    let mut out: Vec<String> = Vec::with_capacity(list.len());
    for item in list {
        let value = item
            .as_str()
            .and_then(&check)
            .ok_or_else(|| invalid(format!("an entry of {what} is invalid")))?;
        if out.contains(&value) {
            return Err(invalid(msg));
        }
        out.push(value);
    }
    Ok(out)
}

fn kind_of(type_name: &str, settings: &Value) -> Result<ChannelKind> {
    let o = settings
        .as_object()
        .ok_or_else(|| invalid("settings must be an object"))?;
    let shape = |keys: &[&str]| {
        keys_within(o, keys, &[]).then_some(()).ok_or_else(|| {
            invalid(format!(
                "{type_name} settings take {} only",
                keys.join(", ")
            ))
        })
    };
    match type_name {
        "email" => {
            shape(&["addresses"])?;
            Ok(ChannelKind::Email {
                addresses: list_of(&o["addresses"], 10, "addresses", |s| {
                    xpanel_core::validation::assert_email(s, "address")
                        .ok()
                        .map(|e| e.to_ascii_lowercase())
                })?,
            })
        }
        "telegram" => {
            shape(&["chatId"])?;
            let chat = o["chatId"]
                .as_str()
                .map(str::trim)
                .filter(|c| is_telegram_chat(c))
                .ok_or_else(|| {
                    invalid("chatId must be a numeric chat id or a public @channel name")
                })?;
            Ok(ChannelKind::Telegram {
                chat_id: chat.to_owned(),
            })
        }
        "sms" => {
            shape(&["provider", "to"])?;
            let to = list_of(&o["to"], 5, "to", |s| is_e164(s).then(|| s.to_owned()))?;
            let p = o["provider"]
                .as_object()
                .ok_or_else(|| invalid("provider must be an object"))?;
            let provider = match p.get("name").and_then(Value::as_str) {
                Some("twilio") if keys_within(p, &["accountSid", "from", "name"], &[]) => {
                    let sid = p["accountSid"]
                        .as_str()
                        .filter(|s| is_hex_id(s, "AC"))
                        .ok_or_else(|| invalid("accountSid must be AC and 32 hex digits"))?;
                    let from = p["from"]
                        .as_str()
                        .filter(|s| is_e164(s) || is_hex_id(s, "MG"))
                        .ok_or_else(|| {
                            invalid(
                                "from must be a number in +E.164 form or a messaging service id",
                            )
                        })?;
                    SmsProvider::Twilio {
                        account_sid: sid.to_owned(),
                        from: from.to_owned(),
                    }
                }
                Some("http") if keys_within(p, &["name", "url"], &[]) => SmsProvider::Http {
                    url: p["url"]
                        .as_str()
                        .filter(|u| is_webhook_url(u))
                        .ok_or_else(|| invalid("the gateway needs an https URL on a public host"))?
                        .to_owned(),
                },
                _ => {
                    return Err(invalid(
                        "provider must be twilio (accountSid, from) or http (url)",
                    ));
                }
            };
            Ok(ChannelKind::Sms { provider, to })
        }
        "slack" => {
            shape(&[])?;
            Ok(ChannelKind::Slack {})
        }
        "discord" => {
            shape(&[])?;
            Ok(ChannelKind::Discord {})
        }
        "webhook" => {
            shape(&["url"])?;
            Ok(ChannelKind::Webhook {
                url: o["url"]
                    .as_str()
                    .filter(|u| is_webhook_url(u))
                    .ok_or_else(|| {
                        invalid(
                            "the webhook needs an https URL on a public host, off the panel ports",
                        )
                    })?
                    .to_owned(),
            })
        }
        "ntfy" => {
            shape(&["server", "topic"])?;
            let server = o["server"]
                .as_str()
                .map(|u| u.strip_suffix('/').unwrap_or(u))
                .filter(|u| is_webhook_url(u))
                .filter(|u| {
                    u.strip_prefix("https://")
                        .is_some_and(|host| !host.contains(['/', '?']))
                })
                .ok_or_else(|| {
                    invalid("the ntfy server needs an https address on a public host without a path, such as https://ntfy.sh")
                })?;
            let topic = o["topic"]
                .as_str()
                .map(str::trim)
                .filter(|t| is_ntfy_topic(t))
                .ok_or_else(|| {
                    invalid("topic must be 1 to 64 letters, digits, hyphens or underscores")
                })?;
            Ok(ChannelKind::Ntfy {
                server: server.to_owned(),
                topic: topic.to_owned(),
            })
        }
        "browser" => {
            shape(&[])?;
            Ok(ChannelKind::Browser { browsers: vec![] })
        }
        _ => Err(invalid(
            "type must be email, telegram, sms, webhook, slack, discord, ntfy or browser",
        )),
    }
}

/// A secret as sent: `None` keeps the saved one, `Some(None)` removes it, `Some(Some(v))` sets it.
pub type SecretInput = Option<Option<String>>;

fn secret_of(kind: &ChannelKind, value: Option<&Value>) -> Result<SecretInput> {
    let Some(value) = value else {
        return Ok(None);
    };
    let Some(field) = kind.secret_field().filter(|f| *f != "signingKey") else {
        return Err(invalid(format!(
            "a {} channel takes no secret; the server makes the webhook signing key",
            kind.type_name()
        )));
    };
    if value.is_null() {
        return Ok(Some(None));
    }
    let raw = value
        .as_object()
        .filter(|o| keys_within(o, &[field], &[]))
        .and_then(|o| o[field].as_str())
        .map(str::trim)
        .ok_or_else(|| {
            invalid(format!(
                "secret must be an object with {field} only, or null"
            ))
        })?;
    let ok = match kind {
        ChannelKind::Telegram { .. } => is_telegram_token(raw),
        ChannelKind::Slack {} => is_slack_webhook(raw),
        ChannelKind::Discord {} => is_discord_webhook(raw),
        _ => token_ok(raw),
    };
    if !ok {
        return Err(invalid(format!(
            "the {field} is not in the provider's format"
        )));
    }
    Ok(Some(Some(raw.to_owned())))
}

/// A channel create (`existing` is `None`) or update, and its secret. The type cannot change, and
/// a browser channel keeps its browsers.
pub fn parse_channel(
    body: &Value,
    existing: Option<&Channel>,
    account_scope: bool,
    id: &str,
    by: &str,
    now: &str,
) -> Result<(Channel, SecretInput)> {
    let required = [
        "categories",
        "enabled",
        "minSeverity",
        "name",
        "settings",
        "type",
    ];
    let o = body
        .as_object()
        .filter(|o| keys_within(o, &required, &["accounts", "escalation", "secret"]))
        .ok_or_else(|| {
            invalid("type, name, enabled, minSeverity, categories and settings are required; accounts, escalation and secret are optional")
        })?;
    let type_name = o["type"].as_str().unwrap_or_default();
    if let Some(e) = existing
        && e.kind.type_name() != type_name
    {
        return Err(invalid("a channel's type cannot change; add a new channel"));
    }
    let mut kind = kind_of(type_name, &o["settings"])?;
    if let (ChannelKind::Browser { .. }, Some(e)) = (&kind, existing) {
        kind = e.kind.clone();
    }
    let name = o["name"]
        .as_str()
        .map(str::trim)
        .filter(|n| text_ok(n, 64))
        .ok_or_else(|| invalid("name must be 1 to 64 characters"))?;
    let min_severity = o["minSeverity"]
        .as_str()
        .and_then(Severity::parse)
        .ok_or_else(|| invalid("minSeverity must be info, warning or critical"))?;
    let msg = "categories must list security, monitoring or both";
    let list = o["categories"]
        .as_array()
        .filter(|l| !l.is_empty())
        .ok_or_else(|| invalid(msg))?;
    let mut categories = Vec::new();
    for c in list {
        match c.as_str().and_then(Category::parse) {
            Some(c) if !categories.contains(&c) => categories.push(c),
            _ => return Err(invalid(msg)),
        }
    }
    categories.sort();
    let flag = |key: &str| match o.get(key) {
        None => Ok(false),
        Some(Value::Bool(b)) => Ok(*b),
        Some(_) => Err(invalid(format!("{key} must be a boolean"))),
    };
    let accounts = flag("accounts")?;
    if accounts && account_scope {
        return Err(invalid(
            "accounts applies to administrators; an account receives its own alerts",
        ));
    }
    let secret = secret_of(&kind, o.get("secret"))?;
    Ok((
        Channel {
            id: id.to_owned(),
            name: name.to_owned(),
            enabled: o["enabled"]
                .as_bool()
                .ok_or_else(|| invalid("enabled must be a boolean"))?,
            min_severity,
            categories,
            escalation: flag("escalation")?,
            accounts,
            kind,
            created_at: existing.map_or_else(|| now.to_owned(), |e| e.created_at.clone()),
            updated_at: now.to_owned(),
            updated_by: by.to_owned(),
        },
        secret,
    ))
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
    fn rules_saved_before_a_rule_existed_still_load() {
        let mut rules = default_rules();
        rules[0].enabled = false;
        rules.retain(|r| r.id != "mail-queue");
        let file =
            json!({ "rules": rules, "updatedAt": "2026-12-01T00:00:00.000Z", "updatedBy": "root" });
        let read = read_saved_rules(&file).expect("the saved rules").rules;
        assert_eq!(read.len(), default_rules().len());
        assert!(!read[0].enabled);
        assert!(read.iter().any(|r| r.id == "mail-queue" && r.enabled));
    }

    #[test]
    fn rules_parse_only_every_saved_rule_in_order_inside_bounds() {
        let ok = serde_json::to_value(default_rules()).unwrap();
        assert_eq!(parse_rules(&ok).unwrap()[0].threshold, Some(1.0));
        assert!(
            parse_rules(&ok)
                .unwrap()
                .iter()
                .all(|r| r.id != "ssh-login"),
            "the SSH page switches the sign-in rule"
        );
        let mut bad = ok.clone();
        bad[0]["threshold"] = json!(1.25);
        assert!(parse_rules(&bad).is_err());
        let mut bad = ok.clone();
        bad[5]["threshold"] = json!(3);
        assert!(parse_rules(&bad).is_err());
        let mut bad = ok.clone();
        bad[7]["threshold"] = json!(30);
        assert!(parse_rules(&bad).is_err());
        let mut raised = ok.clone();
        raised[10]["severity"] = json!("critical");
        assert_eq!(
            parse_rules(&raised).unwrap()[10].severity,
            Some(Severity::Critical)
        );
        raised[10]["severity"] = json!("urgent");
        assert!(parse_rules(&raised).is_err());
        let mut swapped = ok.clone();
        swapped.as_array_mut().unwrap().swap(0, 1);
        assert!(parse_rules(&swapped).is_err());
        assert_eq!(RULES.iter().filter(|r| r.ssh_switch).count(), 1);
        for (i, id) in HEALTH_RULE_IDS.iter().enumerate() {
            assert_eq!(RULES[i].id, *id);
        }
    }

    #[test]
    fn policy_parses_quiet_hours_escalation_and_account_mutes() {
        let p = parse_policy(
            &json!({ "quiet": { "start": "22:00", "end": "06:00", "allowCritical": true },
                     "escalateAfterMinutes": 30, "muted": ["account-disk"] }),
            true,
        )
        .unwrap();
        assert_eq!(p.escalate_after_minutes, Some(30));
        let q = p.quiet.as_ref();
        assert!(in_quiet_window(q, 23 * 60) && in_quiet_window(q, 60));
        assert!(!in_quiet_window(q, 12 * 60) && !in_quiet_window(None, 60));
        let quiet = |start: &str, end: &str| {
            json!({ "quiet": { "start": start, "end": end, "allowCritical": true },
                    "escalateAfterMinutes": null, "muted": [] })
        };
        for bad in [
            quiet("22:00", "22:00"),
            quiet("24:00", "06:00"),
            quiet("2:00", "06:00"),
            json!({ "quiet": null, "escalateAfterMinutes": 2, "muted": [] }),
            json!({ "quiet": null, "escalateAfterMinutes": null, "muted": ["load", "load"] }),
            json!({ "quiet": null, "escalateAfterMinutes": null, "muted": ["nope"] }),
            json!({ "quiet": null, "muted": [] }),
        ] {
            assert!(parse_policy(&bad, false).is_err(), "{bad}");
        }
        let server_rule = json!({ "quiet": null, "escalateAfterMinutes": null, "muted": ["load"] });
        assert!(parse_policy(&server_rule, false).is_ok());
        assert!(parse_policy(&server_rule, true).is_err());
    }

    fn channel(body: Value, account: bool) -> Result<(Channel, SecretInput)> {
        parse_channel(
            &body,
            None,
            account,
            "chn_1",
            "root",
            "2026-12-21T10:00:00.000Z",
        )
    }

    fn base(t: &str, settings: Value) -> Value {
        json!({ "type": t, "name": "Ops", "enabled": true, "minSeverity": "warning",
                "categories": ["security", "monitoring"], "settings": settings })
    }

    #[test]
    fn channels_parse_strictly_and_keep_secrets_apart() {
        let (email, secret) = channel(
            base("email", json!({ "addresses": ["Ops@Example.com"] })),
            true,
        )
        .unwrap();
        assert_eq!(
            email.kind,
            ChannelKind::Email {
                addresses: vec!["ops@example.com".into()]
            }
        );
        assert_eq!(secret, None);
        let saved = serde_json::to_value(&email).unwrap();
        assert_eq!(saved["type"], "email");
        assert_eq!(saved["settings"]["addresses"][0], "ops@example.com");
        assert_eq!(serde_json::from_value::<Channel>(saved).unwrap(), email);
        let mut tg = base("telegram", json!({ "chatId": "-100123" }));
        tg["secret"] = json!({ "botToken": format!("123456:{}", "A".repeat(35)) });
        let (tg, secret) = channel(tg, false).unwrap();
        assert_eq!(tg.kind.secret_field(), Some("botToken"));
        assert!(matches!(secret, Some(Some(_))));
        let mut sms = base(
            "sms",
            json!({ "to": ["+970599000000"], "provider": { "name": "twilio",
                    "accountSid": format!("AC{}", "a".repeat(32)), "from": "+15005550006" } }),
        );
        sms["secret"] = json!({ "authToken": "f".repeat(32) });
        let (sms, _) = channel(sms, false).unwrap();
        assert_eq!(sms.kind.hourly_limit(), 5);
        let gateway = base(
            "sms",
            json!({ "to": ["+15005550006"], "provider": { "name": "http", "url": "https://sms.example.com/send" } }),
        );
        assert!(channel(gateway, false).is_ok());
        let hook = base("webhook", json!({ "url": "https://hooks.example.com/x" }));
        assert!(channel(hook.clone(), false).is_ok());
        let mut keyed = hook.clone();
        keyed["secret"] = json!({ "signingKey": "x".repeat(40) });
        assert!(
            channel(keyed, false).is_err(),
            "the server makes webhook keys"
        );
        let mut admin = hook;
        admin["accounts"] = json!(true);
        assert!(channel(admin.clone(), false).unwrap().0.accounts);
        assert!(channel(admin, true).is_err());
        for bad in [
            base("email", json!({ "addresses": [] })),
            base(
                "email",
                json!({ "addresses": ["a@example.com", "A@example.com"] }),
            ),
            base("telegram", json!({ "chatId": "@ab" })),
            base(
                "sms",
                json!({ "to": ["0599000000"], "provider": { "name": "http", "url": "https://sms.example.com/" } }),
            ),
            base(
                "sms",
                json!({ "to": ["+15005550006"], "provider": { "name": "http", "url": "https://10.0.0.1/" } }),
            ),
            base(
                "webhook",
                json!({ "url": "https://panel.example.com:2087/x" }),
            ),
            base("pager", json!({})),
        ] {
            assert!(channel(bad.clone(), false).is_err(), "{bad}");
        }
        let mut bad_token = base("telegram", json!({ "chatId": "42" }));
        bad_token["secret"] = json!({ "botToken": "not-a-token" });
        assert!(channel(bad_token, false).is_err());
        let retype = base("webhook", json!({ "url": "https://hooks.example.com/x" }));
        assert!(parse_channel(&retype, Some(&email), false, "chn_1", "root", "t").is_err());
        assert!(email.wants(Severity::Critical, Category::Security, false));
        assert!(!email.wants(Severity::Info, Category::Security, false));
        assert!(!email.wants(Severity::Critical, Category::Security, true));
    }

    #[test]
    fn slack_and_discord_keep_their_webhook_url_as_the_secret() {
        let mut slack = base("slack", json!({}));
        slack["secret"] = json!({ "webhookUrl": "https://hooks.slack.com/services/T0/B0/x" });
        let (c, secret) = channel(slack, false).unwrap();
        assert_eq!(c.kind, ChannelKind::Slack {});
        assert_eq!(c.kind.secret_field(), Some("webhookUrl"));
        assert!(matches!(secret, Some(Some(_))));
        let saved = serde_json::to_value(&c).unwrap();
        assert_eq!(saved["type"], "slack");
        assert_eq!(saved["settings"], json!({}));
        assert!(!saved.to_string().contains("hooks.slack.com"));
        assert_eq!(serde_json::from_value::<Channel>(saved).unwrap(), c);
        let mut discord = base("discord", json!({}));
        discord["secret"] = json!({ "webhookUrl": "https://discord.com/api/webhooks/1/abc" });
        assert_eq!(
            channel(discord, false).unwrap().0.kind,
            ChannelKind::Discord {}
        );
        for (t, url) in [
            ("slack", "https://discord.com/api/webhooks/1/abc"),
            ("slack", "https://hooks.slack.com/services/"),
            ("slack", "http://hooks.slack.com/services/T0/B0/x"),
            (
                "discord",
                "https://discord.com.evil.example/api/webhooks/1/abc",
            ),
            ("discord", "https://u@discord.com/api/webhooks/1/abc"),
        ] {
            let mut bad = base(t, json!({}));
            bad["secret"] = json!({ "webhookUrl": url });
            assert!(channel(bad, false).is_err(), "{t} {url}");
        }
        assert!(
            channel(
                base(
                    "slack",
                    json!({ "url": "https://hooks.slack.com/services/x" })
                ),
                false
            )
            .is_err()
        );
    }

    #[test]
    fn ntfy_takes_a_public_server_a_topic_and_an_optional_token() {
        let ntfy =
            |server: &str, topic: &str| base("ntfy", json!({ "server": server, "topic": topic }));
        let (c, secret) = channel(ntfy("https://ntfy.sh/", "ops-7Kd"), true).unwrap();
        assert_eq!(
            c.kind,
            ChannelKind::Ntfy {
                server: "https://ntfy.sh".into(),
                topic: "ops-7Kd".into()
            }
        );
        assert!(secret.is_none() && c.kind.configured(false));
        let mut keyed = ntfy("https://ntfy.example.com:8443", "ops");
        keyed["secret"] = json!({ "accessToken": "tk_0123456789" });
        let (keyed, secret) = channel(keyed, false).unwrap();
        assert_eq!(secret, Some(Some("tk_0123456789".into())));
        assert_ne!(
            keyed.kind.secret_binding(),
            c.kind.secret_binding(),
            "a token never goes to another server"
        );
        for (server, topic) in [
            ("http://ntfy.sh", "ops"),
            ("https://10.0.0.1", "ops"),
            ("https://ntfy.sh/ops", "ops"),
            ("https://ntfy.sh?x=1", "ops"),
            ("https://ntfy.sh", ""),
            ("https://ntfy.sh", "a/b"),
            ("https://ntfy.sh", "a b"),
        ] {
            assert!(
                channel(ntfy(server, topic), false).is_err(),
                "{server} {topic}"
            );
        }
    }

    #[test]
    fn a_browser_channel_keeps_its_browsers_through_an_update() {
        let (mut c, _) = channel(base("browser", json!({})), true).unwrap();
        assert!(!c.kind.configured(false) && c.kind.secret_field().is_none());
        let browser = Browser {
            id: "br_1".into(),
            label: "Firefox on Linux".into(),
            added_by: "root".into(),
            added_at: "t".into(),
        };
        c.kind = ChannelKind::Browser {
            browsers: vec![browser],
        };
        assert!(c.kind.configured(false));
        let update = base("browser", json!({}));
        let (kept, _) = parse_channel(&update, Some(&c), true, "chn_1", "root", "t").unwrap();
        assert_eq!(kept.kind, c.kind);
        let forged = base("browser", json!({ "browsers": [] }));
        assert!(parse_channel(&forged, Some(&c), true, "chn_1", "root", "t").is_err());
    }

    #[test]
    fn a_push_subscription_is_a_public_https_address_and_two_keys() {
        let sent = |endpoint: &str, p256dh: &str, auth: &str, label: &str| json!({ "endpoint": endpoint, "p256dh": p256dh, "auth": auth, "label": label });
        let (key, auth) = (format!("B{}", "a".repeat(86)), "a".repeat(22));
        let at = "https://push.example.net/w/1";
        let (s, label) = parse_subscription(&sent(at, &key, &auth, " Safari on iPhone ")).unwrap();
        assert_eq!(
            (s.endpoint.as_str(), label.as_str()),
            (at, "Safari on iPhone")
        );
        for bad in [
            sent("http://push.example.net/w/1", &key, &auth, "x"),
            sent("https://192.168.1.4/w/1", &key, &auth, "x"),
            sent("https://localhost/w/1", &key, &auth, "x"),
            sent(at, "short", &auth, "x"),
            sent(at, &key, &format!("{}=", "a".repeat(21)), "x"),
            sent(at, &key, &auth, ""),
            json!({ "endpoint": at }),
        ] {
            assert!(parse_subscription(&bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_secret_is_bound_to_its_field_and_receiver() {
        let twilio = |sid: &str| ChannelKind::Sms {
            provider: SmsProvider::Twilio {
                account_sid: sid.into(),
                from: "+15005550006".into(),
            },
            to: vec!["+15005550001".into()],
        };
        let gateway = |url: &str| ChannelKind::Sms {
            provider: SmsProvider::Http { url: url.into() },
            to: vec!["+15005550001".into()],
        };
        let hook = |url: &str| ChannelKind::Webhook { url: url.into() };
        let sid = format!("AC{}", "a".repeat(32));
        assert_eq!(twilio(&sid).secret_binding(), twilio(&sid).secret_binding());
        assert_ne!(
            twilio(&sid).secret_binding(),
            twilio(&format!("AC{}", "b".repeat(32))).secret_binding()
        );
        assert_ne!(
            twilio(&sid).secret_binding(),
            gateway("https://sms.example.com/send").secret_binding()
        );
        assert_eq!(
            gateway("https://sms.example.com/a").secret_binding(),
            gateway("https://SMS.example.com:443/b").secret_binding(),
            "the same receiver on another path"
        );
        assert_ne!(
            gateway("https://sms.example.com/a").secret_binding(),
            gateway("https://sms.example.net/a").secret_binding()
        );
        assert_ne!(
            hook("https://a.example.com/x").secret_binding(),
            hook("https://a.example.com:8443/x").secret_binding()
        );
        let telegram = |chat: &str| ChannelKind::Telegram {
            chat_id: chat.into(),
        };
        assert_eq!(
            telegram("1").secret_binding(),
            telegram("2").secret_binding()
        );
        assert_eq!(
            ChannelKind::Email { addresses: vec![] }.secret_binding(),
            None
        );
    }

    #[test]
    fn addresses_and_numbers_follow_their_standards() {
        assert!(is_e164("+15005550006") && !is_e164("+05005550006") && !is_e164("15005550006"));
        assert!(
            is_telegram_chat("42")
                && is_telegram_chat("-1001234")
                && is_telegram_chat("@xpanel_ops")
        );
        assert!(!is_telegram_chat("@1abcd") && !is_telegram_chat("--1"));
        assert!(is_webhook_url("https://hooks.example.com/x"));
        for bad in [
            "http://hooks.example.com/x",
            "https://127.0.0.1/x",
            "https://localhost/x",
            "https://u:p@hooks.example.com/",
        ] {
            assert!(!is_webhook_url(bad), "{bad}");
        }
    }
}
