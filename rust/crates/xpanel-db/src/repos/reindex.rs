use crate::client::Db;
use crate::errors::{SqliteResultExt, fail_precondition, fail_validation};
use crate::repos::util::clamp_limit;
use crate::validation::now_iso;
use rusqlite::{Connection, params, params_from_iter, types::Value};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use xpanel_core::{
    Account, AccountStatus, DomainKind, Id, Limit, PhpHandler, Result, ShellAccess, SiteType,
};
use xpanel_state::validate::checksum_state_tree;
use xpanel_state::{DatabaseEngine, StateSnapshot, StoredResellerOversell};

pub const REBUILT_DERIVED_TABLES: &[&str] = &[
    "idx_resellers",
    "idx_plans",
    "idx_accounts",
    "idx_domains",
    "idx_service_users",
    "idx_databases",
    "search_fts",
];

pub const UNTOUCHED_OPERATIONAL_TABLES: &[&str] = &[
    "principals",
    "sessions",
    "totp_enrollments",
    "api_tokens",
    "audit_log",
    "jobs",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SearchEntityKind {
    Account,
    Domain,
    ServiceUser,
    Database,
    Plan,
    Reseller,
}

impl SearchEntityKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Account => "account",
            Self::Domain => "domain",
            Self::ServiceUser => "service-user",
            Self::Database => "database",
            Self::Plan => "plan",
            Self::Reseller => "reseller",
        }
    }

    pub fn from_db(s: &str) -> Self {
        match s {
            "domain" => Self::Domain,
            "service-user" => Self::ServiceUser,
            "database" => Self::Database,
            "plan" => Self::Plan,
            "reseller" => Self::Reseller,
            _ => Self::Account,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SearchHit {
    pub kind: SearchEntityKind,
    pub entity_id: String,
    pub account_id: Option<String>,
    pub owner_id: Option<String>,
    pub title: String,
    pub subtitle: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IndexedDomainRow {
    pub id: Id,
    pub account_id: Id,
    pub name: String,
    pub kind: DomainKind,
    pub doc_root: String,
    pub site_type: SiteType,
    pub php_version: String,
    pub php_handler: String,
    pub suspended: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IndexedResellerRow {
    pub id: Id,
    pub username: String,
    pub acl: Vec<String>,
    pub max_accounts: Limit,
    pub total_disk_mb: Limit,
    pub total_bandwidth_mb: Limit,
    pub oversell_disk: bool,
    pub oversell_bandwidth: bool,
    pub nameservers: Vec<String>,
    pub delegated_ips: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IndexedPlanRow {
    pub id: Id,
    pub name: String,
    pub owner_id: Option<Id>,
    pub feature_list_id: Id,
    pub disk_mb: Limit,
    pub bandwidth_mb_month: Limit,
    pub memory_mb: Limit,
    pub cpu_percent: Limit,
    pub max_processes: Limit,
    pub php_workers: Limit,
    pub dedicated_ip: bool,
    pub shell: ShellAccess,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReindexResult {
    pub resellers: usize,
    pub plans: usize,
    pub accounts: usize,
    pub domains: usize,
    pub service_users: usize,
    pub databases: usize,
    pub fts_entries: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReindexDomainInput {
    pub id: Id,
    pub account_id: Id,
    pub name: String,
    pub kind: DomainKind,
    pub parent_id: Option<Id>,
    pub doc_root: String,
    pub site_type: SiteType,
    pub upstream: Option<String>,
    pub redirect_to: Option<String>,
    pub redirect_code: Option<i64>,
    pub php_version: String,
    pub php_handler: String,
    pub wildcard: bool,
    pub certificate_id: Option<Id>,
    pub suspended: bool,
    pub expires_at: Option<String>,
    pub path_quota_mb: Option<Limit>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReindexServiceUserInput {
    pub id: Id,
    pub account_id: Id,
    pub domain_id: Id,
    pub local_part: String,
    pub login: String,
    pub email: bool,
    pub ftp: bool,
    pub webdisk: bool,
    pub mailbox_quota_mb: Limit,
    pub ftp_dir: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReindexDatabaseInput {
    pub id: Id,
    pub account_id: Id,
    pub engine: String,
    pub name: String,
    pub trashed_at: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct ReindexSnapshot {
    pub resellers: Vec<IndexedResellerRow>,
    pub plans: Vec<IndexedPlanRow>,
    pub accounts: Vec<Account>,
    pub domains: Vec<ReindexDomainInput>,
    pub service_users: Vec<ReindexServiceUserInput>,
    pub databases: Vec<ReindexDatabaseInput>,
}

fn limit_to_sql(l: Limit) -> Option<i64> {
    match l {
        Limit::Unlimited => None,
        Limit::Bounded(n) => i64::try_from(n).ok(),
    }
}

fn sql_to_limit(v: Option<i64>) -> Limit {
    match v {
        None => Limit::Unlimited,
        Some(n) if n >= 0 => Limit::Bounded(n as u64),
        Some(_) => Limit::Bounded(0),
    }
}

fn read_operational_counts(conn: &Connection) -> Result<BTreeMap<&'static str, i64>> {
    let mut counts = BTreeMap::new();
    for &table in UNTOUCHED_OPERATIONAL_TABLES {
        let cnt: i64 = conn
            .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0))
            .map_db()?;
        counts.insert(table, cnt);
    }
    Ok(counts)
}

struct InternalReindexAccount<'a> {
    id: &'a str,
    username: &'a str,
    uid: u32,
    gid: u32,
    home: &'a str,
    primary_domain: &'a str,
    plan_id: &'a str,
    owner_id: Option<&'a str>,
    status: AccountStatus,
    suspend_reason: Option<&'a str>,
    suspended_at: Option<&'a str>,
    contact_email: &'a str,
    ipv4: &'a str,
    shell: ShellAccess,
    created_at: &'a str,
}

fn assert_unique_by<'a, T, K, F>(
    items: &'a [T],
    key_fn: F,
    label: &str,
) -> Result<HashMap<String, &'a T>>
where
    K: AsRef<str>,
    F: Fn(&'a T) -> K,
{
    let mut map = HashMap::with_capacity(items.len());
    for item in items {
        let key = key_fn(item).as_ref().to_string();
        if map.contains_key(&key) {
            return Err(fail_validation(format!(
                "snapshot has duplicate {label}: \"{key}\""
            )));
        }
        map.insert(key, item);
    }
    Ok(map)
}

fn is_lower_sha256_hex(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// Verifies that a `StateSnapshot` is checksum-coherent, UID-allocator-coherent,
/// and referentially intact before derived SQLite index tables are wiped.
pub fn verify_snapshot_coherence(snapshot: &StateSnapshot) -> Result<()> {
    if !is_lower_sha256_hex(&snapshot.checksum) {
        return Err(fail_validation(
            "snapshot.checksum must be a 64-character lowercase hex SHA-256 digest",
        ));
    }
    let computed = checksum_state_tree(snapshot);
    if computed != snapshot.checksum {
        return Err(fail_validation(format!(
            "snapshot checksum mismatch: refusing to wipe derived SQLite indexes (expected {}, actual {computed})",
            snapshot.checksum
        )));
    }

    let feature_by_id = assert_unique_by(
        &snapshot.feature_lists,
        |f| f.id.as_str(),
        "feature list id",
    )?;
    let reseller_by_id = assert_unique_by(&snapshot.resellers, |r| r.id.as_str(), "reseller id")?;
    let _ = assert_unique_by(
        &snapshot.resellers,
        |r| r.username.to_ascii_lowercase(),
        "reseller username",
    )?;
    let plan_by_id = assert_unique_by(&snapshot.plans, |p| p.id.as_str(), "plan id")?;
    let _ = assert_unique_by(
        &snapshot.plans,
        |p| p.name.to_ascii_lowercase(),
        "plan name",
    )?;
    let account_by_id = assert_unique_by(&snapshot.accounts, |a| a.id.as_str(), "account id")?;
    let _ = assert_unique_by(
        &snapshot.accounts,
        |a| a.username.to_ascii_lowercase(),
        "account username",
    )?;
    let _ = assert_unique_by(&snapshot.accounts, |a| a.uid.to_string(), "account uid")?;
    let domain_by_id = assert_unique_by(&snapshot.domains, |d| d.id.as_str(), "domain id")?;
    let _ = assert_unique_by(
        &snapshot.domains,
        |d| d.name.to_ascii_lowercase(),
        "domain name",
    )?;
    let _ = assert_unique_by(
        &snapshot.service_users,
        |u| u.id.as_str(),
        "service user id",
    )?;
    let _ = assert_unique_by(
        &snapshot.service_users,
        |u| u.login.to_ascii_lowercase(),
        "service user login",
    )?;
    let db_by_id = assert_unique_by(&snapshot.databases, |d| d.id.as_str(), "database id")?;
    let _ = assert_unique_by(
        &snapshot.databases,
        |d| d.name.to_ascii_lowercase(),
        "database name",
    )?;

    for p in &snapshot.plans {
        if !feature_by_id.contains_key(p.feature_list_id.as_str()) {
            return Err(fail_validation(format!(
                "snapshot plan \"{}\" references missing featureListId \"{}\"",
                p.name, p.feature_list_id
            )));
        }
        if let Some(owner_id) = p.owner_id.as_deref()
            && !reseller_by_id.contains_key(owner_id)
        {
            return Err(fail_validation(format!(
                "snapshot plan \"{}\" references missing reseller \"{}\"",
                p.name, owner_id
            )));
        }
    }

    let mut allocated_by_uid: HashMap<u32, &str> =
        HashMap::with_capacity(snapshot.uid_allocator.allocated.len());
    for entry in &snapshot.uid_allocator.allocated {
        if allocated_by_uid.contains_key(&entry.uid) {
            return Err(fail_validation(format!(
                "snapshot uidAllocator has duplicate uid {}",
                entry.uid
            )));
        }
        allocated_by_uid.insert(entry.uid, entry.username.as_str());
    }

    for a in &snapshot.accounts {
        if !plan_by_id.contains_key(a.plan_id.as_str()) {
            return Err(fail_validation(format!(
                "snapshot account \"{}\" references missing plan \"{}\"",
                a.username, a.plan_id
            )));
        }
        if let Some(owner_id) = a.owner_id.as_deref()
            && !reseller_by_id.contains_key(owner_id)
        {
            return Err(fail_validation(format!(
                "snapshot account \"{}\" references missing reseller \"{}\"",
                a.username, owner_id
            )));
        }
        let allocated_user = allocated_by_uid.get(&a.uid).copied();
        if allocated_user != Some(a.username.as_str()) || snapshot.uid_allocator.next_uid <= a.uid {
            return Err(fail_validation(format!(
                "snapshot account \"{}\" (uid {}) is incoherent with uidAllocator",
                a.username, a.uid
            )));
        }
        let has_primary = snapshot.domains.iter().any(|d| {
            d.account_id == a.id && d.kind == DomainKind::Primary && d.name == a.primary_domain
        });
        if !has_primary {
            return Err(fail_validation(format!(
                "snapshot account \"{}\" is missing its primary domain \"{}\"",
                a.username, a.primary_domain
            )));
        }
    }

    for d in &snapshot.domains {
        if !account_by_id.contains_key(d.account_id.as_str()) {
            return Err(fail_validation(format!(
                "snapshot domain \"{}\" references missing account \"{}\"",
                d.name, d.account_id
            )));
        }
        if let Some(parent_id) = d.parent_id.as_deref() {
            let valid_parent = domain_by_id
                .get(parent_id)
                .is_some_and(|parent| parent.account_id == d.account_id);
            if !valid_parent {
                return Err(fail_validation(format!(
                    "snapshot domain \"{}\" references invalid parent domain \"{}\"",
                    d.name, parent_id
                )));
            }
        }
    }

    for u in &snapshot.service_users {
        if !account_by_id.contains_key(u.account_id.as_str()) {
            return Err(fail_validation(format!(
                "snapshot service user \"{}\" references missing account \"{}\"",
                u.login, u.account_id
            )));
        }
        let valid_domain = domain_by_id
            .get(u.domain_id.as_str())
            .is_some_and(|dom| dom.account_id == u.account_id);
        if !valid_domain {
            return Err(fail_validation(format!(
                "snapshot service user \"{}\" references invalid domain \"{}\"",
                u.login, u.domain_id
            )));
        }
    }

    for d in &snapshot.databases {
        if !account_by_id.contains_key(d.account_id.as_str()) {
            return Err(fail_validation(format!(
                "snapshot database \"{}\" references missing account \"{}\"",
                d.name, d.account_id
            )));
        }
    }

    for du in &snapshot.database_users {
        if !account_by_id.contains_key(du.account_id.as_str()) {
            return Err(fail_validation(format!(
                "snapshot database user \"{}\" references missing account \"{}\"",
                du.name, du.account_id
            )));
        }
        for g in &du.grants {
            let valid_db = db_by_id
                .get(g.database_id.as_str())
                .is_some_and(|target| target.account_id == du.account_id);
            if !valid_db {
                return Err(fail_validation(format!(
                    "snapshot database user \"{}\" references invalid grant database \"{}\"",
                    du.name, g.database_id
                )));
            }
        }
    }

    Ok(())
}

/// Verifies referential integrity and identifier uniqueness on a `ReindexSnapshot`
/// before derived SQLite index tables are wiped.
pub fn verify_reindex_snapshot_coherence(snapshot: &ReindexSnapshot) -> Result<()> {
    let reseller_by_id = assert_unique_by(&snapshot.resellers, |r| r.id.as_str(), "reseller id")?;
    let _ = assert_unique_by(
        &snapshot.resellers,
        |r| r.username.to_ascii_lowercase(),
        "reseller username",
    )?;
    let plan_by_id = assert_unique_by(&snapshot.plans, |p| p.id.as_str(), "plan id")?;
    let _ = assert_unique_by(
        &snapshot.plans,
        |p| p.name.to_ascii_lowercase(),
        "plan name",
    )?;
    let account_by_id = assert_unique_by(&snapshot.accounts, |a| a.id.as_str(), "account id")?;
    let _ = assert_unique_by(
        &snapshot.accounts,
        |a| a.username.to_ascii_lowercase(),
        "account username",
    )?;
    let _ = assert_unique_by(&snapshot.accounts, |a| a.uid.to_string(), "account uid")?;
    let domain_by_id = assert_unique_by(&snapshot.domains, |d| d.id.as_str(), "domain id")?;
    let _ = assert_unique_by(
        &snapshot.domains,
        |d| d.name.to_ascii_lowercase(),
        "domain name",
    )?;
    let _ = assert_unique_by(
        &snapshot.service_users,
        |u| u.id.as_str(),
        "service user id",
    )?;
    let _ = assert_unique_by(
        &snapshot.service_users,
        |u| u.login.to_ascii_lowercase(),
        "service user login",
    )?;
    let _ = assert_unique_by(&snapshot.databases, |d| d.id.as_str(), "database id")?;
    let _ = assert_unique_by(
        &snapshot.databases,
        |d| d.name.to_ascii_lowercase(),
        "database name",
    )?;

    for p in &snapshot.plans {
        if let Some(owner_id) = p.owner_id.as_deref()
            && !reseller_by_id.contains_key(owner_id)
        {
            return Err(fail_validation(format!(
                "snapshot plan \"{}\" references missing reseller \"{}\"",
                p.name, owner_id
            )));
        }
    }

    for a in &snapshot.accounts {
        if !plan_by_id.contains_key(a.plan_id.as_str()) {
            return Err(fail_validation(format!(
                "snapshot account \"{}\" references missing plan \"{}\"",
                a.username, a.plan_id
            )));
        }
        if let Some(owner_id) = a.owner_id.as_deref()
            && !reseller_by_id.contains_key(owner_id)
        {
            return Err(fail_validation(format!(
                "snapshot account \"{}\" references missing reseller \"{}\"",
                a.username, owner_id
            )));
        }
        let has_primary = snapshot.domains.iter().any(|d| {
            d.account_id == a.id && d.kind == DomainKind::Primary && d.name == a.primary_domain
        });
        if !has_primary {
            return Err(fail_validation(format!(
                "snapshot account \"{}\" is missing its primary domain \"{}\"",
                a.username, a.primary_domain
            )));
        }
    }

    for d in &snapshot.domains {
        if !account_by_id.contains_key(d.account_id.as_str()) {
            return Err(fail_validation(format!(
                "snapshot domain \"{}\" references missing account \"{}\"",
                d.name, d.account_id
            )));
        }
        if let Some(parent_id) = d.parent_id.as_deref() {
            let valid_parent = domain_by_id
                .get(parent_id)
                .is_some_and(|parent| parent.account_id == d.account_id);
            if !valid_parent {
                return Err(fail_validation(format!(
                    "snapshot domain \"{}\" references invalid parent domain \"{}\"",
                    d.name, parent_id
                )));
            }
        }
    }

    for u in &snapshot.service_users {
        if !account_by_id.contains_key(u.account_id.as_str()) {
            return Err(fail_validation(format!(
                "snapshot service user \"{}\" references missing account \"{}\"",
                u.login, u.account_id
            )));
        }
        let valid_domain = domain_by_id
            .get(u.domain_id.as_str())
            .is_some_and(|dom| dom.account_id == u.account_id);
        if !valid_domain {
            return Err(fail_validation(format!(
                "snapshot service user \"{}\" references invalid domain \"{}\"",
                u.login, u.domain_id
            )));
        }
    }

    for d in &snapshot.databases {
        if !account_by_id.contains_key(d.account_id.as_str()) {
            return Err(fail_validation(format!(
                "snapshot database \"{}\" references missing account \"{}\"",
                d.name, d.account_id
            )));
        }
    }

    Ok(())
}

pub fn reindex_from_state(db: &Db, snapshot: &StateSnapshot) -> Result<ReindexResult> {
    verify_snapshot_coherence(snapshot)?;

    let resellers: Vec<IndexedResellerRow> = snapshot
        .resellers
        .iter()
        .map(|r| {
            let (oversell_disk, oversell_bandwidth) = match &r.oversell {
                StoredResellerOversell::PerResource(ov) => (ov.disk, ov.bandwidth),
                StoredResellerOversell::UniformBool(b) => (*b, *b),
            };
            IndexedResellerRow {
                id: r.id.clone(),
                username: r.username.clone(),
                acl: r.acl.clone(),
                max_accounts: r.max_accounts,
                total_disk_mb: r.total_disk_mb,
                total_bandwidth_mb: r.total_bandwidth_mb,
                oversell_disk,
                oversell_bandwidth,
                nameservers: r.nameservers.clone(),
                delegated_ips: r.delegated_ips.clone(),
            }
        })
        .collect();

    let plans: Vec<IndexedPlanRow> = snapshot
        .plans
        .iter()
        .map(|p| IndexedPlanRow {
            id: p.id.clone(),
            name: p.name.clone(),
            owner_id: p.owner_id.clone(),
            feature_list_id: p.feature_list_id.clone(),
            disk_mb: p.resources.disk_mb,
            bandwidth_mb_month: p.resources.bandwidth_mb_month,
            memory_mb: p.resources.memory_mb,
            cpu_percent: p.resources.cpu_percent,
            max_processes: p.resources.max_processes,
            php_workers: p.caps.php_workers,
            dedicated_ip: p.dedicated_ip,
            shell: p.shell,
        })
        .collect();

    let accounts: Vec<InternalReindexAccount<'_>> = snapshot
        .accounts
        .iter()
        .map(|a| InternalReindexAccount {
            id: a.id.as_str(),
            username: a.username.as_str(),
            uid: a.uid,
            gid: a.gid,
            home: a.home.as_str(),
            primary_domain: a.primary_domain.as_str(),
            plan_id: a.plan_id.as_str(),
            owner_id: a.owner_id.as_deref(),
            status: a.status,
            suspend_reason: a.suspend_reason.as_deref(),
            suspended_at: a.suspended_at.as_deref(),
            contact_email: a.contact_email.as_str(),
            ipv4: a.ipv4.as_str(),
            shell: a.shell,
            created_at: a.created_at.as_str(),
        })
        .collect();

    let domains: Vec<ReindexDomainInput> = snapshot
        .domains
        .iter()
        .map(|d| {
            let php_handler = match d.php.handler {
                PhpHandler::Fpm => "fpm",
                PhpHandler::Cgi => "cgi",
                PhpHandler::Suphp => "suphp",
                PhpHandler::Lsphp => "lsphp",
            }
            .to_string();
            ReindexDomainInput {
                id: d.id.clone(),
                account_id: d.account_id.clone(),
                name: d.name.clone(),
                kind: d.kind,
                parent_id: d.parent_id.clone(),
                doc_root: d.doc_root.clone(),
                site_type: d.site_type,
                upstream: d.upstream.clone(),
                redirect_to: d.redirect.as_ref().map(|r| r.to.clone()),
                redirect_code: d.redirect.as_ref().map(|r| i64::from(r.code)),
                php_version: d.php.version.clone(),
                php_handler,
                wildcard: d.wildcard,
                certificate_id: d.certificate_id.clone(),
                suspended: d.suspended,
                expires_at: d.expires_at.clone(),
                path_quota_mb: Some(d.path_quota_mb),
            }
        })
        .collect();

    let service_users: Vec<ReindexServiceUserInput> = snapshot
        .service_users
        .iter()
        .map(|su| ReindexServiceUserInput {
            id: su.id.clone(),
            account_id: su.account_id.clone(),
            domain_id: su.domain_id.clone(),
            local_part: su.local_part.clone(),
            login: su.login.clone(),
            email: su.services.email,
            ftp: su.services.ftp,
            webdisk: su.services.webdisk,
            mailbox_quota_mb: su.mailbox_quota_mb,
            ftp_dir: su.ftp_dir.clone(),
        })
        .collect();

    let databases: Vec<ReindexDatabaseInput> = snapshot
        .databases
        .iter()
        .map(|db_item| ReindexDatabaseInput {
            id: db_item.id.clone(),
            account_id: db_item.account_id.clone(),
            engine: match db_item.engine {
                DatabaseEngine::Mariadb => "mariadb".to_string(),
                DatabaseEngine::Postgresql => "postgresql".to_string(),
            },
            name: db_item.name.clone(),
            trashed_at: db_item.trashed_at.clone(),
        })
        .collect();

    reindex_inner(
        db,
        &resellers,
        &plans,
        &accounts,
        &domains,
        &service_users,
        &databases,
    )
}

pub fn reindex_from_snapshot(db: &Db, snapshot: &ReindexSnapshot) -> Result<ReindexResult> {
    verify_reindex_snapshot_coherence(snapshot)?;

    let accounts: Vec<InternalReindexAccount<'_>> = snapshot
        .accounts
        .iter()
        .map(|a| InternalReindexAccount {
            id: a.id.as_str(),
            username: a.username.as_str(),
            uid: a.uid,
            gid: a.gid,
            home: a.home.as_str(),
            primary_domain: a.primary_domain.as_str(),
            plan_id: a.plan_id.as_str(),
            owner_id: a.owner_id.as_deref(),
            status: a.status,
            suspend_reason: a.suspend_reason.as_deref(),
            suspended_at: None,
            contact_email: a.contact_email.as_str(),
            ipv4: a.ipv4.as_str(),
            shell: a.shell,
            created_at: a.created_at.as_str(),
        })
        .collect();

    reindex_inner(
        db,
        &snapshot.resellers,
        &snapshot.plans,
        &accounts,
        &snapshot.domains,
        &snapshot.service_users,
        &snapshot.databases,
    )
}

fn reindex_inner(
    db: &Db,
    resellers: &[IndexedResellerRow],
    plans: &[IndexedPlanRow],
    accounts: &[InternalReindexAccount<'_>],
    domains: &[ReindexDomainInput],
    service_users: &[ReindexServiceUserInput],
    databases: &[ReindexDatabaseInput],
) -> Result<ReindexResult> {
    db.transaction(|tx| {
        let before = read_operational_counts(tx)?;
        tx.execute_batch(
            "DELETE FROM idx_databases;
             DELETE FROM idx_service_users;
             DELETE FROM idx_domains;
             DELETE FROM idx_accounts;
             DELETE FROM idx_plans;
             DELETE FROM idx_resellers;
             DELETE FROM search_fts;",
        )
        .map_db()?;

        let now = now_iso();
        let mut fts_entries = 0usize;

        for r in resellers {
            let acl_json = serde_json::to_string(&r.acl).unwrap_or_else(|_| "[]".to_string());
            let ns_json =
                serde_json::to_string(&r.nameservers).unwrap_or_else(|_| "[]".to_string());
            let ip_json =
                serde_json::to_string(&r.delegated_ips).unwrap_or_else(|_| "[]".to_string());
            tx.execute(
                "INSERT INTO idx_resellers (
                   id, username, acl, max_accounts, total_disk_mb, total_bandwidth_mb,
                   oversell, oversell_bandwidth, nameservers, delegated_ips, created_at, updated_at
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
                params![
                    r.id,
                    r.username,
                    acl_json,
                    limit_to_sql(r.max_accounts),
                    limit_to_sql(r.total_disk_mb),
                    limit_to_sql(r.total_bandwidth_mb),
                    if r.oversell_disk { 1i64 } else { 0i64 },
                    if r.oversell_bandwidth { 1i64 } else { 0i64 },
                    ns_json,
                    ip_json,
                    now,
                    now,
                ],
            )
            .map_db()?;
            let kw = [r.nameservers.join(" "), r.delegated_ips.join(" ")].join(" ");
            tx.execute(
                "INSERT INTO search_fts (kind, entity_id, account_id, owner_id, title, subtitle, keywords)
                 VALUES ('reseller', ?1, '', '', ?2, 'reseller', ?3)",
                params![r.id, r.username, kw.trim()],
            )
            .map_db()?;
            fts_entries += 1;
        }

        for p in plans {
            let shell_s = match p.shell {
                ShellAccess::None => "none",
                ShellAccess::Jailed => "jailed",
            };
            tx.execute(
                "INSERT INTO idx_plans (
                   id, name, owner_id, feature_list_id, disk_mb, bandwidth_mb_month,
                   memory_mb, cpu_percent, max_processes, php_workers, dedicated_ip, shell, created_at, updated_at
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
                params![
                    p.id,
                    p.name,
                    p.owner_id,
                    p.feature_list_id,
                    limit_to_sql(p.disk_mb),
                    limit_to_sql(p.bandwidth_mb_month),
                    limit_to_sql(p.memory_mb),
                    limit_to_sql(p.cpu_percent),
                    limit_to_sql(p.max_processes),
                    limit_to_sql(p.php_workers),
                    if p.dedicated_ip { 1i64 } else { 0i64 },
                    shell_s,
                    now,
                    now,
                ],
            )
            .map_db()?;
            tx.execute(
                "INSERT INTO search_fts (kind, entity_id, account_id, owner_id, title, subtitle, keywords)
                 VALUES ('plan', ?1, '', ?2, ?3, 'hosting plan', ?4)",
                params![p.id, p.owner_id.as_deref().unwrap_or(""), p.name, shell_s],
            )
            .map_db()?;
            fts_entries += 1;
        }

        let mut account_by_id: HashMap<&str, &InternalReindexAccount<'_>> = HashMap::new();
        for a in accounts {
            account_by_id.insert(a.id, a);
            let status_s = match a.status {
                AccountStatus::Active => "active",
                AccountStatus::Suspended => "suspended",
                AccountStatus::Terminating => "terminating",
            };
            let shell_s = match a.shell {
                ShellAccess::None => "none",
                ShellAccess::Jailed => "jailed",
            };
            tx.execute(
                "INSERT INTO idx_accounts (
                   id, username, uid, gid, home, primary_domain, plan_id, owner_id,
                   status, suspend_reason, suspended_at, contact_email, ipv4, shell, created_at, updated_at
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16)",
                params![
                    a.id,
                    a.username,
                    i64::from(a.uid),
                    i64::from(a.gid),
                    a.home,
                    a.primary_domain,
                    a.plan_id,
                    a.owner_id,
                    status_s,
                    a.suspend_reason,
                    a.suspended_at,
                    a.contact_email,
                    a.ipv4,
                    shell_s,
                    a.created_at,
                    now,
                ],
            )
            .map_db()?;
            let kw = format!("{} {} uid:{} {}", a.contact_email, a.ipv4, a.uid, status_s);
            tx.execute(
                "INSERT INTO search_fts (kind, entity_id, account_id, owner_id, title, subtitle, keywords)
                 VALUES ('account', ?1, ?1, ?2, ?3, ?4, ?5)",
                params![
                    a.id,
                    a.owner_id.unwrap_or(""),
                    a.username,
                    a.primary_domain,
                    kw,
                ],
            )
            .map_db()?;
            fts_entries += 1;
        }

        for d in domains {
            let acc = account_by_id
                .get(d.account_id.as_str())
                .copied()
                .ok_or_else(|| {
                    fail_validation(format!(
                        "snapshot domain \"{}\" references missing account \"{}\"",
                        d.name, d.account_id
                    ))
                })?;
            let kind_s = match d.kind {
                DomainKind::Primary => "primary",
                DomainKind::Addon => "addon",
                DomainKind::Alias => "alias",
                DomainKind::Subdomain => "subdomain",
            };
            let site_s = match d.site_type {
                SiteType::Php => "php",
                SiteType::Static => "static",
                SiteType::Proxy => "proxy",
                SiteType::Node => "node",
                SiteType::Python => "python",
            };
            tx.execute(
                "INSERT INTO idx_domains (
                   id, account_id, name, kind, parent_id, doc_root, site_type,
                   upstream, redirect_to, redirect_code, php_version, php_handler,
                   wildcard, certificate_id, suspended, expires_at, path_quota_mb, created_at, updated_at
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19)",
                params![
                    d.id,
                    d.account_id,
                    d.name,
                    kind_s,
                    d.parent_id,
                    d.doc_root,
                    site_s,
                    d.upstream,
                    d.redirect_to,
                    d.redirect_code,
                    d.php_version,
                    d.php_handler,
                    if d.wildcard { 1i64 } else { 0i64 },
                    d.certificate_id,
                    if d.suspended { 1i64 } else { 0i64 },
                    d.expires_at,
                    d.path_quota_mb.and_then(limit_to_sql),
                    acc.created_at,
                    now,
                ],
            )
            .map_db()?;
            let sub = format!("{} ({})", acc.username, kind_s);
            let kw = format!("{} {} php{}", d.doc_root, site_s, d.php_version);
            tx.execute(
                "INSERT INTO search_fts (kind, entity_id, account_id, owner_id, title, subtitle, keywords)
                 VALUES ('domain', ?1, ?2, ?3, ?4, ?5, ?6)",
                params![
                    d.id,
                    d.account_id,
                    acc.owner_id.unwrap_or(""),
                    d.name,
                    sub,
                    kw,
                ],
            )
            .map_db()?;
            fts_entries += 1;
        }

        for su in service_users {
            let acc = account_by_id
                .get(su.account_id.as_str())
                .copied()
                .ok_or_else(|| {
                    fail_validation(format!(
                        "snapshot service user \"{}\" references missing account \"{}\"",
                        su.login, su.account_id
                    ))
                })?;
            tx.execute(
                "INSERT INTO idx_service_users (
                   id, account_id, domain_id, local_part, address,
                   email, ftp, webdisk, mailbox_quota_mb, ftp_dir, created_at, updated_at
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
                params![
                    su.id,
                    su.account_id,
                    su.domain_id,
                    su.local_part,
                    su.login,
                    if su.email { 1i64 } else { 0i64 },
                    if su.ftp { 1i64 } else { 0i64 },
                    if su.webdisk { 1i64 } else { 0i64 },
                    limit_to_sql(su.mailbox_quota_mb),
                    su.ftp_dir,
                    acc.created_at,
                    now,
                ],
            )
            .map_db()?;
            let mut kw_parts = Vec::new();
            if su.email {
                kw_parts.push("email");
            }
            if su.ftp {
                kw_parts.push("ftp");
            }
            if su.webdisk {
                kw_parts.push("webdisk");
            }
            tx.execute(
                "INSERT INTO search_fts (kind, entity_id, account_id, owner_id, title, subtitle, keywords)
                 VALUES ('service-user', ?1, ?2, ?3, ?4, ?5, ?6)",
                params![
                    su.id,
                    su.account_id,
                    acc.owner_id.unwrap_or(""),
                    su.login,
                    acc.username,
                    kw_parts.join(" "),
                ],
            )
            .map_db()?;
            fts_entries += 1;
        }

        // The index holds MariaDB databases; PostgreSQL ones are read from the state store.
        for db_item in databases
            .iter()
            .filter(|d| d.engine.is_empty() || d.engine == "mariadb")
        {
            let acc = account_by_id
                .get(db_item.account_id.as_str())
                .copied()
                .ok_or_else(|| {
                    fail_validation(format!(
                        "snapshot database \"{}\" references missing account \"{}\"",
                        db_item.name, db_item.account_id
                    ))
                })?;
            tx.execute(
                "INSERT INTO idx_databases (id, account_id, engine, name, trashed_at, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![
                    db_item.id,
                    db_item.account_id,
                    db_item.engine,
                    db_item.name,
                    db_item.trashed_at,
                    acc.created_at,
                ],
            )
            .map_db()?;
            tx.execute(
                "INSERT INTO search_fts (kind, entity_id, account_id, owner_id, title, subtitle, keywords)
                 VALUES ('database', ?1, ?2, ?3, ?4, ?5, ?6)",
                params![
                    db_item.id,
                    db_item.account_id,
                    acc.owner_id.unwrap_or(""),
                    db_item.name,
                    acc.username,
                    db_item.engine,
                ],
            )
            .map_db()?;
            fts_entries += 1;
        }

        let after = read_operational_counts(tx)?;
        for &table in UNTOUCHED_OPERATIONAL_TABLES {
            if after.get(table) != before.get(table) {
                return Err(fail_precondition(format!(
                    "reindex unexpectedly mutated operational table \"{table}\""
                )));
            }
        }

        Ok(ReindexResult {
            resellers: resellers.len(),
            plans: plans.len(),
            accounts: accounts.len(),
            domains: domains.len(),
            service_users: service_users.len(),
            databases: databases.len(),
            fts_entries,
        })
    })
}

fn sanitize_fts_query(raw: &str) -> String {
    let tokens: Vec<String> = raw
        .split_whitespace()
        .map(|t| {
            t.chars()
                .filter(|&c| !matches!(c, '"' | '\'' | '*' | '^' | '(' | ')' | ':' | '-'))
                .collect::<String>()
                .trim()
                .to_string()
        })
        .filter(|t| !t.is_empty())
        .collect();
    if tokens.is_empty() {
        String::new()
    } else {
        tokens
            .into_iter()
            .map(|t| format!("\"{t}\"*"))
            .collect::<Vec<_>>()
            .join(" AND ")
    }
}

pub fn search_index(
    db: &Db,
    query: &str,
    account_id: Option<&str>,
    owner_id: Option<&str>,
    kind: Option<SearchEntityKind>,
    limit: Option<usize>,
) -> Result<Vec<SearchHit>> {
    let fts_expr = sanitize_fts_query(query);
    if fts_expr.is_empty() {
        return Ok(Vec::new());
    }
    let lim = clamp_limit(limit, 25, 200)?;
    let mut clauses = vec!["search_fts MATCH ?1".to_string()];
    let mut params: Vec<Value> = vec![Value::Text(fts_expr)];
    if let Some(aid) = account_id {
        params.push(Value::Text(aid.to_ascii_lowercase()));
        clauses.push(format!("account_id = ?{}", params.len()));
    }
    if let Some(oid) = owner_id {
        params.push(Value::Text(oid.to_ascii_lowercase()));
        clauses.push(format!("owner_id = ?{}", params.len()));
    }
    if let Some(k) = kind {
        params.push(Value::Text(k.as_str().to_string()));
        clauses.push(format!("kind = ?{}", params.len()));
    }
    params.push(Value::Integer(lim as i64));
    let sql = format!(
        "SELECT kind, entity_id, account_id, owner_id, title, subtitle
         FROM search_fts
         WHERE {}
         ORDER BY rank
         LIMIT ?{}",
        clauses.join(" AND "),
        params.len()
    );

    db.with_conn(|conn| {
        let mut stmt = conn.prepare(&sql).map_db()?;
        let rows = stmt
            .query_map(params_from_iter(params), |r| {
                let kind_s: String = r.get(0)?;
                let aid: String = r.get(2)?;
                let oid: String = r.get(3)?;
                Ok(SearchHit {
                    kind: SearchEntityKind::from_db(&kind_s),
                    entity_id: r.get(1)?,
                    account_id: if aid.is_empty() { None } else { Some(aid) },
                    owner_id: if oid.is_empty() { None } else { Some(oid) },
                    title: r.get(4)?,
                    subtitle: r.get(5)?,
                })
            })
            .map_db()?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r.map_db()?);
        }
        Ok(out)
    })
}

pub fn list_indexed_accounts(
    db: &Db,
    owner_id: Option<&str>,
    plan_id: Option<&str>,
    status: Option<AccountStatus>,
    limit: Option<usize>,
) -> Result<Vec<Account>> {
    let lim = clamp_limit(limit, 100, 1000)?;
    let mut clauses: Vec<String> = Vec::new();
    let mut params: Vec<Value> = Vec::new();
    if let Some(oid) = owner_id {
        params.push(Value::Text(oid.to_ascii_lowercase()));
        clauses.push(format!("owner_id = ?{}", params.len()));
    }
    if let Some(pid) = plan_id {
        params.push(Value::Text(pid.to_ascii_lowercase()));
        clauses.push(format!("plan_id = ?{}", params.len()));
    }
    if let Some(st) = status {
        let s = match st {
            AccountStatus::Active => "active",
            AccountStatus::Suspended => "suspended",
            AccountStatus::Terminating => "terminating",
        };
        params.push(Value::Text(s.to_string()));
        clauses.push(format!("status = ?{}", params.len()));
    }
    params.push(Value::Integer(lim as i64));
    let where_sql = if clauses.is_empty() {
        String::new()
    } else {
        format!("WHERE {}", clauses.join(" AND "))
    };
    let sql = format!(
        "SELECT id, username, uid, gid, home, primary_domain, plan_id, owner_id,
                status, suspend_reason, contact_email, ipv4, shell, created_at
         FROM idx_accounts {where_sql} ORDER BY username ASC LIMIT ?{}",
        params.len()
    );

    db.with_conn(|conn| {
        let mut stmt = conn.prepare(&sql).map_db()?;
        let rows = stmt
            .query_map(params_from_iter(params), |r| {
                let status_s: String = r.get(8)?;
                let shell_s: String = r.get(12)?;
                let uid: i64 = r.get(2)?;
                let gid: i64 = r.get(3)?;
                Ok(Account {
                    id: r.get(0)?,
                    username: r.get(1)?,
                    uid: u32::try_from(uid).unwrap_or(0),
                    gid: u32::try_from(gid).unwrap_or(0),
                    home: r.get(4)?,
                    primary_domain: r.get(5)?,
                    plan_id: r.get(6)?,
                    owner_id: r.get(7)?,
                    status: match status_s.as_str() {
                        "suspended" => AccountStatus::Suspended,
                        "terminating" => AccountStatus::Terminating,
                        _ => AccountStatus::Active,
                    },
                    suspend_reason: r.get(9)?,
                    contact_email: r.get(10)?,
                    ipv4: r.get(11)?,
                    ipv6: None,
                    shell: if shell_s == "jailed" {
                        ShellAccess::Jailed
                    } else {
                        ShellAccess::None
                    },
                    created_at: r.get(13)?,
                })
            })
            .map_db()?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r.map_db()?);
        }
        Ok(out)
    })
}

pub fn list_indexed_domains(
    db: &Db,
    account_id: Option<&str>,
    kind: Option<DomainKind>,
    limit: Option<usize>,
) -> Result<Vec<IndexedDomainRow>> {
    let lim = clamp_limit(limit, 100, 1000)?;
    let mut clauses: Vec<String> = Vec::new();
    let mut params: Vec<Value> = Vec::new();
    if let Some(aid) = account_id {
        params.push(Value::Text(aid.to_ascii_lowercase()));
        clauses.push(format!("account_id = ?{}", params.len()));
    }
    if let Some(k) = kind {
        let s = match k {
            DomainKind::Primary => "primary",
            DomainKind::Addon => "addon",
            DomainKind::Alias => "alias",
            DomainKind::Subdomain => "subdomain",
        };
        params.push(Value::Text(s.to_string()));
        clauses.push(format!("kind = ?{}", params.len()));
    }
    params.push(Value::Integer(lim as i64));
    let where_sql = if clauses.is_empty() {
        String::new()
    } else {
        format!("WHERE {}", clauses.join(" AND "))
    };
    let sql = format!(
        "SELECT id, account_id, name, kind, doc_root, site_type, php_version, php_handler, suspended
         FROM idx_domains {where_sql} ORDER BY name ASC LIMIT ?{}",
        params.len()
    );
    db.with_conn(|conn| {
        let mut stmt = conn.prepare(&sql).map_db()?;
        let rows = stmt
            .query_map(params_from_iter(params), |r| {
                let kind_s: String = r.get(3)?;
                let site_s: String = r.get(5)?;
                let suspended: i64 = r.get(8)?;
                Ok(IndexedDomainRow {
                    id: r.get(0)?,
                    account_id: r.get(1)?,
                    name: r.get(2)?,
                    kind: match kind_s.as_str() {
                        "addon" => DomainKind::Addon,
                        "alias" => DomainKind::Alias,
                        "subdomain" => DomainKind::Subdomain,
                        _ => DomainKind::Primary,
                    },
                    doc_root: r.get(4)?,
                    site_type: match site_s.as_str() {
                        "static" => SiteType::Static,
                        "proxy" => SiteType::Proxy,
                        "node" => SiteType::Node,
                        "python" => SiteType::Python,
                        _ => SiteType::Php,
                    },
                    php_version: r.get(6)?,
                    php_handler: r.get(7)?,
                    suspended: suspended != 0,
                })
            })
            .map_db()?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r.map_db()?);
        }
        Ok(out)
    })
}

pub fn list_indexed_resellers(db: &Db) -> Result<Vec<IndexedResellerRow>> {
    db.with_conn(|conn| {
        let mut stmt = conn
            .prepare(
                "SELECT id, username, acl, max_accounts, total_disk_mb, total_bandwidth_mb,
                        oversell, oversell_bandwidth, nameservers, delegated_ips
                 FROM idx_resellers ORDER BY username ASC",
            )
            .map_db()?;
        let rows = stmt
            .query_map([], |r| {
                let acl_s: String = r.get(2)?;
                let ns_s: String = r.get(8)?;
                let ip_s: String = r.get(9)?;
                let oversell: i64 = r.get(6)?;
                let oversell_bw: i64 = r.get(7)?;
                Ok(IndexedResellerRow {
                    id: r.get(0)?,
                    username: r.get(1)?,
                    acl: serde_json::from_str(&acl_s).unwrap_or_default(),
                    max_accounts: sql_to_limit(r.get(3)?),
                    total_disk_mb: sql_to_limit(r.get(4)?),
                    total_bandwidth_mb: sql_to_limit(r.get(5)?),
                    oversell_disk: oversell != 0,
                    oversell_bandwidth: oversell_bw != 0,
                    nameservers: serde_json::from_str(&ns_s).unwrap_or_default(),
                    delegated_ips: serde_json::from_str(&ip_s).unwrap_or_default(),
                })
            })
            .map_db()?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r.map_db()?);
        }
        Ok(out)
    })
}

pub fn list_indexed_plans(db: &Db, owner_id: Option<Option<&str>>) -> Result<Vec<IndexedPlanRow>> {
    let (where_sql, param_opt): (&str, Option<String>) = match owner_id {
        None => ("", None),
        Some(None) => ("WHERE owner_id IS NULL", None),
        Some(Some(oid)) => ("WHERE owner_id = ?1", Some(oid.to_ascii_lowercase())),
    };
    let sql = format!(
        "SELECT id, name, owner_id, feature_list_id, disk_mb, bandwidth_mb_month,
                memory_mb, cpu_percent, max_processes, php_workers, dedicated_ip, shell
         FROM idx_plans {where_sql} ORDER BY name ASC"
    );
    db.with_conn(|conn| {
        let mut stmt = conn.prepare(&sql).map_db()?;
        let map_row = |r: &rusqlite::Row<'_>| -> rusqlite::Result<IndexedPlanRow> {
            let ded_ip: i64 = r.get(10)?;
            let shell_s: String = r.get(11)?;
            Ok(IndexedPlanRow {
                id: r.get(0)?,
                name: r.get(1)?,
                owner_id: r.get(2)?,
                feature_list_id: r.get(3)?,
                disk_mb: sql_to_limit(r.get(4)?),
                bandwidth_mb_month: sql_to_limit(r.get(5)?),
                memory_mb: sql_to_limit(r.get(6)?),
                cpu_percent: sql_to_limit(r.get(7)?),
                max_processes: sql_to_limit(r.get(8)?),
                php_workers: sql_to_limit(r.get(9)?),
                dedicated_ip: ded_ip != 0,
                shell: if shell_s == "jailed" {
                    ShellAccess::Jailed
                } else {
                    ShellAccess::None
                },
            })
        };
        let mut out = Vec::new();
        if let Some(p) = param_opt {
            let rows = stmt.query_map(params![p], map_row).map_db()?;
            for r in rows {
                out.push(r.map_db()?);
            }
        } else {
            let rows = stmt.query_map([], map_row).map_db()?;
            for r in rows {
                out.push(r.map_db()?);
            }
        }
        Ok(out)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn postgresql_databases_stay_out_of_the_mariadb_index() {
        let db = Db::open_test().unwrap();
        let account: Account = serde_json::from_value(serde_json::json!({
            "id": "11111111-1111-4111-8111-111111111111", "username": "al", "uid": 20000, "gid": 20000,
            "home": "/home/al", "primaryDomain": "al.example", "planId": "22222222-2222-4222-8222-222222222222",
            "ownerId": null, "status": "active", "suspendReason": null, "contactEmail": "a@al.example",
            "ipv4": "192.0.2.1", "shell": "none", "createdAt": "2026-12-16T00:00:00Z"
        }))
        .unwrap();
        let database = |id: &str, engine: &str, name: &str| ReindexDatabaseInput {
            id: id.to_owned(),
            account_id: account.id.clone(),
            engine: engine.to_owned(),
            name: name.to_owned(),
            trashed_at: None,
        };
        let snapshot = ReindexSnapshot {
            plans: vec![IndexedPlanRow {
                id: account.plan_id.clone(),
                name: "basic".to_owned(),
                owner_id: None,
                feature_list_id: "55555555-5555-4555-8555-555555555555".to_owned(),
                disk_mb: Limit::Unlimited,
                bandwidth_mb_month: Limit::Unlimited,
                memory_mb: Limit::Unlimited,
                cpu_percent: Limit::Unlimited,
                max_processes: Limit::Unlimited,
                php_workers: Limit::Unlimited,
                dedicated_ip: false,
                shell: account.shell,
            }],
            accounts: vec![account.clone()],
            domains: vec![ReindexDomainInput {
                id: "66666666-6666-4666-8666-666666666666".to_owned(),
                account_id: account.id.clone(),
                name: account.primary_domain.clone(),
                kind: DomainKind::Primary,
                parent_id: None,
                doc_root: "/home/al/public_html".to_owned(),
                site_type: SiteType::Php,
                upstream: None,
                redirect_to: None,
                redirect_code: None,
                php_version: "8.3".to_owned(),
                php_handler: "fpm".to_owned(),
                wildcard: false,
                certificate_id: None,
                suspended: false,
                expires_at: None,
                path_quota_mb: None,
            }],
            databases: vec![
                database("33333333-3333-4333-8333-333333333333", "mariadb", "al_m"),
                database("44444444-4444-4444-8444-444444444444", "postgresql", "al_p"),
            ],
            ..ReindexSnapshot::default()
        };
        reindex_from_snapshot(&db, &snapshot)
            .expect("a PostgreSQL database does not break the reindex");
        let engines: Vec<String> = db
            .with_conn(|c| {
                let mut st = c.prepare("SELECT engine FROM idx_databases").map_db()?;
                let rows = st.query_map([], |r| r.get(0)).map_db()?;
                rows.collect::<std::result::Result<_, _>>().map_db()
            })
            .unwrap();
        assert_eq!(engines, ["mariadb"]);
    }
}
