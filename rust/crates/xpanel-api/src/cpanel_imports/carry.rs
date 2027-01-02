//! What an import carries beside sites, mailboxes and databases, and the mapping of every item of
//! the account: as the source had it and as it is here. The account's mapping report reads the
//! rows from the import's result (`result.mapping`); a row's note starts with the review code.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Map, Value, json};
use xpanel_core::{Limit, PlanCaps, ResourceLimits, ShellAccess};
use xpanel_lifecycle::inplace::model::{Mapping, MappingState};
use xpanel_os::mail_routing::check_change;
use xpanel_os::mail_spam::account_settings;
use xpanel_state::{
    AccountLimits, DatabaseRemoteAccessEntry, MutationOptions, NewReseller, PhpSettings, Plan,
    ResellerOversell, StateStore,
};

use crate::mail_routing::{context, records};

/// The rows of one account's mapping, in the order the import met the items.
pub(super) struct Report {
    account: String,
    rows: Vec<Mapping>,
}

impl Report {
    pub(super) fn new(account: &str) -> Self {
        Self {
            account: account.to_owned(),
            rows: Vec::new(),
        }
    }

    fn row(
        &mut self,
        kind: &str,
        subject: &str,
        source: Option<&str>,
        xpanel: Option<&str>,
        state: MappingState,
        note: Option<&str>,
    ) {
        self.rows.push(Mapping {
            account: self.account.clone(),
            kind: kind.to_owned(),
            subject: subject.to_owned(),
            source: source.map(str::to_owned),
            xpanel: xpanel.map(str::to_owned),
            state,
            note: note.map(str::to_owned),
        });
    }

    /// Carried with the same value.
    pub(super) fn same(&mut self, kind: &str, subject: &str, source: Option<&str>, xpanel: &str) {
        self.row(
            kind,
            subject,
            source,
            Some(xpanel),
            MappingState::Same,
            None,
        );
    }

    /// Carried in this server's form; `note` says how.
    pub(super) fn converted(
        &mut self,
        kind: &str,
        subject: &str,
        source: Option<&str>,
        xpanel: &str,
        note: &str,
    ) {
        self.row(
            kind,
            subject,
            source,
            Some(xpanel),
            MappingState::Converted,
            Some(note),
        );
    }

    /// Not here; `note` says why.
    pub(super) fn not_carried(
        &mut self,
        kind: &str,
        subject: &str,
        source: Option<&str>,
        note: &str,
    ) {
        self.row(
            kind,
            subject,
            source,
            None,
            MappingState::NotCarried,
            Some(note),
        );
    }

    /// Adds the rows to the mapping a result already holds.
    pub(super) fn append_to(self, result: &mut Value) {
        let mut rows = match result.get_mut("mapping").map(Value::take) {
            Some(Value::Array(rows)) => rows,
            _ => Vec::new(),
        };
        rows.extend(
            self.rows
                .into_iter()
                .filter_map(|m| serde_json::to_value(m).ok()),
        );
        result["mapping"] = Value::Array(rows);
    }
}

fn limit_text(l: Limit) -> String {
    match l {
        Limit::Unlimited => "unlimited".to_owned(),
        Limit::Bounded(n) => n.to_string(),
    }
}

fn read_limit(v: Option<&Value>) -> Option<Limit> {
    v.and_then(|v| serde_json::from_value(v.clone()).ok())
}

// ---- owner --------------------------------------------------------------------------------------

/// The reseller an import put the account under, and whether the import made it.
pub(super) struct Owner {
    pub(super) id: Option<String>,
    pub(super) created: bool,
}

/// The reseller that owns the account here: the reseller of that name, or a new one with no
/// privileges and no sign-in until root grants them. A customer some panels keep above their
/// accounts has nothing like it here and is named.
pub(super) fn owner(
    store: &StateStore,
    acc: &Value,
    report: &mut Report,
    opts: &MutationOptions,
) -> xpanel_core::Result<Owner> {
    if let Some(customer) = acc["customer"].as_str().filter(|c| !c.is_empty()) {
        report.not_carried(
            "owner",
            customer,
            Some(customer),
            "customer-not-carried: a customer above several accounts has no counterpart here; each account stands alone",
        );
    }
    let root = Owner {
        id: None,
        created: false,
    };
    let Some(login) = acc["owner"]
        .as_str()
        .filter(|o| !o.is_empty() && *o != "root")
    else {
        report.same("owner", "root", Some("root"), "root");
        return Ok(root);
    };
    let Ok(name) = xpanel_core::validation::validate_username(login) else {
        report.not_carried(
            "owner",
            login,
            Some(login),
            "reseller-name-unusable: this server gives no reseller that name; the account belongs to root",
        );
        return Ok(root);
    };
    if let Some(r) = store.get_reseller_by_username(&name)? {
        report.same("owner", login, Some(login), &r.username);
        return Ok(Owner {
            id: Some(r.id),
            created: false,
        });
    }
    let made = store.create_reseller(
        &NewReseller {
            id: None,
            username: name,
            acl: Vec::new(),
            max_accounts: Limit::Unlimited,
            total_disk_mb: Limit::Unlimited,
            total_bandwidth_mb: Limit::Unlimited,
            oversell: ResellerOversell {
                disk: false,
                bandwidth: false,
            },
            nameservers: Vec::new(),
            delegated_ips: Vec::new(),
            package_limits: None,
            shared_ip: None,
            contact_email: None,
            suspended: None,
        },
        opts,
    );
    match made {
        Ok(r) => {
            report.converted(
                "owner",
                login,
                Some(login),
                &r.username,
                "reseller-created: the reseller has no privileges and no sign-in until root grants them in Resellers",
            );
            Ok(Owner {
                id: Some(r.id),
                created: true,
            })
        }
        Err(e) => {
            report.not_carried(
                "owner",
                login,
                Some(login),
                &format!(
                    "reseller-not-created: {}; the account belongs to root",
                    e.message
                ),
            );
            Ok(root)
        }
    }
}

// ---- shell --------------------------------------------------------------------------------------

/// The shell access a source grants, as this server grants it: a login shell runs jailed here
/// and a shell that refuses logins is none. None for a value not read here.
pub(super) fn shell_of(raw: &str) -> Option<ShellAccess> {
    match raw {
        "none" => Some(ShellAccess::None),
        "jailed" | "full" => Some(ShellAccess::Jailed),
        path if path.starts_with('/') && !path.ends_with('/') => {
            let program = path.rsplit('/').next().unwrap_or_default();
            Some(if matches!(program, "nologin" | "false" | "noshell") {
                ShellAccess::None
            } else {
                ShellAccess::Jailed
            })
        }
        _ => None,
    }
}

/// The account's shell access under a plan that grants `plan_shell`, with its row.
pub(super) fn shell(
    acc: &Value,
    subject: &str,
    plan_shell: ShellAccess,
    report: &mut Report,
) -> ShellAccess {
    let raw = acc["shell"].as_str().unwrap_or("none");
    let Some(wanted) = shell_of(raw) else {
        report.not_carried(
            "shell",
            subject,
            Some(raw),
            "shell-unknown: the shell is not one this server reads; the account has no shell access",
        );
        return ShellAccess::None;
    };
    match (wanted, plan_shell) {
        (ShellAccess::None, _) if raw == "none" => report.same("shell", subject, Some(raw), "none"),
        (ShellAccess::None, _) => report.converted(
            "shell",
            subject,
            Some(raw),
            "none",
            "shell-none: a shell that refuses logins is no shell access here",
        ),
        (ShellAccess::Jailed, ShellAccess::Jailed) if raw == "jailed" => {
            report.same("shell", subject, Some(raw), "jailed");
        }
        (ShellAccess::Jailed, ShellAccess::Jailed) => report.converted(
            "shell",
            subject,
            Some(raw),
            "jailed",
            "shell-jailed: a login shell runs in the account's jail here",
        ),
        (ShellAccess::Jailed, ShellAccess::None) => {
            report.not_carried(
                "shell",
                subject,
                Some(raw),
                "shell-not-in-plan: the account's plan grants no shell access",
            );
            return ShellAccess::None;
        }
    }
    wanted
}

// ---- limits and features ------------------------------------------------------------------------

const RESOURCE_KEYS: [&str; 9] = [
    "diskMb",
    "bandwidthMbMonth",
    "ioReadBps",
    "ioWriteBps",
    "ioReadIops",
    "ioWriteIops",
    "memoryMb",
    "maxProcesses",
    "cpuPercent",
];
const CAP_KEYS: [&str; 9] = [
    "addonDomains",
    "aliasDomains",
    "subdomains",
    "mailboxes",
    "forwarders",
    "mailingLists",
    "ftpAccounts",
    "databases",
    "phpWorkers",
];
const MAILBOX_QUOTA: &str = "defaultMailboxQuotaMb";

/// The account's own value of each plan limit the source states, by its name here: disk and
/// bandwidth as `diskQuotaMb` and `bandwidthMbMonth`, the other resources in `resources`, the
/// counts in `caps`, and `defaultMailboxQuotaMb`. A value in a form not read here is left out.
pub(super) fn source_limits(acc: &Value) -> BTreeMap<&'static str, Limit> {
    let mut out = BTreeMap::new();
    for key in RESOURCE_KEYS {
        let v = match key {
            "diskMb" => acc.get("diskQuotaMb"),
            "bandwidthMbMonth" => acc.get("bandwidthMbMonth"),
            k => acc["resources"].get(k),
        };
        if let Some(l) = read_limit(v) {
            out.insert(key, l);
        }
    }
    for key in CAP_KEYS {
        if let Some(l) = read_limit(acc["caps"].get(key)) {
            out.insert(key, l);
        }
    }
    if let Some(l) = read_limit(acc.get(MAILBOX_QUOTA)) {
        out.insert(MAILBOX_QUOTA, l);
    }
    out
}

/// The limits the account `plan` brings states. A source that shows how many pages the PHP of a site
/// ran at once and sets no limit on them keeps the largest of these numbers past `here`, the one
/// the account would get: its sites on one PHP version share a pool.
pub(super) fn stated_limits(plan: &Value, here: Limit) -> BTreeMap<&'static str, Limit> {
    let mut limits = source_limits(&plan["account"]);
    let domains = plan["domains"].as_array().into_iter().flatten();
    let pool = domains.filter_map(|d| d["phpWorkers"].as_u64()).max();
    let pool = pool.map(|n| n.min(u64::from(xpanel_os::validate::FPM_MAX_CHILDREN)));
    if let (Some(pool), Limit::Bounded(here)) = (pool, here)
        && pool > here
    {
        limits.entry("phpWorkers").or_insert(Limit::Bounded(pool));
    }
    limits
}

/// Limits the old server says nothing of, each with the value it has here.
#[derive(Default)]
pub(super) struct Unstated {
    resources: Vec<(&'static str, u64)>,
    caps: Vec<(&'static str, u64)>,
}

impl Unstated {
    /// As the arguments of `xwhmapi account set-limits`.
    pub(super) fn arguments(&self) -> String {
        let group = |name: &str, limits: &[(&str, u64)]| {
            let values: Vec<String> = limits.iter().map(|(k, n)| format!("\"{k}\":{n}")).collect();
            (!values.is_empty()).then(|| format!("'{name}:={{{}}}'", values.join(",")))
        };
        let groups = [
            group("resources", &self.resources),
            group("caps", &self.caps),
        ];
        groups.into_iter().flatten().collect::<Vec<_>>().join(" ")
    }
}

impl std::fmt::Display for Unstated {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let all = self.resources.iter().chain(&self.caps);
        let words: Vec<String> = all.map(|(k, n)| format!("{k} {n}")).collect();
        f.write_str(&words.join(", "))
    }
}

/// The limits `source` says nothing of. Those that are off here need no word.
pub(super) fn unstated(
    resources: &ResourceLimits,
    caps: &PlanCaps,
    source: &BTreeMap<&'static str, Limit>,
) -> Unstated {
    let (mut resources, mut caps) = (resources.clone(), caps.clone());
    let mut out = Unstated::default();
    for key in RESOURCE_KEYS.into_iter().chain(CAP_KEYS) {
        if source.contains_key(key) {
            continue;
        }
        if let Some(Limit::Bounded(n)) = resource_slot(&mut resources, key) {
            out.resources.push((key, *n));
        } else if let Some(Limit::Bounded(n)) = cap_slot(&mut caps, key) {
            out.caps.push((key, *n));
        }
    }
    out
}

fn resource_slot<'a>(r: &'a mut ResourceLimits, key: &str) -> Option<&'a mut Limit> {
    Some(match key {
        "diskMb" => &mut r.disk_mb,
        "bandwidthMbMonth" => &mut r.bandwidth_mb_month,
        "ioReadBps" => &mut r.io_read_bps,
        "ioWriteBps" => &mut r.io_write_bps,
        "ioReadIops" => &mut r.io_read_iops,
        "ioWriteIops" => &mut r.io_write_iops,
        "memoryMb" => &mut r.memory_mb,
        "maxProcesses" => &mut r.max_processes,
        "cpuPercent" => &mut r.cpu_percent,
        _ => return None,
    })
}

fn cap_slot<'a>(c: &'a mut PlanCaps, key: &str) -> Option<&'a mut Limit> {
    Some(match key {
        "addonDomains" => &mut c.addon_domains,
        "aliasDomains" => &mut c.alias_domains,
        "subdomains" => &mut c.subdomains,
        "mailboxes" => &mut c.mailboxes,
        "forwarders" => &mut c.forwarders,
        "mailingLists" => &mut c.mailing_lists,
        "ftpAccounts" => &mut c.ftp_accounts,
        "databases" => &mut c.databases,
        "phpWorkers" => &mut c.php_workers,
        _ => return None,
    })
}

/// Sets the source's limits on a new plan's values. The default mailbox quota never passes the
/// disk quota, which the plan check requires.
pub(super) fn set_limits(
    resources: &mut ResourceLimits,
    caps: &mut PlanCaps,
    mailbox_quota: &mut Limit,
    source: &BTreeMap<&'static str, Limit>,
) {
    for (key, value) in source {
        if let Some(slot) = resource_slot(resources, key).or_else(|| cap_slot(caps, key)) {
            *slot = *value;
        } else if *key == MAILBOX_QUOTA {
            *mailbox_quota = *value;
        }
    }
    if let (Limit::Bounded(disk), Limit::Bounded(quota)) = (resources.disk_mb, *mailbox_quota)
        && quota > disk
    {
        *mailbox_quota = Limit::Bounded(disk);
    }
}

/// A plan's value of limit `key`; None for a name no plan limit has.
pub(super) fn plan_value(plan: &Plan, key: &str) -> Option<Limit> {
    let mut resources = plan.resources.clone();
    let mut caps = plan.caps.clone();
    if key == MAILBOX_QUOTA {
        return Some(plan.default_mailbox_quota_mb);
    }
    resource_slot(&mut resources, key)
        .or_else(|| cap_slot(&mut caps, key))
        .map(|l| *l)
}

/// The source's limits that differ from those of `plan`, as the account's own limits; None
/// when none differs. The default mailbox quota is the plan's alone.
pub(super) fn overrides(
    plan: &Plan,
    source: &BTreeMap<&'static str, Limit>,
) -> Option<AccountLimits> {
    let mut resources = BTreeMap::new();
    let mut caps = BTreeMap::new();
    for (key, value) in source {
        if plan_value(plan, key) == Some(*value) || *key == MAILBOX_QUOTA {
            continue;
        }
        if RESOURCE_KEYS.contains(key) {
            resources.insert((*key).to_owned(), Some(*value));
        } else {
            caps.insert((*key).to_owned(), Some(*value));
        }
    }
    (!resources.is_empty() || !caps.is_empty()).then(|| AccountLimits {
        resources: (!resources.is_empty()).then_some(resources),
        caps: (!caps.is_empty()).then_some(caps),
    })
}

/// A row for each limit the source names (`account.limits`), against the account's effective
/// plan here.
pub(super) fn limit_rows(acc: &Value, effective: &Plan, report: &mut Report) {
    for l in acc["limits"].as_array().into_iter().flatten() {
        let name = l["sourceName"].as_str().unwrap_or_default();
        let value = l["sourceValue"].as_str().unwrap_or_default();
        match l["xpanelName"].as_str() {
            None => report.not_carried(
                "limit",
                name,
                Some(value),
                "limit-not-carried: no limit here of that kind",
            ),
            Some(key) => match plan_value(effective, key) {
                None => report.not_carried(
                    "limit",
                    name,
                    Some(value),
                    &format!("limit-not-carried: no limit here is called {key}"),
                ),
                Some(here) if limit_text(here) == value => {
                    report.same("limit", name, Some(value), &limit_text(here));
                }
                Some(here) => {
                    let here = limit_text(here);
                    report.converted(
                        "limit",
                        name,
                        Some(value),
                        &here,
                        &format!("limit-converted: {key} {here}"),
                    );
                }
            },
        }
    }
}

fn feature_key(f: &Value) -> Option<String> {
    f["xpanelName"]
        .as_str()
        .filter(|k| xpanel_state::validate::validate_feature_keys(&[(*k).to_owned()]).is_ok())
        .map(str::to_owned)
}

/// The features here the source switched off (`account.features`), in one sorted list; None
/// when the source names no features.
pub(super) fn disabled_features(acc: &Value) -> Option<Vec<String>> {
    let list = acc["features"].as_array().filter(|f| !f.is_empty())?;
    let set: BTreeSet<String> = list
        .iter()
        .filter(|f| f["enabled"] == false)
        .filter_map(feature_key)
        .collect();
    Some(set.into_iter().collect())
}

/// The global feature list that switches off exactly `disabled`, or a new one named after
/// `name`. Returns its id and whether it was made now.
pub(super) fn feature_list(
    store: &StateStore,
    name: &str,
    disabled: &[String],
    opts: &MutationOptions,
) -> xpanel_core::Result<(String, bool)> {
    let lists = store.list_feature_lists(Some(None))?;
    if let Some(f) = lists
        .iter()
        .find(|f| f.name.eq_ignore_ascii_case(name) && f.disabled == disabled)
        .or_else(|| lists.iter().find(|f| f.disabled == disabled))
    {
        return Ok((f.id.clone(), false));
    }
    let taken = |n: &str| lists.iter().any(|f| f.name.eq_ignore_ascii_case(n));
    let free = std::iter::once(name.to_owned())
        .chain((2..100).map(|i| format!("{name}-{i}")))
        .find(|n| !taken(n))
        .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
    let made = store.create_feature_list(
        &xpanel_state::NewFeatureList {
            name: free,
            owner_id: None,
            disabled: disabled.to_vec(),
        },
        opts,
    )?;
    Ok((made.id, true))
}

/// A row for each feature the source names, against the feature list of the account's plan.
pub(super) fn feature_rows(acc: &Value, disabled_here: &[String], report: &mut Report) {
    for f in acc["features"].as_array().into_iter().flatten() {
        let name = f["sourceName"].as_str().unwrap_or_default();
        let on = f["enabled"] == true;
        let source = if on { "on" } else { "off" };
        let Some(key) = feature_key(f) else {
            let why = match f["xpanelName"].as_str() {
                None => "feature-not-carried: no feature here of that kind".to_owned(),
                Some(k) => format!("feature-not-carried: no feature here is called {k}"),
            };
            report.not_carried("feature", name, Some(source), &why);
            continue;
        };
        let here_on = !disabled_here.contains(&key);
        let here = format!("{key} {}", if here_on { "on" } else { "off" });
        if here_on == on {
            report.same("feature", name, Some(source), &here);
        } else {
            report.converted(
                "feature",
                name,
                Some(source),
                &here,
                "feature-plan: the plan chosen here sets it otherwise",
            );
        }
    }
}

// ---- remote database hosts ----------------------------------------------------------------------

/// The hosts other than this one the source let every database user of the account connect from
/// (`remoteDbHosts`), as remote access entries here: an entry opens to all of them, so a host that
/// only some of them had is named with its user. The source server's own address becomes the
/// account's address here. Every host (`%`), a host name and a pattern are never granted here and
/// are named.
pub(super) fn remote_hosts(
    plan: &Value,
    here: &str,
    report: &mut Report,
) -> Vec<DatabaseRemoteAccessEntry> {
    let source_ips: BTreeSet<&str> = plan["account"]["sourceIps"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    let listed: Vec<&str> = plan["remoteDbHosts"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    // The host as the source wrote it, and whether every user had it.
    let mut asked: Vec<(String, &str, bool)> =
        listed.iter().map(|h| ((*h).to_owned(), *h, true)).collect();
    for user in plan["dbUsers"].as_array().into_iter().flatten() {
        let name = user["name"].as_str().unwrap_or_default();
        let hosts = user["hosts"]
            .as_array()
            .into_iter()
            .flatten()
            .chain(std::iter::once(&user["host"]))
            .filter_map(Value::as_str)
            .filter(|h| !listed.contains(h));
        asked.extend(hosts.map(|h| (format!("{name}@{h}"), h, false)));
    }
    let now = crate::session::now_iso_utc();
    let mut out: Vec<DatabaseRemoteAccessEntry> = Vec::new();
    let mut seen = BTreeSet::new();
    for (subject, raw, everyone) in asked {
        let host = raw.trim().to_ascii_lowercase();
        if matches!(host.as_str(), "localhost" | "127.0.0.1" | "::1")
            || !seen.insert(subject.clone())
        {
            continue;
        }
        if host == "%" {
            report.not_carried(
                "remote-access",
                &subject,
                Some(raw),
                "remote-mysql-any-host: this server never lets a database user connect from every host; add the hosts it needs in Remote Database Access",
            );
            continue;
        }
        let entry = match xpanel_os::db::assert_db_host(&host) {
            Ok(_) if !everyone => {
                report.not_carried(
                    "remote-access",
                    &subject,
                    Some(raw),
                    "remote-mysql-hosts: an address in Remote Database Access lets in every database user of the account, and the old server did not let all of them in from this one",
                );
                continue;
            }
            Ok(_) if source_ips.contains(host.as_str()) => {
                report.converted(
                    "remote-access",
                    &subject,
                    Some(raw),
                    here,
                    "remote-mysql-own-address: the old server's own address is the account's address here",
                );
                here.to_owned()
            }
            Ok(h) => {
                report.same("remote-access", &subject, Some(raw), &h);
                h
            }
            Err(e) => {
                report.not_carried(
                    "remote-access",
                    &subject,
                    Some(raw),
                    &format!("remote-mysql-host-unusable: {}", e.message),
                );
                continue;
            }
        };
        if out.iter().any(|e| e.host == entry) {
            continue;
        }
        if out.len() >= 100 {
            report.not_carried(
                "remote-access",
                &subject,
                Some(raw),
                "remote-mysql-too-many: an account here lets at most 100 hosts connect",
            );
            continue;
        }
        out.push(DatabaseRemoteAccessEntry {
            host: entry,
            comment: "Imported from the old server".to_owned(),
            created_at: now.clone(),
        });
    }
    out
}

// ---- site settings ------------------------------------------------------------------------------

/// The PHP settings a site set at the source (`domains[].phpIni`) that a site may set here,
/// added to its PHP settings, each checked on its own; every other one is named.
/// An upload size above the server's largest upload stays the site's own and runs as that limit, and
/// so does a `memory_limit` above the account's `memory`.
pub(super) fn php_ini(
    php: &mut PhpSettings,
    domain: &Value,
    upload_mb: u64,
    memory: Limit,
    report: &mut Report,
) {
    let name = domain["name"].as_str().unwrap_or_default();
    let size = xpanel_os::validate::parse_ini_size;
    let request = domain["phpIni"]["post_max_size"].as_str();
    let request = request.filter(|r| size(r).is_some_and(|bytes| bytes > 0));
    for (key, raw) in domain["phpIni"].as_object().into_iter().flatten() {
        let subject = format!("{name} {key}");
        let value = raw.as_str().unwrap_or_default();
        // PHP took no file above its request, whatever the source wrote.
        let taken = request
            .filter(|r| key == "upload_max_filesize" && size(value) > size(r))
            .unwrap_or(value);
        // What the source kept from the site stays off beside this server's own list.
        if key == "disable_functions" {
            php.disabled_functions = xpanel_os::validate::site_disabled_functions(value);
            report.same("php-setting", &subject, Some(value), value);
            continue;
        }
        if php.ini.len() >= xpanel_os::validate::MAX_INI_ENTRIES && !php.ini.contains_key(key) {
            report.not_carried(
                "php-setting",
                &subject,
                Some(value),
                "php-setting-not-carried: a site sets at most 64 PHP settings here",
            );
            continue;
        }
        let one = BTreeMap::from([(key.clone(), taken.to_owned())]);
        match xpanel_os::validate::sanitize_php_ini(&one, None) {
            Ok(clean) => {
                let here = clean.get(key).cloned().unwrap_or_default();
                if xpanel_os::validate::assert_upload_sizes(&clean, upload_mb).is_err() {
                    report.converted(
                        "php-setting",
                        &subject,
                        Some(value),
                        &format!("{upload_mb}M"),
                        "php-setting-limited: this is the largest upload this server allows a site",
                    );
                } else if let Limit::Bounded(mb) = memory
                    && xpanel_os::validate::sanitize_php_ini(&clean, Some(memory)).is_err()
                {
                    report.converted(
                        "php-setting",
                        &subject,
                        Some(value),
                        &format!("{mb}M"),
                        "php-setting-limited: this is all the memory the account may use here",
                    );
                } else if here == value {
                    report.same("php-setting", &subject, Some(value), &here);
                } else if taken != value {
                    report.converted(
                        "php-setting",
                        &subject,
                        Some(value),
                        &here,
                        "php-setting-limited: PHP takes no file larger than post_max_size",
                    );
                } else {
                    report.converted(
                        "php-setting",
                        &subject,
                        Some(value),
                        &here,
                        "php-setting-converted: written in this server's form",
                    );
                }
                php.ini.extend(clean);
            }
            Err(e) => report.not_carried(
                "php-setting",
                &subject,
                Some(value),
                &format!("php-setting-not-carried: {}", e.message),
            ),
        }
    }
}

/// The pages the source's PHP ran at once for a site (`domains[].phpWorkers`), as far as the
/// account's limit `cap` and this server allow them. A site never runs fewer than any other here.
pub(super) fn php_workers(php: &mut PhpSettings, domain: &Value, cap: Limit, report: &mut Report) {
    let own = php.fpm.max_children;
    let Some(there) = domain["phpWorkers"].as_u64().filter(|n| *n > own) else {
        return;
    };
    let most = match cap {
        Limit::Bounded(n) => n,
        Limit::Unlimited => u64::MAX,
    };
    let here = (there.min(most)).min(u64::from(xpanel_os::validate::FPM_MAX_CHILDREN));
    php.fpm.max_children = here.max(own);
    let name = domain["name"].as_str().unwrap_or_default();
    let (source, here) = (there.to_string(), php.fpm.max_children.to_string());
    if source == here {
        report.same("php-workers", name, Some(&source), &here);
    } else {
        let note = "php-workers-limited: the pages PHP runs at once for a site here";
        report.converted("php-workers", name, Some(&source), &here, note);
    }
}

// ---- mail settings ------------------------------------------------------------------------------

/// The account's spam settings (`spam`, in the fields Spam Filters saves) as its spam policy.
pub(super) fn spam(
    store: &StateStore,
    account_id: &str,
    plan: &Value,
    report: &mut Report,
    opts: &MutationOptions,
) -> xpanel_core::Result<()> {
    let Some(change) = plan["spam"].as_object() else {
        return Ok(());
    };
    let unsaved = crate::mail_spam::unsaved(store)?;
    let mut rec = match account_settings(&unsaved, change) {
        Ok(rec) => rec,
        Err(why) => {
            report.not_carried(
                "spam",
                "spam settings",
                None,
                &format!("spam-not-carried: {why}"),
            );
            return Ok(());
        }
    };
    rec["scope"] = json!("account");
    rec["accountId"] = json!(account_id);
    rec["updatedAt"] = json!(crate::session::now_iso_utc());
    let ctx = context(store)?;
    let saved = store.update_mail_routing(opts, |routing| {
        let before = routing.clone();
        let list = routing.spam_policies.get_or_insert_with(Vec::new);
        list.retain(|r| !(r["scope"] == "account" && r["accountId"] == account_id));
        list.push(rec.clone());
        check_change(&ctx, &records(&before), &records(routing))
    });
    match saved {
        Ok(()) => report.converted(
            "spam",
            "spam settings",
            None,
            "account spam settings",
            "spam-carried: saved as the account's Spam Filters settings",
        ),
        Err(e) => report.not_carried(
            "spam",
            "spam settings",
            None,
            &format!("spam-not-carried: {}", e.message),
        ),
    }
    Ok(())
}

/// Where the account's cron jobs mail their output (`cronMailto`, the `MAILTO` lines of the
/// crontab): an address mails every run's output, as cron does; an empty one mails nothing. The
/// last line counts: an account has one address here.
pub(super) fn cron_mailto(
    store: &StateStore,
    account_id: &str,
    plan: &Value,
    report: &mut Report,
) -> xpanel_core::Result<()> {
    let last = plan["cronMailto"].as_array().and_then(|lines| lines.last());
    let Some(raw) = last.and_then(Value::as_str) else {
        return Ok(());
    };
    let mailto = match crate::cron_mailto_value(Some(&json!(raw))) {
        Ok(m) => m,
        Err(e) => {
            report.not_carried(
                "cron",
                "MAILTO",
                Some(raw),
                &format!("cron-mailto-not-carried: {}", e.message),
            );
            return Ok(());
        }
    };
    let mode = if mailto.is_null() { "never" } else { "always" };
    store.server_settings().write_json(
        &format!("cron/mailto/{account_id}.json"),
        &json!({ "mailto": mailto, "mode": mode, "updatedAt": crate::session::now_iso_utc() }),
    )?;
    let here = mailto.as_str().unwrap_or("no mail");
    report.converted(
        "cron",
        "MAILTO",
        Some(raw),
        here,
        if mailto.is_null() {
            "cron-mailto: the account's cron jobs send no email, as at the source"
        } else {
            "cron-mailto: the output of the account's cron jobs is sent to this address"
        },
    );
    Ok(())
}

/// One cPanel filter test (`filter.yaml` `rules[]`: `part`, `match`, `val`) as a condition here.
fn cpanel_condition(r: &Value) -> Result<Value, String> {
    let part = r["part"].as_str().unwrap_or_default().trim();
    let value = r["val"].as_str().unwrap_or_default();
    let header = |name: &str| json!({ "field": "header", "headerName": name });
    let mut cond = match part {
        "$header_from:" => json!({ "field": "from" }),
        "$header_to:" => json!({ "field": "to" }),
        "$header_subject:" => json!({ "field": "subject" }),
        "$message_body" => json!({ "field": "body" }),
        "$message_size" => json!({ "field": "size" }),
        "$reply_address:" => header("Reply-To"),
        p if p.starts_with("$header_") && p.ends_with(':') => header(&p[8..p.len() - 1]),
        p if p.starts_with("$h_") && p.ends_with(':') => header(&p[3..p.len() - 1]),
        _ => return Err(format!("the test of {part} has no counterpart here")),
    };
    // A glob here (`:matches`) needs its own `*`, `?` and `\` quoted.
    let literal: String = value
        .chars()
        .flat_map(|c| {
            matches!(c, '\\' | '*' | '?')
                .then_some('\\')
                .into_iter()
                .chain([c])
        })
        .collect();
    let size = cond["field"] == "size";
    let (comparator, text) = match r["match"].as_str().unwrap_or_default() {
        "contains" if !size => ("contains", value.to_owned()),
        "is" | "equals" if !size => ("is", value.to_owned()),
        "begins" if !size => ("matches", format!("{literal}*")),
        "ends" if !size => ("matches", format!("*{literal}")),
        "is above" | "above" if size => ("over", value.to_owned()),
        "is below" | "below" if size => ("under", value.to_owned()),
        "matches" => return Err("a regular expression test has no counterpart here".to_owned()),
        m if m.starts_with("does not") || m.starts_with("is not") => {
            return Err(format!("the test \"{m}\" has no counterpart here"));
        }
        m => return Err(format!("the test \"{m}\" is not read here")),
    };
    cond["comparator"] = json!(comparator);
    cond["value"] = json!(text);
    Ok(cond)
}

/// One cPanel filter action (`actions[]`: `action`, `dest`) as an action here.
fn cpanel_action(a: &Value) -> Result<Value, String> {
    let dest = a["dest"].as_str().unwrap_or_default().trim();
    Ok(match a["action"].as_str().unwrap_or_default() {
        "save" if dest == "/dev/null" => json!({ "type": "discard" }),
        "save" if dest.is_empty() || dest.eq_ignore_ascii_case("inbox") => {
            json!({ "type": "keep" })
        }
        "save" => {
            // A Maildir++ folder `.Name` (or `.Parent.Child`) below the mailbox.
            let folder = dest
                .rsplit('/')
                .next()
                .and_then(|f| f.strip_prefix('.'))
                .filter(|f| !f.is_empty())
                .ok_or_else(|| format!("the folder {dest} is not one of the mailbox's"))?;
            json!({ "type": "fileinto", "target": folder })
        }
        "deliver" => json!({ "type": "redirect", "target": dest }),
        "fail" => json!({
            "type": "reject",
            "target": if dest.is_empty() { "This address does not accept the message." } else { dest },
        }),
        "finish" => json!({ "type": "stop" }),
        "pipe" => return Err("a filter that runs a program is never imported".to_owned()),
        other => return Err(format!("the action \"{other}\" is not read here")),
    })
}

/// A cPanel filter (`format` `cpanel`: `name`, `enabled`, `rules`, `actions`) as a rule in the
/// form Email Filters saves. A filter that links its tests with both `and` and `or` has no
/// counterpart here.
pub(super) fn cpanel_rule(f: &Value) -> Result<Map<String, Value>, String> {
    let tests = f["rules"].as_array().map(Vec::as_slice).unwrap_or_default();
    let links: BTreeSet<&str> = tests
        .iter()
        .take(tests.len().saturating_sub(1))
        .map(|r| r["opt"].as_str().unwrap_or("and"))
        .collect();
    if links.len() > 1 {
        return Err(
            "a filter that links its tests with both and and or has no counterpart here".to_owned(),
        );
    }
    let conditions = tests
        .iter()
        .map(cpanel_condition)
        .collect::<Result<Vec<_>, _>>()?;
    let actions = f["actions"]
        .as_array()
        .into_iter()
        .flatten()
        .map(cpanel_action)
        .collect::<Result<Vec<_>, _>>()?;
    let mut rule = Map::new();
    rule.insert("name".to_owned(), f["name"].clone());
    rule.insert("enabled".to_owned(), json!(f["enabled"] != false));
    rule.insert("matchAll".to_owned(), json!(!links.contains("or")));
    rule.insert("conditions".to_owned(), json!(conditions));
    rule.insert("actions".to_owned(), json!(actions));
    Ok(rule)
}

/// The account's mail filters (`mailFilters[]`: `mailbox` or null for every mailbox of the
/// account, `format`, `name`): a cPanel filter becomes a rule here, and a Sieve filter arrives as
/// one (`rule`). One that has no counterpart here (`refused` says why when the reader found it)
/// is named and its source text kept in the result.
pub(super) fn mail_filters(
    store: &StateStore,
    account_id: &str,
    plan: &Value,
    report: &mut Report,
) -> xpanel_core::Result<Vec<Value>> {
    let mut kept = Vec::new();
    let mut rules = Vec::new();
    for f in plan["mailFilters"].as_array().into_iter().flatten() {
        let mailbox = f["mailbox"].as_str().map(str::to_ascii_lowercase);
        let name = f["name"].as_str().unwrap_or_default();
        let subject = format!("{} {name}", mailbox.as_deref().unwrap_or("account"));
        let rule = match (f["refused"].as_str(), f["format"].as_str(), &f["rule"]) {
            (Some(why), ..) => Err(why.to_owned()),
            (_, Some("cpanel"), _) => cpanel_rule(f),
            (_, Some("sieve"), Value::Object(rule)) => Ok(rule.clone()),
            (_, Some(other), _) => Err(format!("a {other} filter is not translated here")),
            (_, None, _) => Err("the filter names no format".to_owned()),
        };
        match rule {
            Ok(rule) => rules.push((subject, mailbox, rule)),
            Err(why) => {
                report.not_carried(
                    "mail-filter",
                    &subject,
                    None,
                    &format!("filter-not-imported: {why}; the source is kept in the import"),
                );
                kept.push(json!({ "mailbox": mailbox, "name": name, "source": f }));
            }
        }
    }
    let planned: Vec<(Option<String>, Map<String, Value>)> = rules
        .iter()
        .map(|(_, m, r)| (m.clone(), r.clone()))
        .collect();
    let saved = crate::mail_filters::import(store, account_id, &planned)?;
    for ((subject, _, rule), outcome) in rules.into_iter().zip(saved) {
        match outcome {
            Ok(()) => report.converted(
                "mail-filter",
                &subject,
                None,
                rule.get("name").and_then(Value::as_str).unwrap_or_default(),
                "filter-translated: saved as an Email Filters rule",
            ),
            Err(why) => {
                report.not_carried(
                    "mail-filter",
                    &subject,
                    None,
                    &format!("filter-not-imported: {why}; the source is kept in the import"),
                );
                kept.push(json!({ "name": rule.get("name"), "source": rule }));
            }
        }
    }
    Ok(kept)
}

/// The account's mailing lists (`mailingLists[]`, in the fields a new list takes).
pub(super) fn mailing_lists(
    store: &StateStore,
    account_id: &str,
    plan: &Value,
    report: &mut Report,
    opts: &MutationOptions,
) -> xpanel_core::Result<()> {
    let lists: Vec<Value> = plan["mailingLists"].as_array().cloned().unwrap_or_default();
    let saved = crate::mail_routing::lists_import(store, account_id, &lists, opts)?;
    for (list, outcome) in lists.iter().zip(saved) {
        let subject = list["address"].as_str().unwrap_or_default();
        let members = list["members"].as_array().map_or(0, Vec::len).to_string();
        match outcome {
            Ok(()) => report.same("mailing-list", subject, Some(&members), &members),
            Err(why) => report.not_carried(
                "mailing-list",
                subject,
                Some(&members),
                &format!("mailing-list-not-imported: {why}"),
            ),
        }
    }
    Ok(())
}

/// The Git repositories of the home the source listed (`gitRepositories[]`: `path` below the
/// home), listed in Git Version Control here; the files come with the home.
pub(super) fn git_repositories(
    store: &StateStore,
    account_id: &str,
    plan: &Value,
    report: &mut Report,
    opts: &MutationOptions,
) {
    for repo in plan["gitRepositories"].as_array().into_iter().flatten() {
        let path = repo["path"].as_str().unwrap_or_default();
        let subject = format!("git {path}");
        match crate::account_git::change(
            store,
            account_id,
            "register",
            &json!({ "path": path }),
            opts,
        ) {
            Ok(_) => report.same("app", &subject, Some(path), path),
            Err(e) => report.not_carried(
                "app",
                &subject,
                Some(path),
                &format!("git-not-listed: {}", e.message),
            ),
        }
    }
}

/// Each certificate the reader left out (`certificatesLeft`: expired, foreign, unusable or
/// unreadable), with its end date and the reader's reason.
pub(super) fn not_carried(plan: &Value, report: &mut Report) {
    for c in plan["certificatesLeft"].as_array().into_iter().flatten() {
        report.not_carried(
            "certificate",
            c["domain"].as_str().unwrap_or_default(),
            c["notAfter"].as_str(),
            c["reason"].as_str().unwrap_or_default(),
        );
    }
}

/// The pages cPanel shows for an error (`404.shtml` in a site's folder), saved in the site's Error
/// Pages, which on this server name each page. A code the site answers already keeps its answer.
pub(super) async fn error_pages(
    state: &crate::AppState,
    caller: &crate::routes::CallerContext,
    rec: &Value,
    report: &mut Report,
) {
    let plan = &rec["plan"];
    let Some(pages) = plan["errorPages"].as_array().filter(|p| !p.is_empty()) else {
        return;
    };
    let username = plan["account"]["username"].as_str().unwrap_or_default();
    let store = state.store.clone();
    let account = rec["createdAccountId"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    let domains = tokio::task::spawn_blocking(move || store.list_domains(Some(&account)))
        .await
        .ok()
        .and_then(Result::ok)
        .unwrap_or_default();
    for site in pages {
        let name = site["domain"].as_str().unwrap_or_default();
        let codes: Vec<u64> = site["codes"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_u64)
            .collect();
        let shown = codes
            .iter()
            .map(|c| format!("{c}.shtml"))
            .collect::<Vec<_>>()
            .join(", ");
        let subject = format!("{name} error pages");
        let saved = match domains.iter().find(|d| d.name == name) {
            Some(domain) => set_error_pages(state, caller, username, &domain.id, &codes).await,
            None => Err("the site is not here".to_owned()),
        };
        match saved {
            Ok(()) => report.converted(
                "error-pages",
                &subject,
                Some(&shown),
                &shown,
                "error-pages-set: named in the site's Error Pages",
            ),
            Err(e) => report.not_carried(
                "error-pages",
                &subject,
                Some(&shown),
                &format!("error-page-not-set: {shown} not set in Error Pages: {e}"),
            ),
        }
    }
}

/// `entries` of a site's Error Pages with a page for each code that has none; `None` when every
/// code has one, as on an alias, which shares the folder of a site that came before it.
fn with_pages(entries: &Value, codes: &[u64]) -> Option<Vec<Value>> {
    let mut out = entries.as_array().cloned().unwrap_or_default();
    let before = out.len();
    for code in codes {
        if !out.iter().any(|e| e["code"] == *code) {
            out.push(json!({ "code": code, "path": format!("/{code}.shtml") }));
        }
    }
    (out.len() > before).then_some(out)
}

async fn set_error_pages(
    state: &crate::AppState,
    caller: &crate::routes::CallerContext,
    username: &str,
    domain_id: &str,
    codes: &[u64],
) -> Result<(), String> {
    let path = format!("/accounts/{username}/htaccess/{domain_id}");
    let send = |body: Value| {
        state.forward_agent_json(Some(caller), axum::http::Method::POST, &path, Some(body))
    };
    let view = send(json!({ "op": "directive", "feature": "error-pages" }))
        .await
        .map_err(|e| e.message)?;
    if !view["conflict"].is_null() {
        return Err("the site's .htaccess names its own error pages".to_owned());
    }
    let Some(entries) = with_pages(&view["model"]["entries"], codes) else {
        return Ok(());
    };
    let saved = send(json!({
        "op": "directive",
        "feature": "error-pages",
        "model": { "entries": entries },
        "expectedRevision": view["document"]["revision"],
    }))
    .await
    .map_err(|e| e.message)?;
    if saved["application"]["status"] != "saved" {
        return Err("the web server did not take the .htaccess with them".to_owned());
    }
    Ok(())
}

/// The contacts and identities of the source's webmail into each mailbox. The host holds them and brings them page by
/// page; what is said of them here is counts only. A mailbox whose contacts did not come is a `webmail` row; a part that
/// has no place here, or a file that cannot be read through a fault of its own, is one of `webmail-details`.
pub(super) async fn webmail(state: &crate::AppState, rec: &Value, report: &mut Report) {
    for c in rec["plan"]["webmailCalendars"]
        .as_array()
        .into_iter()
        .flatten()
    {
        let (subject, note) = match c["left"].as_str() {
            Some("attachments") => (
                "attachments of calendar entries".to_owned(),
                "webmail-calendars-not-imported: the files attached to calendar entries are not carried; the entries came, and the files stay in the home",
            ),
            Some(_) => (
                "shared calendars".to_owned(),
                "webmail-calendars-not-imported: the calendars that users of the old server share with each other are not shared here; each owner shares them again",
            ),
            None => (
                format!("{} calendars", c["user"].as_str().unwrap_or_default()),
                "webmail-calendars-not-imported: this user of the old panel's calendar server has no mailbox here; the calendar entries, tasks and contacts stay in the home",
            ),
        };
        let entries = c["entries"].as_u64().map(|n| n.to_string());
        report.not_carried("webmail-details", &subject, entries.as_deref(), note);
    }
    let from = &rec["plan"]["webmailFrom"];
    // A source that was not asked, such as a backup without its webmail.
    if !from.is_object() {
        return;
    }
    let ask = |op: &'static str, mailbox: &str, after: u64| {
        let body = json!({ "import": rec["id"], "from": from, "after": after });
        let asked =
            json!({ "accountId": rec["createdAccountId"], "mailbox": mailbox, "body": body });
        state.mailbox_op(None, op, asked)
    };
    let missed = |why: &str| format!("webmail-contacts-not-imported: {why}");
    let held = match ask("webmail.carry.list", "", 0).await {
        Ok(v) => {
            if v["short"] == true {
                let note = "webmail-contacts-not-imported: the old webmail did not give all its contacts; compare the address books";
                report.not_carried("webmail", "contacts", None, note);
            }
            v["mailboxes"].as_array().cloned().unwrap_or_default()
        }
        Err(e) => {
            report.not_carried("webmail", "contacts", None, &missed(&e.message));
            return;
        }
    };
    for w in &held {
        let Some(mailbox) = w["mailbox"].as_str() else {
            continue;
        };
        let mut sums = serde_json::Map::new();
        let mut after = 0;
        let failed = loop {
            match ask("webmail.carry", mailbox, after).await {
                Ok(page) => {
                    for (key, n) in page.as_object().into_iter().flatten() {
                        let sum = sums.get(key).and_then(Value::as_u64).unwrap_or(0);
                        sums.insert(key.clone(), json!(sum + n.as_u64().unwrap_or(0)));
                    }
                    match page["next"].as_u64().filter(|next| *next > after) {
                        Some(next) => after = next,
                        None => break None,
                    }
                }
                Err(e) => break Some(e.message),
            }
        };
        let of = |key: &str| sums.get(key).and_then(Value::as_u64).unwrap_or(0);
        let subject = format!("{mailbox} contacts");
        let here = of("contacts") + of("before");
        let held = w["contacts"]
            .as_u64()
            .or_else(|| sums.get("held").and_then(Value::as_u64));
        let short = held.is_some_and(|held| here < held);
        let source = held.map(|n| n.to_string());
        if let Some(why) = failed {
            report.not_carried("webmail", &subject, source.as_deref(), &missed(&why));
        } else if short {
            let note = "webmail-contacts-not-imported: fewer contacts came than the old webmail holds; compare the two address books";
            report.not_carried("webmail", &subject, source.as_deref(), note);
        } else if here > 0 {
            report.converted(
                "webmail",
                &subject,
                source.as_deref(),
                &here.to_string(),
                "webmail-contacts: vCards in the mailbox's address book",
            );
        }
        let entries = of("entries") + of("entriesBefore");
        let calendar = format!("{mailbox} calendar entries");
        if entries < of("entriesHeld") {
            let source = of("entriesHeld").to_string();
            let note = "webmail-calendars-not-imported: fewer calendar entries came than the old calendar server holds; compare the calendars";
            report.not_carried("webmail", &calendar, Some(&source), note);
        } else if entries > 0 {
            let n = entries.to_string();
            report.same("webmail", &calendar, Some(&n), &n);
        }
        if of("identities") > 0 {
            let n = of("identities").to_string();
            report.same(
                "webmail-details",
                &format!("{mailbox} identities"),
                Some(&n),
                &n,
            );
        }
        for (key, subject, note) in [
            (
                "unread",
                "webmail files",
                "webmail-contacts-not-imported: a webmail file that is damaged, too large, in use or no plain file is not read; its contacts are not carried, and it stays in the home",
            ),
            (
                "entriesUnread",
                "calendar files",
                "webmail-calendars-not-imported: a file or an entry of the old calendar server that is damaged, too large or no plain file is not read; it stays in the home",
            ),
            (
                "entriesPlain",
                "damaged calendar entries",
                "webmail-calendars-not-imported: these entries were damaged; their title, time, place and text came, and not their repeats and reminders",
            ),
            (
                "plain",
                "vCards",
                "webmail-contacts-not-imported: these vCards were too large or damaged; the names, addresses and groups of their contacts came",
            ),
            (
                "groupsLeft",
                "contact groups",
                "webmail-contacts-not-imported: these groups found no place; a mailbox takes 256 of them and a contact is in 32 at most",
            ),
            (
                "groupsChanged",
                "contact group names",
                "webmail-contacts-not-imported: these names were cut to 64 characters or lost a character that a name here may not have",
            ),
            (
                "identitiesOther",
                "identities of other addresses",
                "webmail-identity-other-address: an identity here sends as its own mailbox only",
            ),
            (
                "identitiesLeft",
                "identities",
                "webmail-identity-not-imported: the mailbox did not take these identities; its user adds them once",
            ),
            (
                "identityParts",
                "identity details",
                "webmail-identity-not-imported: the organization, the Bcc address or a signature over 20,000 bytes of these identities has no place here; the rest came",
            ),
        ] {
            if of(key) > 0 {
                let n = of(key).to_string();
                let subject = format!("{mailbox} {subject}");
                report.not_carried("webmail-details", &subject, Some(&n), note);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_page_the_site_names_itself_stays() {
        let entries = json!([{ "code": 404, "path": "/lost.html" }]);
        assert_eq!(
            with_pages(&entries, &[404, 500]),
            Some(vec![
                json!({ "code": 404, "path": "/lost.html" }),
                json!({ "code": 500, "path": "/500.shtml" }),
            ])
        );
        assert_eq!(with_pages(&entries, &[404]), None);
    }

    #[test]
    fn a_login_shell_runs_jailed_and_a_refusing_shell_is_none() {
        assert_eq!(shell_of("/bin/bash"), Some(ShellAccess::Jailed));
        assert_eq!(
            shell_of("/usr/local/cpanel/bin/jailshell"),
            Some(ShellAccess::Jailed)
        );
        assert_eq!(shell_of("full"), Some(ShellAccess::Jailed));
        assert_eq!(shell_of("/sbin/nologin"), Some(ShellAccess::None));
        assert_eq!(shell_of("/bin/false"), Some(ShellAccess::None));
        assert_eq!(
            shell_of("/usr/local/cpanel/bin/noshell"),
            Some(ShellAccess::None)
        );
        assert_eq!(shell_of("bash"), None);
        let mut report = Report::new("bob");
        let acc = json!({ "shell": "/bin/bash" });
        assert_eq!(
            shell(&acc, "bob", ShellAccess::None, &mut report),
            ShellAccess::None
        );
        assert_eq!(
            shell(&acc, "bob", ShellAccess::Jailed, &mut report),
            ShellAccess::Jailed
        );
        let rows = serde_json::to_value(&report.rows).unwrap();
        assert_eq!(rows[0]["state"], "not-carried");
        assert_eq!(rows[1]["state"], "converted");
        assert_eq!(rows[1]["xpanel"], "jailed");
    }

    #[test]
    fn source_limits_set_a_new_plan_and_differences_become_account_limits() {
        let acc = json!({
            "diskQuotaMb": 500, "bandwidthMbMonth": "unlimited",
            "resources": { "memoryMb": 2048, "cpuPercent": "fast" },
            "caps": { "forwarders": 40, "phpWorkers": 8, "mailboxes": "unlimited" },
            "defaultMailboxQuotaMb": 1024,
        });
        let source = source_limits(&acc);
        assert!(!source.contains_key("cpuPercent"));
        let mut resources = crate::default_resource_limits();
        let mut caps = crate::default_plan_caps();
        let mut quota = Limit::Bounded(1024);
        set_limits(&mut resources, &mut caps, &mut quota, &source);
        assert_eq!(resources.disk_mb, Limit::Bounded(500));
        assert_eq!(resources.memory_mb, Limit::Bounded(2048));
        assert_eq!(caps.forwarders, Limit::Bounded(40));
        assert_eq!(caps.php_workers, Limit::Bounded(8));
        // the mailbox default never passes the disk
        assert_eq!(quota, Limit::Bounded(500));
        let plan = Plan {
            id: uuid::Uuid::new_v4().to_string(),
            name: "basic".to_owned(),
            owner_id: None,
            feature_list_id: uuid::Uuid::new_v4().to_string(),
            resources: resources.clone(),
            caps: caps.clone(),
            dedicated_ip: false,
            shell: ShellAccess::None,
            default_mailbox_quota_mb: quota,
            enforce_bandwidth: None,
            updated_at: None,
            updated_by: None,
        };
        assert_eq!(overrides(&plan, &source), None);
        let other = source_limits(&json!({ "diskQuotaMb": 900, "caps": { "forwarders": 40 } }));
        let own = overrides(&plan, &other).unwrap();
        assert_eq!(own.resources.unwrap()["diskMb"], Some(Limit::Bounded(900)));
        assert_eq!(own.caps, None);
        let mut report = Report::new("bob");
        limit_rows(
            &json!({ "limits": [
                { "sourceName": "QUOTA", "sourceValue": "500", "xpanelName": "diskMb" },
                { "sourceName": "MAXPOP", "sourceValue": "unlimited", "xpanelName": "mailboxes" },
                { "sourceName": "MAXLST", "sourceValue": "12", "xpanelName": "mailingLists" },
                { "sourceName": "MAX_EMAILACCT_QUOTA", "sourceValue": "2048", "xpanelName": null },
            ] }),
            &plan,
            &mut report,
        );
        let rows = serde_json::to_value(&report.rows).unwrap();
        assert_eq!(rows[0]["state"], "same");
        assert_eq!(rows[1]["state"], "same");
        assert_eq!(rows[2]["state"], "converted");
        assert_eq!(rows[3]["state"], "not-carried");
    }

    #[test]
    fn remote_hosts_open_what_every_user_had_and_name_the_rest() {
        let plan = json!({
            "account": { "sourceIps": ["203.0.113.5"] },
            "remoteDbHosts": ["198.51.100.7", "203.0.113.5", "%"],
            "dbUsers": [
                { "name": "bob_wp", "host": "localhost" },
                { "name": "bob_app", "hosts": ["198.51.100.7", "10.0.0.0/255.0.0.0", "db.example.net", "10.1.%"] },
            ],
        });
        let mut report = Report::new("bob");
        let hosts: Vec<String> = remote_hosts(&plan, "192.0.2.10", &mut report)
            .into_iter()
            .map(|e| e.host)
            .collect();
        assert_eq!(hosts, ["198.51.100.7", "192.0.2.10"]);
        let rows = serde_json::to_value(&report.rows).unwrap();
        let state_of = |subject: &str| {
            rows.as_array()
                .unwrap()
                .iter()
                .find(|r| r["subject"] == subject)
                .map(|r| r["state"].clone())
                .unwrap()
        };
        assert_eq!(state_of("%"), "not-carried");
        assert_eq!(state_of("203.0.113.5"), "converted");
        // The account's list would open it to `bob_wp` too.
        assert_eq!(state_of("bob_app@10.0.0.0/255.0.0.0"), "not-carried");
        assert_eq!(state_of("bob_app@db.example.net"), "not-carried");
        assert_eq!(state_of("bob_app@10.1.%"), "not-carried");
    }

    #[test]
    fn cpanel_filters_become_rules_or_say_why_not() {
        let spam = json!({
            "name": "spam", "enabled": 1,
            "rules": [
                { "part": "$header_subject:", "match": "begins", "val": "[SPAM*]", "opt": "or" },
                { "part": "$h_X-Spam-Flag:", "match": "is", "val": "YES", "opt": "or" },
            ],
            "actions": [{ "action": "save", "dest": "/home/bob/mail/a.test/info/.Junk" }, { "action": "finish" }],
        });
        let rule = cpanel_rule(&spam).unwrap();
        assert_eq!(rule["matchAll"], false);
        assert_eq!(rule["conditions"][0]["comparator"], "matches");
        assert_eq!(rule["conditions"][0]["value"], "[SPAM\\*]*");
        assert_eq!(rule["conditions"][1]["headerName"], "X-Spam-Flag");
        assert_eq!(
            rule["actions"][0],
            json!({ "type": "fileinto", "target": "Junk" })
        );
        assert_eq!(rule["actions"][1], json!({ "type": "stop" }));
        let pipe = json!({ "name": "p", "rules": [], "actions": [{ "action": "pipe", "dest": "|/bin/sh" }] });
        assert!(cpanel_rule(&pipe).unwrap_err().contains("runs a program"));
        let mixed = json!({ "name": "m", "rules": [
            { "part": "$header_from:", "match": "contains", "val": "a", "opt": "and" },
            { "part": "$header_from:", "match": "contains", "val": "b", "opt": "or" },
            { "part": "$header_from:", "match": "contains", "val": "c", "opt": "and" },
        ], "actions": [{ "action": "save", "dest": "/dev/null" }] });
        assert!(cpanel_rule(&mixed).is_err());
        let regex = json!({ "name": "r", "rules": [
            { "part": "$header_from:", "match": "matches", "val": "^a" },
        ], "actions": [{ "action": "save", "dest": "/dev/null" }] });
        assert!(cpanel_rule(&regex).is_err());
    }

    #[test]
    fn a_php_setting_above_a_limit_here_is_kept_and_reported_as_the_limit() {
        let mut php = PhpSettings {
            version: "8.3".to_owned(),
            handler: xpanel_core::PhpHandler::Fpm,
            fpm: crate::default_fpm_settings(),
            ini: BTreeMap::new(),
            disabled_functions: Vec::new(),
            slow_log_seconds: None,
        };
        let site = json!({ "name": "a.test",
            "phpIni": { "upload_max_filesize": "512M", "post_max_size": "64M", "memory_limit": "4G" } });
        let mut report = Report::new("bob");
        php_ini(&mut php, &site, 128, Limit::Bounded(2048), &mut report);
        assert_eq!(php.ini["upload_max_filesize"], "64M");
        assert_eq!(php.ini["memory_limit"], "4G");
        xpanel_os::validate::sanitize_php_ini(&php.ini, None).unwrap();
        let mut result = json!({});
        report.append_to(&mut result);
        let row = |key: &str| {
            let rows = result["mapping"].as_array().unwrap();
            rows.iter()
                .find(|r| r.to_string().contains(key))
                .unwrap()
                .to_string()
        };
        assert!(row("upload_max_filesize").contains("php-setting-limited"));
        assert!(row("upload_max_filesize").contains("\"64M\""));
        assert!(!row("post_max_size").contains("php-setting-limited"));
        assert!(row("memory_limit").contains("php-setting-limited"));
        assert!(row("memory_limit").contains("\"2048M\""));
        let site = json!({ "name": "a.test",
            "phpIni": { "upload_max_filesize": "512M", "post_max_size": "512M", "memory_limit": "4G" } });
        let mut told = |upload_mb: u64, memory: Limit| {
            let mut report = Report::new("bob");
            php_ini(&mut php, &site, upload_mb, memory, &mut report);
            serde_json::to_value(&report.rows).unwrap().to_string()
        };
        for enough in [Limit::Bounded(4096), Limit::Unlimited] {
            let rows = told(512, enough);
            assert!(!rows.contains("limited"), "{rows}");
        }
        let rows = told(128, Limit::Unlimited);
        assert_eq!(rows.matches("\"128M\"").count(), 2, "{rows}");
        assert_eq!(php.ini["upload_max_filesize"], "512M");
    }

    #[test]
    fn a_site_keeps_the_pages_its_source_ran_at_once_up_to_what_is_allowed_here() {
        let here = |there: u64, cap: Limit| {
            let mut php = PhpSettings {
                version: "8.3".to_owned(),
                handler: xpanel_core::PhpHandler::Fpm,
                fpm: crate::default_fpm_settings(),
                ini: BTreeMap::new(),
                disabled_functions: Vec::new(),
                slow_log_seconds: None,
            };
            let mut report = Report::new("bob");
            let site = json!({ "name": "a.test", "phpWorkers": there });
            php_workers(&mut php, &site, cap, &mut report);
            let rows = serde_json::to_value(&report.rows).unwrap();
            (php.fpm.max_children, rows[0]["state"].clone())
        };
        assert_eq!(here(5, Limit::Unlimited), (8, Value::Null));
        assert_eq!(here(100, Limit::Unlimited), (100, json!("same")));
        assert_eq!(here(100, Limit::Bounded(8)), (8, json!("converted")));
        assert_eq!(here(5000, Limit::Unlimited), (1024, json!("converted")));
    }

    #[test]
    fn rows_append_to_the_mapping_a_result_holds() {
        let mut result = json!({ "mapping": [{ "kind": "account" }] });
        let mut report = Report::new("bob");
        report.same("domain", "a.test", Some("primary"), "primary");
        report.append_to(&mut result);
        assert_eq!(result["mapping"].as_array().unwrap().len(), 2);
        assert_eq!(result["mapping"][1]["account"], "bob");
    }

    #[test]
    fn a_certificate_the_reader_left_out_is_a_not_carried_row_with_its_end_date() {
        let mut report = Report::new("bob");
        not_carried(
            &json!({ "certificatesLeft": [{
                "domain": "blog.bob.example", "notAfter": "2025-12-01T00:00:00.000Z",
                "reason": "ssl-cert-expired: it expired on 2025-12-01T00:00:00.000Z; AutoSSL issues one",
            }] }),
            &mut report,
        );
        let rows = serde_json::to_value(&report.rows).unwrap();
        assert_eq!(rows.as_array().unwrap().len(), 1, "{rows}");
        assert_eq!(
            (&rows[0]["kind"], &rows[0]["subject"], &rows[0]["state"]),
            (
                &json!("certificate"),
                &json!("blog.bob.example"),
                &json!("not-carried")
            )
        );
        assert_eq!(rows[0]["source"], "2025-12-01T00:00:00.000Z");
        assert!(
            rows[0]["note"]
                .as_str()
                .unwrap()
                .starts_with("ssl-cert-expired: it expired on 2025-12-01")
        );
    }
}
