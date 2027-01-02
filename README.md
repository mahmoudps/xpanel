<div align="center">

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="assets/xpanel-hero-dark.png">
  <source media="(prefers-color-scheme: light)" srcset="assets/xpanel-hero-light.png">
  <img alt="xPanel — open-source web hosting control panel. Technology by Atyaf. xpanel.atyaf.co" src="assets/xpanel-hero-light.png" width="100%">
</picture>

### Three portals. One Linux server. Open source.

The account panel, the server and reseller panel, and webmail — built in Rust, free under AGPL-3.0.

[![License: AGPL-3.0-only](https://img.shields.io/badge/license-AGPL--3.0--only-0A6A5F?style=flat)](LICENSE)
[![CI](https://github.com/mahmoudps/xpanel/actions/workflows/ci.yml/badge.svg)](https://github.com/mahmoudps/xpanel/actions/workflows/ci.yml)
[![Latest release](https://img.shields.io/github/v/release/mahmoudps/xpanel?style=flat&color=0A1830&label=release)](https://github.com/mahmoudps/xpanel/releases)
![Backend: Rust](https://img.shields.io/badge/backend-Rust-0A1830?style=flat&logo=rust&logoColor=white)
![Interface: React and TypeScript](https://img.shields.io/badge/interface-React%20%2B%20TypeScript-1A51C2?style=flat&logo=react&logoColor=white)
![Status: released](https://img.shields.io/badge/status-released-0A6A5F?style=flat)
[![Website: xpanel.atyaf.co](https://img.shields.io/badge/website-xpanel.atyaf.co-1A51C2?style=flat)](https://xpanel.atyaf.co)
[![Technology by Atyaf](https://img.shields.io/badge/technology%20by-Atyaf-0A6A5F?style=flat)](https://atyaf.co)

**[Live demo](https://demo.xpanel.atyaf.co/?lang=en)** · [Features](#features) · [Migration](#migration-and-transfer) · [vs cPanel](#xpanel-and-cpanel--whm-a-factual-comparison) · [Architecture](#architecture) · [Quick Start](#installation) · [Commercial License](COMMERCIAL-LICENSE.md) · [العربية](README.ar.md)

</div>

**xPanel** is an open-source web hosting control panel for Linux servers. It brings the account panel, the server and reseller panel, and webmail together on one server, in the same class of software as cPanel and WHM. The control plane is written in Rust and compiled to native binaries; the interface is a static React and TypeScript application served by nginx.

xPanel is developed by **[Mahmoud Matar](https://www.linkedin.com/in/mahmoudps)**, founder of **[Atyaf for Technology](https://atyaf.co)**, in the [`mahmoudps/xpanel`](https://github.com/mahmoudps/xpanel) repository. Project website: [xpanel.atyaf.co](https://xpanel.atyaf.co).

> [!NOTE]
> **Released.** xPanel is published as signed releases on the [releases page](https://github.com/mahmoudps/xpanel/releases). It runs in production and is tested end to end in labs that reproduce real servers: installation, updates, migration and recovery. See [Project status](#project-status).

## The three portals

| Portal | Who uses it | HTTPS port |
|---|---|---|
| **xPanel** | Hosting account owners and their team members | `2083` |
| **xWHM** | The server administrator (root) and resellers | `2087` |
| **xMail** | Mailbox users: webmail, calendars and contacts | `2096` |

Each portal is served on its own HTTPS origin and host name. Sessions are bound to the portal they belong to, and moving between portals happens only through single-use, audited sign-in handoffs.

<!-- Screenshots: add real captures from a running server (light/dark, English/Arabic) in assets/screenshots/ when available. Do not use mockups. -->

## Why xPanel

- **Per-account isolation.** Each account gets its own user and group ID, a private home directory, its own identity in Apache (`mpm-itk`), its own PHP-FPM pools, a systemd cgroup v2 slice with the plan's limits, and kernel disk quotas where the file system supports them.
- **Configuration files are the source of truth.** Desired hosting state is stored in plain files, and its index in SQLite can be rebuilt from them. SQLite itself keeps the sign-ins, tokens, jobs and the audit log.
- **Privilege separation.** The web API runs unprivileged. A separate root agent carries out host changes through validated requests over a protected local socket.
- **Checked changes.** The agent writes configuration as a generation, tests it with each service's own configuration check before reloading, and restores the previous generation if verification fails.
- **Signed releases with rollback.** Releases are signed with Ed25519. Upgrades install side by side, save the panel's database, switch over, and go back automatically if a step fails.
- **Native binaries on the server.** Production servers run compiled Rust binaries and static interface files. Node.js is needed only to build the interface, not to run the panel.
- **English and Arabic.** Both languages, full right-to-left layout for Arabic, and light and dark modes across all three portals.

## Features

### At a glance

| | |
|---|---|
| 🧩 **Three portals, one server**<br>xPanel `2083`, xWHM `2087` and xMail `2096`, each on its own HTTPS origin | 🔒 **Isolation by design**<br>Per-account users, PHP-FPM pools, cgroup v2 limits and disk quotas |
| 🚚 **Migration built in**<br>cPanel, DirectAdmin, Plesk, HestiaCP, CyberPanel, aaPanel, Virtualmin, CloudPanel and servers without a panel, with a plan you can review before an account is imported | 🦀 **Rust control plane**<br>Compiled binaries and a static React interface; no Node.js on production servers |
| ✍️ **Signed releases**<br>Ed25519-signed archives, side-by-side upgrades and automatic rollback | 🌍 **English and Arabic**<br>Full right-to-left layout, light and dark modes, installable color themes |

### Migration and transfer

| Capability | How it works |
|---|---|
| **Import from cPanel** | Upload a cPanel full backup (`cpmove-<user>.tar.gz` or `backup-<date>_<user>.tar.gz`), pull accounts from a cPanel server over pinned SSH, where xPanel runs `pkgacct` on the source, or import one cPanel account with that account's own sign-in, without root or reseller access. |
| **What a cPanel import brings over** | The home directory, databases, mailboxes with their mail, DNS zones, SSL certificates, FTP accounts, cron jobs (they arrive paused) and mail rules such as forwarders, filters and vacation messages. Where the stored password hash is one this server can check (including bcrypt hashes), the account, mailbox, FTP and database-user passwords keep working; otherwise a new password is required and the report says so. A DKIM key of 2048 bits or more moves too, so outgoing mail keeps signing under the selector its DNS zone already publishes. PostgreSQL databases do not move from other panels. |
| **Review before an import** | Every account can be inspected and shown as a plan before it is imported. In **Move a server** this is the choice when **Import at once** is off; `xwhmapi import server` imports the accounts as they arrive. The review lists every service of the account (websites, PHP, databases, mail, DNS, FTP, scheduled tasks, certificates, limits) with what the source holds and what moves, plus conflicts, PHP versions and what is left to do by hand. After an import over SSH, the front page of each site is opened here and at the source, and the report names a different status, address or title. A site that was not reached in time is marked as unverified, and an uploaded backup has no source to compare with. |
| **Applications of a site** | A Node.js, Python or Ruby application that ran at the source is added under **Applications** with its folder, startup file and variables, its packages are installed as the account, and it starts here, so the site answers after the move. What cannot run this way (Java, Go, .NET, ASGI servers) is named with the reason. |
| **Sync changes before cut-over** | For accounts fetched over SSH, **Sync changes** copies home files changed since the last copy and takes fresh database dumps, so the final switch can happen later. |
| **Plans and server settings from cPanel** | Import a cPanel server's packages as plans, and review its WHM settings (nameservers, contact email, default DNS TTL, default PHP version, SQL auto-tuning, feature lists) item by item before taking the ones you choose. |
| **Other panels** | Import accounts from DirectAdmin, Plesk, HestiaCP and CyberPanel, from an uploaded backup or over SSH, and from aaPanel, Virtualmin 8 and CloudPanel 2 over SSH, through the same review. Each reader takes folders, PHP versions, rules and redirects from the source panel's own records and the configuration its services run with, not from an expected layout. xPanel can also import sites, databases, scheduled tasks and certificates from a Linux server that runs no panel; its mailboxes, FTP logins and DNS zones are not moved. Nothing is installed on the source server. |
| **Move a whole server** | In xWHM, **Transfers > Move a server** reads a source over SSH, lists every account with its domains, and moves the chosen accounts, up to 500, one or two at a time; the panel holds the queue, so the page can be closed. The same move runs from `xwhmapi import server`. A searchable log of every moved account, with its steps, times, result and what needs work by hand, can be downloaded. |
| **Server-to-server transfer between xPanel servers** | Link two xPanel servers, grant a time-limited migration permission on the source, then move one account, several, or the whole server (up to 5,000 accounts per session). Conflicts are resolved in a review, a pre-flight checks free space, PHP and xPanel versions, and each moved account is verified afterwards: files, databases, mailboxes, DNS zones and the site's response. Applications and some settings stay behind, and the review names them; DKIM keys do not move. |
| **Live transfer with a short cut-over** | Between linked xPanel servers, an account is copied first while the source keeps serving. The source is then frozen briefly, the changed files and fresh database dumps are sent, and the cut-over points the account's DNS records, sites and mail at the destination. If the cut-over fails, the source is asked to revert. |

> [!IMPORTANT]
> **In-place conversion.** `xpanel-install.sh --migrate-in-place` turns a server running another panel into an xPanel server on the same machine: files, databases and mail stay on their disk, and one command brings the old panel back until you remove it. It is open for HestiaCP, CyberPanel, DirectAdmin, CloudPanel and aaPanel on [the systems it passed on in the lab](docs/CONVERT.md#1-what-is-open); for aaPanel [the guide says what a server may run](docs/CONVERT.md#5-aapanel). For cPanel & WHM and Plesk it only plans a conversion: `--dry-run` shows what would happen and changes nothing. Move such accounts by installing xPanel on another server and transferring them from xWHM → Transfers.

<details>
<summary><b>Migration matrix: sources, methods and what moves</b></summary>

| Source | Methods | Notes |
|---|---|---|
| cPanel | Uploaded full backup (`cpmove-<user>.tar.gz`, `backup-<date>_<user>.tar.gz`); pinned SSH with `pkgacct`; the account's own sign-in | Home directory, databases, mailboxes and mail, DNS zones, SSL certificates, FTP accounts, cron jobs (paused), mail rules, PHP versions per domain; **Sync changes** before cut-over for SSH |
| cPanel server settings | Pinned SSH, reviewed item by item | Packages as plans; nameservers, contact email, default DNS TTL, default PHP version, SQL auto-tuning, feature lists |
| DirectAdmin, Plesk, HestiaCP | Uploaded account backup, or SSH stream from disk | Same review; content delta and fresh dumps for **Sync changes** |
| CyberPanel | Uploaded website backup, or SSH stream from disk | CyberPanel's own backup leaves much of a site behind, so SSH always streams |
| aaPanel | SSH stream | aaPanel's own site backup holds only the files |
| Virtualmin 8, CloudPanel 2 | SSH stream | Tried on Debian 12; CloudPanel has no mail and no DNS to move |
| Linux server without a panel | SSH stream | Sites, databases, cron and certificates, with the settings of its web servers and PHP; no mailboxes, FTP logins or DNS zones |
| Another xPanel server | Linked servers with a time-limited migration permission | One account, several, or up to 5,000 accounts per session; verified after the move |
| Another xPanel server (live) | Linked servers | First copy, freeze, final sync, cut-over, source asked to revert on failure |
| Server running aaPanel 7.65 or 8, in place | `xpanel-install.sh --migrate-in-place` | Ubuntu 22.04, Ubuntu 24.04, Debian 12 and Rocky Linux 9, with Apache or nginx, aaPanel's MariaDB, PHP sites, FTP logins and its mail plugin; [the plan refuses every other shape](docs/CONVERT.md#5-aapanel) before it changes anything |
| Server running HestiaCP, CyberPanel, DirectAdmin or CloudPanel, in place | `xpanel-install.sh --migrate-in-place` | On [the systems it passed on](docs/CONVERT.md#1-what-is-open); a plan only on others |
| Server running cPanel or Plesk, in place | `xpanel-install.sh --migrate-in-place --dry-run` | A plan only |

</details>

### Everything else, by area

| Area | What xPanel provides |
|---|---|
| **Accounts, plans and resellers** | Account creation, suspension and termination; account trash; plans with feature lists and resource limits; resellers with their own permissions; skeleton directories and account templates; demo mode; converting an addon domain into its own account; moving an account's home to another disk; the IP migration wizard; bulk account actions; account health checks |
| **Web hosting** | nginx at the edge in front of Apache `mpm-itk`, or OpenLiteSpeed as an alternative backend engine once its package source is added; per-account PHP-FPM and PHP version selection; copies of a site with its databases, for staging or as a site of its own, with refresh and push to live; WordPress management with one-click sign-in, page cache purge and object cache; web apps deployed from Git or an archive with the command line; applications from a signed index: accounts install those of their sites (WordPress, Joomla, Drupal and others), the administrator those of containers (Gitea, Ghost and others); Site Publisher templates; redirects, domain forwarding and reverse-proxy rules and projects; with Apache, `.htaccess` editing, web directives and directory privacy with leech protection; response compression; nginx cache control per account; Cloudflare cache purge for linked zones; AWStats statistics, and Webalizer where the system packages it |
| **Domains, DNS and TLS** | PowerDNS with BIND-format zones; zone editor, with BIND zone file import and export in xWHM; DNSSEC; DNS cluster between xPanel servers; zone transfers to secondary nameservers; dynamic DNS (dyndns2); DNS provider accounts (Cloudflare); AutoSSL with Let's Encrypt; per-account SSL store for keys, signing requests and certificates |
| **Email** | Postfix and Dovecot; DKIM signing with OpenDKIM; SPF, DKIM, DMARC, MX and reverse-DNS checks on the mail quality page; forwarders, autoresponders, Sieve filters and mailing lists; address importer from CSV; settings for rspamd (with greylisting) or SpamAssassin once one of them is installed, with a spam quarantine for account owners; BoxTrapper; outbound sending limits with held-mail release; a nightly look at block lists, and a weekly one at the end of the domain registrations; mail queue, delivery reports and route tracing; read receipts in xMail; xMail webmail with calendars and contacts; these and tasks sync between devices over CalDAV and CardDAV; optional mailbox two-factor sign-in for xMail |
| **Files** | File manager confined to the account; trash; backup and restore wizard; image tools; Web Disk (WebDAV); FTP with Pure-FTPd, anonymous FTP and live FTP sessions; Git repositories with `.cpanel.yml` deployments; website backups of one site and its databases; browser terminal; jailed login shell |
| **Databases** | MariaDB and PostgreSQL databases and users; single sign-on to phpMyAdmin once the administrator adds it; size limits for MariaDB databases; database insights; MariaDB check, repair and character-set tools; remote access hosts; MongoDB databases, users and backups; Redis or Valkey key browser and backups; MariaDB tuning and upgrades; limits on what one database user may take, and, once the slow query log is on, the queries that take longest and where an index seems to be missing; snapshots of one database that an account can take, schedule, restore and delete, with a snapshot taken before the panel loads a dump into MariaDB |
| **Security** | nftables firewall with confirm-or-revert changes; ban lists; SSH auto-ban; per-source traffic limits; SSH login alarm and a sign-in policy that refuses lock-out; per-account IP blocker; ModSecurity WAF with vendor rule sets, where the system packages the module for nginx (not Ubuntu 22.04 or Enterprise Linux 8 and 10); access-log security analysis; optional TOTP two-factor sign-in; security questions for sign-in from new addresses; OpenID Connect sign-in; scoped API tokens with call limits and idempotency keys; panel access allowlists and entrance controls; account scans with quarantine once ClamAV is installed; a site cleaner that finds harmful code and brings back the original of WordPress and of plugins from its directory; compiler access control; fork-bomb protection; works with SELinux enforcing on Enterprise Linux |
| **Backups** | Each scheduled run writes a complete archive with gzip, zstd or no compression. Encrypted restic repositories on a separate disk, S3, Azure, Google Cloud, REST, SFTP or rsync receive only new data blocks. FTP over TLS receives the entire encrypted archive. Keep the recovery key for either format. Restore files, databases, websites or accounts through the panel or `xuapi`. One command restores a lost server on an empty one and reports differences. A standby server can take over accounts and DNS from a linked server. |
| **Operations and monitoring** | Server health report; alerts by email, SMS, Telegram, Slack, Discord or signed webhook; performance history and daily process log; the slowest pages of a site in Metrics; alerts that name an application or container that stopped and can start it; traffic monitor; service manager and service watchdog, which starts a service again if you allow it, with PHP-FPM guardian; logs and log cleanup; a repair center for databases, packages, files, DNS, disk space, websites and mail, with undo for some of its repairs; configuration drift detection; configuration as code; configuration cluster that pushes portable settings to linked servers; scheduled tasks with triggers and inbound webhooks; lifecycle hooks; OS updates; Linux tools (time zone, swap, hosts, RAM disks); NFS file sharing; frp tunnels; rootless containers and compose stacks; application runtimes for Python and Node.js accounts |
| **Automation** | HTTP API for each portal with OpenAPI documents; `xuapi` and `xwhmapi` command line; TypeScript and Python SDKs; MCP server over stdio and HTTP; API shell in the panel; billing modules for WHMCS, FOSSBilling, Blesta and WiseCP; optional server assistant that connects to Anthropic Claude, OpenAI, DeepSeek or Google Gemini with the operator's own key |
| **Interface and branding** | English and Arabic with right-to-left layout; uploaded translations for the messages of the server; light and dark modes; tools-grid home page with search; command palette; installable color themes; custom logo and favicon; bilingual notification templates, among them an optional weekly report to each customer; announcements |

## xPanel and cPanel / WHM: a factual comparison

Each row states facts that can be checked: xPanel facts against this repository, and cPanel & WHM facts against cPanel's public pricing page, its imprint and its Wikipedia entry (checked December 2026). It is not a benchmark.

| | xPanel | cPanel & WHM |
|---|---|---|
| **License and price** | Free and open source under AGPL-3.0-only, with no account limit set by a license; a commercial license is available from Atyaf | Proprietary commercial license, sold in tiers by number of accounts (Solo: 1 account; Admin: up to 5; Pro: up to 30; Premier: up to 100, then a fee per additional account) |
| **Source code** | Public on GitHub; hosting configuration is kept in plain state files that can be read and rebuilt | Proprietary |
| **Implementation** | Compiled Rust binaries with bundled SQLite and a static React interface; Node.js is not needed on production servers | Written in Perl, PHP, C/C++ and JavaScript |
| **Migration sources** | cPanel by uploaded backup, over SSH, or with the account's own sign-in, including cPanel packages as plans and reviewed WHM server settings; DirectAdmin, Plesk, HestiaCP, CyberPanel, aaPanel, Virtualmin and CloudPanel; Linux servers without a panel; transfers between linked xPanel servers; an in-place converter for HestiaCP, CyberPanel, DirectAdmin, CloudPanel and aaPanel servers on the systems it passed on, and plan-only for cPanel and Plesk servers | Built-in Transfer Tool and self-guided migration tools |
| **Passwords and DKIM on import** | Carries over account, mailbox, FTP and database-user password hashes that this server can check, including bcrypt and yescrypt, and a DKIM key of 2048 bits or more (not from CyberPanel) | Migrates accounts with its built-in Transfer Tool |
| **Live transfer** | Between linked xPanel servers: first copy while the source keeps serving, short freeze, final sync, cut-over, and the source is asked to revert if the cut-over fails | Built-in Transfer Tool for moving accounts between servers |
| **Portals and ports** | xPanel `2083`, xWHM `2087`, xMail `2096` | cPanel `2083`, WHM `2087`, Webmail `2096` |
| **Languages** | English and Arabic, with full right-to-left layout | Languages and right-to-left support as documented by cPanel |
| **Automation and AI** | HTTP API, `xuapi` / `xwhmapi`, OpenAPI documents, TypeScript and Python SDKs, MCP server, optional server assistant | UAPI, WHM API 1, command-line tools; AI Assistant and MCP from v138 |
| **Included security features** | nftables firewall, SSH auto-ban, ModSecurity WAF with vendor rule sets (on systems that package it for nginx), scans with ClamAV once it is installed, TOTP two-factor sign-in, OpenID Connect sign-in | Part of its core product; its pricing page also lists separately priced add-ons and extensions, starting at US$3.18 to US$47.70 a month |
| **Maturity and ecosystem** | First released in December 2026; signed releases, running in production and tested end to end in labs that reproduce real servers | First released in 1996; commercially available, with paid add-ons and extensions |

The table lists features; it does not rank them.

<sub>cPanel® and WHM® are registered trademarks of WebPros International L.L.C. This comparison is for informational purposes only. xPanel is not affiliated with, endorsed by or sponsored by WebPros.</sub>

## Why is xPanel free?

xPanel is **free and open-source software** under the [GNU Affero General Public License v3.0](LICENSE) (AGPL-3.0-only). You can run it, study it, modify it and share it under that license. If you modify xPanel and let users interact with your modified version over a network, the AGPL requires you to offer those users its source code.

Some organizations need terms other than the AGPL, for example to remove the xPanel attribution or to keep their modifications private. For them, a **commercial license from Atyaf for Technology** is available, covering white-label use, proprietary modifications and commercial support. This dual-license model keeps xPanel open source while allowing commercial use under separate terms. See [COMMERCIAL-LICENSE.md](COMMERCIAL-LICENSE.md).

## Architecture

```mermaid
flowchart LR
  browser[Browser: xPanel / xWHM / xMail]
  ingress[nginx TLS 2083 / 2087 / 2096 + static interface]
  api[xpanel-api: unprivileged Rust daemon]
  state[(State files)]
  db[(SQLite)]
  agent[xpanel-agent: root Rust agent]
  host[Host services]
  browser --> ingress
  ingress --> api
  api --> state
  api --> db
  api <-->|protected local socket| agent
  agent --> host
```

- **Rust workspace:** 18 crates covering the API, the root agent, lifecycle and upgrades, state, the database, OS profiles, ACME certificates, command-line clients, the MCP server and confined helpers.
- **Storage:** plain state files for hosting configuration, and bundled SQLite for identities, sessions, two-factor secrets, API tokens, jobs and the audit log.
- **Supported systems:** Ubuntu 22.04, 24.04 and 26.04 LTS; Debian 12 and 13; AlmaLinux and Rocky Linux 8, 9 and 10; CentOS Stream 9 and 10.
- **Details:** [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md).

<details>
<summary><b>The 18 Rust crates</b></summary>

| Crate | Role |
|---|---|
| `xpanel-api` | HTTP, WebSocket and command-line socket API server for xPanel, xWHM and xMail |
| `xpanel-agent` | Privileged root agent on a local socket with kernel peer checks; reconciler, backups, metrics, terminal sessions |
| `xpanel-core` | Domain types, validation, authorization, feature catalog and bilingual text |
| `xpanel-state` | Atomic desired-state store in plain files, with locking and generation snapshots |
| `xpanel-db` | SQLite operational database, migrations, and a SHA-256 hash-chained audit log |
| `xpanel-os` | Linux distribution detection and configuration renderers for host services |
| `xpanel-lifecycle` | Installs, upgrades, release verification, kernel quotas and management TLS |
| `xpanel-cli` | Command-line clients `xuapi` and `xwhmapi` |
| `xpanel-contract` | The API contract: every function an API token may call |
| `xpanel-mcp` | MCP server whose tools follow the API contract and the caller's access |
| `xpanel-assistant` | Optional xWHM server assistant for Anthropic Claude, OpenAI, DeepSeek or Google Gemini |
| `xpanel-account-files` | Confined helper for account file operations |
| `xpanel-terminal-pty` | Pseudo-terminal helper for the browser terminal |
| `xpanel-host-programs` | Small host programs (BoxTrapper, list gate, host tasks, BIND guard, mail submission) |
| `xpanel-peer-identity` | Local-socket ownership and peer verification |
| `xpanel-setup` | The setup page a new server serves while xPanel is installed on it |
| `xpanel-apache-https` | Apache module that passes on HTTPS as nginx received it and enforces the file rights of the site's account |
| `xpanel-acme` | ACME client for site and panel certificates (Let's Encrypt) |

</details>

## Security model

- Three separate HTTPS origins, one per portal, with sessions bound to their portal.
- A Content Security Policy on every page of the three portals, with no inline scripts.
- Argon2id hashing of panel passwords (mailboxes use SHA-512 crypt), optional TOTP with single-use recovery codes, and hashed, scoped API tokens.
- Kernel peer-credential checks on the root agent's socket.
- Signed release archives, verified before extraction.
- Per-account isolation, as described above.

Report vulnerabilities privately as described in [SECURITY.md](SECURITY.md).

## Automation: API, SDKs and MCP

- **HTTP API** for each portal, described by OpenAPI documents in [`packages/sdk/openapi/`](packages/sdk/openapi/).
- **Command line:** `xuapi` for account operations and `xwhmapi` for server operations, with the same authorization rules as the web interface.
- **SDKs:** TypeScript ([`packages/sdk`](packages/sdk/)) and Python ([`packages/sdk-python`](packages/sdk-python/)). Both live in this repository and are not yet published to npm or PyPI.
- **MCP server** ([`xpanel-mcp`](docs/API-PLATFORM.md)), so AI assistants can work with the panel through scoped tokens, or over stdio as the local user who starts it.
- **Optional server assistant** in xWHM, which uses an AI provider configured by the operator.

## Installation
<a id="quick-start"></a>

On a fresh, dedicated server, as root:

```bash
curl --proto '=https' --tlsv1.2 -fsSL https://github.com/mahmoudps/xpanel/releases/latest/download/xpanel-install.sh | sudo bash
```

The command downloads the latest release, checks it against the release signing key, and prints the address of the setup page. There you check the server, set its name and certificate, choose services and PHP, review, and start and watch the installation. The [install command generator](https://xpanel.atyaf.co/install/) builds the same command with options, such as `--dry-run` to see the planned changes first, or `--with-mail`, `--with-dns`, `--with-ftp`, `--with-mariadb` and `--with-modsecurity`.

| Item | Requirement |
|---|---|
| Operating system | Ubuntu 22.04, 24.04 or 26.04 LTS; Debian 12 or 13; AlmaLinux or Rocky Linux 8, 9 or 10; CentOS Stream 9 or 10 |
| Host | A fresh, dedicated server with root access, systemd and a public address on the server itself. AlmaLinux 8 and Rocky Linux 8 need cgroup v2 switched on first, with one command and a restart |
| Size | 1 GB of memory for the panel, 2 GB with mail and databases, and 5 GB of free disk; the websites need their own on top |
| Storage | `/home` on ext4, or on XFS mounted with `uquota` |
| DNS | One name for the panel, such as `panel.example.com` |
| Ports | `2083`, `2087`, `2096`, `80` and `443`, and `2085` during the setup |

The full guide is [docs/INSTALL.md](docs/INSTALL.md). Upgrades and rollback are described in [docs/OPERATIONS.md](docs/OPERATIONS.md).

## Project status

xPanel is **released**. It runs in production, and each part below was tested end to end in labs that reproduce real servers.

- **Installation and updates** ran on all 13 supported systems, on Enterprise Linux with SELinux enforcing.
- **Migration** ran from cPanel, Plesk, DirectAdmin, HestiaCP, CyberPanel, aaPanel, Virtualmin, CloudPanel and a server without a panel, with ten or more sites of different kinds on each source. Afterwards each site was compared with its source: pages, files, database rows, mail, and DNS where the source held it.
- **In-place conversion** ran forward, back to the old panel, and through the clean-up, on [the systems listed here](docs/CONVERT.md#1-what-is-open).
- **Automated tests**, more than 4,000 at the unit, HTTP and browser levels, pass before a release is signed.

[docs/STATUS.md](docs/STATUS.md) says what was tried on which system, what was not, and what comes next.

### Before you move a server

xPanel is open source: study it, and write a migration plan that fits your own server. Take full backups and keep them outside that server before you move anything. Start with one small site, compare it with its source, then move the rest and adopt the release.

## Technology by Atyaf

xPanel is developed by **[Mahmoud Matar](https://www.linkedin.com/in/mahmoudps)**, founder of **[Atyaf for Technology](https://atyaf.co)** (أطياف للتكنولوجيا).

- Project website: [xpanel.atyaf.co](https://xpanel.atyaf.co)
- Public demo, without signing in: [demo.xpanel.atyaf.co](https://demo.xpanel.atyaf.co/?lang=en)
- Atyaf for Technology: [atyaf.co](https://atyaf.co)
- LinkedIn: [Mahmoud Matar](https://www.linkedin.com/in/mahmoudps) · [Atyaf](https://www.linkedin.com/company/atyaf)

## Contributing

Contributions are welcome. Please read [CONTRIBUTING.md](CONTRIBUTING.md) first. Contributors agree once to the [Contributor License Agreement](CLA.md), and everyone follows the [Code of Conduct](CODE_OF_CONDUCT.md).

## License

xPanel is licensed under the [GNU Affero General Public License v3.0 only](LICENSE) (AGPL-3.0-only). A [commercial license](COMMERCIAL-LICENSE.md) is available from Atyaf for Technology.

| File | What it contains |
|---|---|
| [LICENSE](LICENSE) | The AGPL-3.0 license text |
| [NOTICE](NOTICE) | Copyright, the "xPanel · Technology by Atyaf" attribution notice, and pointers to the other license files |
| [COMMERCIAL-LICENSE.md](COMMERCIAL-LICENSE.md) | Dual licensing: the free AGPL community edition and the commercial license |
| [TRADEMARKS.md](TRADEMARKS.md) | The xPanel name and logo: what is allowed, and what needs permission |
| [THIRD-PARTY-NOTICES.md](THIRD-PARTY-NOTICES.md) | Licenses and notices of third-party components, including MPL-2.0 source availability |
| [CLA.md](CLA.md) | The Contributor License Agreement |
| [README.ar.md](README.ar.md) | This README in Arabic |

### Trademarks

The AGPL covers the code, not the name. A modified version may be published under a name and a logo of its own; using the name xPanel or its logo for it needs written permission. See [TRADEMARKS.md](TRADEMARKS.md).

cPanel® and WHM® are registered trademarks of WebPros International L.L.C. DirectAdmin, Plesk, HestiaCP, CyberPanel and other product names are trademarks of their respective owners. xPanel is an independent project and is not affiliated with, endorsed by or sponsored by any of them; these names are used only to describe compatibility and migration paths.

---

<div align="center">

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="assets/xpanel-mark-dark.svg">
  <source media="(prefers-color-scheme: light)" srcset="assets/xpanel-mark.svg">
  <img alt="xPanel" src="assets/xpanel-mark.svg" width="48" height="48">
</picture>

**xPanel · Technology by Atyaf**

Developed by Mahmoud Matar, founder of Atyaf for Technology.

[xpanel.atyaf.co](https://xpanel.atyaf.co) · [atyaf.co](https://atyaf.co) · [Mahmoud Matar on LinkedIn](https://www.linkedin.com/in/mahmoudps) · [Atyaf on LinkedIn](https://www.linkedin.com/company/atyaf) · [العربية](README.ar.md)

</div>
