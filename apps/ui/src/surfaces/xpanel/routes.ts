import type { SurfaceRouteManifest } from '../../lib/types.ts'

export const xpanelManifest: SurfaceRouteManifest = {
  "surface": "xpanel",
  "sections": [
    {
      "id": "general",
      "name": "General",
      "icon": "LayoutDashboard",
      "pages": [
        {
          "id": "home",
          "name": "Home",
          "route": "/home",
          "template": "dashboard",
          "primaryAction": "Add domain",
          "roles": [
            "owner"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xpanel.home"
        },
        {
          "id": "resources",
          "name": "Resources & quotas",
          "route": "/resources",
          "template": "dashboard",
          "primaryAction": null,
          "roles": [
            "owner"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xpanel.resources"
        },
        {
          "id": "site-health",
          "name": "Site health",
          "route": "/health",
          "template": "dashboard",
          "primaryAction": "Check again",
          "roles": [
            "owner"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xpanel.site-health"
        },
        {
          "id": "alerts",
          "name": "Alerts",
          "route": "/alerts",
          "template": "list",
          "primaryAction": "Add channel",
          "roles": [
            "owner"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xpanel.alerts"
        },
        {
          "id": "server-information",
          "name": "Server information",
          "route": "/server-information",
          "template": "custom",
          "primaryAction": null,
          "roles": [
            "owner"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xpanel.server-information"
        }
      ]
    },
    {
      "id": "email",
      "name": "Email",
      "icon": "Mail",
      "pages": [
        {
          "id": "email-accounts",
          "name": "Email accounts",
          "route": "/email/accounts",
          "template": "list",
          "primaryAction": "Create mailbox",
          "roles": [
            "owner"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xpanel.email-accounts"
        },
        {
          "id": "forwarders",
          "name": "Forwarders",
          "route": "/email/forwarders",
          "template": "list",
          "primaryAction": "Add forwarder",
          "roles": [
            "owner"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xpanel.forwarders"
        },
        {
          "id": "mailing-lists",
          "name": "Mailing lists",
          "route": "/email/mailing-lists",
          "template": "list",
          "primaryAction": "Create list",
          "roles": [
            "owner"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xpanel.mailing-lists"
        },
        {
          "id": "email-filters",
          "name": "Email filters",
          "route": "/email/filters",
          "template": "list",
          "primaryAction": "Create filter",
          "roles": [
            "owner"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xpanel.email-filters"
        },
        {
          "id": "deliverability",
          "name": "Deliverability",
          "route": "/email/deliverability",
          "template": "matrix",
          "primaryAction": "Check again",
          "roles": [
            "owner"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xpanel.deliverability"
        },
        {
          "id": "spam-filters",
          "name": "Spam filters",
          "route": "/email/spam-filters",
          "template": "settings",
          "primaryAction": "Review & apply",
          "roles": [
            "owner"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xpanel.spam-filters"
        },
        {
          "id": "spam-quarantine",
          "name": "Spam quarantine",
          "route": "/email/spam-quarantine",
          "template": "list",
          "primaryAction": "Release selected",
          "roles": [
            "owner"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xpanel.spam-quarantine"
        },
        {
          "id": "email-archive",
          "name": "Email archive",
          "route": "/email/archive",
          "template": "settings",
          "primaryAction": "Review & apply",
          "roles": [
            "owner"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xpanel.email-archive"
        },
        {
          "id": "encryption",
          "name": "Email encryption",
          "route": "/email/encryption",
          "template": "list",
          "primaryAction": "Generate key",
          "roles": [
            "owner"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xpanel.encryption"
        },
        {
          "id": "calendars-contacts",
          "name": "Calendars and contacts",
          "route": "/email/calendars-contacts",
          "template": "list",
          "primaryAction": "Create calendar",
          "roles": [
            "owner"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xpanel.calendars-contacts"
        }
      ]
    },
    {
      "id": "files",
      "name": "Files",
      "icon": "FolderOpen",
      "pages": [
        {
          "id": "file-manager",
          "name": "File manager",
          "route": "/files/manager",
          "template": "custom",
          "primaryAction": "Upload",
          "roles": [
            "owner"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xpanel.file-manager"
        },
        {
          "id": "trash",
          "name": "Trash",
          "route": "/files/trash",
          "template": "list",
          "primaryAction": "Restore selected",
          "roles": [
            "owner"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xpanel.trash"
        },
        {
          "id": "directory-privacy",
          "name": "Directory privacy",
          "route": "/files/directory-privacy",
          "template": "list",
          "primaryAction": "Protect a directory",
          "roles": [
            "owner"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xpanel.directory-privacy"
        },
        {
          "id": "web-disk",
          "name": "Web Disk",
          "route": "/files/web-disk",
          "template": "list",
          "primaryAction": "Create Web Disk account",
          "roles": [
            "owner"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xpanel.web-disk"
        },
        {
          "id": "ftp",
          "name": "FTP accounts",
          "route": "/files/ftp",
          "template": "list",
          "primaryAction": "Create FTP account",
          "roles": [
            "owner"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xpanel.ftp"
        },
        {
          "id": "backup",
          "name": "Backup wizard",
          "route": "/files/backup",
          "template": "wizard",
          "primaryAction": "Back up now",
          "roles": [
            "owner"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xpanel.backup"
        },
        {
          "id": "git",
          "name": "Git & deployments",
          "route": "/files/git",
          "template": "list",
          "primaryAction": "Create repository",
          "roles": [
            "owner"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xpanel.git"
        }
      ]
    },
    {
      "id": "databases",
      "name": "Databases",
      "icon": "Database",
      "pages": [
        {
          "id": "phpmyadmin",
          "name": "phpMyAdmin",
          "route": "/databases/phpmyadmin",
          "template": "custom",
          "primaryAction": "Open phpMyAdmin",
          "roles": [
            "owner"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xpanel.phpmyadmin"
        },
        {
          "id": "mariadb",
          "name": "MariaDB databases",
          "route": "/databases/mariadb",
          "template": "list",
          "primaryAction": "Create database",
          "roles": [
            "owner"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xpanel.mariadb"
        },
        {
          "id": "database-insights",
          "name": "Database insights",
          "route": "/databases/insights",
          "template": "dashboard",
          "primaryAction": "Run analysis",
          "roles": [
            "owner"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xpanel.database-insights"
        },
        {
          "id": "remote-database-access",
          "name": "Remote database access",
          "route": "/databases/remote-access",
          "template": "list",
          "primaryAction": "Add host",
          "roles": [
            "owner"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xpanel.remote-database-access"
        },
        {
          "id": "postgresql",
          "name": "PostgreSQL databases",
          "route": "/databases/postgresql",
          "template": "list",
          "primaryAction": "Create database",
          "roles": [
            "owner"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xpanel.postgresql"
        },
        {
          "id": "phppgadmin",
          "name": "phpPgAdmin",
          "route": "/databases/phppgadmin",
          "template": "custom",
          "primaryAction": "Open phpPgAdmin",
          "roles": [
            "owner"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xpanel.phppgadmin"
        }
      ]
    },
    {
      "id": "domains",
      "name": "Domains",
      "icon": "Globe",
      "pages": [
        {
          "id": "domains",
          "name": "Domains",
          "route": "/domains",
          "template": "list",
          "primaryAction": "Add domain",
          "roles": [
            "owner"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xpanel.domains"
        },
        {
          "id": "site-settings",
          "name": "Site settings",
          "route": "/domains/site-settings",
          "template": "settings",
          "primaryAction": "Review & apply",
          "roles": [
            "owner"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xpanel.site-settings"
        },
        {
          "id": "staging",
          "name": "Staging sites",
          "route": "/domains/staging",
          "template": "list",
          "primaryAction": "Create staging site",
          "roles": [
            "owner"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xpanel.staging"
        },
        {
          "id": "redirects",
          "name": "Redirects",
          "route": "/domains/redirects",
          "template": "list",
          "primaryAction": "Add redirect",
          "roles": [
            "owner"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xpanel.redirects"
        },
        {
          "id": "reverse-proxy",
          "name": "Reverse proxy",
          "route": "/domains/reverse-proxy",
          "template": "list",
          "primaryAction": "Add proxy",
          "roles": [
            "owner"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xpanel.reverse-proxy"
        },
        {
          "id": "zone-editor",
          "name": "Zone editor",
          "route": "/domains/zone-editor",
          "template": "editor",
          "primaryAction": "Add record",
          "roles": [
            "owner"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xpanel.zone-editor"
        },
        {
          "id": "dynamic-dns",
          "name": "Dynamic DNS",
          "route": "/domains/dynamic-dns",
          "template": "list",
          "primaryAction": "Create hostname",
          "roles": [
            "owner"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xpanel.dynamic-dns"
        },
        {
          "id": "cloudflare",
          "name": "Cloudflare",
          "route": "/domains/cloudflare",
          "template": "settings",
          "primaryAction": "Connect Cloudflare",
          "roles": [
            "owner"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xpanel.cloudflare"
        },
        {
          "id": "site-publisher",
          "name": "Site publisher",
          "route": "/domains/site-publisher",
          "template": "wizard",
          "primaryAction": "Publish site",
          "roles": [
            "owner"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xpanel.site-publisher"
        }
      ]
    },
    {
      "id": "metrics",
      "name": "Metrics",
      "icon": "BarChart3",
      "pages": [
        {
          "id": "traffic",
          "name": "Traffic & bandwidth",
          "route": "/metrics/traffic",
          "template": "dashboard",
          "primaryAction": null,
          "roles": [
            "owner"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xpanel.traffic"
        },
        {
          "id": "logs",
          "name": "Site logs",
          "route": "/metrics/logs",
          "template": "log",
          "primaryAction": null,
          "roles": [
            "owner"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xpanel.logs"
        },
        {
          "id": "web-statistics",
          "name": "Web statistics",
          "route": "/metrics/web-stats",
          "template": "dashboard",
          "primaryAction": null,
          "roles": [
            "owner"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xpanel.web-statistics"
        }
      ]
    },
    {
      "id": "security",
      "name": "Security",
      "icon": "ShieldCheck",
      "pages": [
        {
          "id": "ssl",
          "name": "SSL/TLS",
          "route": "/security/ssl",
          "template": "list",
          "primaryAction": "Add certificate",
          "roles": [
            "owner"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xpanel.ssl"
        },
        {
          "id": "issue-certificate",
          "name": "Certificate wizard",
          "route": "/security/ssl/issue",
          "template": "custom",
          "primaryAction": "Issue certificate",
          "roles": [
            "owner"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xpanel.issue-certificate"
        },
        {
          "id": "certificate-files",
          "name": "Certificate files",
          "route": "/security/ssl/files",
          "template": "list",
          "primaryAction": null,
          "roles": [
            "owner"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xpanel.certificate-files"
        },
        {
          "id": "account-security",
          "name": "Account security",
          "route": "/security/account",
          "template": "settings",
          "primaryAction": "Set up two-factor",
          "roles": [
            "owner",
            "team"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xpanel.account-security"
        },
        {
          "id": "waf",
          "name": "Web application firewall",
          "route": "/security/waf",
          "template": "settings",
          "primaryAction": "Review & apply",
          "roles": [
            "owner"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xpanel.waf"
        },
        {
          "id": "ip-blocker",
          "name": "IP blocker",
          "route": "/security/ip-blocker",
          "template": "list",
          "primaryAction": "Block an address",
          "roles": [
            "owner"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xpanel.ip-blocker"
        },
        {
          "id": "hotlink-protection",
          "name": "Hotlink protection",
          "route": "/security/hotlink",
          "template": "settings",
          "primaryAction": "Review & apply",
          "roles": [
            "owner"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xpanel.hotlink-protection"
        },
        {
          "id": "ssh-access",
          "name": "SSH access",
          "route": "/security/ssh",
          "template": "list",
          "primaryAction": "Add key",
          "roles": [
            "owner"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xpanel.ssh-access"
        },
        {
          "id": "virus-scanner",
          "name": "Virus scanner",
          "route": "/security/virus-scanner",
          "template": "custom",
          "primaryAction": "Start scan",
          "roles": [
            "owner"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xpanel.virus-scanner"
        }
      ]
    },
    {
      "id": "software",
      "name": "Software",
      "icon": "Code",
      "pages": [
        {
          "id": "php",
          "name": "PHP",
          "route": "/software/php",
          "template": "list",
          "primaryAction": "Review & apply",
          "roles": [
            "owner"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xpanel.php"
        },
        {
          "id": "app-installer",
          "name": "App catalog",
          "route": "/software/installer",
          "template": "list",
          "primaryAction": "Install app",
          "roles": [
            "owner"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xpanel.app-installer"
        },
        {
          "id": "applications",
          "name": "Applications",
          "route": "/software/apps",
          "template": "list",
          "primaryAction": "Create application",
          "roles": [
            "owner"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xpanel.applications"
        },
        {
          "id": "containers",
          "name": "Containers",
          "route": "/software/containers",
          "template": "list",
          "primaryAction": "Run container",
          "roles": [
            "owner"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xpanel.containers"
        },
        {
          "id": "cache",
          "name": "Redis & Memcached",
          "route": "/software/cache",
          "template": "settings",
          "primaryAction": "Enable",
          "roles": [
            "owner"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xpanel.cache"
        },
        {
          "id": "htaccess",
          "name": ".htaccess editor",
          "route": "/software/htaccess",
          "template": "editor",
          "primaryAction": "Review & apply",
          "roles": [
            "owner"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xpanel.htaccess"
        },
        {
          "id": "optimize-website",
          "name": "Optimize website",
          "route": "/software/optimize",
          "template": "settings",
          "primaryAction": "Review & apply",
          "roles": [
            "owner"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xpanel.optimize-website"
        },
        {
          "id": "packages",
          "name": "Packages & modules",
          "route": "/software/packages",
          "template": "list",
          "primaryAction": "Install package",
          "roles": [
            "owner"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xpanel.packages"
        }
      ]
    },
    {
      "id": "advanced",
      "name": "Advanced",
      "icon": "Wrench",
      "pages": [
        {
          "id": "terminal",
          "name": "Terminal",
          "route": "/advanced/terminal",
          "template": "custom",
          "primaryAction": null,
          "roles": [
            "owner"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xpanel.terminal"
        },
        {
          "id": "cron",
          "name": "Cron jobs",
          "route": "/advanced/cron",
          "template": "list",
          "primaryAction": "Add cron job",
          "roles": [
            "owner"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xpanel.cron"
        },
        {
          "id": "network-tools",
          "name": "Network tools",
          "route": "/advanced/network-tools",
          "template": "custom",
          "primaryAction": "Run lookup",
          "roles": [
            "owner"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xpanel.network-tools"
        },
        {
          "id": "indexes",
          "name": "Directory indexes",
          "route": "/advanced/indexes",
          "template": "settings",
          "primaryAction": "Review & apply",
          "roles": [
            "owner"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xpanel.indexes"
        },
        {
          "id": "error-pages",
          "name": "Error pages",
          "route": "/advanced/error-pages",
          "template": "editor",
          "primaryAction": "Review & apply",
          "roles": [
            "owner"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xpanel.error-pages"
        },
        {
          "id": "apache-handlers",
          "name": "Apache handlers",
          "route": "/advanced/handlers",
          "template": "list",
          "primaryAction": "Add handler",
          "roles": [
            "owner"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xpanel.apache-handlers"
        },
        {
          "id": "mime-types",
          "name": "MIME types",
          "route": "/advanced/mime-types",
          "template": "list",
          "primaryAction": "Add MIME type",
          "roles": [
            "owner"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xpanel.mime-types"
        },
        {
          "id": "api-shell",
          "name": "API explorer",
          "route": "/advanced/api-shell",
          "template": "custom",
          "primaryAction": "Run call",
          "roles": [
            "owner"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xpanel.api-shell"
        }
      ]
    },
    {
      "id": "preferences",
      "name": "Preferences",
      "icon": "UserCog",
      "pages": [
        {
          "id": "account-preferences",
          "name": "Preferences",
          "route": "/preferences",
          "template": "settings",
          "primaryAction": "Save",
          "roles": [
            "owner"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xpanel.account-preferences"
        },
        {
          "id": "language",
          "name": "Language",
          "route": "/preferences/language",
          "template": "settings",
          "primaryAction": "Save",
          "roles": [
            "owner"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xpanel.language"
        },
        {
          "id": "user-manager",
          "name": "Service users",
          "route": "/preferences/users",
          "template": "list",
          "primaryAction": "Add user",
          "roles": [
            "owner"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xpanel.user-manager"
        },
        {
          "id": "manage-team",
          "name": "Account team",
          "route": "/preferences/team",
          "template": "list",
          "primaryAction": "Add team user",
          "roles": [
            "owner"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xpanel.manage-team"
        }
      ]
    }
  ],
  "aliases": [
    {
      "route": "/software/store",
      "parentRoute": "/software/installer"
    },
    {
      "route": "/software/store/app",
      "parentRoute": "/software/installer"
    },
    {
      "route": "/software/store/install",
      "parentRoute": "/software/installer"
    },
    {
      "route": "/software/store/progress",
      "parentRoute": "/software/installer"
    },
    {
      "route": "/software/store/installed",
      "parentRoute": "/software/installer"
    },
    {
      "route": "/software/store/updates",
      "parentRoute": "/software/installer"
    },
    {
      "route": "/software/store/error",
      "parentRoute": "/software/installer"
    }
  ]
} as const
