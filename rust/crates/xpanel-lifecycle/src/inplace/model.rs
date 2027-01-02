//! The shapes every part of an in-place migration shares: what was found on the server, the plan,
//! the phases of a run and the checks that decide whether it stands. Serialized in camelCase for
//! the journal, `--json` and the API.

use std::collections::BTreeMap;
use std::net::IpAddr;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// The control panel a server runs, or none.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Panel {
    Cpanel,
    Directadmin,
    Plesk,
    /// HestiaCP, and VestaCP, which keeps the same records below `/usr/local/vesta`.
    Hestia,
    Cyberpanel,
    Aapanel,
    Cloudpanel,
    /// No panel: web server sites, Linux users, databases and certificates as they are.
    Generic,
}

impl Panel {
    pub const ALL: [Panel; 8] = [
        Panel::Cpanel,
        Panel::Directadmin,
        Panel::Plesk,
        Panel::Hestia,
        Panel::Cyberpanel,
        Panel::Aapanel,
        Panel::Cloudpanel,
        Panel::Generic,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Panel::Cpanel => "cPanel & WHM",
            Panel::Directadmin => "DirectAdmin",
            Panel::Plesk => "Plesk",
            Panel::Hestia => "HestiaCP",
            Panel::Cyberpanel => "CyberPanel",
            Panel::Aapanel => "aaPanel",
            Panel::Cloudpanel => "CloudPanel",
            Panel::Generic => "no control panel",
        }
    }

    /// Whether the panel built its own servers, so that what does not disturb them is installed while
    /// it still serves. The others run packages of the system, which hold the places of xPanel's:
    /// for those every package is only downloaded.
    pub fn installs_ahead(self) -> bool {
        matches!(self, Panel::Aapanel | Panel::Directadmin)
    }
}

/// What the server is, read without changing anything.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Detection {
    pub panel: Panel,
    /// The panel's own version text; None for `Generic` or when the panel does not say.
    pub panel_version: Option<String>,
    /// Every other panel whose marker is present: more than one panel is a refusal.
    pub also_present: Vec<Panel>,
    pub os: OsFacts,
    pub stack: Stack,
    /// Free space on each filesystem the migration writes to, in bytes.
    pub free_bytes: Vec<FreeSpace>,
    /// What listens on the ports xPanel takes, as `ss -ltnp` names it.
    pub ports: Vec<PortUse>,
    /// The database server's package, kept with its package source: xPanel uses it as it is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub database: Option<DatabaseServer>,
    /// The database server the panel built itself, in no package: the system's own MariaDB takes
    /// its place and its data.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub built_database: Option<BuiltDatabase>,
}

/// The installed database server. Often newer than the system's own package; never retired.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DatabaseServer {
    /// `mariadb` or `mysql`.
    pub engine: String,
    /// The upstream version of its package (`10.11.20`).
    pub version: String,
    /// The package, as the package manager names it.
    pub package: String,
    /// The package source file that offers it; None when it is the system's own.
    pub source: Option<PathBuf>,
}

/// A running database server that no package installed, as it describes itself.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BuiltDatabase {
    /// `@@version`: `10.11.19-MariaDB-log`.
    pub version: String,
    /// The folder its programs lie below.
    pub base: PathBuf,
    /// Its data folder, renamed to the one of the system's MariaDB.
    pub data: PathBuf,
    /// The data lie on another disk than that place: they stay there and are mounted into it.
    #[serde(default)]
    pub own_disk: bool,
    /// The socket its programs and the sites' code connect to.
    pub socket: PathBuf,
    /// The settings its data and the sites depend on, which the system's MariaDB gets too.
    pub settings: BTreeMap<String, String>,
    /// Those of them that asked for more memory than this server has beside xPanel, as they were.
    pub limited: BTreeMap<String, String>,
    /// The other settings its file gave it, by name: they stay behind.
    pub left: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OsFacts {
    /// `ID` and `VERSION_ID` of `/etc/os-release`.
    pub id: String,
    pub version_id: String,
    /// Whether xPanel's installer supports this system.
    pub supported: bool,
    /// A container (LXC, OpenVZ, Docker): xPanel needs its own kernel.
    pub container: Option<String>,
}

/// The servers that serve the sites, mail, DNS and databases now.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Stack {
    /// `apache`, `nginx`, `openlitespeed`, `litespeed`, as running or installed.
    pub web: Vec<String>,
    /// PHP versions installed, as `8.3`.
    pub php: Vec<String>,
    /// `exim`, `postfix`, `dovecot`, `courier`.
    pub mail: Vec<String>,
    /// `mariadb 10.11.8`, `mysql 8.0.36`, `postgresql 16`.
    pub databases: Vec<String>,
    /// `bind`, `powerdns`.
    pub dns: Vec<String>,
    /// `firewalld`, `csf`, `ufw`, `iptables`, `nftables`.
    pub firewall: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FreeSpace {
    pub path: PathBuf,
    pub free_bytes: u64,
    /// The filesystem that holds the path, by its mount point; empty in a plan of an earlier release.
    #[serde(default)]
    pub mount: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PortUse {
    pub port: u16,
    pub program: String,
}

/// Every hosted thing of the server, as the panel (or the system) lists it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Inventory {
    pub accounts: Vec<Account>,
    /// Hosting packages (plans) by name, with the limits the panel stores, as text.
    pub packages: Vec<HostingPackage>,
    /// Server-wide settings kept for review: the panel's files that hold them.
    pub settings_files: Vec<PathBuf>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Account {
    /// The Linux user that owns the account's files; with a `shared_login`, the one it gets.
    pub user: String,
    /// The login the old panel runs the sites of several accounts as (aaPanel's `www`): it stays,
    /// and each of these accounts gets one of its own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shared_login: Option<String>,
    /// The account's name here when xPanel's rules give it another one; None when it is `user`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub xpanel_user: Option<String>,
    pub home: PathBuf,
    /// The folder the home is kept below here when that is not `/home`: a home on another
    /// filesystem than `/home` stays on its own (`home_base`, a Plesk `/var/www/vhosts`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub home_base: Option<PathBuf>,
    /// The folder of the new home that the old one becomes (`public_html`, where the web server
    /// serves the whole folder of an aaPanel site); None when it becomes the home itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub home_place: Option<PathBuf>,
    pub package: Option<String>,
    /// The reseller that owns the account; None when root does.
    pub owner: Option<String>,
    pub suspended: bool,
    /// Shell access as the panel grants it (`none`, `jailed`, `full`).
    pub shell: String,
    /// The account's limits as the panel stores them (disk, bandwidth, domains, mailboxes, databases ...), each
    /// with the panel's own name and value, and the xPanel name it maps to.
    pub limits: Vec<Limit>,
    /// Features the panel switched on or off for the account (its feature list or permissions).
    pub features: Vec<Feature>,
    pub domains: Vec<Domain>,
    pub mailboxes: Vec<Mailbox>,
    pub forwarders: Vec<Forwarder>,
    pub databases: Vec<Database>,
    pub database_users: Vec<DatabaseUser>,
    pub zones: Vec<String>,
    pub certificates: Vec<Certificate>,
    pub cron_jobs: Vec<CronJob>,
    /// The PHP extensions its sites had beyond every PHP, by PHP version.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub php_extensions: BTreeMap<String, Vec<String>>,
    pub ftp_users: Vec<FtpUser>,
    /// The account's backup archives, in its home or in the panel's backup folders, never
    /// removed. One outside the home is renamed into `~/backups/<panel>/` when it lies on the
    /// home's filesystem and stays where it lies otherwise; the plan names which.
    #[serde(default)]
    pub backups: Vec<PathBuf>,
    /// The sites' web logs outside the home, on the filesystem of `/var/log/xpanel`: renamed
    /// into the account's logs before the folder that holds them is retired. Logs on another
    /// filesystem stay where they lie and are not listed here.
    #[serde(default)]
    pub logs: Vec<PathBuf>,
    /// Its programs that the import registers as applications.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub applications: Vec<Application>,
    /// The account's own password: SSH, FTP and the panel sign-in.
    pub password: Option<HashScheme>,
    /// Bytes below the home, as `du` counts them.
    pub disk_bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Application {
    pub site: String,
    pub folder: PathBuf,
    /// It answers visitors now.
    pub running: bool,
    /// The systemd service that starts it alone; None where another program starts it, such as pm2.
    pub unit: Option<String>,
}

impl Account {
    /// The Linux user the account's files belong to before the conversion.
    pub fn source_login(&self) -> &str {
        self.shared_login.as_deref().unwrap_or(&self.user)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Domain {
    pub name: String,
    /// `primary`, `addon`, `subdomain`, `alias`, `redirect`.
    pub kind: String,
    /// The domain a subdomain, alias or redirect belongs to; None for a primary or addon domain.
    pub parent: Option<String>,
    pub doc_root: Option<PathBuf>,
    pub wildcard: bool,
    /// The folder the wildcard serves, when it is not the domain's own.
    #[serde(default)]
    pub wildcard_doc_root: Option<PathBuf>,
    /// Switched off on its own at the source, and here.
    #[serde(default)]
    pub suspended: bool,
    /// The old panel had mail or a zone for the name and no website.
    #[serde(default)]
    pub without_site: bool,
    pub php: Option<String>,
    /// DKIM selector when the domain signs its mail.
    pub dkim_selector: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Mailbox {
    pub address: String,
    /// The account's own inbox, whose webmail the old panel keeps under the account's login.
    #[serde(default)]
    pub own_inbox: bool,
    /// The Maildir as it lies on the disk now.
    pub maildir: PathBuf,
    pub password: Option<HashScheme>,
    /// None for no limit.
    pub quota_bytes: Option<u64>,
    pub messages: Option<u64>,
    pub autoresponder: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Forwarder {
    pub address: String,
    pub to: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Database {
    /// The name at the source.
    pub name: String,
    /// The name xPanel's rules give it (section 17); None when it keeps `name`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub xpanel_name: Option<String>,
    /// `mariadb`, `mysql` or `postgresql`.
    pub engine: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DatabaseUser {
    /// The name at the source.
    pub name: String,
    /// The name xPanel's rules give it; None when it keeps `name`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub xpanel_name: Option<String>,
    pub host: String,
    /// The host it signs in from here; None when it keeps `host`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub xpanel_host: Option<String>,
    /// `mysql_native_password`, `caching_sha2_password`, `ed25519`, `scram-sha-256`.
    pub plugin: String,
    pub grants: Vec<Grant>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Grant {
    /// The database's name at the source.
    pub database: String,
    /// `ALL PRIVILEGES` or the privileges in the order SHOW GRANTS gives them.
    pub privileges: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Limit {
    /// The panel's own name (`QUOTA`, `MAXADDON`, `bandwidth`).
    pub source_name: String,
    /// As the panel stores it; `unlimited` for no limit.
    pub source_value: String,
    /// The plan limit it becomes here (`diskMb`, `addonDomains` ...); None when xPanel has none.
    pub xpanel_name: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Feature {
    pub source_name: String,
    pub enabled: bool,
    /// The xPanel feature it becomes; None when xPanel has none.
    pub xpanel_name: Option<String>,
}

/// A scheduled task the way it is here.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CronJob {
    /// `<schedule> <command>`.
    pub line: String,
    /// The notice that says why it stays paused; without one it runs again after the verification.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub held: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Certificate {
    pub domain: String,
    /// None where the old panel's files do not name the domain (Plesk's).
    pub path: Option<PathBuf>,
    /// RFC 3339; None when it could not be read.
    pub not_after: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FtpUser {
    /// The login at the source.
    pub name: String,
    /// The login here; None when it keeps `name`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub xpanel_name: Option<String>,
    pub home: PathBuf,
    pub password: Option<HashScheme>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HostingPackage {
    pub name: String,
    pub limits: Vec<(String, String)>,
}

/// The scheme of a stored password hash, never the hash itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum HashScheme {
    Sha512Crypt,
    Sha256Crypt,
    Bcrypt,
    Yescrypt,
    Md5Crypt,
    /// Plain text or a scheme this server cannot check: the password is set again.
    Other,
}

impl HashScheme {
    /// Whether the password keeps working here as it is.
    pub fn kept(self) -> bool {
        matches!(
            self,
            HashScheme::Sha512Crypt | HashScheme::Bcrypt | HashScheme::Yescrypt
        )
    }

    /// As [`HashScheme::kept`], for a mailbox: Dovecot checks an MD5-crypt hash itself.
    pub fn kept_for_mail(self) -> bool {
        self.kept() || self == HashScheme::Md5Crypt
    }

    /// The scheme of a crypt(3) hash by its prefix; None for an empty or locked one.
    pub fn of(hash: &str) -> Option<HashScheme> {
        let hash = hash.rsplit_once('}').map_or(hash, |(_, h)| h);
        if hash.is_empty() || hash.starts_with(['!', '*']) {
            return None;
        }
        Some(match hash.get(..3) {
            Some("$6$") => HashScheme::Sha512Crypt,
            Some("$5$") => HashScheme::Sha256Crypt,
            Some("$y$") => HashScheme::Yescrypt,
            Some("$1$") => HashScheme::Md5Crypt,
            Some("$2a" | "$2b" | "$2y") => HashScheme::Bcrypt,
            _ => HashScheme::Other,
        })
    }
}

/// What a run does, decided before anything changes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Plan {
    pub detection: Detection,
    pub inventory: Inventory,
    /// Kept where it lies: homes, mail, the database server's data. Each with its size.
    pub adopted: Vec<PlanItem>,
    /// Written again for xPanel: web, PHP, mail, DNS and TLS settings of every site.
    pub converted: Vec<PlanItem>,
    /// Stopped and disabled at the cutover, removed by `cleanup`.
    pub retired: Retired,
    /// Warnings: what cannot be carried or gets a default, each with its reason. The run goes on
    /// and says so.
    pub notices: Vec<Notice>,
    /// Critical: a run would lose data, sites or the way in, or could not be undone. It does not
    /// start while one is here.
    pub refusals: Vec<Notice>,
    /// Bytes the snapshot, the package cache and the temporary folder need, against
    /// `detection.free_bytes`.
    pub needed_bytes: u64,
    /// The source's mail stores outside the homes (`/home/vmail`, `/var/qmail/mailnames`): never
    /// quarantined, and kept by the cleanup until the verification passed and while one holds a
    /// message.
    #[serde(default)]
    pub mail_roots: Vec<PathBuf>,
    /// Folders and files holding customers' backup archives: never moved or removed; the cleanup
    /// lists them.
    #[serde(default)]
    pub backups: Vec<PathBuf>,
    /// Stopped while the accounts' files and logins change.
    #[serde(default)]
    pub services: Vec<AccountService>,
    /// What the old panel set for the server, which xPanel's server settings take at
    /// `start-units`.
    pub server: ServerFacts,
    /// Addresses only the old panel adds to the server, at each start: a unit of the server's own
    /// adds them from the cutover on.
    #[serde(default)]
    pub addresses: Vec<ExtraAddress>,
}

/// An address the server holds beside its own.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExtraAddress {
    pub address: IpAddr,
    pub prefix: u8,
    pub interface: String,
    /// The server never sends from it by itself (IPv6 `deprecated`).
    pub never_source: bool,
}

/// A service the administrator wrote for an account: it runs as the account or from its home.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountService {
    pub unit: String,
    /// It stays off: its file names a login or a home the account has no more, or its program is an
    /// application of the account here.
    pub outdated: bool,
}

/// The server settings the old panel gave while it served. A value it did not give is a refusal
/// of the plan, never filled in.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServerFacts {
    pub hostname: Option<String>,
    pub nameservers: Option<Vec<String>>,
    pub admin_email: Option<String>,
    /// The largest upload, in MiB, the old web servers or their PHP allowed anywhere, so that no
    /// site takes less than before.
    pub upload_mb: Option<u64>,
    /// The default collation and SQL mode of the old MariaDB: a program that names none writes and
    /// reads its letters by them.
    pub database_collation: Option<String>,
    pub database_mode: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlanItem {
    pub what: String,
    pub path: Option<PathBuf>,
    pub bytes: Option<u64>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Retired {
    pub units: Vec<String>,
    pub packages: Vec<String>,
    pub package_sources: Vec<PathBuf>,
    /// The panel's own folders and files: program, settings, cache, logs.
    pub paths: Vec<PathBuf>,
    pub system_users: Vec<String>,
    /// The panel's own databases (`psa`, `cyberpanel`), never an account's.
    pub databases: Vec<String>,
    /// Of `databases`, those that also hold customers' rows (a Roundcube database: contacts,
    /// identities, settings). The cleanup drops one only when the verification's mapping report
    /// carried its rows: at least one row whose `source` is `<database>` or `<database>.<table>`,
    /// none of them `not-carried`.
    #[serde(default)]
    pub customer_databases: Vec<String>,
    /// A line of a schedule that holds one of these is the panel's (`panel_cron`).
    pub cron_marks: Vec<String>,
    /// Retired only once what they hold is carried, and kept where they are until then.
    pub deferred: Vec<Deferred>,
}

impl Retired {
    /// Whether a line of a schedule calls the panel. A mark that is a path matches only as a
    /// whole path, never as the end of a longer one (`/scripts/`, not `/home/bob/scripts/`).
    pub fn panel_cron(&self, line: &str) -> bool {
        self.cron_marks.iter().any(|mark| {
            line.match_indices(mark.as_str()).any(|(at, _)| {
                !mark.starts_with('/')
                    || line[..at]
                        .chars()
                        .next_back()
                        .is_none_or(|c| !(c.is_alphanumeric() || "_./-".contains(c)))
            })
        })
    }
}

/// A folder retired after a step of the run: `log` once the web logs it holds are renamed into
/// the accounts, `webmail` once every webmail row of the mapping is carried.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Deferred {
    pub path: PathBuf,
    pub after: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Notice {
    /// Stable kebab-case code, as the import review's.
    pub code: String,
    pub message: String,
    pub subject: Option<String>,
}

/// The phases of a run, in order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Phase {
    Preflight,
    Snapshot,
    Stage,
    Cutover,
    Verify,
    Cleanup,
}

/// Where a run stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum RunState {
    /// Planned or between phases; `apply --run-id` goes on.
    Running,
    /// A phase failed before the cutover: the server is as it was.
    Failed,
    /// xPanel serves and every critical check passed; the old panel is quarantined.
    Verified,
    /// The cutover or the verification failed and the run was rolled back.
    RolledBack,
    /// A rollback that did not finish: the journal names each step left.
    RollbackFailed,
    /// The old panel is removed and the final verification passed.
    Cleaned,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum StepState {
    /// Written before the step changes anything; a resumed run does it again.
    Started,
    Done,
    Failed,
    /// Its undo ran during a rollback.
    Undone,
}

/// What puts back what one step changed. Written to the journal before the step runs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", tag = "kind")]
pub enum Undo {
    /// Nothing changed that a rollback must put back.
    None,
    /// Rename `to` back to `from`.
    Rename { from: PathBuf, to: PathBuf },
    /// Set these paths back to what the snapshot's archive holds.
    Restore { paths: Vec<PathBuf> },
    /// Enable and start these units again, as the snapshot lists their states.
    Units { units: Vec<String> },
    /// Install these packages again from the snapshot's package cache.
    Packages { packages: Vec<String> },
    /// Give these paths back to their owners, as the snapshot's owner list records: an adopted
    /// tree, or a file a source uid owns elsewhere on a local filesystem (or a folder above such
    /// files). A path a rename of the run moved is named where it lies now.
    Owners { paths: Vec<PathBuf> },
    /// Stop and disable xPanel's units and remove what its installer put in place.
    Install,
    /// Remove the packages and package sources that came while the old panel still served, and put back its links
    /// (each with its target) in the place of the programs those packages bring.
    PackagesAhead { links: Vec<(PathBuf, PathBuf)> },
    /// Rename the data folder of the panel's own database server back from `to` to `from`, once
    /// the system's MariaDB stands.
    DatabaseData { from: PathBuf, to: PathBuf },
    /// Put back one change the adoption of an account made that is not a rename or an owner
    /// change (a database renamed in place, a file the readers edited): the adoption undoes it.
    Adoption { account: String, change: String },
    /// A database the adoption moved to its xPanel name (`RENAME TABLE`, then the old one dropped):
    /// put back as the adoption's own put-back does it ([`super::database::put_back`]).
    Database(DatabaseMove),
    /// Set the accounts' users on the database server back as the snapshot recorded them: xPanel
    /// takes away the hosts it does not know (`%`) and makes users under their xPanel names.
    DatabaseUsers,
    /// Take the adopted account (its user name in the plan) out of xPanel's state again, leaving
    /// its files, mail and databases where they are.
    State { account: String },
}

/// A database the adoption moves to its xPanel name, as it was read before the move: the undo of
/// the move and what the move itself works from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DatabaseMove {
    pub from: String,
    pub to: String,
    pub charset: String,
    pub collation: String,
    /// The tables, views aside.
    pub tables: Vec<String>,
    /// Routines first, then views in the order they can be made, triggers, events.
    pub definitions: Vec<Definition>,
    /// The `GRANT` statements that name `from`, as `SHOW GRANTS` gave them: never a password or
    /// a hash.
    pub grants: Vec<String>,
    /// The accounts those grants are given to.
    pub grantees: Vec<Grantee>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DefinitionKind {
    Procedure,
    Function,
    View,
    Trigger,
    Event,
}

impl DefinitionKind {
    pub fn sql(self) -> &'static str {
        match self {
            DefinitionKind::Procedure => "PROCEDURE",
            DefinitionKind::Function => "FUNCTION",
            DefinitionKind::View => "VIEW",
            DefinitionKind::Trigger => "TRIGGER",
            DefinitionKind::Event => "EVENT",
        }
    }
}

/// A view, routine, trigger or event as `SHOW CREATE` gave it in the old database, with the SQL
/// mode and time zone it was made with.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Definition {
    pub kind: DefinitionKind,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sql_mode: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub time_zone: Option<String>,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Grantee {
    pub user: String,
    pub host: String,
}

/// When a check is taken: before the cutover, after it, after `cleanup`, and after a rollback
/// (the old server probed again, compared with `before`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Pass {
    Before,
    After,
    Final,
    BeforeAgain,
}

impl Pass {
    pub fn as_str(self) -> &'static str {
        match self {
            Pass::Before => "before",
            Pass::After => "after",
            Pass::Final => "final",
            Pass::BeforeAgain => "before-again",
        }
    }
}

/// One check of the server, before or after the cutover.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Check {
    /// `portal`, `site`, `pages`, `certificate`, `tls`, `database`, `grant`, `dns`, `smtp`, `submission`,
    /// `imap`, `mailbox`, `mail-user`, `mail-accepted`, `webmail`, `dav`, `backup`, `shell`,
    /// `cleanup`.
    pub kind: String,
    pub subject: String,
    pub state: CheckState,
    /// A failed critical check rolls the run back (unless `--no-auto-rollback`).
    pub critical: bool,
    pub before: Option<String>,
    pub after: Option<String>,
    pub detail: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CheckState {
    Passed,
    Failed,
    /// The server before gave no answer to compare with: never counted as passed.
    NotProbed,
}

/// One item of an account, as the source had it and as xPanel has it after the cutover: the
/// mapping report every verification writes for each account.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Mapping {
    pub account: String,
    /// `account`, `owner`, `shell`, `limit`, `feature`, `domain`, `mailbox`, `quota`, `forwarder`,
    /// `autoresponder`, `database`, `database-user`, `grant`, `ftp`, `cron`, `zone`, `certificate`,
    /// `ssh-key`, `ip`, `web-config`, `php-setting`, `protected-directory`, `log`, `bandwidth`,
    /// `dkim`, `spam`, `mail-filter`, `mailing-list`, `webmail`, `dav`, `app`, `backup`.
    pub kind: String,
    /// The item's name at the source (`info@a.test`, `bob_wp`, `MAXADDON`).
    pub subject: String,
    pub source: Option<String>,
    pub xpanel: Option<String>,
    pub state: MappingState,
    /// Why it is converted or not carried; the import review's code where there is one.
    pub note: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum MappingState {
    /// The same value here.
    Same,
    /// Carried in xPanel's form (a renamed database, a limit in other units); `note` says how.
    Converted,
    /// Not here; `note` says why. A critical item not carried fails the verification.
    NotCarried,
}

/// What a panel installs and owns, read on a lab server of that panel. `Generic` owns nothing.
/// Paths are absolute server paths; a pattern may end in `*`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PanelFacts {
    pub panel: Panel,
    /// Present only where the panel is installed.
    pub markers: &'static [&'static str],
    /// The file that names the panel's version, read by the panel's own rule.
    pub version_file: Option<&'static str>,
    /// What starts a stopped service again; stopped first (cPanel's `tailwatchd`).
    pub monitor_units: &'static [&'static str],
    /// The panel's own daemons, by name or as a pattern the plan resolves.
    pub units: &'static [&'static str],
    /// The panel's own packages, as patterns of the system's package manager.
    pub packages: &'static [&'static str],
    pub package_sources: &'static [&'static str],
    /// The panel's program, settings, cache and log folders: quarantined at the cutover, never
    /// a home, a mail folder or a database's data.
    pub paths: &'static [&'static str],
    pub system_users: &'static [&'static str],
    /// The panel's own databases.
    pub databases: &'static [&'static str],
    /// Where the panel keeps mailboxes outside the homes: adopted, never quarantined.
    pub mail_roots: &'static [&'static str],
    /// Where the panel keeps backup archives outside the homes: kept, never removed.
    pub backups: &'static [&'static str],
    /// Where the panel keeps each site's web logs outside the homes, `{domain}` standing for
    /// the site: renamed into the account's logs, or kept where they lie on another filesystem.
    pub logs: &'static [&'static str],
    /// The panel's webmail program and settings: retired only once the webmail data is carried.
    pub webmail: &'static [&'static str],
    /// Mounts the panel keeps below one of its own folders (cPanel's jailed shells below
    /// `/home/virtfs`, HestiaCP's SFTP jails): unmounted at the cutover before the folder moves,
    /// with the units that make them, never a refusal.
    pub unmount: Option<&'static str>,
    /// Server settings kept in the snapshot for review.
    pub settings: &'static [&'static str],
    /// A line of root's schedule that holds one of these is the panel's.
    pub cron_marks: &'static [&'static str],
    /// The lab server the lists were read on; None when they are not read on one yet.
    pub measured: Option<&'static str>,
}

impl PanelFacts {
    /// The panel's daemons given by name. What a pattern matches on the server is in the plan's
    /// retired units, and a pattern itself is no unit.
    pub fn named_units(&self) -> impl Iterator<Item = &str> {
        let units = self.units.iter().copied();
        units.filter(|u| !u.contains(['*', '?', '[']))
    }
}

/// The server a run works on: its files below `root` and the programs it runs. Tests give a
/// fixture tree and a stand-in for the programs; nothing else reaches the host.
pub trait Host {
    /// `/` on a live server.
    fn root(&self) -> &Path;

    /// Runs `argv[0]` with the rest as arguments, never through a shell. Standard input is
    /// `input` when given. Returns the exit status and the output.
    fn run(&self, argv: &[&str], input: Option<&[u8]>) -> std::io::Result<Output>;

    /// `rel` (an absolute server path such as `/etc/os-release`) below `root`.
    fn path(&self, rel: &Path) -> PathBuf {
        self.root().join(rel.strip_prefix("/").unwrap_or(rel))
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Output {
    pub status: i32,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

impl Output {
    pub fn ok(&self) -> bool {
        self.status == 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_hash_is_named_by_its_scheme_and_only_the_checkable_ones_are_kept() {
        for (hash, scheme, kept) in [
            ("$6$salt$x", Some(HashScheme::Sha512Crypt), true),
            (
                "{SHA512-CRYPT}$6$salt$x",
                Some(HashScheme::Sha512Crypt),
                true,
            ),
            ("$y$j9T$salt$x", Some(HashScheme::Yescrypt), true),
            ("{BLF-CRYPT}$2y$10$x", Some(HashScheme::Bcrypt), true),
            ("$1$salt$x", Some(HashScheme::Md5Crypt), false),
            ("$5$salt$x", Some(HashScheme::Sha256Crypt), false),
            ("{PLAIN}secret", Some(HashScheme::Other), false),
        ] {
            assert_eq!(HashScheme::of(hash), scheme, "{hash}");
            assert_eq!(scheme.unwrap().kept(), kept, "{hash}");
            let md5 = scheme == Some(HashScheme::Md5Crypt);
            assert_eq!(scheme.unwrap().kept_for_mail(), kept || md5, "{hash}");
        }
        for locked in ["", "!", "!$6$x", "*"] {
            assert_eq!(HashScheme::of(locked), None, "{locked}");
        }
    }
}
