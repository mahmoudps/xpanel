# xPanel

xPanel is an open-source web hosting control panel for Linux servers, in the class of cPanel and WHM, built as a compiled Pure-Rust control plane with a prebuilt static React/TypeScript SPA (`apps/ui/dist/`). It ships as three separate products on one server:

| Product | For | Public HTTPS port |
|---|---|---|
| **xPanel** | Account owners and their team members | `2083` |
| **xWHM** | The server administrator (root) and resellers | `2087` |
| **xMail** | Mailbox users: webmail, calendars and contacts | `2096` |

> **Project status: prelaunch.** Production readiness is not claimed. The `0.1.69` five-profile qualification baseline in `rust/crates/xpanel-core/src/catalog_manifest.json` covers `516/537` in-scope single-server tools (`21` multi-server and external-provider tools remain `researched`), and Stage runs the Pure-Rust release, upgraded with `xpanel-ctl upgrade`. See [Project status](#project-status).

## Contents

- [Why xPanel](#why-xpanel)
- [Capabilities by area](#capabilities-by-area)
- [Architecture](#architecture)
- [Security model](#security-model)
- [Requirements](#requirements)
- [Installation](#installation)
- [Upgrade and rollback](#upgrade-and-rollback)
- [Development and testing](#development-and-testing)
- [Project status](#project-status)
- [Contributing, security and license](#contributing-security-and-license)

## Why xPanel

- **Real per-account isolation.** Each account gets its own UID and GID, a private home, an Apache `mpm-itk` identity, its own PHP-FPM pools, a systemd cgroup v2 slice with plan limits, and kernel disk quotas.
- **Configuration files are the source of truth.** Desired hosting state lives in plain entity files, as on cPanel. The SQLite index is derived and can be rebuilt; identity and security records are authoritative and live beside it in the SQLite control database.
- **Privilege separation.** The web API runs unprivileged. One root agent performs host changes through explicit, validated contracts over a protected local socket.
- **Safe changes.** The agent compiles desired state into a configuration generation, validates it with each service's own config test before any reload, and restores the previous generation when verification fails.
- **Signed releases and a native lifecycle.** Releases are authenticated archives with an Ed25519 publisher signature. Upgrades install side by side, snapshot state, migrate, switch atomically and rewind automatically when the health gate fails.
- **Zero runtime interpreter on production servers.** Production hosts run compiled Rust binaries (`rust/bin/*`) with bundled SQLite (`rusqlite`) and static `apps/ui/dist/` assets served directly by nginx—zero Node.js or TypeScript runtime on target servers. The lifecycle coordinator (`xpanel-lifecycle`) is socket-activated on `xpanel-lifecycle.socket` (`0 MB` idle RSS after `15s` idle grace). The control plane targets a 1 vCPU / 1 GB server.
- **Truthful by design.** An unavailable capability refuses with a stable machine code and shows its real state. The catalog opens a tool only on native evidence.
- **English and Arabic.** Full right-to-left support, JSON locale catalogs (`apps/ui/src/lib/locales/{en,ar}.json`), Light and Dark themes across all three portals, `<bdi dir="ltr">` technical isolation, and ASCII `0-9` digits throughout.

## Capabilities by area

The catalog (`rust/crates/xpanel-core/src/catalog_manifest.json`) declares `601` tools: `537` in-scope tools across `203` canonical pages (`68` in xPanel, `116` in xWHM, and `19` in xMail) plus `18` registered route aliases (`221` total routes), and `64` out-of-scope entries. `516` single-server tools carry the `0.1.69` five-profile qualification baseline, while `21` multi-server or external-provider tools remain `researched`; see [Project status](#project-status).

| Area | Implemented in source |
|---|---|
| Accounts, plans and resellers | Account creation, suspension and target-bound termination; plans with feature lists and resource limits; reseller ACLs; account team members; bulk account actions; one-time sign-in handoffs from xWHM to xPanel and from xPanel to xMail |
| Web hosting | nginx edge in front of Apache `mpm-itk`; per-account PHP-FPM and PHP version management; redirects, domain forwarding and reverse-proxy rules; `.htaccess` editing; directory privacy and hotlink protection; optional ModSecurity; AWStats, Webalizer and access-log analytics; application catalog and installer |
| Domains, DNS and TLS | PowerDNS with BIND-backend zone files; zone editor with candidate validation; DNSSEC; DNS cluster sync; dynamic DNS; ACME certificates for sites; Let's Encrypt certificates for the three management origins |
| Email | Postfix and Dovecot with maildir, IMAP, POP3, LMTP and Sieve; OpenDKIM; forwarders, autoresponders and filters; mailing lists; BoxTrapper and spam controls; xMail webmail; CalDAV and CardDAV through Radicale |
| Files | File manager confined by a native helper; Web Disk (WebDAV); FTP with Pure-FTPd; Git repositories; file share links; browser terminal through a native PTY helper; jailed login shell |
| Databases | MariaDB and PostgreSQL databases and users; phpMyAdmin and phpPgAdmin single sign-on; remote access rules |
| Security | nftables firewall with ban lists and flood limits; SSH policy that refuses lock-out; optional TOTP two-factor sign-in; scoped API tokens; panel access allowlists and entrance controls; ClamAV account scans; SELinux enforcing on Enterprise Linux |
| Backups and transfers | Scheduled backups with a control-state snapshot per run; gzip or zstd with read-back verification; local disk, S3-compatible and SFTP destinations; granular restore; account transfers between servers; cPanel backup import |
| Operations | Server health and resource observations; service manager; logs; rootless container tools; `xuapi` and `xwhmapi` command-line APIs with the same authorization as the web |

## Architecture

```mermaid
flowchart LR
  browser[Browser: xPanel / xWHM / xMail]
  ingress[nginx TLS ingress 2083 / 2087 / 2096 + static apps/ui/dist]
  api[xpanel-api: unprivileged Rust HTTP/WS/CLI daemon]
  state[(Desired state files)]
  db[(SQLite control database)]
  agent[xpanel-agent: root Rust reconciler]
  lifecycle[xpanel-lifecycle: socket-activated coordinator]
  host[Host services and confined Rust helpers]
  browser --> ingress
  ingress -->|static SPA + auth_request| api
  ingress -->|/api/ and WebSocket| api
  api --> state
  api --> db
  api <-->|protected AF_UNIX socket + SO_PEERCRED| agent
  agent --> state
  agent --> db
  agent <-->|upgrade.sock| lifecycle
  agent --> host
```

The workspace consists of 15 Rust crates under `rust/crates/` and the prebuilt SPA under `apps/ui/`:

- **API daemon** (`xpanel-api`): unprivileged Rust process (`rust/bin/xpanel-api`) with three immutable HTTP/WS listeners on loopback ports `12083`, `12087`, and `12096` behind nginx, plus `SO_PEERCRED` CLI sockets under `/run/xpanel-api/{xuapi,xwhmapi}.sock`. It enforces authentication and authorization and never runs host commands.
- **Privileged agent** (`xpanel-agent`): root Rust daemon (`rust/bin/xpanel-agent` on `/run/xpanel/agent.sock`). It revalidates every request, reconciles desired state into host configuration, runs allowlisted commands as argv arrays, and dispatches confined Rust host helpers.
- **Lifecycle & control CLI** (`xpanel-lifecycle`, `xpanel-ctl`): socket-activated root lifecycle coordinator (`rust/bin/xpanel-lifecycle`, `LISTEN_FDS=2` on `/run/xpanel-lifecycle/{upgrade,operator}.sock`, `0 MB` idle RSS) and operator CLI (`rust/bin/xpanel-ctl`) for installation, release verification, management TLS, kernel quotas, DB migrations, retention pruning, upgrades and release rollback.
- **Native CLI & confined helpers** (`xpanel-cli`, `xpanel-host-programs`, `xpanel-account-files`, `xpanel-terminal-pty`, `xpanel-peer-identity`): `xuapi`/`xwhmapi` socket clients, `xpanel-boxtrapper`/`xpanel-list-gate`/`xpanel-host-task`, confined tenant file and PTY helpers, and Linux `SO_PEERCRED` identity verification.
- **Core, OS, state & SQLite** (`xpanel-core`, `xpanel-os`, `xpanel-state`, `xpanel-db`): domain rules, catalog manifest, OS profiles and service config renderers, atomic desired-state files (`/var/lib/xpanel/state`) with `flock(2)` writer fencing and generation snapshots, and bundled SQLite (`/var/lib/xpanel/control.db`) for identity, sessions, MFA, API tokens, jobs, audit, and derived indexes.
- **Programmatic access** uses the [role-bound contract, SDK and MCP tools](docs/API-PLATFORM.md) from `xpanel-contract` and `xpanel-mcp`. The [optional server assistant](docs/decisions/ai-server-assistant.md) uses `xpanel-assistant` and the same API.
- **Static frontend** (`apps/ui/`): React + TypeScript + Tailwind CSS v4 SPA compiled at build time into `apps/ui/dist/` and served directly by nginx behind `auth_request /_xpanel_gate`.

See [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) for the full design and [docs/STANDARDS.md](docs/STANDARDS.md) for the engineering rules.

## Security model

- **Three separate origins.** Each product has its own HTTPS origin on its own host name. Sessions and CSRF values are bound to their audience, mutations require the exact `Origin`, and the only crossings are single-use, audited handoffs.
- **Content Security Policy on every document:** `script-src 'self'`, `object-src 'none'`, `base-uri 'none'`, `frame-ancestors 'none'`, with no inline scripts.
- **Tenant isolation:** per-account UID, `mpm-itk`, PHP-FPM, cgroup slice and quota; `/home` at `0711`; tenant identities never join the service groups.
- **Credentials:** Argon2id password hashes, optional TOTP with single-use recovery codes, hashed scoped API tokens, and session revocation on credential changes.
- **Privileged boundary:** kernel peer-credential checks on the agent socket, a protected service credential, config tests before every reload, and native file and terminal helpers that the agent runs only while they match their root-owned digests.
- **Signed releases:** the installer and upgrader verify the archive inventory and the Ed25519 publisher signature before any file is extracted.
- **Native lifecycle with rollback:** writers are drained under an admission lock, state is snapshotted, and a failed health gate rewinds the release link, state files, index and units.

Report vulnerabilities privately as described in [SECURITY.md](SECURITY.md).

## Requirements

| Item | Requirement |
|---|---|
| Operating system | Ubuntu 22.04, 24.04 or 26.04 LTS, Debian 12 or 13, AlmaLinux or Rocky Linux 8, 9 or 10, CentOS Stream 9 or 10 ([details](docs/INSTALL.md#requirements)) |
| Host | A fresh, dedicated server with root access, systemd and the cgroup v2 `cpu`, `memory`, `io` and `pids` controllers |
| Size | The control plane targets 1 vCPU and 1 GB of memory; hosted services and accounts need more |
| Account storage | `/home` on ext4 (the installer enables journaled quota) or XFS mounted with `uquota` |
| Runtime (production host) | None — compiled Rust binaries + static `apps/ui/dist/` only (no Node.js/TypeScript on target hosts) |
| Build-time toolchain | Rust `1.100.1` (`rust-toolchain.toml`) + Node `>=26.12.1 <27` / pnpm `12.15.0` to build `apps/ui/` and run QA gates |
| DNS | Three names on the management address: `<name>`, `whm.<name>` and `mail.<name>` |
| Ports | `2083`, `2087`, `2096`, `80` and `443` reachable; `80` serves the ACME HTTP-01 challenge |

## Installation

Run as root on a fresh server dedicated to xPanel, after its DNS names point at it:

```sh
curl --proto '=https' --tlsv1.2 -fsSL https://github.com/mahmoudps/xpanel/releases/latest/download/xpanel-install.sh | sudo bash
```

The terminal then shows an address and a one-time code. Open the address in your browser: the **setup page** measures the server, fills every field with a value that suits it, lets you review the choices and try the install without changes, and shows the install as it happens. It works in English and Arabic, on a phone too.

To install in the terminal instead, give the command options (`| sudo bash -s -- OPTIONS`). `--dry-run` alone shows the plan. An install needs `--management-hostname=NAME`, the name the panel answers on. Add the management certificate options so it opens in the browser at once, and options such as `--with-mail`, `--with-dns --dns-address=IP`, `--with-ftp`, `--with-mariadb` and `--php=8.3`; the **[install command generator](https://mahmoudps.github.io/xpanel/install/)** builds the command from your choices (`node scripts/install-command.mjs print [options]` does the same from a checkout). `--migrate-in-place` converts a server that runs another panel, or none, in place.

`xpanel-install.sh` downloads one release, checks its SHA-256 and the publisher's Ed25519 signature against the keys pinned in the script, and only then runs that release's `scripts/install.sh`. The [releases page](https://github.com/mahmoudps/xpanel/releases) lists what is published.

[docs/INSTALL.md](docs/INSTALL.md) is the complete guide: host requirements, DNS, firewall ports, the management TLS step, the download-verify-run form, and the same installation by hand from release files you hold. A server that already runs cPanel, Plesk, HestiaCP or CyberPanel can also be converted with `scripts/convert-server.sh`: [docs/CONVERT.md](docs/CONVERT.md).

## Upgrade and rollback

Upgrades run side by side under the socket-activated root lifecycle coordinator (`xpanel-lifecycle.socket` / `xpanel-lifecycle.service`, `0 MB` idle RSS):

1. **Stage** the signed release: authenticate the archive and prepare `/opt/xpanel/releases/<version>` (`rust/bin/*` + `apps/ui/dist/`).
2. **Verify / Plan** with `xpanel-ctl update --check` or `xpanel-ctl upgrade` (`--plan` by default).
3. **Apply** the upgrade from xWHM (**Server > Upgrade**) or via `xpanel-ctl upgrade --apply --yes` / `xpanel-lifecycle` operator socket.

The upgrade snapshots state, applies expand-only SQLite migrations, switches the `current` link and passes a health gate. A failure after the switch rewinds the release link, state files, index and units to the snapshot (`xpanel-ctl recover` handles interrupted operations, and `xpanel-ctl rollback-release --release VER` rolls back to an installed release). After a successful upgrade, `xpanel-ctl releases prune` removes unneeded releases (`--dry-run` previews retention). `xpanel-ctl status` and `xpanel-ctl doctor` report lifecycle health. Configuration generations roll back separately through the API/agent generation controls.

See [docs/OPERATIONS.md](docs/OPERATIONS.md) for the exact commands, recovery, backups and TLS.

## Development and testing

Build and test the Rust workspace with the toolchain in [rust-toolchain.toml](rust-toolchain.toml), and build/verify `apps/ui/` with Node `>=26.12.1 <27` ([.node-version](.node-version)) and pnpm `12.15.0` ([package.json](package.json)):

```sh
cargo test --workspace
pnpm --filter @xpanel/ui typecheck
pnpm --filter @xpanel/ui test
pnpm --filter @xpanel/ui build
pnpm --filter @xpanel/ui check:bundle
node scripts/design-qa-gates.mjs --static
node scripts/i18n-catalog.mjs check
node --test scripts/*.test.mjs
node scripts/test-browser.mjs
node tests/ui/playwright-spa-smoke.mjs --rust
```

- [docs/DEVELOPMENT.md](docs/DEVELOPMENT.md): local runtime, watch mode and development MFA policy.
- [docs/TESTING.md](docs/TESTING.md): test layers, the fast, full and release lanes, browser and native Linux suites.
- [docs/decisions/](docs/decisions/): architecture decision records.

## Project status

xPanel is **prelaunch**. Production readiness is not claimed.

- **Activation gate.** A tool goes live only with native evidence on all five profiles: unit, HTTP, browser, Linux host and external observation. `rust/crates/xpanel-core/src/catalog_manifest.json` carries the `0.1.69` qualification baseline (**516** single-server tools across `ubuntu-22.04`, `ubuntu-24.04`, `almalinux-9`, `rocky-9`, and `centos-stream-9`), while **21** multi-server and external-provider tools remain `researched` and gated controls stay disabled without matching host admission.
- **Stage is not production.** Stage runs each release through `xpanel-ctl upgrade`; prelaunch host/production readiness remain gated on release-specific deployment, recovery, and pilot acceptance.
- **What tests prove.** Unit, loopback HTTP, and Playwright browser smoke/acceptance suites use disposable fixtures where marked; they do not by themselves prove live hosting, mail delivery, recovery, or capacity on a target host.

See [docs/STATUS.md](docs/STATUS.md), [docs/CAPABILITY-BOUNDARIES.md](docs/CAPABILITY-BOUNDARIES.md) and [docs/decisions/qualification.md](docs/decisions/qualification.md).

## Contributing, security and license

- **Contributing:** see [CONTRIBUTING.md](CONTRIBUTING.md). Contributors sign the [Contributor License Agreement](CLA.md) once, and everyone follows the [Code of Conduct](CODE_OF_CONDUCT.md).
- **Security:** report vulnerabilities privately through [SECURITY.md](SECURITY.md). Do not open public issues for security problems.
- **License:** [GNU Affero General Public License v3.0 only](LICENSE) (AGPL-3.0-only). Commercial licensing is available from the maintainer.

### Trademarks

cPanel® and WHM® are registered trademarks of cPanel, L.L.C. aaPanel, CloudLinux, WHMCS, Cloudflare and other product names are trademarks of their respective owners. xPanel is an independent project and is not affiliated with, endorsed by or sponsored by any of them; these names are used only to describe compatibility and migration paths.
