import type { SurfaceRouteManifest } from '../../lib/types.ts'

export const xwhmManifest: SurfaceRouteManifest = {
  "surface": "xwhm",
  "sections": [
    {
      "id": "home",
      "name": "Home",
      "icon": "LayoutDashboard",
      "pages": [
        {
          "id": "dashboard",
          "name": "Server dashboard",
          "route": "/whm",
          "template": "dashboard",
          "primaryAction": "Create account",
          "roles": [
            "root",
            "reseller"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xwhm.dashboard"
        },
        {
          "id": "jobs",
          "name": "Jobs",
          "route": "/whm/jobs",
          "template": "log",
          "primaryAction": null,
          "roles": [
            "root",
            "reseller"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xwhm.jobs"
        },
        {
          "id": "audit-log",
          "name": "Audit log",
          "route": "/whm/audit",
          "template": "log",
          "primaryAction": null,
          "roles": [
            "root"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xwhm.audit-log"
        },
        {
          "id": "support",
          "name": "Support",
          "route": "/whm/support",
          "template": "custom",
          "primaryAction": null,
          "roles": [
            "root",
            "reseller"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xwhm.support"
        }
      ]
    },
    {
      "id": "accounts",
      "name": "Accounts, plans & resellers",
      "icon": "Users",
      "pages": [
        {
          "id": "accounts",
          "name": "Accounts",
          "route": "/whm/accounts",
          "template": "list",
          "primaryAction": "Create account",
          "roles": [
            "root",
            "reseller:list-accounts"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xwhm.accounts"
        },
        {
          "id": "create-account",
          "name": "Create account",
          "route": "/whm/accounts/new",
          "template": "wizard",
          "primaryAction": "Create account",
          "roles": [
            "root",
            "reseller:create-account"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xwhm.create-account"
        },
        {
          "id": "account-health",
          "name": "Account health & repair",
          "route": "/whm/accounts/health",
          "template": "list",
          "primaryAction": "Check again",
          "roles": [
            "root"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xwhm.account-health"
        },
        {
          "id": "bandwidth",
          "name": "Bandwidth",
          "route": "/whm/accounts/bandwidth",
          "template": "list",
          "primaryAction": null,
          "roles": [
            "root",
            "reseller:list-accounts"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xwhm.bandwidth"
        },
        {
          "id": "announcements",
          "name": "Announcements",
          "route": "/whm/accounts/announcements",
          "template": "editor",
          "primaryAction": "Send announcement",
          "roles": [
            "root"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xwhm.announcements"
        },
        {
          "id": "templates",
          "name": "Templates",
          "route": "/whm/accounts/templates",
          "template": "editor",
          "primaryAction": "Save template",
          "roles": [
            "root",
            "reseller:edit-account"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xwhm.templates"
        },
        {
          "id": "plans",
          "name": "Plans",
          "route": "/whm/plans",
          "template": "list",
          "primaryAction": "Create plan",
          "roles": [
            "root",
            "reseller:manage-plans"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xwhm.plans"
        },
        {
          "id": "feature-lists",
          "name": "Feature lists",
          "route": "/whm/plans/features",
          "template": "matrix",
          "primaryAction": "Create feature list",
          "roles": [
            "root",
            "reseller:manage-feature-lists"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xwhm.feature-lists"
        },
        {
          "id": "account-enhancements",
          "name": "Account enhancements",
          "route": "/whm/plans/enhancements",
          "template": "list",
          "primaryAction": "Assign enhancement",
          "roles": [
            "root",
            "reseller:edit-account"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xwhm.account-enhancements"
        },
        {
          "id": "resellers",
          "name": "Resellers",
          "route": "/whm/resellers",
          "template": "list",
          "primaryAction": "Add reseller",
          "roles": [
            "root"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xwhm.resellers"
        },
        {
          "id": "reseller-privileges",
          "name": "Reseller privileges",
          "route": "/whm/resellers/privileges",
          "template": "matrix",
          "primaryAction": "Save",
          "roles": [
            "root"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xwhm.reseller-privileges"
        },
        {
          "id": "reseller-ips-nameservers",
          "name": "IPs & nameservers",
          "route": "/whm/resellers/ips-nameservers",
          "template": "settings",
          "primaryAction": "Review & apply",
          "roles": [
            "root",
            "reseller:manage-dns"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xwhm.reseller-ips-nameservers"
        }
      ]
    },
    {
      "id": "domains",
      "name": "Domains, DNS & SSL",
      "icon": "Globe",
      "pages": [
        {
          "id": "domains",
          "name": "Domains",
          "route": "/whm/domains",
          "template": "list",
          "primaryAction": "Add alias domain",
          "roles": [
            "root",
            "reseller:manage-dns"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xwhm.domains"
        },
        {
          "id": "dns-zones",
          "name": "DNS zones",
          "route": "/whm/dns",
          "template": "editor",
          "primaryAction": "Add zone",
          "roles": [
            "root",
            "reseller:manage-dns"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xwhm.dns-zones"
        },
        {
          "id": "ssl-certificates",
          "name": "SSL/TLS",
          "route": "/whm/ssl",
          "template": "list",
          "primaryAction": "Run automatic SSL",
          "roles": [
            "root",
            "reseller:manage-ssl"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xwhm.ssl-certificates"
        },
        {
          "id": "install-ssl",
          "name": "Install a certificate",
          "route": "/whm/ssl/install",
          "template": "wizard",
          "primaryAction": "Install certificate",
          "roles": [
            "root",
            "reseller:manage-ssl"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xwhm.install-ssl"
        },
        {
          "id": "cloudflare-dns-providers",
          "name": "Cloudflare & DNS providers",
          "route": "/whm/dns/providers",
          "template": "list",
          "primaryAction": "Connect provider",
          "roles": [
            "root"
          ],
          "disposition": "unavailable",
          "summaryKey": "nav.pages.xwhm.cloudflare-dns-providers"
        },
        {
          "id": "dns-cluster",
          "name": "DNS cluster",
          "route": "/whm/dns/cluster",
          "template": "settings",
          "primaryAction": "Add cluster member",
          "roles": [
            "root"
          ],
          "disposition": "unavailable",
          "summaryKey": "nav.pages.xwhm.dns-cluster"
        }
      ]
    },
    {
      "id": "email",
      "name": "Email",
      "icon": "Mail",
      "pages": [
        {
          "id": "mail-monitor",
          "name": "Mail monitor",
          "route": "/whm/email/monitor",
          "template": "dashboard",
          "primaryAction": null,
          "roles": [
            "root"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xwhm.mail-monitor"
        },
        {
          "id": "mail-queue",
          "name": "Mail queue",
          "route": "/whm/email/queue",
          "template": "list",
          "primaryAction": "Retry all",
          "roles": [
            "root"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xwhm.mail-queue"
        },
        {
          "id": "delivery-reports",
          "name": "Delivery reports",
          "route": "/whm/email/delivery",
          "template": "log",
          "primaryAction": "Trace an address",
          "roles": [
            "root"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xwhm.delivery-reports"
        },
        {
          "id": "outbound-spam",
          "name": "Outbound mail routing",
          "route": "/whm/email/outbound",
          "template": "settings",
          "primaryAction": "Review & apply",
          "roles": [
            "root"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xwhm.outbound-spam"
        },
        {
          "id": "inbound-spam",
          "name": "Inbound spam protection",
          "route": "/whm/email/spam",
          "template": "settings",
          "primaryAction": "Review & apply",
          "roles": [
            "root"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xwhm.inbound-spam"
        },
        {
          "id": "mail-quality",
          "name": "Mail quality",
          "route": "/whm/email/quality",
          "template": "dashboard",
          "primaryAction": "Check again",
          "roles": [
            "root"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xwhm.mail-quality"
        },
        {
          "id": "mail-routing",
          "name": "Mail routing",
          "route": "/whm/email/routing",
          "template": "list",
          "primaryAction": "Review & apply",
          "roles": [
            "root",
            "reseller:manage-dns"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xwhm.mail-routing"
        },
        {
          "id": "smtp-relay",
          "name": "SMTP relay",
          "route": "/whm/email/relay",
          "template": "settings",
          "primaryAction": "Review & apply",
          "roles": [
            "root"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xwhm.smtp-relay"
        },
        {
          "id": "mail-server",
          "name": "Mail server",
          "route": "/whm/email/server",
          "template": "settings",
          "primaryAction": "Review & apply",
          "roles": [
            "root"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xwhm.mail-server"
        },
        {
          "id": "mailbox-maintenance",
          "name": "Mailbox maintenance",
          "route": "/whm/email/maintenance",
          "template": "custom",
          "primaryAction": "Repair permissions",
          "roles": [
            "root"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xwhm.mailbox-maintenance"
        },
        {
          "id": "mail-bcc",
          "name": "Mail BCC copies",
          "route": "/whm/email/bcc",
          "template": "list",
          "primaryAction": null,
          "roles": [
            "root"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xwhm.mail-bcc"
        },
        {
          "id": "mail-marketing",
          "name": "Mail campaigns & automation",
          "route": "/whm/email/marketing",
          "template": "list",
          "primaryAction": null,
          "roles": [
            "root"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xwhm.mail-marketing"
        }
      ]
    },
    {
      "id": "databases",
      "name": "Databases",
      "icon": "Database",
      "pages": [
        {
          "id": "databases",
          "name": "Databases",
          "route": "/whm/databases",
          "template": "list",
          "primaryAction": null,
          "roles": [
            "root"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xwhm.databases"
        },
        {
          "id": "database-users",
          "name": "Database users",
          "route": "/whm/databases/users",
          "template": "list",
          "primaryAction": null,
          "roles": [
            "root"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xwhm.database-users"
        },
        {
          "id": "phpmyadmin",
          "name": "phpMyAdmin",
          "route": "/whm/databases/phpmyadmin",
          "template": "custom",
          "primaryAction": "Open phpMyAdmin",
          "roles": [
            "root"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xwhm.phpmyadmin"
        },
        {
          "id": "database-tuning",
          "name": "Database tuning",
          "route": "/whm/databases/tuning",
          "template": "settings",
          "primaryAction": "Review & apply",
          "roles": [
            "root"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xwhm.database-tuning"
        },
        {
          "id": "database-processes",
          "name": "Database processes",
          "route": "/whm/databases/processes",
          "template": "list",
          "primaryAction": null,
          "roles": [
            "root"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xwhm.database-processes"
        },
        {
          "id": "database-use",
          "name": "Database use",
          "route": "/whm/databases/use",
          "template": "settings",
          "primaryAction": null,
          "roles": [
            "root"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xwhm.database-use"
        },
        {
          "id": "database-servers",
          "name": "Database servers",
          "route": "/whm/databases/servers",
          "template": "settings",
          "primaryAction": "Add server profile",
          "roles": [
            "root"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xwhm.database-servers"
        },
        {
          "id": "database-upgrade",
          "name": "Database upgrade",
          "route": "/whm/databases/upgrade",
          "template": "wizard",
          "primaryAction": "Start upgrade",
          "roles": [
            "root"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xwhm.database-upgrade"
        },
        {
          "id": "redis",
          "name": "Redis",
          "route": "/whm/databases/redis",
          "template": "custom",
          "primaryAction": "Review & apply",
          "roles": [
            "root"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xwhm.redis"
        },
        {
          "id": "mongodb",
          "name": "MongoDB",
          "route": "/whm/databases/mongodb",
          "template": "custom",
          "primaryAction": "Create database",
          "roles": [
            "root"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xwhm.mongodb"
        }
      ]
    },
    {
      "id": "software",
      "name": "Software",
      "icon": "Boxes",
      "pages": [
        {
          "id": "php",
          "name": "PHP versions and handlers",
          "route": "/whm/software/php",
          "template": "list",
          "primaryAction": "Review & apply",
          "roles": [
            "root"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xwhm.php"
        },
        {
          "id": "app-runtimes",
          "name": "App runtimes",
          "route": "/whm/software/runtimes",
          "template": "list",
          "primaryAction": "Install version",
          "roles": [
            "root"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xwhm.app-runtimes"
        },
        {
          "id": "software-catalog",
          "name": "Software center",
          "route": "/whm/software/catalog",
          "template": "list",
          "primaryAction": "Import plugin",
          "roles": [
            "root"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xwhm.software-catalog"
        },
        {
          "id": "site-software",
          "name": "App catalog",
          "route": "/whm/software/site-software",
          "template": "list",
          "primaryAction": "Install for an account",
          "roles": [
            "root"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xwhm.site-software"
        },
        {
          "id": "module-installers",
          "name": "Module installers",
          "route": "/whm/software/modules",
          "template": "list",
          "primaryAction": "Install module",
          "roles": [
            "root"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xwhm.module-installers"
        },
        {
          "id": "addon-services",
          "name": "Add-on services",
          "route": "/whm/software/addon-services",
          "template": "list",
          "primaryAction": "Install service",
          "roles": [
            "root"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xwhm.addon-services"
        },
        {
          "id": "containers",
          "name": "Containers",
          "route": "/whm/software/containers",
          "template": "list",
          "primaryAction": "Create container",
          "roles": [
            "root"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xwhm.containers"
        },
        {
          "id": "container-engine",
          "name": "Container engine",
          "route": "/whm/software/containers/engine",
          "template": "settings",
          "primaryAction": "Pull image",
          "roles": [
            "root"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xwhm.container-engine"
        },
        {
          "id": "system-updates",
          "name": "System updates",
          "route": "/whm/software/updates",
          "template": "custom",
          "primaryAction": "Update system",
          "roles": [
            "root"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xwhm.system-updates"
        },
        {
          "id": "application-deployments",
          "name": "Application deployments",
          "route": "/whm/software/deployments",
          "template": "list",
          "primaryAction": null,
          "roles": [
            "root"
          ],
          "disposition": "host-gated",
          "summaryKey": "nav.pages.xwhm.application-deployments"
        },
        {
          "id": "application-projects",
          "name": "Go & Java projects",
          "route": "/whm/software/application-projects",
          "template": "list",
          "primaryAction": null,
          "roles": [
            "root"
          ],
          "disposition": "host-gated",
          "summaryKey": "nav.pages.xwhm.application-projects"
        },
        {
          "id": "composer",
          "name": "Composer diagnostics",
          "route": "/whm/software/composer",
          "template": "list",
          "primaryAction": null,
          "roles": [
            "root"
          ],
          "disposition": "host-gated",
          "summaryKey": "nav.pages.xwhm.composer"
        }
      ]
    },
    {
      "id": "services",
      "name": "Services",
      "icon": "ServerCog",
      "pages": [
        {
          "id": "services",
          "name": "Services",
          "route": "/whm/services",
          "template": "list",
          "primaryAction": null,
          "roles": [
            "root"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xwhm.services"
        },
        {
          "id": "web-status",
          "name": "Apache status",
          "route": "/whm/services/web-status",
          "template": "dashboard",
          "primaryAction": null,
          "roles": [
            "root"
          ],
          "disposition": "host-gated",
          "summaryKey": "nav.pages.xwhm.web-status"
        },
        {
          "id": "web-server",
          "name": "Web server",
          "route": "/whm/services/web",
          "template": "settings",
          "primaryAction": "Review & apply",
          "roles": [
            "root"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xwhm.web-server"
        },
        {
          "id": "config-health",
          "name": "Configuration health",
          "route": "/whm/services/health",
          "template": "list",
          "primaryAction": "Check again",
          "roles": [
            "root"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xwhm.config-health"
        },
        {
          "id": "ftp-server",
          "name": "FTP server",
          "route": "/whm/services/ftp",
          "template": "settings",
          "primaryAction": "Review & apply",
          "roles": [
            "root"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xwhm.ftp-server"
        },
        {
          "id": "dns-server",
          "name": "DNS server",
          "route": "/whm/services/dns",
          "template": "settings",
          "primaryAction": "Review & apply",
          "roles": [
            "root"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xwhm.dns-server"
        },
        {
          "id": "service-certificates",
          "name": "Service certificates",
          "route": "/whm/services/certificates",
          "template": "list",
          "primaryAction": "Install certificate",
          "roles": [
            "root"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xwhm.service-certificates"
        },
        {
          "id": "ftp-log-analysis",
          "name": "FTP log analysis",
          "route": "/whm/services/ftp-log-analysis",
          "template": "list",
          "primaryAction": null,
          "roles": [
            "root"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xwhm.ftp-log-analysis"
        },
        {
          "id": "default-index",
          "name": "Default index files",
          "route": "/whm/services/default-index",
          "template": "list",
          "primaryAction": null,
          "roles": [
            "root"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xwhm.default-index"
        },
        {
          "id": "nginx-proxy",
          "name": "NGINX reverse proxy",
          "route": "/whm/services/nginx-proxy",
          "template": "list",
          "primaryAction": null,
          "roles": [
            "root"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xwhm.nginx-proxy"
        }
      ]
    },
    {
      "id": "security",
      "name": "Security center",
      "icon": "ShieldCheck",
      "pages": [
        {
          "id": "security-advisor",
          "name": "Security advisor",
          "route": "/whm/security",
          "template": "dashboard",
          "primaryAction": "Check again",
          "roles": [
            "root"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xwhm.security-advisor"
        },
        {
          "id": "firewall",
          "name": "Firewall",
          "route": "/whm/security/firewall",
          "template": "list",
          "primaryAction": "Add rule",
          "roles": [
            "root"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xwhm.firewall"
        },
        {
          "id": "intrusion-detection",
          "name": "Intrusion detection",
          "route": "/whm/security/intrusion",
          "template": "list",
          "primaryAction": "Check an address",
          "roles": [
            "root"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xwhm.intrusion-detection"
        },
        {
          "id": "flood-protection",
          "name": "Flood protection",
          "route": "/whm/security/flood",
          "template": "settings",
          "primaryAction": "Review & apply",
          "roles": [
            "root"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xwhm.flood-protection"
        },
        {
          "id": "waf",
          "name": "Web application firewall",
          "route": "/whm/security/waf",
          "template": "settings",
          "primaryAction": "Review & apply",
          "roles": [
            "root"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xwhm.waf"
        },
        {
          "id": "account-isolation",
          "name": "Account isolation",
          "route": "/whm/security/isolation",
          "template": "list",
          "primaryAction": "Review & apply",
          "roles": [
            "root"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xwhm.account-isolation"
        },
        {
          "id": "antivirus",
          "name": "Antivirus",
          "route": "/whm/security/antivirus",
          "template": "settings",
          "primaryAction": "Start scan",
          "roles": [
            "root"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xwhm.antivirus"
        },
        {
          "id": "site-cleaner",
          "name": "Site cleaner",
          "route": "/whm/security/cleaner",
          "template": "settings",
          "primaryAction": "Check now",
          "roles": [
            "root"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xwhm.site-cleaner"
        },
        {
          "id": "ssh",
          "name": "SSH",
          "route": "/whm/security/ssh",
          "template": "settings",
          "primaryAction": "Review & apply",
          "roles": [
            "root"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xwhm.ssh"
        },
        {
          "id": "panel-access",
          "name": "Panel access",
          "route": "/whm/security/panel-access",
          "template": "settings",
          "primaryAction": "Review & apply",
          "roles": [
            "root"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xwhm.panel-access"
        },
        {
          "id": "sign-in",
          "name": "Password and authenticator",
          "route": "/whm/security/sign-in",
          "template": "settings",
          "primaryAction": "Review & apply",
          "roles": [
            "root"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xwhm.sign-in"
        }
      ]
    },
    {
      "id": "backups",
      "name": "Backups & transfers",
      "icon": "ArchiveRestore",
      "pages": [
        {
          "id": "backups",
          "name": "Server backups",
          "route": "/whm/backups",
          "template": "settings",
          "primaryAction": "Review & apply",
          "roles": [
            "root"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xwhm.backups"
        },
        {
          "id": "backup-destinations",
          "name": "Backup destinations",
          "route": "/whm/backups/destinations",
          "template": "list",
          "primaryAction": "Add destination",
          "roles": [
            "root"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xwhm.backup-destinations"
        },
        {
          "id": "restore-accounts",
          "name": "Restore accounts",
          "route": "/whm/backups/restore",
          "template": "wizard",
          "primaryAction": "Restore account",
          "roles": [
            "root"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xwhm.restore-accounts"
        },
        {
          "id": "restore-files",
          "name": "Restore files",
          "route": "/whm/backups/files",
          "template": "wizard",
          "primaryAction": "Restore files",
          "roles": [
            "root"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xwhm.restore-files"
        },
        {
          "id": "recovery",
          "name": "Recovery",
          "route": "/whm/backups/recovery",
          "template": "settings",
          "primaryAction": "Show recovery sheet",
          "roles": [
            "root"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xwhm.recovery"
        },
        {
          "id": "transfer-tool",
          "name": "Transfer tool",
          "route": "/whm/transfers",
          "template": "wizard",
          "primaryAction": "Start transfer",
          "roles": [
            "root"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xwhm.transfer-tool"
        },
        {
          "id": "move-server",
          "name": "Move a server",
          "route": "/whm/move-server",
          "template": "wizard",
          "primaryAction": "Move accounts",
          "roles": [
            "root"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xwhm.move-server"
        },
        {
          "id": "convert-addon",
          "name": "Convert addon domain",
          "route": "/whm/transfers/convert-addon",
          "template": "wizard",
          "primaryAction": "Convert domain",
          "roles": [
            "root"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xwhm.convert-addon"
        },
        {
          "id": "server-migration",
          "name": "Server migration",
          "route": "/whm/transfers/server",
          "template": "wizard",
          "primaryAction": "Start migration",
          "roles": [
            "root"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xwhm.server-migration"
        },
        {
          "id": "standby",
          "name": "Standby server",
          "route": "/whm/transfers/standby",
          "template": "list",
          "primaryAction": "Switch over",
          "roles": [
            "root"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xwhm.standby"
        }
      ]
    },
    {
      "id": "monitoring",
      "name": "Monitoring",
      "icon": "Activity",
      "pages": [
        {
          "id": "server-health",
          "name": "Server health",
          "route": "/whm/monitoring/health",
          "template": "dashboard",
          "primaryAction": "Check again",
          "roles": [
            "root"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xwhm.server-health"
        },
        {
          "id": "alerts",
          "name": "Alerts",
          "route": "/whm/monitoring/alerts",
          "template": "list",
          "primaryAction": "Evaluate now",
          "roles": [
            "root",
            "reseller"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xwhm.alerts"
        },
        {
          "id": "repair-center",
          "name": "Repair center",
          "route": "/whm/monitoring/repair",
          "template": "custom",
          "primaryAction": "Scan now",
          "roles": [
            "root"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xwhm.repair-center"
        },
        {
          "id": "performance-history",
          "name": "Performance history",
          "route": "/whm/monitoring/performance",
          "template": "dashboard",
          "primaryAction": null,
          "roles": [
            "root"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xwhm.performance-history"
        },
        {
          "id": "traffic-monitor",
          "name": "Traffic monitor",
          "route": "/whm/monitoring/traffic",
          "template": "dashboard",
          "primaryAction": null,
          "roles": [
            "root"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xwhm.traffic-monitor"
        },
        {
          "id": "io-monitor",
          "name": "IO monitor",
          "route": "/whm/monitoring/io",
          "template": "dashboard",
          "primaryAction": null,
          "roles": [
            "root"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xwhm.io-monitor"
        },
        {
          "id": "resource-limits",
          "name": "Resource limits",
          "route": "/whm/monitoring/limits",
          "template": "list",
          "primaryAction": null,
          "roles": [
            "root"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xwhm.resource-limits"
        },
        {
          "id": "processes",
          "name": "Processes",
          "route": "/whm/monitoring/processes",
          "template": "list",
          "primaryAction": null,
          "roles": [
            "root"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xwhm.processes"
        },
        {
          "id": "disk-usage",
          "name": "Disk usage",
          "route": "/whm/monitoring/disk",
          "template": "dashboard",
          "primaryAction": null,
          "roles": [
            "root"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xwhm.disk-usage"
        },
        {
          "id": "logs",
          "name": "Logs",
          "route": "/whm/monitoring/logs",
          "template": "log",
          "primaryAction": null,
          "roles": [
            "root"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xwhm.logs"
        },
        {
          "id": "server-information",
          "name": "Server information",
          "route": "/whm/monitoring/server-info",
          "template": "dashboard",
          "primaryAction": "Run benchmark",
          "roles": [
            "root"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xwhm.server-information"
        },
        {
          "id": "performance-benchmark",
          "name": "Benchmark",
          "route": "/whm/monitoring/benchmark",
          "template": "dashboard",
          "primaryAction": "Run benchmark",
          "roles": [
            "root"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xwhm.performance-benchmark"
        }
      ]
    },
    {
      "id": "server",
      "name": "Server",
      "icon": "Server",
      "pages": [
        {
          "id": "terminal",
          "name": "Terminal",
          "route": "/whm/server/terminal",
          "template": "custom",
          "primaryAction": null,
          "roles": [
            "root"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xwhm.terminal"
        },
        {
          "id": "file-sharing",
          "name": "File sharing links",
          "route": "/whm/server/file-sharing",
          "template": "list",
          "primaryAction": null,
          "roles": [
            "root"
          ],
          "disposition": "host-gated",
          "summaryKey": "nav.pages.xwhm.file-sharing"
        },
        {
          "id": "setup",
          "name": "Set up this server",
          "route": "/whm/server/setup",
          "template": "settings",
          "primaryAction": "Review & apply",
          "roles": [
            "root"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xwhm.setup"
        },
        {
          "id": "networking",
          "name": "Networking",
          "route": "/whm/server/networking",
          "template": "settings",
          "primaryAction": "Review & apply",
          "roles": [
            "root"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xwhm.networking"
        },
        {
          "id": "ip-addresses",
          "name": "IP addresses",
          "route": "/whm/server/ips",
          "template": "list",
          "primaryAction": "Add IP address",
          "roles": [
            "root"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xwhm.ip-addresses"
        },
        {
          "id": "trusted-proxies",
          "name": "Trusted proxies",
          "route": "/whm/server/trusted-proxies",
          "template": "list",
          "primaryAction": "Add proxy",
          "roles": [
            "root"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xwhm.trusted-proxies"
        },
        {
          "id": "scheduled-tasks",
          "name": "Scheduled tasks",
          "route": "/whm/server/cron",
          "template": "list",
          "primaryAction": "Add task",
          "roles": [
            "root"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xwhm.scheduled-tasks"
        },
        {
          "id": "server-nodes",
          "name": "Server nodes",
          "route": "/whm/server/nodes",
          "template": "list",
          "primaryAction": "Link server",
          "roles": [
            "root"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xwhm.server-nodes"
        },
        {
          "id": "server-role",
          "name": "Server role",
          "route": "/whm/server/role",
          "template": "wizard",
          "primaryAction": "Review & apply",
          "roles": [
            "root"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xwhm.server-role"
        },
        {
          "id": "server-assistant",
          "name": "Server assistant",
          "route": "/whm/server/assistant",
          "template": "settings",
          "primaryAction": null,
          "roles": [
            "root"
          ],
          "disposition": "host-gated",
          "summaryKey": "nav.pages.xwhm.server-assistant"
        },
        {
          "id": "server-tuning",
          "name": "Server tuning",
          "route": "/whm/server/tuning",
          "template": "wizard",
          "primaryAction": "Review & apply",
          "roles": [
            "root"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xwhm.server-tuning"
        },
        {
          "id": "upgrade",
          "name": "Upgrade",
          "route": "/whm/server/upgrade",
          "template": "custom",
          "primaryAction": "Upgrade panel",
          "roles": [
            "root"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xwhm.upgrade"
        }
      ]
    },
    {
      "id": "panel",
      "name": "Panel & integrations",
      "icon": "SlidersHorizontal",
      "pages": [
        {
          "id": "panel-settings",
          "name": "Panel settings",
          "route": "/whm/panel/settings",
          "template": "settings",
          "primaryAction": "Review & apply",
          "roles": [
            "root"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xwhm.panel-settings"
        },
        {
          "id": "panel-data",
          "name": "Panel data & recovery",
          "route": "/whm/panel/data",
          "template": "custom",
          "primaryAction": "Back up now",
          "roles": [
            "root"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xwhm.panel-data"
        },
        {
          "id": "branding",
          "name": "Branding & themes",
          "route": "/whm/panel/branding",
          "template": "settings",
          "primaryAction": "Save",
          "roles": [
            "root"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xwhm.branding"
        },
        {
          "id": "languages",
          "name": "Languages",
          "route": "/whm/panel/languages",
          "template": "list",
          "primaryAction": "Add locale",
          "roles": [
            "root"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xwhm.languages"
        },
        {
          "id": "notifications",
          "name": "Notifications",
          "route": "/whm/panel/notifications",
          "template": "matrix",
          "primaryAction": "Save",
          "roles": [
            "root"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xwhm.notifications"
        },
        {
          "id": "integrations",
          "name": "Integrations",
          "route": "/whm/panel/integrations",
          "template": "list",
          "primaryAction": "Connect service",
          "roles": [
            "root"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xwhm.integrations"
        },
        {
          "id": "whmcs",
          "name": "Billing systems",
          "route": "/whm/panel/whmcs",
          "template": "settings",
          "primaryAction": "Connect a billing system",
          "roles": [
            "root"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xwhm.whmcs"
        },
        {
          "id": "api-tokens",
          "name": "API & integrations",
          "route": "/whm/panel/api-tokens",
          "template": "list",
          "primaryAction": "Create API token",
          "roles": [
            "root",
            "reseller"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xwhm.api-tokens"
        },
        {
          "id": "developer-tools",
          "name": "Developer tools",
          "route": "/whm/panel/developer",
          "template": "custom",
          "primaryAction": null,
          "roles": [
            "root"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xwhm.developer-tools"
        },
        {
          "id": "my-preferences",
          "name": "My preferences",
          "route": "/whm/preferences",
          "template": "settings",
          "primaryAction": "Save",
          "roles": [
            "root",
            "reseller"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xwhm.my-preferences"
        }
      ]
    }
  ]
} as const
