//! Server-to-server transfer sessions with another xPanel server as the source, reached through
//! its root API token. A session is a reducer over explicit steps: created, then connected and
//! inventoried by discovery, then selected (with the conflicts against this server's accounts,
//! domains, uids and plans), resolved and reviewed. The review is the dry run: exactly what a run
//! would create, rename, map and skip, bound by its digest.
//!
//! Discovery reads `GET /api/transfers/source/inventory` on the source through the host (the
//! token stays sealed until then and travels only on curl's standard input); this server answers
//! the same route for its own accounts. A confirmed review runs in `transfer_runs`: the session
//! is `applying` while it runs, with each account's phase in `progress` and its outcome in
//! `results`.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Mutex;

use axum::http::Method;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use uuid::Uuid;
use xpanel_core::domain_names::{NameClash, name_clash};
use xpanel_core::{AccountStatus, ErrorCode, XpanelError};
use xpanel_state::StateStore;
use xpanel_state::validate::panel_config_revision;

use crate::AppState;
use crate::routes::{ApiError, CallerContext};

const DOC: &str = "transfers/sessions.json";
const CREDENTIALS: &str = "transfers/credentials.json";
const MAX_SESSIONS: usize = 500;
const MAX_ACCOUNTS: usize = 5000;
pub(crate) const MAX_DOMAINS: usize = 5000;
const MAX_LOG: usize = 5000;

static DOC_LOCK: Mutex<()> = Mutex::new(());

type Result<T> = xpanel_core::Result<T>;

fn fail(code: ErrorCode, message: impl Into<String>) -> XpanelError {
    XpanelError::with_detail(
        code,
        message,
        [("stateChanged".to_owned(), json!(false))].into(),
    )
}

fn invalid(message: impl Into<String>) -> XpanelError {
    fail(ErrorCode::Validation, message)
}

fn short(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Auth {
    pub kind: String,
    pub url: String,
    pub token_id: String,
    pub tls_fingerprint: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct SourceIdentity {
    pub hostname: String,
    pub version: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct SourceAccount {
    pub username: String,
    pub uid: u64,
    pub primary_domain: String,
    pub domains: Vec<String>,
    pub plan: String,
    pub disk_bytes: u64,
    /// Every database of the account, MariaDB and PostgreSQL.
    pub databases: Vec<String>,
    /// How many of `databases` are PostgreSQL; a source of an earlier version does not say.
    pub postgresql_databases: Option<u64>,
    pub mailboxes: u64,
    pub php_versions: Vec<String>,
    /// Observed address role, never inferred from plan entitlement or a count of sites.
    pub dedicated_ipv4: Option<bool>,
    /// Maximum TTL for address and MX records saved on the primary zone, if present.
    pub primary_zone_ttl: Option<u32>,
    /// Kinds of settings the account has that no transfer carries ([`left_behind`]).
    pub left_behind: Option<Vec<String>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SourcePlan {
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Inventory {
    pub accounts: Vec<SourceAccount>,
    pub plans: Vec<SourcePlan>,
}

/// What already exists on this server.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub(crate) struct LocalInventory {
    pub usernames: Vec<String>,
    pub domains: Vec<String>,
    pub uids: Vec<u64>,
    pub plans: Vec<String>,
}

impl LocalInventory {
    /// The plan here that `name` is: that name, or one that differs in capitals only, as the
    /// store keeps no two of those.
    fn plan(&self, name: &str) -> Option<&String> {
        let same = |p: &&String| p.eq_ignore_ascii_case(name);
        let exact = self.plans.iter().find(|p| *p == name);
        exact.or_else(|| self.plans.iter().find(same))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub(crate) struct Selection {
    pub accounts: Vec<String>,
    pub plans: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Conflict {
    pub id: String,
    pub kind: String,
    /// The source account, or the plan name of a plan conflict.
    pub subject: String,
    pub value: String,
    pub choices: Vec<String>,
    pub detail: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "kebab-case")]
pub(crate) enum Resolution {
    Rename { to: String },
    Skip,
    NewUid,
    DropDomain,
    MapPlan { to: String },
}

impl Resolution {
    fn action(&self) -> &'static str {
        match self {
            Self::Rename { .. } => "rename",
            Self::Skip => "skip",
            Self::NewUid => "new-uid",
            Self::DropDomain => "drop-domain",
            Self::MapPlan { .. } => "map-plan",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct LogEntry {
    pub at: String,
    pub event: String,
    pub detail: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Session {
    pub id: String,
    pub actor: String,
    pub created_at: String,
    pub updated_at: String,
    pub state: String,
    pub auth: Auth,
    pub source: Option<SourceIdentity>,
    pub inventory: Option<Inventory>,
    pub local: Option<LocalInventory>,
    pub selection: Selection,
    pub conflicts: Vec<Conflict>,
    pub resolutions: BTreeMap<String, Resolution>,
    pub review_digest: Option<String>,
    pub log: Vec<LogEntry>,
    pub error: Option<String>,
    #[serde(default)]
    pub progress: BTreeMap<String, Progress>,
    #[serde(default)]
    pub results: BTreeMap<String, Value>,
    #[serde(default)]
    pub stop_requested_at: Option<String>,
    /// A live transfer: after the first copy the source is frozen, synced again and cut over.
    #[serde(default)]
    pub live: bool,
    /// The jobs-table row of the last run, which `/api/jobs/{id}` and the CLI follow.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub job: Option<String>,
}

/// One account of a run: pending, exporting, copying, importing, reconciling, then for a live
/// transfer freezing, syncing and cutting-over, and done or failed.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Progress {
    pub target_username: String,
    pub phase: String,
    pub error: Option<String>,
    /// When the current phase began.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub phase_started_at: Option<String>,
    /// The size of the account's package on the source, once it is exported.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bytes: Option<u64>,
    /// The bytes of the package copied here so far, while it copies.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub copied: Option<u64>,
    /// What happened to this account, oldest first, earlier attempts included.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub history: Vec<Step>,
    /// The attempt's live progress in the shared model: its steps, and while it copies the bytes,
    /// rate and time left.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub meter: Option<xpanel_core::progress::Progress>,
}

/// The steps of one account's transfer; a live transfer then freezes, syncs and cuts over.
const STEPS: [&str; 5] = [
    "exporting",
    "copying",
    "importing",
    "reconciling",
    "verifying",
];
const LIVE_STEPS: [&str; 8] = [
    "exporting",
    "copying",
    "importing",
    "reconciling",
    "verifying",
    "freezing",
    "syncing",
    "cutting-over",
];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Step {
    pub at: String,
    pub phase: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// About six attempts of a live move.
const MAX_STEPS: usize = 60;

impl Progress {
    pub(crate) fn enter(&mut self, phase: &str, error: Option<String>, live: bool) {
        use xpanel_core::progress::{Outcome, Tracker};
        let now = time::OffsetDateTime::now_utc();
        let mut meter = match self.meter.take() {
            Some(saved) => Tracker::resume(saved),
            None => Tracker::new(if live { &LIVE_STEPS } else { &STEPS }, now),
        };
        match phase {
            "done" => meter.finish(Outcome::Succeeded, now),
            "failed" => meter.finish(Outcome::Failed, now),
            _ => meter.phase(phase, now),
        }
        self.meter = Some(meter.progress().clone());
        let at = crate::session::now_iso_utc();
        self.history.push(Step {
            at: at.clone(),
            phase: phase.to_owned(),
            error: error.clone(),
        });
        let extra = self.history.len().saturating_sub(MAX_STEPS);
        self.history.drain(..extra);
        self.phase = phase.to_owned();
        self.phase_started_at = Some(at);
        self.error = error;
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ReviewAccount {
    pub source: String,
    pub target: String,
    pub plan: String,
    pub domains: Vec<String>,
    pub dropped_domains: Vec<String>,
    pub databases: Vec<String>,
    /// The databases whose name starts with the source account's, which is another account's
    /// here: the account's new name takes its place, and the site's configuration must follow.
    pub renamed_databases: Vec<RenamedDatabase>,
    pub mailboxes: u64,
    pub disk_bytes: u64,
    /// Imports always allocate a fresh uid, slice and vhosts here.
    pub uid: &'static str,
    /// Source PHP versions no package source builds; those sites run on the nearest installed
    /// version. A version that is only missing here is the preflight's to name.
    pub php_fallback: Vec<String>,
    pub dedicated_ipv4: Option<bool>,
    pub primary_zone_ttl: Option<u32>,
    /// Kinds of settings to make again here by hand.
    pub left_behind: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct RenamedDatabase {
    pub source: String,
    pub target: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct ReviewPlan {
    pub source: String,
    pub action: &'static str,
    pub target: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Review {
    pub source: Option<SourceIdentity>,
    pub accounts: Vec<ReviewAccount>,
    pub skipped: Vec<String>,
    pub plans: Vec<ReviewPlan>,
    pub shared_services: &'static str,
    /// Confirmed with the rest: a live run suspends each account on the source for its cutover.
    pub live: bool,
}

/// One step of a session; discovery feeds `Connected` and `Inventory`, root the others.
pub(crate) enum Event {
    Connected(SourceIdentity),
    Inventory(Inventory),
    Select {
        accounts: Vec<String>,
        plans: Vec<String>,
        local: LocalInventory,
    },
    Resolve {
        conflict_id: String,
        resolution: Resolution,
    },
    Review,
    Cancel,
}

impl Event {
    fn name(&self) -> &'static str {
        match self {
            Self::Connected(_) => "connected",
            Self::Inventory(_) => "inventory",
            Self::Select { .. } => "select",
            Self::Resolve { .. } => "resolve",
            Self::Review => "review",
            Self::Cancel => "cancel",
        }
    }
}

// ---- Names ------------------------------------------------------------------------------------

/// Lowercase letters and digits, starting with a letter: the syntax a source account name has.
fn is_username_syntax(name: &str) -> bool {
    let b = name.as_bytes();
    (1..=32).contains(&b.len())
        && b[0].is_ascii_lowercase()
        && b.iter()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
}

/// A name an account may have here (syntax, length and the reserved names).
fn is_username(name: &str) -> bool {
    xpanel_core::validation::validate_username(name).is_ok()
}

fn is_plan_name(p: &str) -> bool {
    !p.is_empty()
        && p.len() <= 64
        && p.as_bytes()[0].is_ascii_alphanumeric()
        && p.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b" _.-".contains(&b))
}

fn is_domain(d: &str) -> bool {
    xpanel_state::validate::validate_domain_name(d).is_ok_and(|n| n == d)
}

fn is_remote_host(h: &str) -> bool {
    h.parse::<std::net::IpAddr>().is_ok() || (is_domain(h) && h.contains('.'))
}

fn is_version(v: &str) -> bool {
    let core = v.split(['-', '+']).next().unwrap_or_default();
    let parts: Vec<&str> = core.split('.').collect();
    v.len() <= 64
        && parts.len() == 3
        && parts
            .iter()
            .all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
}

/// Why `name` may not be created next to the local domains: taken, the www twin of a local
/// name, or above or below one, which would let one tenant take over another's zone.
fn domain_clash(name: &str, local: &[String]) -> Option<String> {
    local.iter().find_map(|held| {
        Some(match name_clash(name, held)? {
            NameClash::Same => format!("domain {name} already exists"),
            NameClash::Www => format!("domain {name} collides with the www name of {held}"),
            NameClash::Below | NameClash::Above => {
                format!("domain {name} overlaps {held}, which belongs to another account")
            }
        })
    })
}

// ---- Inventory --------------------------------------------------------------------------------

/// The source's reply, by shape and bounds; the reducer applies the naming and domain rules.
pub(crate) fn parse_source_inventory(raw: &Value) -> Result<(SourceIdentity, Inventory)> {
    let bad = || {
        fail(
            ErrorCode::PreconditionFailed,
            "the source returned an invalid inventory reply",
        )
    };
    let obj = raw.as_object().filter(|o| o.len() == 3).ok_or_else(bad)?;
    let source: SourceIdentity = obj
        .get("source")
        .filter(|s| s.as_object().is_some_and(|o| o.len() == 2))
        .and_then(|s| serde_json::from_value(s.clone()).ok())
        .ok_or_else(bad)?;
    let accounts: Vec<SourceAccount> = obj
        .get("accounts")
        .and_then(|a| serde_json::from_value(a.clone()).ok())
        .ok_or_else(bad)?;
    let plans: Vec<SourcePlan> = obj
        .get("plans")
        .and_then(|p| serde_json::from_value(p.clone()).ok())
        .ok_or_else(bad)?;
    if source.hostname.len() > 253 || accounts.len() > MAX_ACCOUNTS || plans.len() > MAX_ACCOUNTS {
        return Err(bad());
    }
    Ok((source, Inventory { accounts, plans }))
}

fn check_source_account(a: &SourceAccount) -> Result<()> {
    if !is_username_syntax(&a.username) {
        return Err(invalid("invalid source account name"));
    }
    let who = &a.username;
    if !is_domain(&a.primary_domain) {
        return Err(invalid(format!("invalid primary domain of {who}")));
    }
    if a.domains.len() > MAX_DOMAINS || !a.domains.contains(&a.primary_domain) {
        return Err(invalid(format!("invalid domains for {who}")));
    }
    if a.domains.iter().any(|d| !is_domain(d)) {
        return Err(invalid(format!("invalid domain of {who}")));
    }
    if a.domains.iter().collect::<BTreeSet<_>>().len() != a.domains.len() {
        return Err(invalid(format!("duplicate domain for {who}")));
    }
    if !is_plan_name(&a.plan) {
        return Err(invalid(format!("invalid plan for {who}")));
    }
    // Whose a database is comes from the source's state; here a name only has to be one.
    if a.databases.len() > 10_000
        || a.databases
            .iter()
            .any(|d| xpanel_os::validate::db_grant_pattern(d).is_err())
    {
        return Err(invalid(format!("invalid databases for {who}")));
    }
    let kind = |k: &String| {
        !k.is_empty() && k.len() <= 40 && k.bytes().all(|b| b.is_ascii_lowercase() || b == b'-')
    };
    if a.left_behind
        .as_ref()
        .is_some_and(|kinds| kinds.len() > 40 || !kinds.iter().all(kind))
    {
        return Err(invalid(format!("invalid settings list for {who}")));
    }
    let php = |v: &String| {
        let (major, minor) = v.split_once('.').unwrap_or_default();
        major.len() == 1
            && (1..=2).contains(&minor.len())
            && v.bytes().filter(|b| *b != b'.').all(|b| b.is_ascii_digit())
    };
    if !a.php_versions.iter().all(php) {
        return Err(invalid(format!("invalid PHP versions for {who}")));
    }
    Ok(())
}

fn check_inventory(inv: &Inventory) -> Result<()> {
    if inv.accounts.len() > MAX_ACCOUNTS || inv.plans.len() > MAX_ACCOUNTS {
        return Err(invalid("invalid inventory"));
    }
    let mut names = BTreeSet::new();
    let mut owner: BTreeMap<&str, &str> = BTreeMap::new();
    for a in &inv.accounts {
        check_source_account(a)?;
        if !names.insert(a.username.as_str()) {
            return Err(invalid(format!("duplicate source account {}", a.username)));
        }
        for d in &a.domains {
            if let Some(prev) = owner.insert(d, &a.username) {
                return Err(invalid(format!(
                    "source lists {d} under both {prev} and {}",
                    a.username
                )));
            }
        }
    }
    let plans: BTreeSet<&str> = inv.plans.iter().map(|p| p.name.as_str()).collect();
    if inv.plans.iter().any(|p| !is_plan_name(&p.name)) || plans.len() != inv.plans.len() {
        return Err(invalid("invalid source plan list"));
    }
    Ok(())
}

// ---- Conflicts and review ---------------------------------------------------------------------

fn conflict(
    id: String,
    kind: &str,
    subject: &str,
    value: &str,
    choices: &[&str],
    detail: String,
) -> Conflict {
    Conflict {
        id,
        kind: kind.to_owned(),
        subject: subject.to_owned(),
        value: value.to_owned(),
        choices: choices.iter().map(|c| (*c).to_owned()).collect(),
        detail,
    }
}

/// Collisions between the selection and this server; a uid clash is resolved to a new uid.
pub(crate) fn detect_conflicts(
    accounts: &[&SourceAccount],
    plans: &[String],
    local: &LocalInventory,
) -> Vec<Conflict> {
    let mut out = Vec::new();
    for a in accounts {
        let taken = local.usernames.contains(&a.username);
        if taken || !is_username(&a.username) {
            let detail = if taken {
                "an account with this name exists here"
            } else {
                "this name is reserved here"
            };
            out.push(conflict(
                format!("username:{}", a.username),
                "username",
                &a.username,
                &a.username,
                &["rename", "skip"],
                detail.to_owned(),
            ));
        }
        if local.uids.contains(&a.uid) {
            out.push(conflict(
                format!("uid:{}", a.username),
                "uid",
                &a.username,
                &a.uid.to_string(),
                &["new-uid", "skip"],
                "uid is taken here; a new uid is allocated on import".to_owned(),
            ));
        }
        for d in &a.domains {
            if let Some(detail) = domain_clash(d, &local.domains) {
                let choices: &[&str] = if *d == a.primary_domain {
                    &["skip"]
                } else {
                    &["drop-domain", "skip"]
                };
                out.push(conflict(
                    format!("domain:{}:{d}", a.username),
                    "domain",
                    &a.username,
                    d,
                    choices,
                    detail,
                ));
            }
        }
        if !plans.contains(&a.plan) && local.plan(&a.plan).is_none() {
            out.push(conflict(
                format!("plan-missing:{}", a.username),
                "plan",
                &a.username,
                &a.plan,
                &["map-plan", "skip"],
                "plan is neither selected nor present here".to_owned(),
            ));
        }
    }
    for p in plans {
        if local.plan(p).is_some() {
            out.push(conflict(
                format!("plan:{p}"),
                "plan",
                p,
                p,
                &["map-plan", "rename", "skip"],
                "a plan with this name exists here".to_owned(),
            ));
        }
    }
    out
}

fn skipped_accounts(s: &Session) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    for c in &s.conflicts {
        if s.resolutions.get(&c.id) != Some(&Resolution::Skip) {
            continue;
        }
        if c.id.starts_with("plan:") {
            for a in s.inventory.iter().flat_map(|i| &i.accounts) {
                if a.plan == c.subject && s.selection.accounts.contains(&a.username) {
                    out.insert(a.username.clone());
                }
            }
        } else {
            out.insert(c.subject.clone());
        }
    }
    out
}

fn target_username(s: &Session, source: &str) -> String {
    match s.resolutions.get(&format!("username:{source}")) {
        Some(Resolution::Rename { to }) => to.clone(),
        _ => source.to_owned(),
    }
}

fn validate_resolution(s: &Session, c: &Conflict, r: &Resolution) -> Result<()> {
    if !c.choices.iter().any(|x| x == r.action()) {
        return Err(invalid(format!(
            "{} is not a valid choice for {}",
            r.action(),
            c.id
        )));
    }
    let local = s.local.clone().unwrap_or_default();
    match r {
        Resolution::Rename { to } if c.kind == "username" => {
            if !is_username(to) {
                return Err(invalid(format!("invalid new username {}", short(to, 40))));
            }
            if local.usernames.contains(to) {
                return Err(fail(
                    ErrorCode::Conflict,
                    format!("{to} already exists here"),
                ));
            }
            let taken = s
                .selection
                .accounts
                .iter()
                .filter(|a| **a != c.subject)
                .any(|a| target_username(s, a) == *to);
            if taken {
                return Err(fail(
                    ErrorCode::Conflict,
                    format!("{to} is already used by another transferred account"),
                ));
            }
        }
        Resolution::Rename { to } if c.kind == "plan" => {
            if !is_plan_name(to) {
                return Err(invalid("invalid plan name"));
            }
            let chosen = |p: &String| p.eq_ignore_ascii_case(to);
            if local.plan(to).is_some() || s.selection.plans.iter().any(chosen) {
                return Err(fail(
                    ErrorCode::Conflict,
                    format!("plan {to} already exists"),
                ));
            }
        }
        Resolution::MapPlan { to }
            if local.plan(to).is_none() && !s.selection.plans.contains(to) =>
        {
            return Err(invalid(format!("plan {} does not exist", short(to, 64))));
        }
        _ => {}
    }
    Ok(())
}

/// The dry run of the selection with its resolutions.
pub(crate) fn build_review(s: &Session) -> Review {
    let skipped = skipped_accounts(s);
    // A plan that is here already goes by its name here.
    let here = |p: &str| {
        let plan = s.local.as_ref().and_then(|l| l.plan(p));
        plan.cloned().unwrap_or_else(|| p.to_owned())
    };
    let plan_target = |p: &str| match s.resolutions.get(&format!("plan:{p}")) {
        Some(Resolution::MapPlan { to } | Resolution::Rename { to }) => here(to),
        _ => here(p),
    };
    let accounts = s
        .inventory
        .iter()
        .flat_map(|i| &i.accounts)
        .filter(|a| s.selection.accounts.contains(&a.username) && !skipped.contains(&a.username))
        .map(|a| {
            let dropped: Vec<String> = a
                .domains
                .iter()
                .filter(|d| {
                    s.resolutions.get(&format!("domain:{}:{d}", a.username))
                        == Some(&Resolution::DropDomain)
                })
                .cloned()
                .collect();
            let plan = match s.resolutions.get(&format!("plan-missing:{}", a.username)) {
                Some(Resolution::MapPlan { to }) => here(to),
                _ => plan_target(&a.plan),
            };
            let target = target_username(s, &a.username);
            ReviewAccount {
                source: a.username.clone(),
                renamed_databases: a
                    .databases
                    .iter()
                    .filter_map(|d| {
                        let here = crate::transfer_runs::rename_prefixed(
                            d,
                            &a.username,
                            &target,
                            xpanel_core::rules::DB_NAME_MAX,
                        );
                        here.ok().filter(|t| t != d).map(|target| RenamedDatabase {
                            source: d.clone(),
                            target,
                        })
                    })
                    .collect(),
                target,
                plan,
                domains: a
                    .domains
                    .iter()
                    .filter(|d| !dropped.contains(d))
                    .cloned()
                    .collect(),
                dropped_domains: dropped,
                databases: a.databases.clone(),
                mailboxes: a.mailboxes,
                disk_bytes: a.disk_bytes,
                uid: "new",
                dedicated_ipv4: a.dedicated_ipv4,
                primary_zone_ttl: a.primary_zone_ttl,
                left_behind: a.left_behind.clone().unwrap_or_default(),
                php_fallback: a
                    .php_versions
                    .iter()
                    .filter(|v| !xpanel_os::validate::is_php_version(v))
                    .cloned()
                    .collect(),
            }
        })
        .collect();
    let plans = s
        .selection
        .plans
        .iter()
        .filter_map(|p| {
            let action = match s.resolutions.get(&format!("plan:{p}")) {
                Some(Resolution::Skip) => return None,
                Some(Resolution::MapPlan { .. }) => "map",
                Some(Resolution::Rename { .. }) => "rename",
                _ => "create",
            };
            Some(ReviewPlan {
                source: p.clone(),
                action,
                target: plan_target(p),
            })
        })
        .collect();
    Review {
        source: s.source.clone(),
        accounts,
        skipped: skipped.into_iter().collect(),
        plans,
        shared_services: "reload-only",
        live: s.live,
    }
}

pub(crate) fn review_digest(r: &Review) -> String {
    hex::encode(Sha256::digest(
        serde_json::to_vec(r).unwrap_or_default().as_slice(),
    ))
}

/// What a run relies on: every target is a valid, free and unique name here, and every account
/// lands on a plan that exists here or that the transfer creates.
fn review_problems(r: &Review, local: &LocalInventory) -> Vec<String> {
    let mut problems = Vec::new();
    let mut targets = BTreeSet::new();
    for a in &r.accounts {
        if !is_username(&a.target) {
            problems.push(format!("{} is not a valid account name here", a.target));
        }
        if local.usernames.contains(&a.target) {
            problems.push(format!("account {} already exists here", a.target));
        }
        if !targets.insert(a.target.clone()) {
            problems.push(format!("two accounts would be named {}", a.target));
        }
    }
    let mut plans: BTreeSet<&str> = local.plans.iter().map(String::as_str).collect();
    plans.extend(
        r.plans
            .iter()
            .filter(|p| p.action != "map")
            .map(|p| p.target.as_str()),
    );
    for p in &r.plans {
        if p.action == "map" && !local.plans.contains(&p.target) {
            problems.push(format!("plan {} does not exist here", p.target));
        }
    }
    for a in &r.accounts {
        if !plans.contains(a.plan.as_str()) {
            problems.push(format!(
                "plan {} of {} would not exist here",
                a.plan, a.source
            ));
        }
    }
    problems
}

// ---- Reducer ----------------------------------------------------------------------------------

fn deny(s: &Session, event: &str) -> XpanelError {
    fail(
        ErrorCode::Conflict,
        format!("cannot {event} a transfer session in state {}", s.state),
    )
}

fn select(
    s: &mut Session,
    prev: &Session,
    accounts: Vec<String>,
    plans: Vec<String>,
    local: LocalInventory,
) -> Result<String> {
    let inv = s.inventory.clone().unwrap_or(Inventory {
        accounts: Vec::new(),
        plans: Vec::new(),
    });
    let dedupe = |v: Vec<String>| {
        let mut seen = BTreeSet::new();
        v.into_iter()
            .filter(|x| seen.insert(x.clone()))
            .collect::<Vec<_>>()
    };
    let (accounts, plans) = (dedupe(accounts), dedupe(plans));
    if accounts.is_empty() && plans.is_empty() {
        return Err(invalid("select at least one account or plan"));
    }
    for a in &accounts {
        if !inv.accounts.iter().any(|x| x.username == *a) {
            return Err(fail(
                ErrorCode::NotFound,
                format!("source account {} not found", short(a, 32)),
            ));
        }
    }
    for p in &plans {
        if !inv.plans.iter().any(|x| x.name == *p) {
            return Err(fail(
                ErrorCode::NotFound,
                format!("source plan {} not found", short(p, 64)),
            ));
        }
    }
    let chosen: Vec<&SourceAccount> = inv
        .accounts
        .iter()
        .filter(|a| accounts.contains(&a.username))
        .collect();
    s.conflicts = detect_conflicts(&chosen, &plans, &local);
    s.local = Some(local);
    s.selection = Selection {
        accounts: accounts.clone(),
        plans: plans.clone(),
    };
    s.resolutions = BTreeMap::new();
    for c in &s.conflicts {
        match prev.resolutions.get(&c.id) {
            Some(r) if c.choices.iter().any(|x| x == r.action()) => {
                s.resolutions.insert(c.id.clone(), r.clone());
            }
            _ if c.kind == "uid" => {
                s.resolutions.insert(c.id.clone(), Resolution::NewUid);
            }
            _ => {}
        }
    }
    // A kept choice may clash with the new selection: it is dropped and asked again.
    for c in s.conflicts.clone() {
        if let Some(r) = s.resolutions.get(&c.id).cloned()
            && validate_resolution(s, &c, &r).is_err()
        {
            s.resolutions.remove(&c.id);
        }
    }
    s.review_digest = None;
    s.state = "selected".to_owned();
    Ok(format!(
        "{} accounts, {} plans, {} conflicts",
        accounts.len(),
        plans.len(),
        s.conflicts.len()
    ))
}

/// Applies one step; a step that is not valid in the current state changes nothing.
pub(crate) fn transition(prev: &Session, event: Event, now: &str) -> Result<Session> {
    let mut s = prev.clone();
    s.updated_at = now.to_owned();
    let name = event.name();
    let detail = match event {
        Event::Connected(source) => {
            if s.state != "created" {
                return Err(deny(&s, name));
            }
            if !is_remote_host(&source.hostname) || !is_version(&source.version) {
                return Err(invalid("invalid source identity"));
            }
            let d = format!("{} {}", source.hostname, source.version);
            s.source = Some(source);
            s.state = "connected".to_owned();
            d
        }
        Event::Inventory(inv) => {
            if !matches!(s.state.as_str(), "connected" | "inventoried") {
                return Err(deny(&s, name));
            }
            check_inventory(&inv)?;
            let d = format!("{} accounts, {} plans", inv.accounts.len(), inv.plans.len());
            s.inventory = Some(inv);
            s.state = "inventoried".to_owned();
            d
        }
        Event::Select {
            accounts,
            plans,
            local,
        } => {
            if !matches!(s.state.as_str(), "inventoried" | "selected" | "reviewed") {
                return Err(deny(&s, name));
            }
            select(&mut s, prev, accounts, plans, local)?
        }
        Event::Resolve {
            conflict_id,
            resolution,
        } => {
            if !matches!(s.state.as_str(), "selected" | "reviewed") {
                return Err(deny(&s, name));
            }
            let c = s
                .conflicts
                .iter()
                .find(|c| c.id == conflict_id)
                .cloned()
                .ok_or_else(|| {
                    fail(
                        ErrorCode::NotFound,
                        format!("no conflict {}", short(&conflict_id, 80)),
                    )
                })?;
            validate_resolution(&s, &c, &resolution)?;
            let d = format!("{} -> {}", c.id, resolution.action());
            s.resolutions.insert(c.id, resolution);
            s.review_digest = None;
            s.state = "selected".to_owned();
            d
        }
        Event::Review => {
            if s.state != "selected" {
                return Err(deny(&s, name));
            }
            let open: Vec<&str> = s
                .conflicts
                .iter()
                .filter(|c| !s.resolutions.contains_key(&c.id))
                .map(|c| c.id.as_str())
                .collect();
            if !open.is_empty() {
                return Err(fail(
                    ErrorCode::PreconditionFailed,
                    format!("unresolved conflicts: {}", open.join(", ")),
                ));
            }
            let r = build_review(&s);
            if r.accounts.is_empty() && r.plans.is_empty() {
                return Err(fail(
                    ErrorCode::PreconditionFailed,
                    "nothing left to transfer",
                ));
            }
            let problems = match &s.local {
                Some(local) => review_problems(&r, local),
                None => vec!["the local inventory is missing".to_owned()],
            };
            if !problems.is_empty() {
                return Err(fail(
                    ErrorCode::PreconditionFailed,
                    format!("the transfer cannot be applied: {}", problems.join("; ")),
                ));
            }
            let digest = review_digest(&r);
            s.review_digest = Some(digest.clone());
            s.state = "reviewed".to_owned();
            digest
        }
        Event::Cancel => {
            if s.state == "applying" {
                return Err(fail(
                    ErrorCode::PreconditionFailed,
                    "a running transfer stops after its current account; use stop",
                ));
            }
            if matches!(s.state.as_str(), "completed" | "failed" | "cancelled") {
                return Err(deny(&s, name));
            }
            s.state = "cancelled".to_owned();
            "cancelled".to_owned()
        }
    };
    s.log.push(LogEntry {
        at: now.to_owned(),
        event: name.to_owned(),
        detail,
    });
    if s.log.len() > MAX_LOG {
        let extra = s.log.len() - MAX_LOG;
        s.log.drain(..extra);
    }
    Ok(s)
}

// ---- Stored sessions --------------------------------------------------------------------------

pub(crate) fn read_all(store: &StateStore) -> Result<Vec<Session>> {
    let doc: Value = store
        .server_settings()
        .read_or_default(DOC, json!({ "sessions": [] }))?;
    serde_json::from_value(doc["sessions"].clone()).map_err(|_| {
        fail(
            ErrorCode::PreconditionFailed,
            "stored transfer sessions require inspection",
        )
    })
}

pub(crate) fn write_all(store: &StateStore, sessions: &[Session]) -> Result<()> {
    store
        .server_settings()
        .write_json(DOC, &json!({ "version": 1, "sessions": sessions }))
}

pub(crate) fn revision(s: &Session) -> String {
    panel_config_revision("transfer-session", &json!(s))
}

pub(crate) fn lock() -> Result<std::sync::MutexGuard<'static, ()>> {
    DOC_LOCK.lock().map_err(|_| {
        XpanelError::new(
            ErrorCode::ServiceUnavailable,
            "the transfer sessions are busy",
        )
    })
}

pub(crate) fn local_inventory(store: &StateStore) -> Result<LocalInventory> {
    let snap = store.read_snapshot()?;
    let mut usernames: Vec<String> = snap.accounts.iter().map(|a| a.username.clone()).collect();
    let mut domains: Vec<String> = snap.domains.iter().map(|d| d.name.clone()).collect();
    let mut uids: Vec<u64> = snap.accounts.iter().map(|a| u64::from(a.uid)).collect();
    let mut plans: Vec<String> = snap.plans.iter().map(|p| p.name.clone()).collect();
    usernames.sort();
    domains.sort();
    uids.sort_unstable();
    plans.sort();
    Ok(LocalInventory {
        usernames,
        domains,
        uids,
        plans,
    })
}

pub(crate) fn capabilities() -> Value {
    json!({
        "discover": true,
        "execute": true,
        "live": true,
        "cpanelImport": true,
        "cpanelUploadMaxBytes": crate::cpanel_imports::UPLOAD_MAX_BYTES,
    })
}

/// A session as the transfer page reads it, with its counts and the dry run of its review.
pub(crate) fn project(s: &Session) -> Value {
    let review = (matches!(
        s.state.as_str(),
        "reviewed" | "applying" | "completed" | "failed"
    ) || (s.state == "cancelled" && s.review_digest.is_some()))
    .then(|| build_review(s));
    let inv = s.inventory.as_ref();
    let selected: BTreeSet<&String> = s.selection.accounts.iter().collect();
    let skipped = skipped_accounts(s);
    let summary = json!({
        "source": s.auth.url,
        "state": s.state,
        "foundCount": inv.map(|i| i.accounts.len()),
        "selectedCount": inv.map(|_| s.selection.accounts.len()),
        "selectedDiskBytes": inv.map(|i| i.accounts.iter().filter(|a| selected.contains(&a.username)).map(|a| a.disk_bytes).sum::<u64>()),
        "conflictCount": inv.map(|_| s.conflicts.len()),
        "unresolvedConflictCount": inv.map(|_| s.conflicts.iter().filter(|c| !s.resolutions.contains_key(&c.id)).count()),
        "readyCount": review.as_ref().map(|r| r.accounts.len()),
    });
    let discovery = inv.map(|i| {
        json!({
            "accountsFound": i.accounts.len(),
            "selected": s.selection.accounts.len(),
            "conflicts": s.conflicts.len(),
            "skipped": skipped.len(),
            "domains": i.accounts.iter().map(|a| a.domains.len()).sum::<usize>(),
            "databases": i.accounts.iter().map(|a| a.databases.len()).sum::<usize>(),
            "mailboxes": i.accounts.iter().map(|a| a.mailboxes).sum::<u64>(),
            "totalDiskBytes": i.accounts.iter().map(|a| a.disk_bytes).sum::<u64>(),
        })
    });
    // What a run would create; each account gets a fresh uid and slice when it is built.
    let candidates: Vec<(String, String, String)> = match &review {
        Some(r) => r
            .accounts
            .iter()
            .map(|a| (a.source.clone(), a.target.clone(), a.plan.clone()))
            .collect(),
        None => s
            .selection
            .accounts
            .iter()
            .filter(|a| !skipped.contains(*a))
            .filter_map(|a| inv?.accounts.iter().find(|x| x.username == *a))
            .map(|a| {
                (
                    a.username.clone(),
                    target_username(s, &a.username),
                    a.plan.clone(),
                )
            })
            .collect(),
    };
    let build_preview: Vec<Value> = candidates
        .into_iter()
        .map(|(source, target, plan)| {
            json!({ "source": source, "target": target, "plan": plan, "uid": "allocated-on-create" })
        })
        .collect();
    json!({
        "id": s.id,
        "session": s,
        "revision": revision(s),
        "digest": review.as_ref().map(review_digest),
        "review": review,
        "summary": summary,
        "discovery": discovery,
        "buildPreview": build_preview,
        "running": crate::transfer_runs::is_running(&s.id),
        "stopRequested": s.stop_requested_at.is_some(),
    })
}

/// Why a run that a restart stopped failed.
pub(crate) const INTERRUPTED: &str =
    "the transfer was interrupted by a restart; review the accounts it reached";

pub(crate) const LIVE_REVIEW: &str = "Live transfer unconfirmed. The destination was kept with its scheduled tasks off. If the account is still suspended on the source, unsuspend it there to open it again. Check DNS, mail and new writes on both servers before starting a new transfer. If the sites of the copy still say that they are being moved, its last sync did not finish; to use it as it is, suspend and unsuspend it here.";

/// The same check when the source confirmed that it took the account back.
pub(crate) const LIVE_RETURNED: &str = "Live transfer undone. The source opened the account again, and its sites, mail and scheduled tasks run there. The destination was kept with its scheduled tasks off. Check DNS, mail and new writes on both servers before you delete it and start a new transfer.";

/// The accounts a restart left between the freeze of the source and the switch. After the switch
/// was asked for, the sites may be served here already, and a person decides.
pub(crate) fn stopped_before_switch(s: &Session) -> impl Iterator<Item = &str> {
    s.progress.iter().filter_map(|(name, p)| {
        let last = p.history.iter().rev().find(|h| h.phase != "failed")?;
        let closed = matches!(last.phase.as_str(), "freezing" | "syncing" | "verifying");
        (closed && s.results.get(name)?["recoveryRequired"] == true).then_some(name.as_str())
    })
}

/// Records that the source took back `account` of a run that a restart ended.
pub(crate) fn returned(s: &mut Session, account: &str) {
    if let Some(result) = s.results.get_mut(account) {
        result["sourceRevertConfirmed"] = json!(true);
    }
    if let Some(p) = s.progress.get_mut(account) {
        p.error = Some(LIVE_RETURNED.to_owned());
        if let Some(last) = p.history.last_mut() {
            last.error = p.error.clone();
        }
    }
    s.error = Some(review_text(s).to_owned());
}

/// What a person has to know of a live run that needs a review: the source opened every account
/// again, or one of them is not known to be open.
pub(crate) fn review_text(s: &Session) -> &'static str {
    let open = |r: &Value| r["recoveryRequired"] != true || r["sourceRevertConfirmed"] == true;
    if s.results.values().all(open) {
        LIVE_RETURNED
    } else {
        LIVE_REVIEW
    }
}

pub(crate) fn requires_recovery(s: &Session) -> bool {
    s.live && s.results.values().any(|r| r["recoveryRequired"] == true)
}

/// A durable freeze checkpoint protects both the source and the destination across
/// restarts. A failed final write must leave the same guard in force.
pub(crate) fn fail_unfinished(s: &mut Session) {
    for (name, p) in &mut s.progress {
        if matches!(p.phase.as_str(), "pending" | "done" | "failed") {
            continue;
        }
        let recovery = s.live
            && (s
                .results
                .get(name)
                .is_some_and(|r| r["recoveryRequired"] == true)
                || matches!(
                    p.phase.as_str(),
                    "freezing" | "syncing" | "verifying" | "cutting-over"
                ));
        let why = if recovery {
            let result = s.results.entry(name.clone()).or_default();
            if !result.is_object() {
                *result = json!({});
            }
            result["recoveryRequired"] = json!(true);
            LIVE_REVIEW.to_owned()
        } else {
            "The transfer stopped before completion. Review this account before retrying."
                .to_owned()
        };
        p.enter("failed", Some(why), s.live);
    }
}

/// Times one run goes on by itself after a restart; a run that keeps stopping the API waits
/// for a person.
const MAX_RESUMES: usize = 3;

/// The interrupted run can go on by itself: nobody asked it to stop, no account reached a step
/// that needs a check of both servers, and it did not go on too often already.
pub(crate) fn resumable(s: &Session) -> bool {
    s.state == "failed"
        && s.stop_requested_at.is_none()
        && !requires_recovery(s)
        && s.log.iter().filter(|e| e.event == "resume").count() < MAX_RESUMES
        && s.progress.values().any(|p| p.phase != "done")
}

/// Records each run this process no longer drives (the API restarted) as failed, with each
/// account it was moving named for review; answers their ids.
pub(crate) fn settle_interrupted(store: &StateStore) -> Result<Vec<String>> {
    let _guard = lock()?;
    let mut sessions = read_all(store)?;
    let settled = settle(&mut sessions);
    if !settled.is_empty() {
        write_all(store, &sessions)?;
    }
    Ok(settled)
}

fn settle(sessions: &mut [Session]) -> Vec<String> {
    let mut settled = Vec::new();
    for s in sessions {
        if s.state != "applying" || crate::transfer_runs::is_running(&s.id) {
            continue;
        }
        settled.push(s.id.clone());
        s.state = "failed".to_owned();
        fail_unfinished(s);
        s.error = Some(if requires_recovery(s) {
            review_text(s).to_owned()
        } else if s.live {
            "the transfer was interrupted by a restart; review the accounts it reached, here and on the source, where one may stay suspended for its move".to_owned()
        } else {
            INTERRUPTED.to_owned()
        });
    }
    settled
}

/// The sessions newest first.
pub(crate) fn list(store: &StateStore) -> Result<Vec<Value>> {
    settle_interrupted(store)?;
    let mut sessions = read_all(store)?;
    sessions.sort_by(|a, b| b.created_at.cmp(&a.created_at));
    Ok(sessions.iter().map(project).collect())
}

/// One session with its saved source reference, for discovery.
pub(crate) fn get(store: &StateStore, id: &str) -> Result<Session> {
    read_all(store)?
        .into_iter()
        .find(|s| s.id == id)
        .ok_or_else(|| fail(ErrorCode::NotFound, "transfer session not found"))
}

fn parse_auth(raw: &Value) -> Result<Auth> {
    let obj = raw
        .as_object()
        .ok_or_else(|| invalid("auth must be an api-token source reference"))?;
    if obj.get("kind").and_then(Value::as_str) != Some("api-token") {
        return Err(invalid(
            "auth must be an api-token source reference; connect a cPanel server over SSH from the archive import",
        ));
    }
    if let Some(k) = obj
        .keys()
        .find(|k| !["kind", "url", "tokenId", "tlsFingerprint"].contains(&k.as_str()))
    {
        return Err(invalid(format!("unsupported auth field {}", short(k, 40))));
    }
    let raw_url = obj.get("url").and_then(Value::as_str).unwrap_or_default();
    let url = url::Url::parse(raw_url).map_err(|_| invalid("invalid source url"))?;
    if url.scheme() != "https"
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(invalid(
            "source url must be https without credentials, query or fragment",
        ));
    }
    let host = url.host_str().unwrap_or_default().trim_matches(['[', ']']);
    if !is_remote_host(host) {
        return Err(invalid("invalid source url host"));
    }
    let origin = url.origin().ascii_serialization();
    let token_id = obj
        .get("tokenId")
        .and_then(Value::as_str)
        .filter(|t| Uuid::parse_str(t).is_ok_and(|u| u.hyphenated().to_string() == **t))
        .ok_or_else(|| invalid("invalid token id"))?;
    let tls_fingerprint = match obj.get("tlsFingerprint") {
        None | Some(Value::Null) => None,
        Some(Value::String(p))
            if p.split(':').count() == 32
                && p.split(':').all(|h| {
                    h.len() == 2 && h.bytes().all(|b| matches!(b, b'0'..=b'9' | b'A'..=b'F'))
                }) =>
        {
            Some(p.clone())
        }
        Some(_) => return Err(invalid("invalid TLS fingerprint")),
    };
    Ok(Auth {
        kind: "api-token".to_owned(),
        url: format!("{origin}{}", url.path().trim_end_matches('/')),
        token_id: token_id.to_owned(),
        tls_fingerprint,
    })
}

/// `transfers.sessions.create`: a session that has not contacted its source yet.
pub(crate) fn create(store: &StateStore, caller: &CallerContext, body: &Value) -> Result<Value> {
    if let Some(k) = body
        .as_object()
        .and_then(|o| o.keys().find(|k| !["auth", "live"].contains(&k.as_str())))
    {
        return Err(invalid(format!(
            "unsupported transfer session field {}",
            short(k, 40)
        )));
    }
    let live = match &body["live"] {
        Value::Null | Value::Bool(false) => false,
        Value::Bool(true) => true,
        _ => return Err(invalid("live is true or false")),
    };
    // A linked node that granted migration is reached at its pinned management address.
    let auth = match body["auth"]["kind"].as_str() {
        Some("node") => {
            if body["auth"].as_object().is_some_and(|o| o.len() != 2) {
                return Err(invalid("a node source is its kind and nodeId only"));
            }
            let node_id = body["auth"]["nodeId"]
                .as_str()
                .ok_or_else(|| invalid("a node source needs its nodeId"))?;
            parse_auth(&crate::migration_grants::session_auth(store, node_id)?)?
        }
        _ => parse_auth(&body["auth"])?,
    };
    if sealed_token(store, &auth.token_id)?.is_none() {
        return Err(fail(ErrorCode::NotFound, "transfer credential not found"));
    }
    if live {
        crate::live_transfer::source_node(store, &auth.url)?;
    }
    let now = crate::session::now_iso_utc();
    let session = Session {
        id: Uuid::new_v4().to_string(),
        actor: caller.username().to_owned(),
        created_at: now.clone(),
        updated_at: now,
        state: "created".to_owned(),
        auth,
        source: None,
        inventory: None,
        local: None,
        selection: Selection::default(),
        conflicts: Vec::new(),
        resolutions: BTreeMap::new(),
        review_digest: None,
        log: Vec::new(),
        error: None,
        progress: BTreeMap::new(),
        results: BTreeMap::new(),
        stop_requested_at: None,
        live,
        job: None,
    };
    let _guard = lock()?;
    let mut all = read_all(store)?;
    if all.len() >= MAX_SESSIONS {
        return Err(fail(
            ErrorCode::LimitExceeded,
            "transfer session capacity reached; remove cancelled sessions first",
        ));
    }
    all.push(session.clone());
    write_all(store, &all)?;
    let mut out = project(&session);
    out["capabilities"] = capabilities();
    Ok(out)
}

fn string_list(v: &Value) -> Result<Vec<String>> {
    let list: Vec<String> = serde_json::from_value(v.clone())
        .map_err(|_| invalid("transfer selection must be a bounded list of unique names"))?;
    if list.len() > MAX_ACCOUNTS || list.iter().collect::<BTreeSet<_>>().len() != list.len() {
        return Err(invalid(
            "transfer selection must be a bounded list of unique names",
        ));
    }
    Ok(list)
}

fn parse_resolution(v: &Value) -> Result<Resolution> {
    let obj = v
        .as_object()
        .ok_or_else(|| invalid("a conflict and resolution are required"))?;
    let action = obj
        .get("action")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let keys: &[&str] = if matches!(action, "rename" | "map-plan") {
        &["action", "to"]
    } else {
        &["action"]
    };
    if obj.len() != keys.len() || !keys.iter().all(|k| obj.contains_key(*k)) {
        return Err(invalid("unsupported resolution fields"));
    }
    serde_json::from_value(v.clone())
        .map_err(|_| invalid(format!("{} is not a resolution", short(action, 40))))
}

/// Runs `step` on session `id` when the caller read its current revision, and saves the result.
fn change(
    store: &StateStore,
    id: &str,
    expected: &str,
    step: impl FnOnce(&Session) -> Result<Session>,
) -> Result<Value> {
    let _guard = lock()?;
    let mut all = read_all(store)?;
    let at = all
        .iter()
        .position(|s| s.id == id)
        .ok_or_else(|| fail(ErrorCode::NotFound, "transfer session not found"))?;
    if revision(&all[at]) != expected {
        return Err(fail(
            ErrorCode::Conflict,
            "transfer session changed; read and review it again",
        ));
    }
    all[at] = step(&all[at])?;
    write_all(store, &all)?;
    let mut out = project(&all[at]);
    out["capabilities"] = capabilities();
    Ok(out)
}

pub(crate) fn expected_revision(body: &Value) -> Result<&str> {
    body["expectedRevision"]
        .as_str()
        .filter(|r| r.len() == 64 && r.bytes().all(|b| b.is_ascii_hexdigit()))
        .ok_or_else(|| invalid("a saved transfer revision is required"))
}

/// `transfers.sessions.discovered`: the source identity and inventory discovery read.
pub(crate) fn discovered(store: &StateStore, params: &Value) -> Result<Value> {
    let id = params["id"].as_str().unwrap_or_default();
    let (source, inventory) = parse_source_inventory(&params["inventory"])?;
    let now = crate::session::now_iso_utc();
    change(store, id, expected_revision(params)?, |s| {
        let connected = transition(s, Event::Connected(source), &now)?;
        transition(&connected, Event::Inventory(inventory), &now)
    })
}

/// `transfers.sessions.update`: select, resolve, review or cancel.
pub(crate) fn update(store: &StateStore, params: &Value) -> Result<Value> {
    let id = params["id"].as_str().unwrap_or_default();
    let body = &params["body"];
    let action = body["action"].as_str().unwrap_or_default();
    let fields: &[&str] = match action {
        "select" => &["accounts", "plans"],
        "resolve" => &["conflictId", "resolution"],
        "resolve-many" => &["resolutions"],
        "review" | "cancel" => &[],
        _ => return Err(invalid("unsupported transfer session action")),
    };
    if let Some(k) = body.as_object().and_then(|o| {
        o.keys().find(|k| {
            !["expectedRevision", "action"].contains(&k.as_str()) && !fields.contains(&k.as_str())
        })
    }) {
        return Err(invalid(format!("unsupported field {}", short(k, 40))));
    }
    let expected = expected_revision(body)?;
    let local = local_inventory(store)?;
    let now = crate::session::now_iso_utc();
    // Several conflicts settled in one step: every one applies, or none does.
    if action == "resolve-many" {
        let events = body["resolutions"]
            .as_array()
            .filter(|l| (1..=MAX_ACCOUNTS * 4).contains(&l.len()))
            .ok_or_else(|| invalid("resolutions must be a non-empty list"))?
            .iter()
            .map(|r| {
                if r.as_object().is_none_or(|o| o.len() != 2) {
                    return Err(invalid("each resolution is a conflictId and a resolution"));
                }
                Ok(Event::Resolve {
                    conflict_id: r["conflictId"]
                        .as_str()
                        .ok_or_else(|| invalid("a conflict and resolution are required"))?
                        .to_owned(),
                    resolution: parse_resolution(&r["resolution"])?,
                })
            })
            .collect::<Result<Vec<_>>>()?;
        return change(store, id, expected, |s| {
            events
                .into_iter()
                .try_fold(s.clone(), |s, e| transition(&s, e, &now))
        });
    }
    let event = match action {
        "select" => Event::Select {
            accounts: string_list(&body["accounts"])?,
            plans: string_list(&body["plans"])?,
            local: local.clone(),
        },
        "resolve" => Event::Resolve {
            conflict_id: body["conflictId"]
                .as_str()
                .ok_or_else(|| invalid("a conflict and resolution are required"))?
                .to_owned(),
            resolution: parse_resolution(&body["resolution"])?,
        },
        "review" => Event::Review,
        _ => Event::Cancel,
    };
    if action == "review" {
        store.assert_accounts_can_be_created()?;
    }
    change(store, id, expected, |s| {
        if action == "review" && s.local.as_ref() != Some(&local) {
            return Err(fail(
                ErrorCode::Conflict,
                "local inventory changed; select and review again",
            ));
        }
        transition(s, event, &now)
    })
}

/// `transfers.sessions.delete`: only a cancelled session is removed.
pub(crate) fn delete(store: &StateStore, id: &str) -> Result<Value> {
    let _guard = lock()?;
    let mut all = read_all(store)?;
    let at = all
        .iter()
        .position(|s| s.id == id)
        .ok_or_else(|| fail(ErrorCode::NotFound, "transfer session not found"))?;
    if !matches!(all[at].state.as_str(), "cancelled" | "completed" | "failed") {
        return Err(fail(
            ErrorCode::Conflict,
            "only a finished or cancelled transfer session can be removed",
        ));
    }
    all.remove(at);
    write_all(store, &all)?;
    Ok(json!({ "deleted": true }))
}

/// The sealed token of a saved source credential.
pub(crate) fn sealed_token(store: &StateStore, id: &str) -> Result<Option<Vec<u8>>> {
    let doc: Value = store
        .server_settings()
        .read_or_default(CREDENTIALS, json!({ "credentials": [] }))?;
    Ok(doc["credentials"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|c| c["id"] == id)
        .and_then(|c| c["sealedToken"].as_str())
        .and_then(|h| hex::decode(h).ok()))
}

/// Discovery: reads the source inventory with the stored credential over the pinned channel and
/// records the source identity and accounts. Nothing is saved when the source cannot be read.
pub(crate) async fn discover(
    state: &AppState,
    caller: &CallerContext,
    id: &str,
    body: &Value,
) -> std::result::Result<Value, ApiError> {
    if let Some(k) = body.as_object().and_then(|o| {
        o.keys()
            .find(|k| !["expectedRevision", "action"].contains(&k.as_str()))
    }) {
        return Err(ApiError::from_xpanel(invalid(format!(
            "unsupported field {}",
            short(k, 40)
        ))));
    }
    let expected = expected_revision(body).map_err(ApiError::from_xpanel)?;
    let session = get(&state.store, id).map_err(ApiError::from_xpanel)?;
    if revision(&session) != expected || session.state != "created" {
        return Err(ApiError::from_xpanel(fail(
            ErrorCode::Conflict,
            "transfer session changed; read it again",
        )));
    }
    let sealed = sealed_token(&state.store, &session.auth.token_id)
        .map_err(ApiError::from_xpanel)?
        .ok_or_else(|| {
            ApiError::from_xpanel(fail(
                ErrorCode::PreconditionFailed,
                "the stored source credential no longer exists",
            ))
        })?;
    let token = crate::session::unseal_transfer_token(&sealed, state.server_secret())?;
    let reply = state
        .forward_agent_json(
            Some(caller),
            Method::POST,
            "/transfers/source-call",
            Some(json!({
                "url": session.auth.url,
                "token": token,
                "tlsFingerprint": session.auth.tls_fingerprint,
                "method": "GET",
                "path": "/api/transfers/source/inventory",
            })),
        )
        .await?;
    let inventory = read_inventory_reply(&reply).map_err(ApiError::from_xpanel)?;
    state
        .store_mutate(
            caller,
            "transfers.sessions.discovered",
            json!({ "id": id, "expectedRevision": expected, "inventory": inventory }),
        )
        .await
}

/// The inventory in the source's answer, or why it is not one.
pub(crate) fn read_inventory_reply(reply: &Value) -> Result<Value> {
    let status = reply["status"].as_u64().unwrap_or(0);
    if status == 401 || status == 403 {
        return Err(fail(
            ErrorCode::Forbidden,
            "the source refused the stored credential; it needs a root API token",
        ));
    }
    let json_type = reply["contentType"]
        .as_str()
        .and_then(|t| t.split(';').next())
        .is_some_and(|t| t.trim().eq_ignore_ascii_case("application/json"));
    if status != 200 || !json_type {
        let mut e = fail(
            ErrorCode::PreconditionFailed,
            "the source did not return an inventory",
        );
        e.detail.insert("sourceStatus".to_owned(), json!(status));
        return Err(e);
    }
    let raw: Value =
        serde_json::from_str(reply["body"].as_str().unwrap_or_default()).map_err(|_| {
            fail(
                ErrorCode::PreconditionFailed,
                "the source returned an invalid inventory reply",
            )
        })?;
    parse_source_inventory(&raw)?;
    Ok(raw)
}

/// A live transfer may suspend an account between packages. A retained account
/// in the trash must never appear in inventory or supply another package.
pub(crate) fn source_available(account: &xpanel_state::StoredAccount) -> bool {
    account.trash.is_none() && account.status != AccountStatus::Terminating
}

/// The kinds of settings `a` has here that a transfer does not carry, so the review can name
/// them before the move, and the check of a standby server before the switch.
pub(crate) fn left_behind(
    store: &StateStore,
    snap: &xpanel_state::StateSnapshot,
    a: &xpanel_state::StoredAccount,
    php: &BTreeSet<&str>,
) -> Result<Vec<&'static str>> {
    use xpanel_state::paths::{self, AccountSetting};
    /// Whether a saved setting says anything: an entry, or something switched on.
    fn says(v: &Value) -> bool {
        match v {
            Value::Bool(on) => *on,
            Value::Array(rows) => !rows.is_empty(),
            Value::Object(fields) => fields.values().any(says),
            _ => false,
        }
    }
    let mut kinds = Vec::new();
    for (kind, setting) in [
        ("web-extras", AccountSetting::WebExtras),
        ("installed-apps", AccountSetting::WebApps),
        ("nginx-cache", AccountSetting::EdgeCache),
        ("leech-protection", AccountSetting::EdgeLeech),
        ("proxy-projects", AccountSetting::EdgeProxyProjects),
        ("proxy-rules", AccountSetting::EdgeProxyRules),
        ("git", AccountSetting::Git),
        ("team", AccountSetting::Team),
        ("staging", AccountSetting::Staging),
        ("mail-archive", AccountSetting::MailArchive),
        ("mail-domains", AccountSetting::MailDomains),
    ] {
        if store
            .read_account_setting::<Value>(&a.id, setting)?
            .is_some_and(|saved| says(&saved))
        {
            kinds.push(kind);
        }
    }
    if store
        .read_json_value(&paths::account_runtime(&a.username))?
        .is_some_and(|mut saved| {
            // Its Redis and Memcached come along.
            if let Some(kept) = saved.as_object_mut() {
                kept.remove("cache");
            }
            says(&saved)
        })
    {
        kinds.push("applications");
    }
    if !store.list_domain_custom_configs(Some(&a.id))?.is_empty() {
        kinds.push("web-directives");
    }
    for user in snap.service_users.iter().filter(|u| u.account_id == a.id) {
        let Some((_, domain)) = user.login.split_once('@') else {
            continue;
        };
        let saved = paths::account_mailbox_boxtrapper(&a.username, domain, &user.login);
        if store.read_json_value(&saved)?.is_some_and(|v| says(&v)) {
            kinds.push("boxtrapper");
            break;
        }
    }
    if a.database_remote_access
        .as_ref()
        .is_some_and(|hosts| !hosts.is_empty())
    {
        kinds.push("remote-database-hosts");
    }
    if a.shell != xpanel_core::ShellAccess::None {
        kinds.push("shell");
    }
    // A site leans on these without saying so, such as `short_open_tag`.
    if snap
        .server
        .as_ref()
        .and_then(|s| s.settings.php_ini.as_ref())
        .is_some_and(|ini| {
            ini.iter()
                .any(|(version, values)| php.contains(version.as_str()) && !values.is_empty())
        })
    {
        kinds.push("server-php");
    }
    Ok(kinds)
}

/// `transfers.source.inventory`: what this server can hand to another xPanel destination,
/// observed facts only. `disk` is the host's account disk usage reading.
pub(crate) fn source_inventory(store: &StateStore, disk: &Value) -> Result<Value> {
    let unavailable = |m: &str| fail(ErrorCode::PreconditionFailed, m);
    let snap = store.read_snapshot()?;
    let hostname = snap
        .server
        .as_ref()
        .map(|s| s.settings.hostname.clone())
        .filter(|h| !h.is_empty())
        .ok_or_else(|| {
            unavailable("this server has no saved hostname; finish server setup first")
        })?;
    if disk["accounts"]["state"] != "read" {
        return Err(unavailable(
            "account disk usage could not be observed on this source",
        ));
    }
    let used: BTreeMap<&str, u64> = disk["accounts"]["items"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|i| Some((i["username"].as_str()?, i["usedBytes"].as_u64()?)))
        .collect();
    let plan_names: BTreeMap<&str, &str> = snap
        .plans
        .iter()
        .map(|p| (p.id.as_str(), p.name.as_str()))
        .collect();
    let mut accounts: Vec<_> = snap
        .accounts
        .iter()
        .filter(|a| source_available(a))
        .collect();
    accounts.sort_by(|a, b| a.username.cmp(&b.username));
    let mut out = Vec::new();
    for a in accounts {
        let plan = plan_names
            .get(a.plan_id.as_str())
            .ok_or_else(|| unavailable("an account refers to a plan that is not saved here"))?;
        let disk_bytes = used.get(a.username.as_str()).copied().ok_or_else(|| {
            unavailable("account disk usage could not be observed on this source")
        })?;
        let domains: Vec<_> = snap
            .domains
            .iter()
            .filter(|d| d.account_id == a.id)
            .collect();
        let mut names: Vec<&str> = domains.iter().map(|d| d.name.as_str()).collect();
        names.sort_unstable();
        let kept = |d: &&xpanel_state::Database| d.account_id == a.id && d.trashed_at.is_none();
        let postgresql = snap.postgresql_databases.iter().flatten().filter(kept);
        let postgresql_databases = postgresql.clone().count();
        let mut databases: Vec<&str> = snap
            .databases
            .iter()
            .filter(kept)
            .chain(postgresql)
            .map(|d| d.name.as_str())
            .collect();
        databases.sort_unstable();
        let php: BTreeSet<&str> = domains.iter().map(|d| d.php.version.as_str()).collect();
        let dedicated = snap
            .ip_pool
            .as_deref()
            .unwrap_or_default()
            .iter()
            .find(|e| e.version == 4 && e.address == a.ipv4)
            .map(|e| e.role == xpanel_state::IpRole::Dedicated);
        let ttl = snap
            .zones
            .iter()
            .find(|zone| {
                zone.account_id.as_deref() == Some(a.id.as_str()) && zone.name == a.primary_domain
            })
            .and_then(|zone| {
                zone.records
                    .iter()
                    .filter(|r| {
                        matches!(
                            r.r#type,
                            xpanel_state::DnsRecordType::A
                                | xpanel_state::DnsRecordType::Aaaa
                                | xpanel_state::DnsRecordType::Mx
                        )
                    })
                    .map(|r| r.ttl)
                    .max()
            });
        out.push(json!({
            "dedicatedIpv4": dedicated, "primaryZoneTtl": ttl,
            "username": a.username, "uid": a.uid, "primaryDomain": a.primary_domain,
            "domains": names, "plan": plan, "diskBytes": disk_bytes, "databases": databases,
            "postgresqlDatabases": postgresql_databases,
            "mailboxes": snap.service_users.iter().filter(|u| u.account_id == a.id && u.services.email).count(),
            "leftBehind": left_behind(store, &snap, a, &php)?,
            "phpVersions": php,
        }));
    }
    let plans: BTreeSet<&str> = snap.plans.iter().map(|p| p.name.as_str()).collect();
    Ok(json!({
        "source": { "hostname": hostname, "version": xpanel_os::panel_release::version() },
        "accounts": out,
        "plans": plans.into_iter().map(|name| json!({ "name": name })).collect::<Vec<_>>(),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn account(name: &str, uid: u64, domains: &[&str], plan: &str) -> SourceAccount {
        SourceAccount {
            username: name.into(),
            uid,
            primary_domain: domains[0].into(),
            domains: domains.iter().map(|d| (*d).to_owned()).collect(),
            plan: plan.into(),
            disk_bytes: 1000,
            databases: vec![format!("{name}_wp")],
            postgresql_databases: Some(0),
            mailboxes: 2,
            php_versions: vec!["8.3".into(), "5.3".into()],
            left_behind: None,
            dedicated_ipv4: Some(false),
            primary_zone_ttl: Some(300),
        }
    }

    fn created() -> Session {
        Session {
            id: Uuid::new_v4().to_string(),
            actor: "root".into(),
            created_at: "2026-12-16T00:00:00.000Z".into(),
            updated_at: "2026-12-16T00:00:00.000Z".into(),
            state: "created".into(),
            auth: Auth {
                kind: "api-token".into(),
                url: "https://source.example.com:2087".into(),
                token_id: Uuid::new_v4().to_string(),
                tls_fingerprint: None,
            },
            source: None,
            inventory: None,
            local: None,
            selection: Selection::default(),
            conflicts: Vec::new(),
            resolutions: BTreeMap::new(),
            review_digest: None,
            log: Vec::new(),
            error: None,
            progress: BTreeMap::new(),
            results: BTreeMap::new(),
            stop_requested_at: None,
            live: false,
            job: None,
        }
    }

    #[test]
    fn interrupted_live_transfer_preserves_destination_identity_and_blocks_retry() {
        for (live, phase, blocked) in [
            (true, "cutting-over", true),
            (true, "syncing", true),
            (true, "verifying", true),
            (true, "copying", false),
            (false, "verifying", false),
        ] {
            let mut session = created();
            session.live = live;
            session
                .results
                .insert("alice".into(), json!({"createdAccountId":"copy"}));
            let mut progress = Progress {
                target_username: "alice".into(),
                ..Progress::default()
            };
            progress.enter(phase, None, live);
            session.progress.insert("alice".into(), progress);
            fail_unfinished(&mut session);
            assert_eq!(session.progress["alice"].phase, "failed");
            let last = session.progress["alice"].history.last().unwrap();
            assert_eq!(
                (last.phase.as_str(), &last.error),
                ("failed", &session.progress["alice"].error)
            );
            assert_eq!(requires_recovery(&session), blocked);
            let asked: Vec<&str> = stopped_before_switch(&session).collect();
            let closed = blocked && phase != "cutting-over";
            assert_eq!(
                asked,
                if closed { vec!["alice"] } else { vec![] },
                "{phase}"
            );
            if closed {
                let mut opened = session.clone();
                returned(&mut opened, "alice");
                assert_eq!(opened.results["alice"]["sourceRevertConfirmed"], true);
                let p = &opened.progress["alice"];
                assert_eq!(p.error.as_deref(), Some(LIVE_RETURNED));
                assert_eq!(p.history.last().unwrap().error, p.error);
                assert_eq!(opened.error.as_deref(), Some(LIVE_RETURNED));
                // One account that is not known to be open keeps the whole run unconfirmed.
                opened.results.insert(
                    "bob".into(),
                    json!({ "recoveryRequired": true, "sourceRevertConfirmed": false }),
                );
                returned(&mut opened, "alice");
                assert_eq!(opened.error.as_deref(), Some(LIVE_REVIEW));
                assert!(
                    requires_recovery(&opened),
                    "the copy is still to be reviewed"
                );
            }
            session.state = "failed".into();
            assert_eq!(resumable(&session), !blocked);
            session.stop_requested_at = Some("2026-01-01T00:00:00.000Z".into());
            assert!(!resumable(&session), "a person asked it to stop");
            session.stop_requested_at = None;
            for _ in 0..MAX_RESUMES {
                session.log.push(LogEntry {
                    at: String::new(),
                    event: "resume".into(),
                    detail: String::new(),
                });
            }
            assert!(!resumable(&session), "it went on too often");
            assert_eq!(session.results["alice"]["createdAccountId"], "copy");
        }
    }

    fn local() -> LocalInventory {
        LocalInventory {
            usernames: vec!["alice".into()],
            domains: vec!["example.com".into(), "shop.other.net".into()],
            uids: vec![20001],
            plans: vec!["Basic".into()],
        }
    }

    const NOW: &str = "2026-12-16T01:00:00.000Z";

    fn inventoried() -> Session {
        let s = transition(
            &created(),
            Event::Connected(SourceIdentity {
                hostname: "source.example.com".into(),
                version: "0.1.0".into(),
            }),
            NOW,
        )
        .unwrap();
        transition(
            &s,
            Event::Inventory(Inventory {
                accounts: vec![
                    account(
                        "alice",
                        20001,
                        &["alice.example.org", "blog.example.com"],
                        "Basic",
                    ),
                    account("bob", 20002, &["bob.example.org"], "Pro"),
                    account("carol", 20003, &["other.net"], "Basic"),
                ],
                plans: vec![
                    SourcePlan {
                        name: "Basic".into(),
                    },
                    SourcePlan { name: "Pro".into() },
                ],
            }),
            NOW,
        )
        .unwrap()
    }

    #[test]
    fn steps_follow_the_session_states_and_refuse_out_of_order() {
        let s = created();
        let err = transition(&s, Event::Review, NOW).unwrap_err();
        assert_eq!(err.code, ErrorCode::Conflict);
        let bad_identity = transition(
            &s,
            Event::Connected(SourceIdentity {
                hostname: "source.example.com".into(),
                version: "latest".into(),
            }),
            NOW,
        );
        assert!(bad_identity.is_err());
        let s = inventoried();
        assert_eq!(s.state, "inventoried");
        assert_eq!(
            s.log.iter().map(|l| l.event.as_str()).collect::<Vec<_>>(),
            ["connected", "inventory"]
        );
        let s = transition(
            &s,
            Event::Select {
                accounts: vec!["bob".into()],
                plans: vec!["Pro".into()],
                local: local(),
            },
            NOW,
        )
        .unwrap();
        assert_eq!(s.state, "selected");
        assert!(s.conflicts.is_empty());
        let reviewed = transition(&s, Event::Review, NOW).unwrap();
        assert_eq!(reviewed.state, "reviewed");
        let r = build_review(&reviewed);
        assert_eq!(
            reviewed.review_digest.as_deref(),
            Some(review_digest(&r).as_str())
        );
        assert_eq!(r.accounts[0].target, "bob");
        assert!(r.accounts[0].renamed_databases.is_empty());
        assert_eq!(r.accounts[0].php_fallback, ["5.3"]);
        assert_eq!(r.plans[0].action, "create");
        let cancelled = transition(&reviewed, Event::Cancel, NOW).unwrap();
        assert_eq!(cancelled.state, "cancelled");
        assert!(transition(&cancelled, Event::Cancel, NOW).is_err());
    }

    #[test]
    fn conflicts_cover_names_uids_domains_and_plans() {
        let s = inventoried();
        let s = transition(
            &s,
            Event::Select {
                accounts: vec!["alice".into(), "carol".into()],
                plans: vec!["Basic".into()],
                local: local(),
            },
            NOW,
        )
        .unwrap();
        let ids: Vec<&str> = s.conflicts.iter().map(|c| c.id.as_str()).collect();
        assert_eq!(
            ids,
            [
                "username:alice",
                "uid:alice",
                "domain:alice:blog.example.com",
                "domain:carol:other.net",
                "plan:Basic"
            ]
        );
        assert!(s.conflicts[2].detail.contains("overlaps example.com"));
        assert_eq!(s.conflicts[3].choices, ["skip"]);
        // A uid clash is resolved to a new uid; the rest wait for root.
        assert_eq!(s.resolutions.get("uid:alice"), Some(&Resolution::NewUid));
        let err = transition(&s, Event::Review, NOW).unwrap_err();
        assert_eq!(err.code, ErrorCode::PreconditionFailed);
        assert!(err.message.contains("username:alice"));
        let resolve = |s: &Session, id: &str, r: Resolution| {
            transition(
                s,
                Event::Resolve {
                    conflict_id: id.into(),
                    resolution: r,
                },
                NOW,
            )
        };
        assert_eq!(
            resolve(
                &s,
                "username:alice",
                Resolution::Rename { to: "alice".into() }
            )
            .unwrap_err()
            .code,
            ErrorCode::Conflict
        );
        assert_eq!(
            resolve(&s, "domain:carol:other.net", Resolution::DropDomain)
                .unwrap_err()
                .code,
            ErrorCode::Validation
        );
        let s = resolve(
            &s,
            "username:alice",
            Resolution::Rename {
                to: "alice2".into(),
            },
        )
        .unwrap();
        let s = resolve(&s, "domain:alice:blog.example.com", Resolution::DropDomain).unwrap();
        let s = resolve(&s, "domain:carol:other.net", Resolution::Skip).unwrap();
        let s = resolve(&s, "plan:Basic", Resolution::MapPlan { to: "Basic".into() }).unwrap();
        let s = transition(&s, Event::Review, NOW).unwrap();
        let r = build_review(&s);
        assert_eq!(r.accounts.len(), 1);
        assert_eq!(r.accounts[0].target, "alice2");
        assert_eq!(
            serde_json::to_value(&r.accounts[0].renamed_databases).unwrap(),
            json!([{ "source": "alice_wp", "target": "alice2_wp" }])
        );
        assert_eq!(r.accounts[0].domains, ["alice.example.org"]);
        assert_eq!(r.accounts[0].dropped_domains, ["blog.example.com"]);
        assert_eq!(r.skipped, ["carol"]);
        assert_eq!(r.plans[0].action, "map");
    }

    #[test]
    fn a_plan_that_differs_in_capitals_only_is_the_plan_here() {
        let choose = |plans: Vec<String>| {
            transition(
                &inventoried(),
                Event::Select {
                    accounts: vec!["bob".into()],
                    plans,
                    local: LocalInventory {
                        plans: vec!["pro".into()],
                        ..local()
                    },
                },
                NOW,
            )
            .unwrap()
        };
        // Not chosen for a copy: the account lands on the plan here, under its name here.
        let s = choose(Vec::new());
        assert!(s.conflicts.is_empty(), "{:?}", s.conflicts);
        let s = transition(&s, Event::Review, NOW).unwrap();
        assert_eq!(build_review(&s).accounts[0].plan, "pro");
        // Chosen for a copy: the same conflict as an exact name.
        let s = choose(vec!["Pro".into()]);
        assert_eq!(s.conflicts[0].id, "plan:Pro");
        let rename = Event::Resolve {
            conflict_id: "plan:Pro".into(),
            resolution: Resolution::Rename { to: "PRO".into() },
        };
        let refused = transition(&s, rename, NOW).unwrap_err();
        assert_eq!(refused.code, ErrorCode::Conflict);
    }

    #[test]
    fn domain_clashes_follow_the_takeover_rule() {
        let local = vec!["example.com".to_owned(), "www.shop.net".to_owned()];
        assert!(
            domain_clash("example.com", &local)
                .unwrap()
                .contains("already exists")
        );
        assert!(
            domain_clash("a.example.com", &local)
                .unwrap()
                .contains("overlaps")
        );
        assert!(
            domain_clash("shop.net", &local)
                .unwrap()
                .contains("www name")
        );
        assert!(domain_clash("com", &local).is_some());
        assert_eq!(domain_clash("example.org", &local), None);
    }

    #[test]
    fn inventory_replies_are_checked_by_shape_and_names() {
        let reply = json!({
            "source": { "hostname": "source.example.com", "version": "0.1.0" },
            "accounts": [{ "username": "bob", "uid": 20002, "primaryDomain": "bob.example.org",
                "domains": ["bob.example.org"], "plan": "Pro", "diskBytes": 5, "databases": ["bob_wp"],
                "mailboxes": 1, "phpVersions": ["8.3"] }],
            "plans": [{ "name": "Pro" }],
        });
        let (source, inv) = parse_source_inventory(&reply).unwrap();
        assert_eq!(source.hostname, "source.example.com");
        assert!(check_inventory(&inv).is_ok());
        let mut extra = reply.clone();
        extra["accounts"][0]["password"] = json!("x");
        assert!(parse_source_inventory(&extra).is_err());
        let mut twice = reply.clone();
        let first = twice["accounts"][0].clone();
        twice["accounts"].as_array_mut().unwrap().push(first);
        let (_, inv) = parse_source_inventory(&twice).unwrap();
        assert!(
            check_inventory(&inv)
                .unwrap_err()
                .message
                .contains("duplicate")
        );
        // A database kept from another panel has no account prefix; a name MariaDB cannot
        // hold is refused.
        let mut kept_db = reply.clone();
        kept_db["accounts"][0]["databases"] = json!(["alice_wp", "wordpress", "Stock-Cap.v2"]);
        let (_, inv) = parse_source_inventory(&kept_db).unwrap();
        assert!(check_inventory(&inv).is_ok());
        for bad in ["bob..wp", "../wp", "mysql", "_wp"] {
            let mut bad_db = reply.clone();
            bad_db["accounts"][0]["databases"] = json!([bad]);
            let (_, inv) = parse_source_inventory(&bad_db).unwrap();
            assert!(check_inventory(&inv).is_err(), "{bad}");
        }
        assert_eq!(
            read_inventory_reply(
                &json!({ "status": 401, "contentType": "application/json", "body": "{}" })
            )
            .unwrap_err()
            .code,
            ErrorCode::Forbidden
        );
        let not_json = read_inventory_reply(
            &json!({ "status": 200, "contentType": "text/html", "body": "<html>" }),
        )
        .unwrap_err();
        assert_eq!(not_json.detail.get("sourceStatus"), Some(&json!(200)));
    }

    #[test]
    fn source_references_never_carry_secrets() {
        let tok = Uuid::new_v4().to_string();
        let auth = parse_auth(&json!({ "kind": "api-token", "url": "https://Source.example.com:2087/", "tokenId": tok, "tlsFingerprint": null })).unwrap();
        assert_eq!(auth.url, "https://source.example.com:2087");
        for bad in [
            json!({ "kind": "api-token", "url": "https://source.example.com", "tokenId": tok, "token": "xp_x" }),
            json!({ "kind": "ssh-key", "host": "source.example.com" }),
            json!({ "kind": "api-token", "url": "http://source.example.com", "tokenId": tok }),
            json!({ "kind": "api-token", "url": "https://source.example.com", "tokenId": "1" }),
        ] {
            assert!(parse_auth(&bad).is_err(), "{bad}");
        }
    }
}
