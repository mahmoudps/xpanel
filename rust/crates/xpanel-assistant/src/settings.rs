//! The assistant's saved settings and the day's spend, as the server keeps them in files.

use serde::{Deserialize, Serialize};

use crate::provider::{Model, Provider, Usage};
use crate::specialty::Specialty;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Budget {
    /// Tokens, input and output, all runs of one UTC day.
    pub daily_tokens: u64,
    /// List-price cost in micro-USD, all runs of one UTC day.
    pub daily_cost: u64,
    /// Model requests in one run.
    pub max_steps: u32,
    /// Output tokens of one model request.
    pub max_output_tokens: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Owner {
    pub principal_id: String,
    pub username: String,
    pub role: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Autorun {
    pub enabled: bool,
    pub every_hours: u32,
    pub specialties: Vec<Specialty>,
    /// What the scheduled check looks at, in the operator's words; empty for a general check.
    pub task: String,
    /// Whose access a scheduled run uses: the operator who last saved the schedule.
    #[serde(default)]
    pub owner: Option<Owner>,
    #[serde(default)]
    pub last_run_at: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ReviewSettings {
    /// A local schedule independent of provider access and spend.
    pub enabled: bool,
    pub every_hours: u32,
    pub share: bool,
}

impl Default for ReviewSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            every_hours: 1,
            share: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Settings {
    /// The provider switch stops model runs at their next step. Local reviews do not use a model.
    pub enabled: bool,
    pub provider: Provider,
    pub model: String,
    /// The provider key sealed with the server secret, hex; never shown or logged.
    #[serde(default)]
    pub key_sealed: Option<String>,
    /// API token scopes a run's token gets, within the operator's role.
    pub scopes: Vec<String>,
    /// Operation ids (`module.fn`) that may run without approval in Fix and Autorun runs.
    pub allow_list: Vec<String>,
    pub specialties: Vec<Specialty>,
    /// The answer language, `en` or `ar`.
    pub language: String,
    pub budget: Budget,
    pub autorun: Autorun,
    #[serde(default)]
    pub review: ReviewSettings,
    /// Hermes asks this provider first and its local model when the provider does not answer.
    #[serde(default)]
    pub hermes: bool,
    #[serde(default)]
    pub updated_at: Option<String>,
    #[serde(default)]
    pub updated_by: Option<String>,
}

impl Default for Settings {
    fn default() -> Self {
        let provider = Provider::Anthropic;
        Self {
            enabled: false,
            provider,
            model: provider.default_model().id.to_owned(),
            key_sealed: None,
            scopes: Vec::new(),
            allow_list: Vec::new(),
            specialties: vec![Specialty::Server],
            language: "en".into(),
            budget: Budget {
                daily_tokens: 2_000_000,
                daily_cost: 5_000_000,
                max_steps: 24,
                max_output_tokens: 8_000,
            },
            review: ReviewSettings::default(),
            hermes: false,
            autorun: Autorun {
                enabled: false,
                every_hours: 24,
                specialties: vec![Specialty::Server, Specialty::Security],
                task: String::new(),
                owner: None,
                last_run_at: None,
            },
            updated_at: None,
            updated_by: None,
        }
    }
}

fn is_scope(s: &str) -> bool {
    s.split_once(':').is_some_and(|(res, access)| {
        (1..=64).contains(&res.len())
            && res
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
            && matches!(access, "read" | "write" | "*")
    })
}

/// An operation id as the contract names them, `module.fn`.
pub fn is_operation_id(s: &str) -> bool {
    (3..=120).contains(&s.len())
        && s.split_once('.')
            .is_some_and(|(m, f)| !m.is_empty() && !f.is_empty())
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

impl Settings {
    pub fn model_info(&self) -> Option<&'static Model> {
        self.provider.model(&self.model)
    }

    /// Checks everything that does not need the API contract; scopes and the allow-list are
    /// checked against the operator's role and the contract by the API.
    pub fn validate(&self) -> Result<(), String> {
        let model = self.model_info().ok_or_else(|| {
            format!(
                "{} is not a {} model this panel knows",
                self.model,
                self.provider.label()
            )
        })?;
        let b = &self.budget;
        if !(10_000..=100_000_000).contains(&b.daily_tokens) {
            return Err("the daily token budget must be from 10,000 to 100,000,000".into());
        }
        if !(10_000..=1_000_000_000).contains(&b.daily_cost) {
            return Err("the daily cost budget must be from 0.01 to 1,000 USD".into());
        }
        if !(1..=60).contains(&b.max_steps) {
            return Err("model requests per run must be from 1 to 60".into());
        }
        if b.max_output_tokens < 1_024 || b.max_output_tokens > model.max_output.min(64_000) {
            return Err(format!(
                "output tokens per request must be from 1,024 to {}",
                model.max_output.min(64_000)
            ));
        }
        if self.scopes.len() > 200 || !self.scopes.iter().all(|s| is_scope(s)) {
            return Err("scopes must be resource:read, resource:write or resource:*".into());
        }
        if self.allow_list.len() > 200 || !self.allow_list.iter().all(|s| is_operation_id(s)) {
            return Err("the allow-list holds operation ids such as module.fn".into());
        }
        if self.specialties.is_empty() || self.autorun.specialties.is_empty() {
            return Err("choose at least one role".into());
        }
        if !matches!(self.language.as_str(), "en" | "ar") {
            return Err("the language must be en or ar".into());
        }
        if !(1..=168).contains(&self.autorun.every_hours)
            || !(1..=168).contains(&self.review.every_hours)
        {
            return Err("scheduled checks run every 1 to 168 hours".into());
        }
        if self.review.share && !self.can_share_review() {
            return Err("sharing a review requires an enabled provider and server:read".into());
        }
        if self.hermes && !self.enabled {
            return Err("Hermes needs an enabled provider".into());
        }
        if self.autorun.task.chars().count() > 2_000 {
            return Err("the scheduled task is at most 2,000 characters".into());
        }
        Ok(())
    }

    /// The model Hermes asks first, when the operator chose the provider for it.
    pub fn hermes_model(&self) -> Option<&'static Model> {
        (self.enabled && self.hermes && self.key_sealed.is_some())
            .then(|| self.model_info())
            .flatten()
    }

    pub fn can_share_review(&self) -> bool {
        self.enabled && self.review.share && self.scopes.iter().any(|s| s == "server:read")
    }

    /// Whether a scheduled run is due at `now_ms`, given when the last one started.
    pub fn autorun_due(&self, last_ms: Option<i64>, now_ms: i64) -> bool {
        self.enabled
            && self.autorun.enabled
            && self.autorun.owner.is_some()
            && last_ms.is_none_or(|l| now_ms - l >= i64::from(self.autorun.every_hours) * 3_600_000)
    }
}

/// What one UTC day spent.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Spend {
    /// `YYYY-MM-DD`.
    pub day: String,
    pub tokens: u64,
    /// Micro-USD at list prices.
    pub cost: u64,
    pub requests: u64,
}

impl Spend {
    /// The day's spend as of `today`: a spend of an earlier day starts over.
    pub fn on(self, today: &str) -> Self {
        if self.day == today {
            self
        } else {
            Self {
                day: today.to_owned(),
                ..Self::default()
            }
        }
    }

    pub fn add(&mut self, usage: &Usage, model: &Model) {
        self.tokens += usage.total();
        self.cost += usage.cost(model);
        self.requests += 1;
    }

    /// Why no further request may be sent today, if the budget is spent.
    pub fn exhausted(&self, budget: &Budget) -> Option<String> {
        if self.tokens >= budget.daily_tokens {
            Some(format!(
                "today's token budget is spent ({} of {})",
                self.tokens, budget.daily_tokens
            ))
        } else if self.cost >= budget.daily_cost {
            Some(format!(
                "today's cost budget is spent ({:.2} of {:.2} USD)",
                self.cost as f64 / 1e6,
                budget.daily_cost as f64 / 1e6
            ))
        } else {
            None
        }
    }
}
