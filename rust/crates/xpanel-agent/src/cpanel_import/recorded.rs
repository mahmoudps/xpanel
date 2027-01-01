//! What the records of a hosting panel say of an account beside what its services are set to. The
//! accounts of Virtualmin and CloudPanel travel in the document of [`super::generic`], whose sites
//! come from the web server that serves them; this is the part their panels' records fill, and what
//! an import makes of it.

use serde::{Deserialize, Serialize};

use super::formats::{
    AccountFacts, Login, Responder, account_json, add_responder, crypt_hash, home_rel, is_db_name,
    join, kept_hash, mailbox_suspended, under, unlimited_account,
};
use super::generic::{Account, Redirect, SERVER_LOGINS, Served, Server, is_www_of};
use super::web_config::Site;
use super::*;

/// A domain the records of a panel give an account.
#[derive(Default)]
pub(super) struct Named {
    pub(super) name: String,
    /// Its folder at the source, as the records write it.
    pub(super) root: String,
    pub(super) php: Option<String>,
    /// Whether it has a website by the records.
    pub(super) site: bool,
    /// The domain whose site it shows, where the web server has none of its own for it.
    pub(super) alias_of: Option<String>,
}

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
pub(super) struct Mailbox {
    pub(super) address: String,
    pub(super) login: String,
    /// The folder of its mail below the account's; None where its mail is not a Maildir there.
    pub(super) folder: Option<String>,
    pub(super) password: String,
    /// In bytes, 0 for no limit.
    pub(super) quota: u64,
    /// The folder its FTP login opens, below the account's.
    pub(super) ftp: Option<String>,
}

/// The records of one account.
#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
pub(super) struct Recorded {
    pub(super) panel: String,
    /// The whole account was switched off, or these of its domains alone.
    pub(super) suspended: bool,
    pub(super) off: Vec<String>,
    pub(super) without_site: Vec<String>,
    /// None where the panel sets an account no limits.
    pub(super) limits: Option<Limits>,
    /// The domains the server takes mail for; None where the panel has no mail server.
    pub(super) mail: Option<Vec<String>>,
    pub(super) mailboxes: Vec<Mailbox>,
    /// An address and one place its mail goes to, as [`cyberpanel::mail_routing`] takes them.
    pub(super) forwardings: Vec<(String, String)>,
    /// An address, and the file of its automatic answer.
    pub(super) replies: Vec<(String, String)>,
    /// Addresses whose mail goes to a program or a file.
    pub(super) unsafe_forwards: Vec<String>,
    /// Tables of addresses that are not read.
    pub(super) unread_tables: Vec<String>,
    /// Domains, each with the file of its zone; None where the panel has no name server.
    pub(super) zones: Option<Vec<(String, String)>>,
    pub(super) zones_elsewhere: Vec<String>,
    /// A certificate, and the file of the ones that sign it.
    pub(super) chains: Vec<(String, String)>,
    pub(super) projects: Vec<applications::Project>,
    /// Sites that hand every visitor to another address.
    pub(super) proxied: Vec<String>,
    /// Sites a Varnish stood in front of.
    pub(super) cached: Vec<String>,
    /// A name that only led to the other one of the site and its `www`.
    pub(super) www: Vec<(String, String)>,
    /// The databases the records list and the server lacks.
    pub(super) gone: Vec<String>,
    /// Other logins with tasks of their own, and how many.
    pub(super) tasks: Vec<(String, u64)>,
    /// The tasks of the account that are switched off.
    pub(super) stopped: Vec<String>,
    /// Mailboxes with rules of their own for procmail.
    pub(super) filtered: Vec<String>,
    /// Whether pm2 started the account's applications after a restart.
    pub(super) pm2: bool,
    /// Whether the account's own login signs in to an FTP server.
    pub(super) own_ftp: bool,
}

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
pub(super) struct Limits {
    pub(super) contact: Option<String>,
    pub(super) plan: Option<String>,
    pub(super) disk_mb: Option<Value>,
    pub(super) bandwidth_mb: Option<Value>,
    pub(super) caps: serde_json::Map<String, Value>,
    /// Each by the panel's name and value, and the limit it sets here.
    pub(super) said: Vec<(String, String, Option<String>)>,
}

/// What an import makes of the mail and the DNS of the records.
#[derive(Default)]
pub(super) struct Kept {
    pub(super) mailboxes: Vec<Value>,
    pub(super) mail: Vec<Value>,
    pub(super) zones: Vec<Value>,
}

impl Server {
    /// The account of the Linux user `login`, whose domains the records name, the main one first
    /// and each alias after the others. It takes its sites from `found` and its `redirects`. `listed`
    /// are its databases by the records. None where the system has no such user.
    pub(super) fn recorded(
        &self,
        login: &str,
        names: &[Named],
        listed: &[String],
        found: &mut Vec<Site>,
        redirects: &mut Vec<Redirect>,
        mut recorded: Recorded,
    ) -> Option<Account> {
        let user = self.users.iter().find(|u| u.name == login)?;
        let main = names.first()?;
        let mut sites: Vec<(Site, String)> = Vec::new();
        let mut unserved = Vec::new();
        for n in names {
            let www = format!("www.{}", n.name);
            let answers = |s: &Site| s.names.contains(&n.name) || s.names.contains(&www);
            if sites.iter().any(|(s, _)| answers(s)) {
                continue;
            }
            let Some(at) = found.iter().position(answers) else {
                unserved.push(n);
                continue;
            };
            let mut site = found.remove(at);
            site.names.retain(|x| *x != n.name);
            site.names.insert(0, n.name.clone());
            site.php = site.php.take().or_else(|| n.php.clone());
            let written = site.root.clone().unwrap_or_default();
            let real = self.real_root(&site).cloned().unwrap_or(written);
            sites.push((site, real));
        }
        let mut account = self.described(Some(user), &user.real, main.name.clone(), sites);
        for n in unserved {
            let shown = n.alias_of.as_ref().and_then(|of| {
                let mut all = account.sites.iter_mut();
                all.find(|s| s.names.contains(of))
            });
            if let Some(site) = shown {
                site.names.push(n.name.clone());
                continue;
            }
            let root = match n.root.as_str() {
                "" => Some(match n.name == main.name {
                    true => "public_html".to_owned(),
                    false => n.name.clone(),
                }),
                root => home_rel(root, &user.home).or_else(|| home_rel(root, &user.real)),
            };
            let mut served = Served::default();
            served.name = n.name.clone();
            served.names = vec![n.name.clone()];
            served.root = root.unwrap_or_else(|| n.root.clone());
            served.php = n.php.clone();
            let at = if n.name == main.name {
                0
            } else {
                account.sites.len()
            };
            account.sites.insert(at, served);
            if !n.site {
                recorded.without_site.push(n.name.clone());
            }
        }
        let bare = |name: &str| name.strip_prefix("www.").unwrap_or(name).to_owned();
        let own = |name: &str| names.iter().any(|n| n.name == name || n.name == bare(name));
        for r in std::mem::take(redirects) {
            if !own(&r.name) {
                redirects.push(r);
                continue;
            }
            if account.leads(&r) {
                continue;
            }
            let host = r.host().to_owned();
            if is_www_of(&r.name, &host) {
                recorded.www.push((r.name, host));
            } else {
                account.redirects.push(r);
            }
        }
        let listed = listed.iter().cloned();
        let (here, gone): (BTreeSet<String>, BTreeSet<String>) =
            listed.partition(|db| self.schemas.contains_key(db));
        recorded.gone.extend(gone);
        (account.databases, account.odd_databases) =
            here.into_iter().partition(|db| is_db_name(db));
        for u in &self.uses {
            if under(&u.file, &user.real).is_none() || u.proof == "postgresql" {
                continue;
            }
            if !self.is_local(&u.host) {
                let named = format!("{} on {}", u.db, u.host);
                account.remote_databases.push(named);
            } else if u.proof == "yes" && SERVER_LOGINS.contains(&u.user.as_str()) {
                account.as_root.push(u.file.clone());
            }
        }
        account.remote_databases.sort();
        account.remote_databases.dedup();
        self.grant(&mut account, BTreeSet::new());
        account.cron = self.cron.get(login).cloned().unwrap_or_default();
        account.recorded = Some(recorded);
        Some(account)
    }

    /// The databases no account has, named for each of `accounts`, and the sites none of them has.
    pub(super) fn unrecorded(&self, accounts: &mut [Account], found: Vec<Site>) -> Vec<String> {
        self.name_loose(accounts);
        let own = |root: &String| !root.starts_with("/usr/");
        found
            .into_iter()
            .filter(|s| s.root.as_ref().is_some_and(own))
            .map(|s| {
                let root = s.root.unwrap_or_default();
                format!("{} ({root})", s.names.join(", "))
            })
            .collect()
    }
}

/// The value of `key` in a row of a panel's database, as text.
pub(super) fn text_of(row: &Value, key: &str) -> String {
    match &row[key] {
        Value::String(text) => text.trim().to_owned(),
        Value::Number(n) => n.to_string(),
        _ => String::new(),
    }
}

impl Recorded {
    /// The panel, as a plan names the source.
    pub(super) fn format(&self) -> &'static str {
        match self.panel.as_str() {
            "virtualmin" => "virtualmin",
            _ => "cloudpanel",
        }
    }

    /// The mailbox whose Sieve scripts the path `rel` of the source's home is one of. They lie
    /// beside its mail.
    pub(super) fn filters_of(&self, rel: &str) -> Option<String> {
        let own = |m: &&Mailbox| {
            let folder = m.folder.as_deref().unwrap_or("/");
            let home = folder.rsplit_once('/').map_or("", |(home, _)| home);
            let file = under(rel, home).unwrap_or_default();
            folder != "/" && matches!(file.split('/').next(), Some(".dovecot.sieve" | "sieve"))
        };
        self.mailboxes.iter().find(own).map(|m| m.address.clone())
    }

    /// Where a path of the source's home that is a mailbox's mail goes in the new one.
    pub(super) fn mail_place(&self, rel: &str) -> Option<String> {
        self.mailboxes.iter().find_map(|m| {
            let folder = m.folder.as_deref()?;
            let (local, domain) = m.address.split_once('@')?;
            let to = format!("mail/{domain}/{local}");
            match under(rel, folder) {
                Some(rest) => Some(join(&to, rest)),
                None => (rel == folder).then_some(to),
            }
        })
    }

    pub(super) fn mark(&self, s: &mut ReadState, domains: &mut [PlanDomain]) {
        s.suspended = self.suspended;
        for d in domains {
            d.without_site = self.without_site.contains(&d.name);
            d.suspended = !self.suspended && self.off.contains(&d.name);
        }
    }

    pub(super) fn account(&self, s: &mut ReadState, primary: &str, ips: Vec<String>) -> Value {
        let Some(l) = &self.limits else {
            return unlimited_account(s, primary, ips);
        };
        s.source_limits
            .extend(l.said.iter().map(|(name, value, here)| Limit {
                source_name: name.clone(),
                source_value: clip(value, 100),
                xpanel_name: here.clone(),
            }));
        let facts = AccountFacts {
            contact: l.contact.clone(),
            plan: l.plan.clone(),
            ips,
            disk_quota_mb: l.disk_mb.clone(),
            bandwidth_mb: l.bandwidth_mb.clone(),
            caps: l.caps.clone(),
        };
        account_json(s, primary, facts)
    }

    /// The FTP logins of the mailboxes and of the account itself.
    pub(super) fn ftp(
        &self,
        s: &mut ReadState,
        own: &BTreeSet<String>,
        mailboxes: &mut [Value],
        out: &mut Vec<Value>,
        d: &Account,
        place: &str,
    ) {
        for m in &self.mailboxes {
            let Some(folder) = &m.ftp else {
                continue;
            };
            let login = FtpLogin {
                login: &m.address,
                source: &m.login,
            };
            let hash = crypt_hash(&m.password);
            add_ftp(
                s,
                own,
                mailboxes,
                out,
                login,
                Some(join(place, folder)),
                hash,
            );
        }
        if self.own_ftp {
            let password = d.shadow.as_deref().unwrap_or_default();
            let home = Some(place.to_owned());
            add_own_ftp(s, own, mailboxes, out, &d.domain, home, password);
        }
    }

    /// The mailboxes, forwarders and zones, from the `texts` of the files the records name.
    pub(super) fn kept(
        &self,
        s: &mut ReadState,
        own: &BTreeSet<String>,
        texts: &BTreeMap<String, String>,
    ) -> Kept {
        for m in &self.mailboxes {
            let Some((local, domain)) = m.address.split_once('@') else {
                continue;
            };
            let locals = s.mail_passwd.entry(domain.to_owned()).or_default();
            locals.push(local.to_owned());
            let quotas = s.mail_quota.entry(domain.to_owned()).or_default();
            quotas.insert(local.to_owned(), m.quota);
            if m.password.starts_with('!') {
                mailbox_suspended(s, &m.address);
            } else if let Some(hash) = kept_hash(s, Login::Mailbox, &m.password) {
                let hashes = s.mail_shadow.entry(domain.to_owned()).or_default();
                hashes.insert(local.to_owned(), hash);
            }
        }
        let mailboxes = build_mailboxes(s, own);
        filters::add(s, own);
        for (address, file) in &self.replies {
            match texts.get(file) {
                Some(text) => reply(s, own, address, text),
                None => s.warn(
                    "autoresponder-not-imported",
                    format!(
                        "the autoresponder of {} has no message this import can read and is not imported; set it again",
                        clip(address, 100)
                    ),
                    None,
                ),
            }
        }
        let mail = match &self.mail {
            Some(_) => cyberpanel::mail_routing(s, own, &mailboxes, &self.forwardings),
            None => Vec::new(),
        };
        let mut elsewhere = self.zones_elsewhere.clone();
        for (domain, file) in self.zones.iter().flatten() {
            match texts.get(file) {
                // The zone of a server that Virtualmin switched off has another name in its file.
                Some(text) => {
                    let text = text.replace(&format!("{domain}.disabled"), domain);
                    s.zones.insert(domain.clone(), text);
                }
                None => elsewhere.push(domain.clone()),
            }
        }
        if !elsewhere.is_empty() {
            s.warn(
                "zone-skipped",
                format!(
                    "the name server of the old server holds no zone of these domains that can be read, so their DNS records are not imported: {}",
                    clip(&elsewhere.join(", "), 1000)
                ),
                None,
            );
        }
        let zones = build_zones(s, own);
        for (cert, chain) in &self.chains {
            if let (Some(pem), Some(more)) = (s.certs.get_mut(cert), texts.get(chain)) {
                *pem = format!("{}\n{}", pem.trim_end(), certificates(more));
            }
        }
        Kept {
            mailboxes,
            mail,
            zones,
        }
    }

    /// What the account has at the source and an import does not make here.
    pub(super) fn name_the_rest(&self, s: &mut ReadState) {
        let line = |all: &[String]| clip(&all.join(", "), 1000);
        if self.panel == "cloudpanel" {
            s.warn(
                "mail-not-carried",
                "CloudPanel has no mail server and no name server, so no mailbox, forwarder or DNS record came with this account; make the ones it needs here",
                None,
            );
        }
        let apart = self.mailboxes.iter().filter(|m| m.folder.is_none());
        let apart: Vec<String> = apart.map(|m| m.address.clone()).collect();
        if !apart.is_empty() {
            s.warn(
                "mail-not-carried",
                format!("the mail server keeps the mail of these mailboxes in folders of their own, which are not moved; copy their mail over IMAP: {}", line(&apart)),
                None,
            );
        }
        for source in &self.unsafe_forwards {
            s.warn(
                "forwarder-unsafe",
                format!(
                    "{} delivers to a {}; not imported and never executed",
                    clip(source, 100),
                    "pipe"
                ),
                None,
            );
        }
        if !self.unread_tables.is_empty() {
            s.warn(
                "forwarder-skipped",
                format!("the mail server of the old server also takes addresses from {}, which this import does not read; compare the forwarders of this account with the ones there", line(&self.unread_tables)),
                None,
            );
        }
        if !self.gone.is_empty() {
            s.warn(
                "database-skipped",
                format!("the old panel still lists these databases of the account, and the database server does not have them: {}", line(&self.gone)),
                None,
            );
        }
        for site in &self.proxied {
            s.warn(
                "app-not-carried",
                format!("{} passes its visitors on to another address, and nothing here does yet; set it up again in Reverse proxy", clip(site, 200)),
                None,
            );
        }
        if !self.cached.is_empty() {
            s.warn(
                "web-config-not-imported",
                format!("a Varnish cache answered for these sites at the source; here they answer without one: {}", line(&self.cached)),
                None,
            );
        }
        for (name, to) in &self.www {
            s.warn(
                "redirect-not-imported",
                format!(
                    "{} redirected to {} at the source; here the site answers its own name and its www name alike",
                    clip(name, 200),
                    clip(to, 100)
                ),
                None,
            );
        }
        for (login, tasks) in &self.tasks {
            s.warn(
                "cron-line-skipped",
                format!(
                    "the login {} has {tasks} scheduled tasks of its own at the source, which are not imported; look through its crontab there and add here what is still wanted",
                    clip(login, 64)
                ),
                None,
            );
        }
        if !self.stopped.is_empty() {
            s.warn(
                "cron-line-skipped",
                format!("these tasks are switched off at the source and are not imported; add the ones still wanted: {}", line(&self.stopped)),
                None,
            );
        }
        if !self.filtered.is_empty() {
            s.warn(
                "filters-not-imported",
                format!("these mailboxes have rules of their own for procmail at the source, which are not imported; make them again as filters: {}", line(&self.filtered)),
                None,
            );
        }
        for project in &self.projects {
            s.applications.project(project.clone());
        }
        if self.pm2 {
            s.warn(
                "cron-line-skipped",
                "the task that starts pm2 after a restart is not imported; this server starts the applications by itself",
                None,
            );
        }
    }
}

/// The certificates in `text` and nothing else of it: a record can name any file of the server.
fn certificates(text: &str) -> String {
    const FROM: &str = "-----BEGIN CERTIFICATE-----";
    const TO: &str = "-----END CERTIFICATE-----";
    let all = text.split(FROM).skip(1).filter_map(|t| t.split_once(TO));
    all.map(|(body, _)| format!("{FROM}{body}{TO}\n")).collect()
}

/// An automatic answer of Webmin's `autoreply.pl`: lines of settings, then the message.
fn reply(s: &mut ReadState, own: &BTreeSet<String>, address: &str, text: &str) {
    const SETTINGS: [&str; 10] = [
        "Reply-Tracking",
        "Reply-Period",
        "No-Autoreply",
        "No-Autoreply-Regexp",
        "Autoreply-File",
        "Autoreply-Start",
        "Autoreply-End",
        "From",
        "Charset",
        "No-Forward-Reply",
    ];
    let mut said = BTreeMap::new();
    let mut body = text;
    while let Some((line, rest)) = body.split_once('\n') {
        match line.split_once(':') {
            Some((name, value)) if SETTINGS.contains(&name) => {
                said.insert(name, value.trim());
            }
            _ if line.trim().is_empty() => {}
            _ => break,
        }
        body = rest;
    }
    let seconds = |name: &str| said.get(name).and_then(|v| v.parse::<i64>().ok());
    let answer = Responder {
        address,
        enabled: true,
        subject: "Autoreply",
        body,
        html: false,
        start: seconds("Autoreply-Start"),
        end: seconds("Autoreply-End"),
        interval_hours: seconds("Reply-Period").map(|n| (n + 3599).div_euclid(3600)),
    };
    add_responder(s, own, answer);
}
