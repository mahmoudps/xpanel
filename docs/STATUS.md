# Project status

Status: **prelaunch; NO-GO for production**. No accepted completion percentage is asserted. Passing tests, available renderers and capability definitions measure different things and must not be added together as product completion. Stage runs the Pure-Rust + static-SPA release and takes each new release through `xpanel-ctl upgrade`.

## Implemented architecture

- **Pure-Rust workspace (`Cargo.toml`):** 16 crates under `rust/crates/` (`xpanel-core`, `xpanel-os`, `xpanel-state`, `xpanel-db`, `xpanel-peer-identity`, `xpanel-account-files`, `xpanel-terminal-pty`, `xpanel-host-programs`, `xpanel-api`, `xpanel-agent`, `xpanel-cli`, `xpanel-contract`, `xpanel-mcp`, `xpanel-assistant`, `xpanel-lifecycle`), built with Rust `1.100.1` (Edition `2024`). Production hosts run compiled Rust binaries with **zero** Node.js or TypeScript runtime.
- **Static SPA frontend (`apps/ui/`):** React + TypeScript + Tailwind CSS v4 SPA compiled at build time into `apps/ui/dist/` and served directly by nginx behind `auth_request /_xpanel_gate`, following [DESIGN-SYSTEM.md](DESIGN-SYSTEM.md).
- **Socket-activated lifecycle coordinator (`xpanel-lifecycle`):** Listens on `xpanel-lifecycle.socket` (`LISTEN_FDS=2` for `/run/xpanel-lifecycle/{upgrade,operator}.sock`), validates `SO_PEERCRED` (`uid == 0, gid == 0`) and Ed25519-signed IPC, and exits cleanly (`0`) after `15s` idle grace (`0 MB` idle RSS).
- **Storage & authority:** File-based desired hosting state (`xpanel-state` under `/var/lib/xpanel/state`, cross-process `flock(2)` locks, fencing tokens, generation snapshots) paired with bundled SQLite (`xpanel-db` / `rusqlite` at `/var/lib/xpanel/control.db`) for principals, Argon2id password hashes, sessions, optional TOTP MFA, scoped API tokens, jobs, hash-chained audit logs, and derived indexes.
- **Three immutable application profiles in `xpanel-api`:** Public HTTPS ports `2083` (`xPanel`), `2087` (`xWHM`), and `2096` (`xMail`) mapped via nginx to private loopback listeners `127.0.0.1:12083`, `127.0.0.1:12087`, and `127.0.0.1:12096`, plus `SO_PEERCRED` CLI sockets `/run/xpanel-api/{xuapi,xwhmapi}.sock` for `xuapi`/`xwhmapi`.
- **Privileged host boundary (`xpanel-agent`):** Root daemon on `/run/xpanel/agent.sock` enforcing `SO_PEERCRED`, service credentials, config validation before reload, generation rollback, and confined Rust helpers (`xpanel-account-files`, `xpanel-terminal-pty`, `xpanel-boxtrapper`, `xpanel-list-gate`, `xpanel-host-task`).

These foundations do not imply that every hosting workflow is connected or qualified for production on the Pure-Rust `0.1.83` target. The catalog manifest (`rust/crates/xpanel-core/src/catalog_manifest.json`) carries the `0.1.69` qualification baseline for **516** single-server tools (with **21** multi-server and external-provider tools `researched`), while live host admission remains separated per release artifact and runtime health checks.

## Source & catalog inventory

Counted from the current Pure-Rust + `apps/ui/` source, without treating a renderer, route or probe as production acceptance:

| Source | Count | Notes / Admission consequence |
|---|---:|---|
| Rust workspace crates (`rust/crates/*`) | 15 | Pure-Rust backend, CLI, lifecycle, and confined host helpers |
| Production Rust executables (`rust/bin/*`) | 13 | 10 required (`xpanel-api`, `xpanel-agent`, `xpanel-lifecycle`, `xpanel-ctl`, `xpanel-cli`, `xpanel-mcp`, `xpanel-boxtrapper`, `xpanel-list-gate`, `xpanel-host-task`, `xpanel-bind-guard`) + 2 optional (`xpanel-account-files`, `xpanel-terminal-pty`); `xpanel-setup` serves the setup page of a new server; beside them the Apache module `mod_xpanel_https.so` |
| Catalog tool definitions (`catalog_manifest.json`) | 602 | 538 in-scope (516 `0.1.69`-sealed single-server + 22 `researched`), 64 `out-of-scope` |
| Canonical UI pages (`apps/ui/src/surfaces/*/routes.ts`) | 204 | 69 xPanel, 116 xWHM, 19 xMail |

In `rust/crates/xpanel-core/src/catalog.rs`, unverified or host-gated tools stay closed/disabled unless host admission and prerequisites agree (`qualify_host_tools` is demotion-only: a probe cannot promote `researched`, `implemented`, or `integrated` to `verified`).

## Stage baseline vs. Pure-Rust cutover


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

1. **Release-bound qualification:** live health/auth/API/CLI/socket probes and qualification across supported Linux profiles (`ubuntu-22.04`, `ubuntu-24.04`, `ubuntu-26.04`, `debian-12`, `debian-13`, `almalinux-8`, `almalinux-9`, `almalinux-10`, `rocky-8`, `rocky-9`, `rocky-10`, `centos-stream-9`, `centos-stream-10`). Ubuntu 26.04, Debian 12 and Debian 13 became qualification profiles on 2026-12-21. A lab build of that day installed on a fresh lab guest of each, with management TLS from Let's Encrypt, and passed the health, auth, API, CLI and socket probes. It also served an account's PHP-FPM site under mpm-itk, its DNS zone and DNSSEC, FTPS, CalDAV, a MariaDB database, web statistics, the account quota and an SSH port move, and mail on Debian 12. The three systems of Enterprise Linux 10 became qualification profiles on 2026-12-24: the public release 0.1.268 installed on a clean lab guest of each with MariaDB, mail, DNS and FTP and SELinux enforcing, and every service answered before and after a restart. Releases up to 0.1.267 stop there at the SELinux step. AlmaLinux 8 and Rocky Linux 8 followed the same day with a lab build of 0.1.269; [the install guide](INSTALL.md#enterprise-linux-8) lists what was tried and where isolation is weaker. On 2026-12-24 the public release 0.1.266 was installed with MariaDB, mail, DNS and FTP on a clean lab guest of each of the other eight profiles and updated to 0.1.267 with no failed request from a client of these services. This covers mail with Dovecot 2.4 on Ubuntu 26.04 and Debian 13, delivered on the guest itself; mail to and from other hosts was not part of it. Ubuntu 26.04 has only its own PHP 8.5 until `ppa:ondrej/php` builds for it.
2. **Hosting services:** Qualify account creation/removal, Apache `mpm-itk`/PHP-FPM workload identity, cgroup v2 and quota enforcement, MariaDB/PostgreSQL, DNS, certificates, SMTP/IMAP, FTP, and cron with real daemons and cross-account negative controls.
3. **Security:** Complete target-host ingress/TLS validation, privileged boundary coverage, durable hash-chained audit verification, and process-failure acceptance across all three profiles (`xPanel`, `xWHM`, `xMail`). `XPANEL_ENV=development` disables runtime MFA only in explicit development; production, unset, and unknown modes enforce optional opt-in MFA.
4. **Recovery:** Prove consistent identity/key/configuration backup, granular and whole-server restore, large-archive safety, real cPanel import, resumable transfers, and upgrade/cutover rollback against actual data and services.
5. **Performance:** Measure real `xpanel-api`, `xpanel-agent`, and socket-activated `xpanel-lifecycle` RSS/CPU, bounded state reads, lock contention, and representative multi-account load on declared Linux profiles.
6. **Release operations & pilot:** Qualify fresh installation, reboot recovery, monitoring, release retention pruning, and [operational runbooks](operations/runbooks.md), followed by a measured 30-60 day pilot and explicit launch decision.

The [acceptance matrix](planning/ACCEPTANCE-MATRIX.md) defines observable acceptance; [scenario mapping](planning/acceptance-scenario-mapping.json) tracks traceability and remains unaccepted until backed by live execution evidence.
