//! Every desired-state path, relative to the state root (`STATE_ROOT`).
//!
//! The tree is scope first, then owner, then feature: an account's settings live under
//! `accounts/<username>/`, one file per aggregate (a unit that changes together), and a list
//! that grows gets its own file. Readers and writers build paths only here; the
//! `state_path_literals` test refuses a hand-written state path anywhere else.
//! `docs/STATE-LAYOUT.md` describes the tree, the scopes and the move from the old layout.

/// The desired-state root on a host.
pub const STATE_ROOT: &str = "/var/lib/xpanel/state";

/// The server scope: settings of the whole server and what no reseller or account owns.
pub const SERVER_DIR: &str = "server";

/// The reseller scope: one folder per reseller, named by its username (fixed for life).
pub const RESELLERS_DIR: &str = "resellers";

/// The account scope: one folder per account, named by its username.
pub const ACCOUNTS_DIR: &str = "accounts";

/// The system UID allocator: store-wide bookkeeping of every account's UID, no owner's
/// desired state, so it stays at the root beside `authority.json`.
pub const UID_ALLOCATOR_FILE: &str = "uid-allocator.json";

/// The ids of accounts deleted for good that a stored generation may still hold: store-wide
/// bookkeeping like the UID allocator, emptied as those generations are removed.
pub const REMOVED_ACCOUNTS_FILE: &str = "removed-accounts.json";

/// Where the server's mail policy keeps which domains have their mail on another server.
pub const MAIL_ROUTES_FILE: &str = "server/mailx/routing.json";

/// The owner a file belongs to: its scope folder.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scope<'a> {
    Server,
    /// A reseller, by username.
    Reseller(&'a str),
    /// An account, by username.
    Account(&'a str),
}

pub fn scope_dir(scope: Scope) -> String {
    match scope {
        Scope::Server => SERVER_DIR.to_owned(),
        Scope::Reseller(username) => reseller_dir(username),
        Scope::Account(username) => account_dir(username),
    }
}

/// The server's saved DNS resolvers: `{ "resolvers": [ip] }`.
pub const RESOLVERS_FILE: &str = "ops-resolvers.json";
/// When accounts are backed up, below the server's folder.
pub const BACKUP_SCHEDULE_FILE: &str = "backups/schedule.json";

/// The records of the transfers and imports. Its own folders hold no state but what a transfer
/// reads or writes: archives of whole accounts, of any size.
pub const TRANSFERS_DIR: &str = "server/transfers";

/// A server setting saved by the server settings store (`ServerSettingsStore`), by its path
/// inside the server folder.
pub fn server_file(rel: &str) -> String {
    format!("{SERVER_DIR}/{rel}")
}

/// The server's own records, saved under the writer lock and part of generation snapshots.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServerRecord {
    /// Server settings and the setup completion time.
    Settings,
    Firewall,
    IpPool,
    Ipv6Ranges,
    MailIps,
}

impl ServerRecord {
    pub const ALL: [ServerRecord; 5] = [
        Self::Settings,
        Self::Firewall,
        Self::IpPool,
        Self::Ipv6Ranges,
        Self::MailIps,
    ];

    fn file_name(self) -> &'static str {
        match self {
            Self::Settings => "settings.json",
            Self::Firewall => "firewall.json",
            Self::IpPool => "ip-pool.json",
            Self::Ipv6Ranges => "ip-ranges.json",
            Self::MailIps => "mail-ips.json",
        }
    }
}

pub fn server_record(record: ServerRecord) -> String {
    format!("{SERVER_DIR}/{}", record.file_name())
}

/// Reseller ACL lists, defined by root for every reseller.
pub fn acl_lists_dir() -> String {
    format!("{SERVER_DIR}/acl-lists")
}

pub fn acl_list(name: &str) -> String {
    format!("{SERVER_DIR}/acl-lists/{name}.json")
}

pub fn reseller_dir(username: &str) -> String {
    format!("{RESELLERS_DIR}/{username}")
}

pub fn reseller_file(username: &str) -> String {
    format!("{RESELLERS_DIR}/{username}/reseller.json")
}

/// Plans and feature lists: root's in the server scope, a reseller's in its folder.
pub fn plans_dir(scope: Scope) -> String {
    format!("{}/plans", scope_dir(scope))
}

pub fn plan(scope: Scope, id: &str) -> String {
    format!("{}/plans/{id}.json", scope_dir(scope))
}

pub fn feature_lists_dir(scope: Scope) -> String {
    format!("{}/feature-lists", scope_dir(scope))
}

pub fn feature_list(scope: Scope, id: &str) -> String {
    format!("{}/feature-lists/{id}.json", scope_dir(scope))
}

pub fn feature_list_backups_dir() -> String {
    server_file("feature-list-backups")
}

pub fn feature_list_backup(id: &str) -> String {
    format!("{}/{id}.json", feature_list_backups_dir())
}

pub fn upload_limit_backup(id: &str) -> String {
    server_file(&format!("upload-limit-backups/{id}.json"))
}

/// DNS zones and certificates: an account's in its folder, the server's in the server scope.
pub fn zones_dir(scope: Scope) -> String {
    format!("{}/zones", scope_dir(scope))
}

pub fn zone(scope: Scope, name: &str) -> String {
    format!("{}/zones/{name}.json", scope_dir(scope))
}

pub fn certificates_dir(scope: Scope) -> String {
    format!("{}/certificates", scope_dir(scope))
}

pub fn certificate(scope: Scope, id: &str) -> String {
    format!("{}/certificates/{id}.json", scope_dir(scope))
}

/// What a sign-in saves for itself, in the scope of the account, reseller or server it
/// belongs to; removing the owner removes them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Preference {
    /// The panel theme choice.
    Ui,
    /// Locale, time zone, notices and onboarding.
    Personal,
    /// xWHM preferences of a root or reseller sign-in.
    Admin,
    /// xWHM favorite pages.
    Favorites,
    /// xWHM notifications read state.
    Notifications,
}

impl Preference {
    pub const ALL: [Preference; 5] = [
        Self::Ui,
        Self::Personal,
        Self::Admin,
        Self::Favorites,
        Self::Notifications,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Self::Ui => "ui",
            Self::Personal => "personal",
            Self::Admin => "admin",
            Self::Favorites => "favorites",
            Self::Notifications => "notifications",
        }
    }

    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|p| p.name() == name)
    }
}

const PREFERENCES_DIR: &str = "preferences";

/// A sign-in's preference: the account owner and team members under the account, a reseller
/// under its folder, root under the server scope.
pub fn preference(scope: Scope, preference: Preference, principal_id: &str) -> String {
    format!(
        "{}/{PREFERENCES_DIR}/{}/{principal_id}.json",
        scope_dir(scope),
        preference.name()
    )
}

/// A mailbox sign-in's preference, in the mailbox's own folder.
pub fn mailbox_preference(
    username: &str,
    domain: &str,
    address: &str,
    preference: Preference,
) -> String {
    format!(
        "{}/{PREFERENCES_DIR}/{}.json",
        account_mailbox_dir(username, domain, address),
        preference.name()
    )
}

/// Server-scope files that belong to generation snapshots: the server records, plans, feature
/// lists, ACL lists, zones and certificates. Every other server file is a setting.
pub fn is_generation_managed_server_file(rel: &str) -> bool {
    let Some(inner) = rel
        .strip_prefix(SERVER_DIR)
        .and_then(|r| r.strip_prefix('/'))
    else {
        return false;
    };
    ServerRecord::ALL.iter().any(|r| r.file_name() == inner)
        || matches!(
            inner.split('/').collect::<Vec<_>>()[..],
            [
                "plans" | "feature-lists" | "acl-lists" | "zones" | "certificates",
                _
            ]
        )
}

/// Reseller-scope files that belong to generation snapshots: the reseller, its plans and
/// feature lists. Its preferences change on their own.
pub fn is_generation_managed_reseller_file(rel: &str) -> bool {
    let Some(inner) = rel
        .strip_prefix(RESELLERS_DIR)
        .and_then(|r| r.strip_prefix('/'))
        .and_then(|r| r.split_once('/'))
        .map(|(_, inner)| inner)
    else {
        return false;
    };
    inner == "reseller.json"
        || matches!(
            inner.split('/').collect::<Vec<_>>()[..],
            ["plans" | "feature-lists", _]
        )
}

/// The username of a reseller-scope path (`resellers/<username>/…`).
pub fn reseller_of(rel: &str) -> Option<&str> {
    rel.strip_prefix(RESELLERS_DIR)?
        .strip_prefix('/')?
        .split_once('/')
        .map(|(username, _)| username)
}

/// The account's own record.
const ACCOUNT_FILE: &str = "account.json";

/// The account's application processes, Python environments and containers: one registry,
/// changed under one revision. Not part of a generation snapshot.
const RUNTIME_FILE: &str = "runtime.json";

pub fn account_dir(username: &str) -> String {
    format!("{ACCOUNTS_DIR}/{username}")
}

pub fn account_file(username: &str) -> String {
    format!("{ACCOUNTS_DIR}/{username}/{ACCOUNT_FILE}")
}

pub fn account_cron(username: &str) -> String {
    format!("{ACCOUNTS_DIR}/{username}/cron.json")
}

pub fn account_runtime(username: &str) -> String {
    format!("{ACCOUNTS_DIR}/{username}/{RUNTIME_FILE}")
}

/// One file per domain: the domain with its PHP settings and certificate reference.
pub fn account_domains_dir(username: &str) -> String {
    format!("{ACCOUNTS_DIR}/{username}/domains")
}

pub fn account_domain(username: &str, domain: &str) -> String {
    format!("{ACCOUNTS_DIR}/{username}/domains/{domain}.json")
}

/// The response headers and cache paths of a domain, keyed by the domain id.
pub fn account_userdata_dir(username: &str) -> String {
    format!("{ACCOUNTS_DIR}/{username}/userdata")
}

pub fn account_userdata(username: &str, domain_id: &str) -> String {
    format!("{ACCOUNTS_DIR}/{username}/userdata/{domain_id}.json")
}

/// Service users (mail, FTP, WebDAV logins) of the account.
pub fn account_users_dir(username: &str) -> String {
    format!("{ACCOUNTS_DIR}/{username}/users")
}

pub fn account_user(username: &str, id: &str) -> String {
    format!("{ACCOUNTS_DIR}/{username}/users/{id}.json")
}

/// The database engines an account owns databases and users in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DatabaseEngine {
    Mariadb,
    Postgresql,
}

impl DatabaseEngine {
    fn dir(self) -> &'static str {
        match self {
            Self::Mariadb => "mariadb",
            Self::Postgresql => "postgresql",
        }
    }
}

/// The folder of an engine's records inside an account's folder.
pub(crate) fn databases_dir(engine: DatabaseEngine) -> String {
    format!("databases/{}", engine.dir())
}

pub fn account_databases_dir(username: &str, engine: DatabaseEngine) -> String {
    format!("{}/{}", account_dir(username), databases_dir(engine))
}

pub fn account_database(username: &str, engine: DatabaseEngine, name: &str) -> String {
    format!(
        "{ACCOUNTS_DIR}/{username}/databases/{}/{name}.json",
        engine.dir()
    )
}

pub fn account_database_users_dir(username: &str, engine: DatabaseEngine) -> String {
    format!("{ACCOUNTS_DIR}/{username}/databases/{}/users", engine.dir())
}

pub fn account_database_user(username: &str, engine: DatabaseEngine, name: &str) -> String {
    format!(
        "{ACCOUNTS_DIR}/{username}/databases/{}/users/{name}.json",
        engine.dir()
    )
}

/// The mail lists saved per domain of an account (`mail/<domain>/<list>.json`), or for the
/// whole account when a record names no domain (`mail/<list>.json`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum MailList {
    Forwarders,
    DomainForwarders,
    DefaultAddresses,
    Filters,
    Autoresponders,
    MailingLists,
    SpamPolicies,
}

impl MailList {
    pub const ALL: [MailList; 7] = [
        Self::Forwarders,
        Self::DomainForwarders,
        Self::DefaultAddresses,
        Self::Filters,
        Self::Autoresponders,
        Self::MailingLists,
        Self::SpamPolicies,
    ];

    pub fn file_name(self) -> &'static str {
        match self {
            Self::Forwarders => "forwarders.json",
            Self::DomainForwarders => "domain-forwarders.json",
            Self::DefaultAddresses => "default-addresses.json",
            Self::Filters => "filters.json",
            Self::Autoresponders => "autoresponders.json",
            Self::MailingLists => "mailing-lists.json",
            Self::SpamPolicies => "spam-policies.json",
        }
    }
}

pub fn account_mail_dir(username: &str) -> String {
    format!("{ACCOUNTS_DIR}/{username}/mail")
}

pub fn account_mail_list(username: &str, domain: Option<&str>, list: MailList) -> String {
    match domain {
        Some(d) => format!("{ACCOUNTS_DIR}/{username}/mail/{d}/{}", list.file_name()),
        None => format!("{ACCOUNTS_DIR}/{username}/mail/{}", list.file_name()),
    }
}

/// A mailbox's vacation reply; `mailbox_segment` is the URI-encoded address.
pub fn account_mail_vacation(username: &str, domain: &str, mailbox_segment: &str) -> String {
    format!("{ACCOUNTS_DIR}/{username}/mail/{domain}/vacations/{mailbox_segment}.json")
}

/// A mailbox's own folder in its domain's mail folder; the address is URI-encoded.
pub fn account_mailbox_dir(username: &str, domain: &str, address: &str) -> String {
    format!(
        "{ACCOUNTS_DIR}/{username}/mail/{domain}/{MAILBOXES_DIR}/{}",
        crate::generation::encode_uri_component(address)
    )
}

/// A mailbox's BoxTrapper settings.
pub fn account_mailbox_boxtrapper(username: &str, domain: &str, address: &str) -> String {
    format!(
        "{}/boxtrapper.json",
        account_mailbox_dir(username, domain, address)
    )
}

/// The folder of the mailboxes' own settings inside a domain's mail folder.
const MAILBOXES_DIR: &str = "mailboxes";

/// The account's web and edge settings folders: everything in them is saved outside
/// generation snapshots.
const WEB_DIR: &str = "web";
const EDGE_DIR: &str = "edge";

/// Account settings that change on their own, outside generation snapshots: one file each in
/// the account folder (`account_setting`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AccountSetting {
    /// IP Blocker entries, redirects, error pages and MIME types.
    WebExtras,
    /// Installed applications listed by the panel.
    WebApps,
    /// NGINX cache control and its purge epoch.
    EdgeCache,
    /// Leech Protection folders.
    EdgeLeech,
    /// Standalone reverse-proxy projects.
    EdgeProxyProjects,
    /// NGINX Reverse Proxy Manager rules.
    EdgeProxyRules,
    /// A live transfer's mark on its source.
    EdgeMoved,
    /// There on the copy a live transfer makes, until the switch.
    EdgeArriving,
    /// Git repositories with their deployment releases and webhook.
    Git,
    /// Team members and their roles.
    Team,
    /// Staging copies of the account's sites.
    Staging,
    /// Announcements the account dismissed.
    AnnouncementDismissals,
    /// The mail archive policy of the account's domains.
    MailArchive,
    /// Transport security, reports and footer of the account's mail domains.
    MailDomains,
    /// There while the account, back from a snapshot of the panel, waits for its files.
    AwaitsFiles,
}

impl AccountSetting {
    pub const ALL: [AccountSetting; 15] = [
        Self::WebExtras,
        Self::WebApps,
        Self::EdgeCache,
        Self::EdgeLeech,
        Self::EdgeProxyProjects,
        Self::EdgeProxyRules,
        Self::EdgeMoved,
        Self::EdgeArriving,
        Self::Git,
        Self::Team,
        Self::Staging,
        Self::AnnouncementDismissals,
        Self::MailArchive,
        Self::MailDomains,
        Self::AwaitsFiles,
    ];

    /// The file, relative to the account folder.
    pub fn file(self) -> &'static str {
        match self {
            Self::WebExtras => "web/extras.json",
            Self::WebApps => "web/apps.json",
            Self::EdgeCache => "edge/cache.json",
            Self::EdgeLeech => "edge/leech.json",
            Self::EdgeProxyProjects => "edge/proxy-projects.json",
            Self::EdgeProxyRules => "edge/proxy-rules.json",
            Self::EdgeMoved => "edge/moved.json",
            Self::EdgeArriving => "edge/arriving.json",
            Self::Git => "git.json",
            Self::Team => "team.json",
            Self::Staging => "staging.json",
            Self::AnnouncementDismissals => "announcement-dismissals.json",
            Self::MailArchive => "mail/archive.json",
            Self::MailDomains => "mail/domains.json",
            Self::AwaitsFiles => "awaits-files.json",
        }
    }
}

pub fn account_setting(username: &str, setting: AccountSetting) -> String {
    format!("{ACCOUNTS_DIR}/{username}/{}", setting.file())
}

/// The alerting folder of a scope: its notification settings, outside generation snapshots.
const ALERTING_DIR: &str = "alerting";

/// Alerting files. Every scope has a policy, channels and their secrets; the server scope also
/// holds the detection rules and the agent's records of every alert and delivery.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AlertingFile {
    /// Detection rules: which rules run and their thresholds (server scope).
    Rules,
    /// Quiet hours, escalation and the rules the owner does not want to hear about.
    Policy,
    /// Delivery channels without their secrets.
    Channels,
    /// Channel secrets, readable by root only.
    Secrets,
    /// The key pair that signs browser notifications, readable by root only (server scope).
    PushKey,
    /// Every alert and its state (server scope, written by the agent).
    Alerts,
    /// The outbox, the delivery log and the rate-limit windows (server scope).
    Deliveries,
    /// How far each event source has been read (server scope).
    Cursors,
}

impl AlertingFile {
    fn name(self) -> &'static str {
        match self {
            Self::Rules => "rules.json",
            Self::Policy => "policy.json",
            Self::Channels => "channels.json",
            Self::Secrets => "secrets.json",
            Self::PushKey => "push-key.json",
            Self::Alerts => "alerts.json",
            Self::Deliveries => "deliveries.json",
            Self::Cursors => "cursors.json",
        }
    }
}

/// An alerting file of a scope.
pub fn alerting_file(scope: Scope, file: AlertingFile) -> String {
    format!("{}/{ALERTING_DIR}/{}", scope_dir(scope), file.name())
}

/// An alerting file of the server, relative to the server folder (`ServerSettingsStore`).
pub fn server_alerting_file(file: AlertingFile) -> String {
    format!("{ALERTING_DIR}/{}", file.name())
}

/// One installed application's record, by its id.
pub fn account_web_app(username: &str, id: &str) -> String {
    format!("{ACCOUNTS_DIR}/{username}/{WEB_DIR}/apps/{id}.json")
}

/// The web feature records of the account read by the panel (`web/features/<name>.json`).
pub fn account_web_feature(username: &str, name: &str) -> String {
    format!("{ACCOUNTS_DIR}/{username}/{WEB_DIR}/features/{name}.json")
}

/// The username of an account-scope path (`accounts/<username>/…`).
pub fn account_of(rel: &str) -> Option<&str> {
    rel.strip_prefix(ACCOUNTS_DIR)?
        .strip_prefix('/')?
        .split_once('/')
        .map(|(username, _)| username)
}

/// Whether an account-scope file belongs to a generation snapshot: a rollback writes and
/// removes these, and leaves the account's runtime registry and settings alone.
pub fn is_generation_managed_account_file(rel: &str) -> bool {
    let Some(rest) = rel
        .strip_prefix(ACCOUNTS_DIR)
        .and_then(|r| r.strip_prefix('/'))
    else {
        return false;
    };
    let Some((_, inner)) = rest.split_once('/') else {
        return false;
    };
    let segments: Vec<&str> = inner.split('/').collect();
    let outside = inner == RUNTIME_FILE
        || AccountSetting::ALL.iter().any(|s| s.file() == inner)
        || matches!(
            segments[..],
            [WEB_DIR | EDGE_DIR | PREFERENCES_DIR | ALERTING_DIR, _, ..]
        )
        || matches!(segments[..], ["mail", _, MAILBOXES_DIR, _, ..]);
    !outside
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn account_paths_are_under_the_account_folder() {
        assert_eq!(account_file("alice"), "accounts/alice/account.json");
        assert_eq!(
            account_database("alice", DatabaseEngine::Mariadb, "alice_wp"),
            "accounts/alice/databases/mariadb/alice_wp.json"
        );
        assert_eq!(
            account_database_user("alice", DatabaseEngine::Postgresql, "alice_ro"),
            "accounts/alice/databases/postgresql/users/alice_ro.json"
        );
        assert_eq!(
            account_mail_list("alice", Some("alice.test"), MailList::Forwarders),
            "accounts/alice/mail/alice.test/forwarders.json"
        );
        assert_eq!(
            account_mail_list("alice", None, MailList::Filters),
            "accounts/alice/mail/filters.json"
        );
        assert_eq!(
            account_mail_vacation("alice", "alice.test", "info%40alice.test"),
            "accounts/alice/mail/alice.test/vacations/info%40alice.test.json"
        );
    }

    #[test]
    fn the_runtime_registry_is_outside_generation_snapshots() {
        assert!(!is_generation_managed_account_file(&account_runtime(
            "alice"
        )));
        assert!(is_generation_managed_account_file(&account_file("alice")));
        assert!(is_generation_managed_account_file(&account_mail_list(
            "alice",
            Some("alice.test"),
            MailList::Filters
        )));
        assert!(!is_generation_managed_account_file(&plan(
            Scope::Server,
            "p1"
        )));
    }

    #[test]
    fn records_sit_in_the_scope_of_their_owner() {
        assert_eq!(
            server_record(ServerRecord::Settings),
            "server/settings.json"
        );
        assert_eq!(acl_list("standard"), "server/acl-lists/standard.json");
        assert_eq!(reseller_file("res1"), "resellers/res1/reseller.json");
        assert_eq!(plan(Scope::Server, "p1"), "server/plans/p1.json");
        assert_eq!(
            plan(Scope::Reseller("res1"), "p2"),
            "resellers/res1/plans/p2.json"
        );
        assert_eq!(
            feature_list(Scope::Reseller("res1"), "f1"),
            "resellers/res1/feature-lists/f1.json"
        );
        assert_eq!(
            zone(Scope::Account("alice"), "alice.test"),
            "accounts/alice/zones/alice.test.json"
        );
        assert_eq!(
            certificate(Scope::Server, "c1"),
            "server/certificates/c1.json"
        );
        assert_eq!(
            preference(Scope::Reseller("res1"), Preference::Favorites, "r1"),
            "resellers/res1/preferences/favorites/r1.json"
        );
        assert_eq!(
            mailbox_preference("alice", "alice.test", "info@alice.test", Preference::Ui),
            "accounts/alice/mail/alice.test/mailboxes/info%40alice.test/preferences/ui.json"
        );
        for pref in Preference::ALL {
            assert_eq!(Preference::from_name(pref.name()), Some(pref));
        }
    }

    #[test]
    fn generation_snapshots_hold_records_and_leave_settings_and_preferences() {
        for record in ServerRecord::ALL {
            assert!(is_generation_managed_server_file(&server_record(record)));
        }
        assert!(is_generation_managed_server_file(&zone(
            Scope::Server,
            "panel.test"
        )));
        assert!(!is_generation_managed_server_file(&server_file(
            "ddns.json"
        )));
        assert!(!is_generation_managed_server_file(&preference(
            Scope::Server,
            Preference::Ui,
            "p"
        )));
        assert!(is_generation_managed_reseller_file(&reseller_file("res1")));
        assert!(is_generation_managed_reseller_file(&plan(
            Scope::Reseller("res1"),
            "p"
        )));
        assert!(!is_generation_managed_reseller_file(&preference(
            Scope::Reseller("res1"),
            Preference::Admin,
            "r"
        )));
        assert!(is_generation_managed_account_file(&zone(
            Scope::Account("alice"),
            "a.test"
        )));
        assert!(!is_generation_managed_account_file(&preference(
            Scope::Account("alice"),
            Preference::Personal,
            "m"
        )));
        assert_eq!(
            reseller_of(&plan(Scope::Reseller("res1"), "p")),
            Some("res1")
        );
    }

    #[test]
    fn account_settings_are_outside_generation_snapshots() {
        for setting in AccountSetting::ALL {
            assert!(
                !is_generation_managed_account_file(&account_setting("alice", setting)),
                "{setting:?}"
            );
        }
        assert_eq!(
            account_setting("alice", AccountSetting::EdgeCache),
            "accounts/alice/edge/cache.json"
        );
        assert!(!is_generation_managed_account_file(&account_web_app(
            "alice", "a1"
        )));
        assert!(!is_generation_managed_account_file(&account_web_feature(
            "alice", "extras"
        )));
        let boxtrapper = account_mailbox_boxtrapper("alice", "alice.test", "info@alice.test");
        assert_eq!(
            boxtrapper,
            "accounts/alice/mail/alice.test/mailboxes/info%40alice.test/boxtrapper.json"
        );
        assert!(!is_generation_managed_account_file(&boxtrapper));
        assert!(is_generation_managed_account_file(&account_mail_vacation(
            "alice",
            "alice.test",
            "info%40alice.test"
        )));
    }
}
