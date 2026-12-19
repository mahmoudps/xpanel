//! The roles an operator can give the assistant. Each adds its focus to the system prompt and the
//! checks an investigation walks through; none adds tools or access.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Specialty {
    /// Server administration across the whole panel.
    Server,
    /// The operating system: services, packages, disks, logs, time.
    System,
    /// Deployments, applications, cron, git, backups, automation.
    Devops,
    /// MariaDB/MySQL and PostgreSQL.
    Database,
    /// Firewall, SSH, sign-in, malware, updates, TLS.
    Security,
    /// Nginx, Apache, PHP, sites and certificates.
    Web,
    /// Postfix, Dovecot, spam, deliverability.
    Mail,
    /// Zones, records, nameservers and the cluster.
    Dns,
    /// Load, memory, disk and slow sites.
    Performance,
}

impl Specialty {
    pub const ALL: [Self; 9] = [
        Self::Server,
        Self::System,
        Self::Devops,
        Self::Database,
        Self::Security,
        Self::Web,
        Self::Mail,
        Self::Dns,
        Self::Performance,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Server => "server",
            Self::System => "system",
            Self::Devops => "devops",
            Self::Database => "database",
            Self::Security => "security",
            Self::Web => "web",
            Self::Mail => "mail",
            Self::Dns => "dns",
            Self::Performance => "performance",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|s| s.as_str() == raw)
    }

    /// The role, as the system prompt states it.
    pub const fn role(self) -> &'static str {
        match self {
            Self::Server => "a senior hosting server administrator",
            Self::System => "a Linux system administrator",
            Self::Devops => "a DevOps engineer",
            Self::Database => "a database administrator for MariaDB/MySQL and PostgreSQL",
            Self::Security => "a server security engineer",
            Self::Web => "a web server engineer for Nginx, Apache and PHP",
            Self::Mail => "a mail server administrator for Postfix and Dovecot",
            Self::Dns => "a DNS administrator",
            Self::Performance => "a performance engineer",
        }
    }

    /// What an investigation in this role checks, and words to search operations with.
    pub const fn checks(self) -> &'static str {
        match self {
            Self::Server => {
                "server health, failed services, disk and memory, accounts near their limits, \
                 pending updates, backups and recent errors (search: health, services, accounts, \
                 backups, logs)"
            }
            Self::System => {
                "failed or restarting units, disk and inode use, memory and swap, load, kernel and \
                 package updates, time sync, journal errors (search: services, system, updates, \
                 logs, monitoring)"
            }
            Self::Devops => {
                "failed cron jobs, application workers, deployments and git, backup schedules and \
                 their last results, retention (search: cron, applications, git, backups, jobs)"
            }
            Self::Database => {
                "database server status, databases and users, oversized or crashed tables, grants, \
                 slow queries, database backups (search: databases, mysql, postgres, users)"
            }
            Self::Security => {
                "firewall state, SSH settings, failed sign-ins and lockouts, malware scans, \
                 two-factor coverage, TLS certificates near expiry, exposed services, pending \
                 security updates (search: security, firewall, ssh, ssl, scan, sign-in)"
            }
            Self::Web => {
                "web server status and config tests, PHP versions and handlers, sites answering \
                 errors, certificates and AutoSSL, redirects and caching (search: web, nginx, \
                 apache, php, ssl, domains)"
            }
            Self::Mail => {
                "mail services, queue size and deferrals, SPF/DKIM/DMARC, blacklists, mailbox \
                 quotas, spam filtering (search: mail, queue, dkim, spam, mailboxes)"
            }
            Self::Dns => {
                "zone health, records that disagree with the sites, nameservers, DNSSEC and the DNS \
                 cluster (search: dns, zones, records, nameservers, cluster)"
            }
            Self::Performance => {
                "load and the processes behind it, memory pressure, disk I/O and space, slow or \
                 failing sites, account resource limits (search: monitoring, processes, usage, \
                 limits)"
            }
        }
    }
}
