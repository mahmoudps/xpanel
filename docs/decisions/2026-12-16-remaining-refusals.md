# Remaining refusals after the Rust cutover

Date: 2026-12-16. Scope: every hit of
`grep -rn "not available yet\|EngineUnavailable\|host_gated(" rust/crates --include=*.rs | grep -v /tests/`
(123 hits at the start of this audit, branch `temp/feat-audit`). Line numbers are those of that run.

The owner's rule: a refusal may stay only when it states a true runtime state of the host (a binary,
package or service is missing, the OS cannot do it, or an owner-approved scope). A refusal that exists
because the Rust port never implemented what the pre-cutover TypeScript (`a582135e^`) did is a defect.

## Classes

| Class | Meaning | Hits |
|---|---|---|
| infra | Error-code definition, mapping, helper constructor or a test assertion; not a refusal | 23 |
| host | Truthful runtime state of the host (missing binary, service, data or certificate; config test failed) | 67 |
| policy | Owner-approved scope (mpm_itk only, no prefork or suPHP; one canonical write path) | 9 |
| ported | Was unported; now real on this branch | 24 |
| large | Unported, a separate large subsystem, listed for its own port | 0 |

## Unported features (the defects)

| File:line | Message (short) | Class | TS evidence (`a582135e^`) | Action |
|---|---|---|---|---|
| xpanel-agent/src/host_packages.rs:1344 | Switching PHP extensions is not available | ported | `apps/agent/src/php-manager.ts` `set-extension` (phpenmod/phpdismod on Debian, php.d rename on Remi, `php-fpm -t`, pool reload, undo) | Ported: `extension_change`, extensions listed in `/host/php/manage`, `capabilities.extensions: true` |
| xpanel-agent/src/account_runtime.rs:1393 | Dependency installs are not available | ported | `apps/agent/src/account-runtime.ts` `buildDepsCommand`, `app.deps` | Ported: `deps_argv`, `RuntimeOp::Deps`, `deps` state in the runtime view |
| xpanel-agent/src/db_services.rs:292 | redis/postgresql version switch | ported | `apps/agent/src/services/*` | Ported: `db_switch.rs` backup-first host jobs with proof and rollback; a PostgreSQL major upgrade on EL stays refused (`postgresql-setup --upgrade` renames the data directory midway) |
| xpanel-agent/src/db_services.rs:295 | PostgreSQL data-directory move | ported | idem | Ported: `db_switch.rs` copy, compare, repoint and prove, with rollback |
| xpanel-agent/src/db_services.rs:304 | MongoDB wire protocol (auth, databases, users) | ported | idem | Ported: `mongo_wire.rs` (BSON, OP_MSG, SCRAM-SHA-256) and `db_mongodb.rs` |
| xpanel-agent/src/host_php_software.rs:217 | Container policies are not saved | ported | `apps/agent/src/ctr-workspace.ts`, `ctr-policy.ts` | Ported: `ctr_policy.rs` saves `extended/containers/policy.json` (0600, revision check, apply with rollback); trusted registries and namespaces bound every pull, stack, search and account container; mirrors render `/etc/containers/registries.conf.d/90-xpanel.conf`; `publicPorts` decides whether a stack may publish on 0.0.0.0 (the firewall still decides whether that port is reachable) |
| xpanel-agent/src/host_php_software.rs:221 | Container catalog feeds are not saved | ported | `apps/agent/src/ctr-catalog.ts` | Ported: shipped apps plus a feed signed with the release keys (`xpanel-container-apps-v1` domain, sequence floor, 90-day lifetime, every app compiled before it is accepted); pasted or fetched over https (1 MiB, 25 s, public address, no redirect) |
| xpanel-agent/src/host_php_software.rs:224 | Container changes are not available | ported | `apps/agent/src/sw-containers.ts` `swContainerActionArgv`, `ctr-command.ts`, `ctr-compose.ts` | Ported: `ctr_workspace.rs` host start/stop/restart jobs with readback; account store ops (images, networks, volumes, registry login on stdin, repair) as rootless Podman through `systemd-run` as the account; compose stacks (`ctr_compose.rs`) saved in the runtime registry and compiled to per-service units |
| xpanel-api/src/routes/xwhm.rs:15471 | theme packages gated | ported | `apps/api/src/theme-packages.ts`, `packages/core/src/theme-packages.ts` (validated token packages in `extended/panel/themes/<id>.json`, install, clone, download, delete, per-principal choice) | Ported: `theme_packages.rs` (same grammar, reasons, limits and SHA-256 record; altered, oversized or non-regular files listed `invalid` and never served); the interface loads the chosen package from `GET /api/auth/ui-themes/{id}/tokens.css`, whose rules need `data-ui-theme`, so the built-in theme is unchanged |
| xpanel-agent/src/host_php_software.rs:240, xpanel-agent/src/routes.rs:8903, :8926, xpanel-api/src/routes/xwhm.rs:15205, :15340, xpanel-agent/src/account_software.rs:998, :999 | no signed application catalog, release store or installer | ported | `apps/agent/src/sw-applications.ts`, `site-software-instances.ts`, `application-install.ts`, `application-provider.ts`, `application-worker.ts`, `sw-application-catalog-store.ts` | Ported: `site_applications.rs` (install, update, rollback, remove and recover of a signed release into an owned site, as the account through a descriptor-confined Python worker under `systemd-run` with preimage journal, readback and commit; installed records read by root through no-follow descriptors), `/host/site-software/{instances,target,jobs}`, one-click install; the API creates, trashes or purges the application database through `databases.application` and keeps owners to root's offer. With no imported catalog the jobs answer host-gated; a host without `/usr/bin/python3` or `systemd-run` reports the worker as unavailable |
| xpanel-agent/src/routes.rs:4382 | per-site snapshots are not available | ported | `apps/agent/src/website-backups.ts` (site tar as the account, chosen database dumps, merge or clean restore with rollback archive, extract to a new folder, delete, notice email, 10 kept) | Ported: `website_backups.rs`; the API forwards `domainId` and streams downloads |
| xpanel-agent/src/account_runtime.rs:1404 | Private Redis and Memcached are not available | ported | `account-runtime.ts` `cache.save`/`cache.flush`, `CACHE_BINARIES`, `system.cachePaths` units | Ported: `RuntimeOp::CacheSave`/`CacheFlush`, `compile_account_cache` |
| xpanel-agent/src/account_runtime.rs:1399 | Web app staging and deployment are not available | ported | `apps/agent/src/web-apps.ts`, `account-runtime.ts` `webapp.*` | Ported: `web_apps.rs` (`webapp.stage`/`configure`/`deploy`/`redeploy`/`mode`, stage and deploy oneshots as the account, `ConditionPathExists` stamp, static category through `static-wsgi.py`, status and detection in the runtime view); no UI caller |
| xpanel-agent/src/backup_restore.rs:485, :530 | zones in an archive / mail preview and restore | ported | `apps/agent/src/acct-restore-components.ts` (DNS zone part restore, mailbox preview and restore) | Ported: mailbox inventory, preview and restore; zone records saved through `dns.zones.put` |
| xpanel-api/src/lib.rs:8540, xpanel-agent/src/routes.rs:7627 | no statistics engine (AWStats, Webalizer, Analog) | ported | `apps/agent/src/web-stats*.ts`, `geoip.ts`; decision `2026-11-07-web-statistics.md` | Ported: spool tee on the bandwidth meter, 15-minute `web-stats` scheduler, AWStats and Webalizer runs as the account, root policy, reseller locks and owner choices in `extended/server/web-stats.json`, process-now, `/host/web-stats/status`; a host without either engine reports it as not installed |
| xpanel-api/src/mail_policy.rs:190 | the country database is not installed | ported | `apps/agent/src/geoip.ts`, `mail-country-filter.ts` | Ported: monthly DB-IP Country Lite refresh in the statistics run, `country_block` CIDR table through the mail compiler; the refusal stays only while no database is installed (host state) |

## Kept refusals

| File:line | Message (short) | Class | Why it stays |
|---|---|---|---|
| xpanel-agent/src/host_packages.rs:1349 | php.ini values are saved on the php.ini tab | policy | One canonical path: `/api/server/php/ini` writes and tests the same values; the UI sends no `set-ini` |
| xpanel-state/src/validate.rs:2661 | prefork is refused: mpm_itk required | policy | Owner decision: accounts are served only under mpm_itk |
| xpanel-os/src/validate.rs:2365, :2380, :2391, :2398, :2402 | prefork refused; Apache handler under OLS; mpm_itk missing; suPHP; lsphp without OLS | policy / host | Owner-approved isolation model and true engine state |
| xpanel-os/src/web_backend.rs:540, :1568 | configuration for the other engine requested | policy | Internal invariant: a renderer never writes the inactive engine |
| xpanel-os/src/profiles.rs:594, :609 | mpm_itk not packaged; OLS not in OS repositories | host | Distribution fact for the install plan |
| xpanel-db/src/errors.rs:118, :124 | database error | host | SQLite index failure |
| xpanel-api/src/server_network.rs:850 | host did not report its interface addresses | host | Observation failed |
| xpanel-api/src/routes/xwhm.rs:1893 | OpenLiteSpeed is not installed | host | Package state |
| xpanel-api/src/routes/xwhm.rs:9874 | the test did not reach | host | Remote test result |
| xpanel-api/src/routes/xwhm.rs:13650 | NFS server (exportfs) is not installed | host | Package state |
| xpanel-agent/src/host_databases.rs:325, :977, :990, :1005 | MariaDB admin access; log not located, outside reviewed folders, unreadable | host | Service or file state |
| xpanel-agent/src/ssh_login_alarm.rs:218, :294 | cursor could not be dropped; journal unreadable | host | File and journal state |
| xpanel-agent/src/host_ops.rs:499 | SSH journal could not be read | host | Journal state |
| xpanel-agent/src/host_composer.rs:568, :632 | Composer not installed; confined file helper missing | host | Binary state |
| xpanel-agent/src/web_stack.rs:704 | this server cannot build the selected stack | host | Package blockers reported by the host |
| xpanel-agent/src/mail_holds.rs:90, mail_queue.rs:200, :292 | Postfix queue tools missing | host | Binary state |
| xpanel-agent/src/mail_marketing.rs:190, mail_ops.rs:2162, mail_messages.rs:1419, schedulers.rs:221 | sendmail missing or refused the message | host | MTA state |
| xpanel-agent/src/outbound_usage.rs:120 | mail log unreadable | host | Log state |
| xpanel-agent/src/host_security_tools.rs:1004, :1254 | fail2ban-client missing; ModSecurity not active | host | Package and module state |
| xpanel-agent/src/db_profiles.rs:499, db_quota.rs:211 | MariaDB client missing; sizes unreadable | host | Service state |
| xpanel-agent/src/mail_maintenance.rs:269, :355, :467, mail_messages.rs:276, mail_quarantine.rs:745, mail_policy.rs:347 | doveadm missing; full text search not configured | host | Dovecot state |
| xpanel-agent/src/mail_policy.rs:381, :389 | no spam filter / training program installed | host | Package state |
| xpanel-agent/src/ftp_sessions.rs:233 | pure-ftpwho missing | host | Binary state |
| xpanel-agent/src/mail_ops.rs:1900 | no certificate serves calendars and contacts | host | Certificate state |
| xpanel-agent/src/mail_quality.rs:585, :631, mail_trace.rs:237 | dig missing | host | Binary state |
| xpanel-agent/src/host_php_software.rs:284, :293, :295, :572, :883, :1099, :1187 | systemctl, unit, engine or git missing | host | Binary and unit state |
| xpanel-agent/src/host_php_software.rs:635 | restart failed | host | Internal rollback trigger after a failed restart |
| xpanel-agent/src/account_software.rs:117, :528, :742, :959 | file helper, PEAR, cpanm, Pillow missing | host | Binary and package state |
| xpanel-agent/src/host_packages.rs:121, :128, :1000, :1278 | package tool missing; database unreadable; no reviewed package; PHP not observed | host | Package database state |
| xpanel-agent/src/log_rotation.rs:385 | archive copy failed | host | I/O failure |
| xpanel-agent/src/antivirus.rs:460, :935 | ClamAV missing | host | Package state |
| xpanel-agent/src/account_git.rs:255 | git missing | host | Binary state |
| xpanel-agent/src/account_pgp.rs:935, :940, routes.rs:9415 | gpg or confined file helper missing | host | Binary state |
| xpanel-agent/src/panel_binding.rs:252 | management TLS not prepared | host | Host preparation state |

## Infrastructure hits (no refusal)

xpanel-core/src/lib.rs:40, :60, :80 (code, name, status); xpanel-api/src/agent_client.rs:468 (mapping);
xpanel-agent/src/error.rs:18, :209, :211 and mail_policy.rs:272, :274 (status and constructors);
xpanel-api/src/site_software.rs:22, :24 (constructor of the application refusal above);
xpanel-agent/src/mail_messages.rs:917, :1864 (classify a host error); tests: account_software.rs:1231-1233,
ftp_sessions.rs:477, routes.rs:11083, web_backend.rs:2312, :2330, :2356, schedulers.rs:312, ssh_login_alarm.rs:520.

## Ported on this branch

- PHP extensions (`set-extension`): `/host/php/manage` lists each version's modules from
  `mods-available` and the FPM `conf.d` (Debian) or `php.d` (Remi), with curated modules installable by
  package. A switch is a host job: `phpenmod`/`phpdismod -v <version> -s fpm <module>` (Debian) or
  `mv -T` of the module's own `NN-name.ini[.disabled]` (Remi), or the extension package install, then
  `php-fpm -t` and `systemctl try-reload-or-restart -- xpanel-php-fpm-*-<version>.service`. A failed test
  or reload runs the reverse switch and tests again; verification re-reads the module state. Bound to the
  observed revision like the version installs.
- Application dependency installs (`app.deps`): a `systemd-run` oneshot
  `xpanel-deps-<user>-<app>.service` as the account's uid and gid in its slice, inside the application
  root, with `npm install --omit=dev`, the named Python environment's `pip install -r requirements.txt`,
  a `.venv` plus requirements install, or `bundle install` with the app's `BUNDLE_GEMFILE`/`BUNDLE_PATH`.
  Projects (a built file), Go and Java have no dependency step. The runtime view reports `deps` as
  `none`, `running`, `succeeded` or `failed`; the reply is 202.

- Website backups (`/accounts/{u}/website-backups`): `GET ?domainId=` lists one site's backups
  with the size estimate, the bytes left under the plan quota and `fits`; `POST` `create` (202) runs
  `tar --create` as the account piped into a root-only `dd` under
  `<backup root>/<user>/website/<domainId>/<id>/`, dumps the chosen databases there and writes the
  manifest last (10 kept); `restore` (merge with `--keep-newer-files`, or clean with a rollback
  archive and `find -delete` as the account) and `extract` (a new `website-restore-<id>` folder,
  refused when it would exceed the quota) extract as the account from `cat` of the root-only archive;
  `delete` removes chosen backups; `GET .../{domainId}/{id}/download` streams the archive. One job
  per account; each end is audited and, when asked, mailed with fixed text.
- Private Redis and Memcached (`cache.save`, `cache.flush`): the registry keeps
  `cache.{redis,memcached}`; the compiler renders `xpanel-<service>-<user>.service` as the account in
  `xpanel-<uid>.slice` with no TCP listener and no persistence, its socket 0700 in
  `~/.xpanel-cache/`, memory capped at a quarter of the plan memory (at most 1 GiB, 256 MiB when
  unlimited) and `MemoryMax` 32 MB above it. Flush restarts the unit (the cache keeps nothing on
  disk). The runtime view reports the installed binary and version, `state`, `since` and
  `memoryBytes` from `systemctl show`.
- Component restore: the archive inventory lists archived mailboxes (messages under
  `mail/<domain>/<local>/[.<folder>/](cur|new)/`) and archived zones as available. Mail preview and
  restore plan the messages of mailboxes that exist now and are missing from the home (500 per run,
  quota checked, bound to a revision) and extract them as the account with `--skip-old-files`. An
  archive carries each zone's saved records, `.xpanel-backup-data/dns/<zone>.json` (root:account
  0640), never the rendered zone file: the SOA, the DKIM key and the CalDAV/CardDAV records the
  compiler adds at render time are not saved state and must not become saved records on restore. A
  zone part is read from the archive by the agent (`components/zones`, at most 512 KiB, each record
  validated as a zone save validates it) and saved by the API over the account's current zone through
  `dns.zones.put` at that zone's current revision, so the reconciler renders and applies it.

## Not checked on a real host

The new jobs ran only as argv and parser unit tests and API contract tests (website backups,
cache units and component restores included): `phpenmod` on Debian 12/13 and
Ubuntu, the Remi `php.d` names on EL 9/10, the glob reload when no pool exists, and the network reach of
`npm`, `pip` and `bundle` inside the account slice are not qualified.
