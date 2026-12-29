# Project status

Status: **prelaunch; NO-GO for production**. No accepted completion percentage is asserted. Passing tests, available renderers and capability definitions measure different things and must not be added together as product completion. The latest public release is `0.1.280` (2026-12-30); the staging server runs it and takes each new release through `xpanel-ctl upgrade`.

## Implemented architecture

- **Pure-Rust workspace (`Cargo.toml`):** 17 crates under `rust/crates/` (`xpanel-core`, `xpanel-os`, `xpanel-state`, `xpanel-db`, `xpanel-peer-identity`, `xpanel-account-files`, `xpanel-terminal-pty`, `xpanel-host-programs`, `xpanel-api`, `xpanel-agent`, `xpanel-cli`, `xpanel-contract`, `xpanel-mcp`, `xpanel-assistant`, `xpanel-lifecycle`, `xpanel-setup`, `xpanel-apache-https`), built with Rust `1.100.1` (Edition `2024`). Production hosts run compiled Rust binaries with **zero** Node.js or TypeScript runtime.
- **Static SPA frontend (`apps/ui/`):** React + TypeScript + Tailwind CSS v4 SPA compiled at build time into `apps/ui/dist/` and served directly by nginx behind `auth_request /_xpanel_gate`, following [DESIGN-SYSTEM.md](DESIGN-SYSTEM.md).
- **Socket-activated lifecycle coordinator (`xpanel-lifecycle`):** Listens on `xpanel-lifecycle.socket` (`LISTEN_FDS=2` for `/run/xpanel-lifecycle/{upgrade,operator}.sock`), validates `SO_PEERCRED` (`uid == 0, gid == 0`) and Ed25519-signed IPC, and exits cleanly (`0`) after `15s` idle grace (`0 MB` idle RSS).
- **Storage & authority:** File-based desired hosting state (`xpanel-state` under `/var/lib/xpanel/state`, cross-process `flock(2)` locks, fencing tokens, generation snapshots) paired with bundled SQLite (`xpanel-db` / `rusqlite` at `/var/lib/xpanel/control.db`) for principals, Argon2id password hashes, sessions, optional TOTP MFA, scoped API tokens, jobs, hash-chained audit logs, and derived indexes.
- **Three immutable application profiles in `xpanel-api`:** Public HTTPS ports `2083` (`xPanel`), `2087` (`xWHM`), and `2096` (`xMail`) mapped via nginx to private loopback listeners `127.0.0.1:12083`, `127.0.0.1:12087`, and `127.0.0.1:12096`, plus `SO_PEERCRED` CLI sockets `/run/xpanel-api/{xuapi,xwhmapi}.sock` for `xuapi`/`xwhmapi`.
- **Privileged host boundary (`xpanel-agent`):** Root daemon on `/run/xpanel/agent.sock` enforcing `SO_PEERCRED`, service credentials, config validation before reload, generation rollback, and confined Rust helpers (`xpanel-account-files`, `xpanel-terminal-pty`, `xpanel-boxtrapper`, `xpanel-list-gate`, `xpanel-host-task`).

These foundations do not imply that every hosting workflow is qualified for production. The catalog manifest (`rust/crates/xpanel-core/src/catalog_manifest.json`) lists all **538** in-scope tools as `researched`: a tool becomes `verified` only through acceptance evidence bound to one release, and no release has published such evidence. Trials on real servers, listed below, are reported as trials.

## Source & catalog inventory

Counted from the current Pure-Rust + `apps/ui/` source, without treating a renderer, route or probe as production acceptance:

| Source | Count | Notes / Admission consequence |
|---|---:|---|
| Rust workspace crates (`rust/crates/*`) | 17 | Pure-Rust backend, CLI, lifecycle, setup page, Apache module and confined host helpers |
| Production Rust executables (`rust/bin/*`) | 14 | 10 required (`xpanel-api`, `xpanel-agent`, `xpanel-lifecycle`, `xpanel-ctl`, `xpanel-cli`, `xpanel-mcp`, `xpanel-boxtrapper`, `xpanel-list-gate`, `xpanel-host-task`, `xpanel-bind-guard`) + 2 optional (`xpanel-account-files`, `xpanel-terminal-pty`); `xpanel-setup` serves the setup page of a new server and `xpanel-sendmail` sends the mail of the accounts' programs; beside them the Apache module `mod_xpanel_https.so` |
| Catalog tool definitions (`catalog_manifest.json`) | 602 | 538 in scope, of which 5 are not implemented and carry the reason (`unimplementedToolReasons`); 64 `out-of-scope` |
| Canonical UI pages (`apps/ui/src/surfaces/*/routes.ts`) | 205 | 69 xPanel, 117 xWHM, 19 xMail |

In `rust/crates/xpanel-core/src/catalog.rs`, unverified or host-gated tools stay closed/disabled unless host admission and prerequisites agree (`qualify_host_tools` is demotion-only: a probe cannot promote `researched`, `implemented`, or `integrated` to `verified`).

## What was tried on real servers

Trials on throw-away lab servers and on the staging server, from 2026-12-21 to 2026-12-27. Each one shows that the named release, or a lab build of the next one, did this on that system. None is acceptance evidence for a catalog tool.

| Area | Tried | Not tried |
|---|---|---|
| Installation | A clean install with MariaDB, mail, DNS and FTP on each of the 13 supported systems, on Enterprise Linux with SELinux enforcing. [The install guide](INSTALL.md#1-check-the-host) names the release for each | Real Let's Encrypt certificate through the setup page |
| Update | 0.1.266 to 0.1.267 on eight systems with no failed request from a web, mail, DNS or FTP client; 0.1.264 to 0.1.265 on a server with 363 accounts, after which every site answered; 0.1.271 to a lab build of 0.1.272 on each of the 13 supported systems, with at most one failed web request of about 1,400 on each; 0.1.271 to 0.1.272 and 0.1.272 to 0.1.273 on Ubuntu 24.04 and Rocky Linux 9 with no failed request. A lab build of 0.1.273: the configuration applied after a restart before anyone signs in, and a change with SSH stopped, on Ubuntu 24.04 | A server of that size with real sites and traffic |
| Move between two xPanel servers | 0.1.270, Rocky Linux 9 and Ubuntu 24.04: three accounts with equal files, database rows and messages, their mail and FTP passwords, cron jobs and DNS; a stop with a retry; a live move. Lab builds of 0.1.272: live moves of one account that was written to all the time, and back, with no confirmed write lost and its sites closed for 66 to 107 seconds; a move that could not finish opened them at the old server again | Many or large accounts; a move over a slow or lossy network |
| Import from another panel | cPanel over SSH: one account with 12 sites, 5 databases and 7 mailboxes (0.1.263), and its redirects to HTTPS (0.1.264). Lab builds: 25 accounts from cPanel, Plesk, HestiaCP and CyberPanel over SSH, and nine from DirectAdmin 1.718 over SSH, with a tenth that was then synced twice. A lab build of 0.1.275, all to one Rocky Linux 9: 30 accounts of cPanel, Plesk, DirectAdmin, HestiaCP, CyberPanel, aaPanel (nginx) and a server without a panel over SSH, each compared with its source: files, database rows, messages, DNS records and pages | A large DirectAdmin account; aaPanel with Apache or OpenLiteSpeed; many accounts at one time |
| Conversion of a server in place | Lab builds, each on a server with ten sites of different kinds, compared before, after the conversion, after its return and after the clean-up: HestiaCP on five systems, CyberPanel on seven and DirectAdmin 1.718 on AlmaLinux 9 ([the table](CONVERT.md#1-what-is-open)). aaPanel 8.0.2 with Apache on Ubuntu 24.04: fourteen conversions of a server with one site of 54,000 to 397,600 files and a database of 6.5 million rows, compared page by page and row by row, with their returns and two clean-ups, each followed by a restart; among them runs cut by a killed program, a restart and a reset. aaPanel 7.65.0 on Ubuntu 22.04 and 8.0.9 on Debian 12 and Rocky Linux 9 with nginx: 21 sites each with their databases, FTP logins, mail and zones, converted, returned, and converted with the clean-up and a restart. Runs with the trouble a server has around it: package sources that fail or are away, spoiled downloads, a held package lock, no network after the stop, a full disk, a power cut. HestiaCP 1.9.9 on Ubuntu 24.04 with 60 small accounts: the sites gave no answer for 206 seconds, and each of the 50 added ones then answered from its own database and read its mail | cPanel, Plesk and a server without a panel: a release [only plans a conversion](CONVERT.md) of them. DirectAdmin with another web, mail or FTP server than Apache, Exim and ProFTPD. A server with hundreds of accounts, or with large ones, of HestiaCP, CyberPanel or DirectAdmin |
| Recovery of a lost server | A lab build of 0.1.272, Rocky Linux 9: a new server at another address, brought back from the encrypted copy of the settings and the archives of the accounts [by the guide](OPERATIONS.md) | Many or large accounts |
| Mail | Delivery, IMAP and SMTP on the server itself | Mail to and from other hosts |
| Outside services | A lab build with Hetzner Object Storage: archives of 87 MB, 1.4 GB and 5.8 GB sent, fetched back and equal | Other S3 providers; Telegram alerts of a release |

## Verification layers and honest limits

| Layer | Command | What it establishes |
|---|---|---|
| Rust workspace tests | `cargo test --workspace` (fast lane), `cargo test --workspace -- --include-ignored` (full lane) | Pure domain rules, state fencing/journals, SQLite repos/migrations, API/agent unit & loopback contracts, lifecycle & cutover machines (synthetic/temp fixtures where marked) |
| UI typecheck & unit tests | `pnpm --filter @xpanel/ui typecheck`, `pnpm --filter @xpanel/ui test` | Type safety and component/formatter/router unit logic in `apps/ui/` |
| UI production build & bundle budget | `pnpm --filter @xpanel/ui build`, `pnpm --filter @xpanel/ui check:bundle` | Static `apps/ui/dist/` bundle within `200 KB` initial JS gzip, `60 KB` lazy chunk gzip (excluding `terminal-vendor`), and `40 KB` CSS gzip |
| Static design & i18n gates | `node scripts/design-qa-gates.mjs --static`, `node scripts/i18n-catalog.mjs check` | Token compliance, logical CSS, zero forbidden identifiers, EN/AR key parity, ASCII `0-9` digits |
| Script & evidence tests | `node --test scripts/*.test.mjs` | Script/evidence contract validation |
| Browser & SPA acceptance | `node scripts/test-browser.mjs`, `node tests/ui/playwright-spa-smoke.mjs --rust`, `node scripts/design-qa-gates.mjs --browser` | Real Chromium flows against `apps/ui/dist/` and compiled `xpanel-api` + `xpanel-agent`, including `axe-core` WCAG 2.2 AA, CDP font/geometry checks, RTL/LTR, and light/dark themes; uses disposable test directories without systemd/TLS/real host daemons |

Clean checkouts and CI must bind results to the exact source revision; earlier results do not automatically apply to a newer commit, and synthetic/loopback browser passes do not establish live hosting, mail delivery, capacity, or recovery readiness.

## Work remaining before launch

1. **Release-bound qualification:** acceptance evidence for one release on every supported system (`ubuntu-22.04`, `ubuntu-24.04`, `ubuntu-26.04`, `debian-12`, `debian-13`, `almalinux-8`, `almalinux-9`, `almalinux-10`, `rocky-8`, `rocky-9`, `rocky-10`, `centos-stream-9`, `centos-stream-10`). The installs and updates above are not that evidence. Enterprise Linux 8 isolates accounts less ([what differs](INSTALL.md#enterprise-linux-8)).
2. **Hosting services:** Qualify account creation/removal, Apache `mpm-itk`/PHP-FPM workload identity, cgroup v2 and quota enforcement, MariaDB/PostgreSQL, DNS, certificates, SMTP/IMAP, FTP, and cron with real daemons and cross-account negative controls.
3. **Security:** Complete target-host ingress/TLS validation, privileged boundary coverage, durable hash-chained audit verification, and process-failure acceptance across all three profiles (`xPanel`, `xWHM`, `xMail`). `XPANEL_ENV=development` disables runtime MFA only in explicit development; production, unset, and unknown modes enforce optional opt-in MFA.
4. **Recovery:** Prove consistent identity/key/configuration backup, granular and whole-server restore, large-archive safety, imports and transfers of many and large accounts, and upgrade/cutover rollback against actual data and services.
5. **Performance:** Measure real `xpanel-api`, `xpanel-agent`, and socket-activated `xpanel-lifecycle` RSS/CPU, bounded state reads, lock contention, and representative multi-account load on declared Linux profiles.
6. **Release operations & pilot:** Qualify fresh installation, reboot recovery, monitoring, release retention pruning, and [operational runbooks](operations/runbooks.md), followed by a measured 30-60 day pilot and explicit launch decision.

The [acceptance matrix](planning/ACCEPTANCE-MATRIX.md) defines observable acceptance; [scenario mapping](planning/acceptance-scenario-mapping.json) tracks traceability and remains unaccepted until backed by live execution evidence.
