# Desired-state layout

Desired hosting state lives in JSON files under `/var/lib/xpanel/state` (`xpanel_state::paths::STATE_ROOT`). This
page describes the tree, the rules every reader and writer follows, and the one-time move from the old layout.

## Rules

- **One path module.** Every state path is built by `rust/crates/xpanel-state/src/paths.rs`. The test
  `rust/crates/xpanel-state/tests/state_path_literals.rs` fails when any crate spells the state root, an account path
  (`"accounts/{…}/…"`), a type-first folder (`plans/`, `zones/`, `resellers/`, …), a root server record
  (`"server.json"`, …) or a retired old path (`extended/…`, the old preference folders) by hand. The move
  (`layout_move.rs`) is the only other file that may name the old paths it retires; the configuration export
  (`config_as_code.rs`) names its archive files after the record types, which are archive names, not state paths.
- **Scope first, then owner, then feature.** Three scopes: `server/`, `resellers/<username>/` and
  `accounts/<username>/`. A record lives in the scope of its owner: a reseller's plans in its folder, root's in the
  server scope; an account's zones and certificates in its folder, unowned ones in the server scope. Accounts are not
  nested under resellers: the owner is a field of `account.json`. A reseller's username never changes, so it names the
  folder.
- **One file per aggregate.** A file holds what changes together (a domain with its PHP settings and certificate
  reference; an account's runtime registry). A list that grows gets its own file per owner and domain, so removing an
  account folder removes everything it owned.
- **Modes and owners.** The state root stays root-only. Files keep the modes and owners they had: the move renames
  files in place (mode, owner and label kept) and writes the split mail files `0600`
  (`account_mail::MAIL_FILE_MODE`), the mode the panel saves them with. Accounts never read the state tree; the API
  and the agent read it on their behalf after the RBAC check, so one account's files are never served to another.
- **Removal.** Deleting an account removes its whole folder under one write intent, its mail routing, runtime
  registry, settings, zones, certificates and the preferences of its sign-ins included. Deleting a reseller removes
  its folder the same way: its record, plans, feature lists and preferences. A reseller whose plan or feature list an
  account or plan still uses cannot be deleted. A plan, feature list, zone or certificate whose owner changes moves to
  the new owner's folder under one write intent (`StateStore::write_moved_entity`).
- **Settings outside generations.** The runtime registry, the account settings (`paths::AccountSetting`, the
  `web/` and `edge/` folders, `mail/archive.json` and each mailbox's `mailboxes/` folder), every `preferences/` folder
  and the server settings (every server-scope file that is not a record listed in
  `paths::is_generation_managed_server_file`) change on their own and are not part of a generation snapshot: a
  rollback leaves them alone for an owner it keeps, and removes them with the folder of an account or reseller it
  removes.

## The tree

```text
authority.json                         revision, fencing token, references (store-wide)
uid-allocator.json                     every account's system UID (store-wide bookkeeping, no owner)
removed-accounts.json                  ids of accounts deleted for good that a stored generation may still hold
.lock/, .writer-mutex.flock, .reconcile-mutex.flock   the writer lease and its write intent
generations/<id>.json                  generation snapshots, with manifests/, journal/ and staging/ beside them
generations/account-units.json         units and folders of single accounts the last apply went past
generations/waiting.json               what the last apply left for later
server/
  settings.json                        server settings (was server.json)
  firewall.json, ip-pool.json, ip-ranges.json, mail-ips.json
  acl-lists/<name>.json                reseller ACL lists
  plans/<id>.json                      root's plans
  feature-lists/<id>.json              root's feature lists
  feature-list-backups/<id>.json      originals from a feature list conversion
  upload-limit-backups/<id>.json      values the one upload limit replaced
  zones/<zone>.json                    DNS zones no account owns (the server's host name zone)
  certificates/<id>.json               certificates no account owns
  preferences/<kind>/<principal id>.json   root sign-ins' preferences (ui, personal, admin, favorites, notifications)
  enhancements.json                    account enhancements (was extended/plans/enhancements.json)
  <feature>/…                          every other server setting, one file per aggregate (security-tools/,
                                       backups/, panel/, mailx/, dns/, integrations.json, ddns.json,
                                       hooks.json, applications.json, host-scheduler.json, saved-commands.json, daemons.json,
                                       linux-tools.json, frp.json, …)
resellers/<username>/
  reseller.json                        the reseller
  plans/<id>.json
  feature-lists/<id>.json
  preferences/<kind>/<principal id>.json   the reseller sign-in's preferences
accounts/<username>/                   the account tree below
```

`paths::Preference` names the kinds: `ui` (panel theme), `personal` (panel preferences), `admin` (xWHM language,
theme and density), `favorites` and `notifications` (xWHM). A sign-in's preferences sit in the scope of its owner:
root's in `server/`, a reseller's in its folder, an account user's and a team member's in the account's
`preferences/`, a mailbox's in that mailbox's folder.

## The account tree

```text
accounts/<username>/
  account.json                         the account (plan, owner, limits, status)
  cron.json                            cron jobs
  runtime.json                         application processes, workers, Python environments, containers (one revision)
  domains/<domain>.json                the domain with its PHP settings and certificate reference
  userdata/<domain id>.json            the response headers and cache paths of the domain
  users/<id>.json                      service users (mail, FTP, WebDAV logins)
  databases/mariadb/<db>.json          the names the account owns, prefixed or not, and their snapshot schedule
  databases/mariadb/users/<user>.json
  databases/postgresql/<db>.json
  databases/postgresql/users/<user>.json
  mail/<list>.json                     records of the whole account (account-wide filters and spam settings)
  mail/<domain>/forwarders.json
  mail/<domain>/domain-forwarders.json
  mail/<domain>/default-addresses.json
  mail/<domain>/filters.json           mailbox filters
  mail/<domain>/autoresponders.json
  mail/<domain>/mailing-lists.json
  mail/<domain>/spam-policies.json     mailbox spam preferences
  mail/<domain>/vacations/<mailbox>.json   a mailbox's vacation reply (address URI-encoded)
  mail/<domain>/mailboxes/<mailbox>/boxtrapper.json   a mailbox's BoxTrapper settings (address URI-encoded)
  mail/archive.json                    the archive policy of the account's domains
  mail/domains.json                    what each mail domain publishes and adds: MTA-STS, reports, footer
  web/extras.json                      IP Blocker entries, redirects, error pages and MIME types
  web/apps.json                        installed applications listed by the panel
  web/apps/<app id>.json               records of an older panel, kept by a move and not read
  web/features/<name>.json             web feature records the panel reads (extras)
  edge/cache.json                      NGINX cache control and its purge epoch
  edge/leech.json                      Leech Protection folders
  edge/proxy-projects.json             standalone reverse-proxy projects
  edge/proxy-rules.json                NGINX Reverse Proxy Manager rules
  edge/moved.json                      a live transfer's mark on its source
  edge/arriving.json                   there on the copy a live transfer makes, until the switch
  git.json                             Git repositories, releases and webhooks
  team.json                            team members and their roles
  staging.json                         staging copies of the account's sites, and copies whose job runs
  announcement-dismissals.json         announcements the account dismissed
  zones/<zone>.json                    the account's DNS zones
  certificates/<id>.json               the account's certificates
  preferences/<kind>/<principal id>.json   preferences of the account's user and team sign-ins
  mail/<domain>/mailboxes/<mailbox>/preferences/<kind>.json   a mailbox sign-in's preferences
```

The settings files are read and written by account through `paths::account_setting`, and through
`StateStore::{read_account_setting, write_account_setting, account_settings}` where only the account id is at hand.

A mail record is saved under the account named by its `accountId`, or, when it has none, the account that owns its
domain. Its domain is its `domain` or `sourceDomain` field, else the domain of its `sourceAddress`, `address` or
`mailbox`; a record with no domain is account-wide. The panel still reads and changes the mail routing as one
`MailRoutingState`; `account_mail::split` turns it into these files and `account_mail::read` gathers them back, so API
response shapes did not change.

## Writes and transactions

- Every file is written through a temporary file, `fsync`, and `rename` (`atomic.rs`).
- Every desired-state write holds the writer lease. Records go through the store's mutations; settings (account
  settings, server settings, preferences) through `lock::write_setting` and `lock::remove_setting`, which journal the
  pre-image like a mutation but leave the desired-state revision alone, since settings are outside generation
  snapshots. A caller that holds the lease for a read-check-write of its own (the dynamic DNS registry) saves under
  that lease with `lock::write_setting_under`; taking the lease a second time in one process would wait for itself.
  The agent saves the server settings it owns (security tools, container policy, host task registry)
  through `state_store::write_state_setting`, the same lease. Not under the lease: run records and ledgers the agent
  alone writes from its own loops (alert state and deliveries, the dynamic DNS status, the SSH sign-in alarm cursor,
  webhook deliveries, the cursors of the server events, the AutoSSL run summary, the database quota locks, the mail
  marketing run), and the root-only secrets the agent creates (`ddns.json`, the webhook signing key, the push key of the
  alerts, the unsubscribe key), whose write-intent pre-image would copy the secret into the lease journal.
- A mutation holds the state writer lock (`flock`, fencing token) and records a write intent before it touches a file:
  the pre-image of every file it changes and the list of files it creates (`lock.rs`, `record_intent`). A failed write
  replays the intent; a crash leaves the intent, and the next lock holder replays it before anything else runs. Account
  create and delete, domain renames, account moves, generation rollback and mail routing changes each use one intent
  across all their files, so they either complete or leave every file as it was.
- A batch of nginx cache changes checks every account revision under one writer lock and journals all changed
  settings together. A purge or re-enable advances the cache key even within a millisecond or after a clock
  correction. The API and compiler use the same validator for the saved setting.
- Announcement edits and dismissals read and write under the same writer lock. An account can dismiss only
  an active announcement addressed to it. Repeating a dismissal leaves other dismissals in place.
- Per-file revisions are the sha256 of the saved content; a route that receives an `expectedRevision` that no longer
  matches answers 409. Mail routing revisions are computed over the records, not the file bytes, so they did not change
  with the move.
- A generation snapshot holds data, not paths: a rollback rebuilds the account files from the snapshot through the same
  path functions. `runtime.json` is not part of a snapshot and a rollback leaves it alone
  (`paths::is_generation_managed_account_file`).

## Which generations stay

One rule decides, `generation::kept_generations`. The agent applies it when a generation is live, and before it makes
a new one, since a failed change leaves a generation too.

- The newest 50 generations that went live stay, and at most 50 failed ones among them. Fifty covers every generation
  the agent and xWHM list.
- The live generation, the newest, and the ones an open reconciliation names (`journal/active-journal.json`, which
  waits for the operator after a failed rollback) stay whatever their age.
- A generation goes whole: its line in the control database first, then its snapshot, manifest, journal and staged
  files. What a crash or a failed removal leaves on the disk is on no list and goes the next time. A failure is logged
  and never fails the change. Ids go on counting.
- An account deleted for good is recorded in `removed-accounts.json` in the same write as its removal. Once a
  generation without it is live, every stored generation that still holds it is removed, and then the record. The
  checksums of a generation cover all its records, so none can be taken out of it. Until then a rollback to such a
  generation is refused, because the user, files and databases of the account are gone. An account that only a
  rollback took out of the state is not deleted: the generations that hold it stay, to go forward to again.
- The journal of a generation that ended keeps no copy of the previous generation's files.

## The move from the old layout

`xpanel_state::layout_move::move_state_layout` runs once, inside the release upgrade (`xpanel-lifecycle`
`transition::upgrade`), after the API and the agent are stopped and the control database is migrated, and before the
new binaries are installed; the agent runs it again at start, so a tree that missed the upgrade step moves before
anything reads it, and the API waits for it (`wait_for_layout`). Both pass the control database's map of user
sign-ins to accounts (`xpanel_db::repos::principals::user_principal_accounts`), which names the account of a user
sign-in's preferences.

| Old path | New path |
|---|---|
| `extended/mail/forwarders.json` and the other six shared lists | `accounts/<username>/mail/[<domain>/]<list>.json` |
| `extended/webmail/vacation/<mailbox>.json` | `accounts/<username>/mail/<domain>/vacations/<mailbox>.json` |
| `extended/runtime/<account id>.json` | `accounts/<username>/runtime.json` |
| `accounts/<username>/databases/<db>.json` | `accounts/<username>/databases/mariadb/<db>.json` |
| `accounts/<username>/db-users/<user>.json` | `accounts/<username>/databases/mariadb/users/<user>.json` |
| `accounts/<username>/postgresql/databases/<db>.json` | `accounts/<username>/databases/postgresql/<db>.json` |
| `accounts/<username>/postgresql/users/<user>.json` | `accounts/<username>/databases/postgresql/users/<user>.json` |
| `extended/web/extras/<account id>.json` | `accounts/<username>/web/extras.json` |
| `extended/apps/<account id>.json` | `accounts/<username>/web/apps.json` |
| `extended/apps/<account id>/<app id>.json` | `accounts/<username>/web/apps/<app id>.json` |
| `extended/web-features/<account id>/<name>.json` | `accounts/<username>/web/features/<name>.json` |
| `extended/edge/{cache,leech,proxy-projects,proxy-rules,moved}/<account id>.json` | `accounts/<username>/edge/<name>.json` |
| `extended/git/<account id>.json` | `accounts/<username>/git.json` |
| `extended/accounts/{team,staging,announcement-dismissals}/<account id>.json` | `accounts/<username>/<name>.json` |
| `extended/mailx/archive/<account id>.json` | `accounts/<username>/mail/archive.json` |
| `extended/webmail/boxtrapper/<mailbox>.json` | `accounts/<username>/mail/<domain>/mailboxes/<mailbox>/boxtrapper.json`, under the account that owns the mailbox's domain |
| `server.json` | `server/settings.json` |
| `firewall.json`, `ip-pool.json`, `ip-ranges.json`, `mail-ips.json` | `server/<same name>` |
| `acl-lists/<name>.json` | `server/acl-lists/<name>.json` |
| `resellers/<id>.json` | `resellers/<username>/reseller.json` |
| `plans/<id>.json`, `feature-lists/<id>.json` | `resellers/<username>/{plans,feature-lists}/<id>.json` by `ownerId`; `server/…` for root's |
| `zones/<zone>.json`, `certificates/<id>.json` | `accounts/<username>/{zones,certificates}/…` by `accountId`; `server/…` when none |
| `extended/preferences/<principal>.json` | `<scope>/preferences/admin/<principal>.json`: the reseller's folder for a reseller sign-in, else `server/` |
| `extended/admin/{favorites,notifications}/<principal>.json` | `<scope>/preferences/{favorites,notifications}/<principal>.json`, the same way |
| `extended/panel/preferences/<kind>/root-<principal>.json` | `server/preferences/<kind>/<principal>.json` |
| `extended/panel/preferences/<kind>/reseller-<principal>.json` | `resellers/<username>/preferences/<kind>/<principal>.json` |
| `extended/panel/preferences/<kind>/user-<principal>.json` | `accounts/<username>/preferences/<kind>/<principal>.json`, the account from the control database |
| `extended/panel/preferences/<kind>/team-<member>.json` | `accounts/<username>/preferences/<kind>/<member>.json`, the account whose team lists the member |
| `extended/panel/preferences/<kind>/mailbox-<sha256 of the address>.json` | `accounts/<username>/mail/<domain>/mailboxes/<mailbox>/preferences/<kind>.json`, the account whose service user has that address |
| `extended/plans/enhancements.json` | `server/enhancements.json` |
| `extended/server/<path>` | `server/<path>` |
| every other `extended/<path>` | `server/<path>` |
| `extended/setup-wizard.json`, `extended/ui-preferences/`, `private/` (written by the removed TypeScript services), temporary dot files | none: kept in the backup only |

Steps:

1. Take and release the state writer lock, which replays any unfinished write intent.
2. Stop if no old path is left: the move runs once and a second upgrade changes nothing.
3. Copy the whole state root beside it with `cp -a` (`/var/lib/xpanel/state.layout-backup-<UTC stamp>`), keeping
   modes, owners and labels.
4. Write the split mail files and rename the moved files into place; new folders take the mode and owner of the
   account folder, split files the owner of the old mail files. A tree whose earlier groups were moved by a previous
   release moves only what is still old.
5. Read every new file back and compare it with what was written or moved.
6. Remove every old file and folder (`extended/` and the type-first folders included), then check that no old path
   is left.

Two old files for one new path (`extended/server/x.json` beside `extended/x.json`), or a new path already taken, stop
the move before anything changes.

If any step fails, the copy is renamed back in place of the root and the upgrade aborts on the old tree
(`UPGRADE_STATE_LAYOUT_FAILED`). If a later upgrade step fails, the upgrade puts the copy back before it restores the
previous release. After a successful upgrade the copy stays beside the root as the recovery backup; the upgrade outcome
names it (`stateLayout.backupPath`). Records whose owner no longer exists (left by removed accounts or resellers), and
preferences of a sign-in whose owner cannot be found, are not carried into the new tree; they stay in the backup and
the outcome counts them (`stateLayout.dropped`).

Tests: `rust/crates/xpanel-state/tests/layout_move.rs` runs the move on a copy of the old layout, checks the new tree
(root and reseller plans, account and server zones, preferences of every sign-in kind), the retired paths, the backup
and a second run, and checks that a failed move puts the old tree back byte for byte.

## Server files with per-account entries

These server files keep one entry per account id; they stay in the server scope because each is one aggregate the
server reads whole:

| File | Entries | On account removal |
|---|---|---|
| `server/live-transfers/<account id>.json` | a live transfer | removed (`live_transfer::forget`) |
| `server/file-sharing/shares.json`, `applied.json` | shared folders by account | kept; the account id is never reused, so the entry is inert |
| `server/panel/quota-warnings.json`, `server/mail/outbound-usage.json`, `server/panel/ftp-anonymous.json` | ledgers and switches by account id | kept, inert the same way |
| `server/enhancements.json` (`accountAssignments`) | values by account id | kept, inert the same way |
| `server/accounts/web-templates/<scope>.json`, `server/accounts/skeletons/<scope>.json` | by owner scope (root or reseller) | kept |
| `server/dynamic-dns.json`, `server/mail/mailing-list-passwords.json`, `server/git-webhooks/` | by host name, list or hook | kept |

## Generated configuration of each account

A generation renders every host file of one account under `/etc/xpanel/accounts/<username>/`, one folder per service.
`rust/crates/xpanel-os/src/account_config.rs` is the one module that spells these paths; the test
`rust/crates/xpanel-os/tests/account_config_literals.rs` fails when any crate spells the tree, or a retired place of
an account file, by hand.

| Path | Contents | Folder mode |
|---|---|---|
| `nginx/site.conf` | Server blocks of the account's sites | `0755` root |
| `nginx/dav.conf` | Server blocks of Web Disk and calendars and contacts | `0755` root |
| `apache/site-<domain>.conf`, `apache/wild-<order>-<domain>.conf` | Apache virtual hosts (Apache engine) | `0755` root |
| `php-fpm/<version>.conf`, `php-fpm/<version>.pool.conf` | Master and pool of the account's PHP-FPM instance, group-readable by the account (`0640`) | `0750` root, group the account |
| `runtime/caldav.conf`, `runtime/webdisk-<id>.conf`, `runtime/<app>.env`, `runtime/ctr-<name>.env` | Calendar and Web Disk configurations, application and container environment files (`0600`) | `0700` root |

`/etc/xpanel/accounts` and each account folder are `0711` root: an account can never write its configuration, and
another account cannot list it. Each service loads every account through one include file:

| Include | Loads |
|---|---|
| `/etc/nginx/conf.d/xpanel-accounts.conf` | `include /etc/xpanel/accounts/*/nginx/*.conf;` |
| `xpanel-accounts.conf` in the Apache site folder (`/etc/apache2/sites-enabled` or `/etc/httpd/conf.d`) | `IncludeOptional …/*/apache/site-*.conf`, then `…/*/apache/wild-*.conf`: exact names before wildcard names |

Three things of the web server belong to no account and are written by the agent:

| Path | Holds |
|---|---|
| `/etc/nginx/xpanel-fronts.conf` | The networks Cloudflare sends visitors from, whose header names the visitor. Part of a generation, only while a site is connected to Cloudflare |
| `/etc/nginx/xpanel-visitor-check.conf`, `/etc/nginx/xpanel-visitor-check/` | The secret and the pages of the browser check. The file is readable by root alone |
| `/etc/nginx/xpanel-held/<site>/` | One empty file for each visitor a site's sensor holds off. nginx looks for the file at each request, so holding and letting in need no reload. Not part of a generation: the sensor writes it again from its state |

The choices of the sensors and the connections to Cloudflare are saved in `server/security-tools/waf-sensor.json` and
`server/security-tools/cloudflare-waf.json`; no token is in them. What the protection measured is not desired state and
lies outside the state root: `/var/lib/xpanel/protection` holds an hourly history of 30 days and, under `sites/`, what
each sensor measured. Both are readable by root alone, and a server without them starts to measure again.

These tools keep their choices in the state root and their findings outside it, readable by root alone. A server
without the findings looks again. `/var/lib/xpanel/svc/reputation.json` holds the last answers of the block lists and the
registries, and has no choices.

| Choices | Findings and copies |
|---|---|
| `server/security-tools/site-cleaner.json` | `/var/lib/xpanel/svc/cleaner/`: one file for each account under `rows/`, and the sums of the publishers under `originals/`. What was taken out of a website lies in `.xpanel-quarantine/<id>` of its home for 30 days |
| `server/repair-center.json` | `/var/lib/xpanel/svc/repair/`: what was found and done, and for 30 days what a repair changed. `/var/lib/xpanel/svc/security-updates.json`: the last 30 runs of the daily security updates |
| none | `/var/lib/xpanel/svc/system-files.json`: the system files that differ from their packages |
| `server/panel/db-use.json` | `/var/lib/xpanel/svc/db-use.json`: what MariaDB counted until the last night |

`/var/lib/xpanel/account-renames.json` is the journal of the changes of user names, readable by root alone: the names before
and after, the step that may have begun and how it ended. It also tells which earlier names an account's backups carry, so
every change stays in it as long as its account exists. While a name changes, the account's own file holds the new name and home in `homeMove`
(`home` and `username`), and no other change of the account is accepted.

Apache's main file is xPanel's on every system (`/etc/apache2/apache2.conf`, `/etc/httpd/conf/httpd.conf`), written
by the installer: on Debian and Ubuntu it is the distribution's own without its comments, so its site folder is read
whatever the server held before, a panel's file that reads no `sites-enabled` included.

Apache gives a request with an unbound host name to the first virtual host of the address: the default host in
`000-xpanel-base.conf`, which sorts before `xpanel-accounts.conf`. PHP-FPM units (`--fpm-config`), the calendar units
(`LoadCredential`), application and container units (`EnvironmentFile`) and the PHP-FPM configuration tests name the
files in the tree. A pool restarts only when its own master, pool or unit file changes.

A PHP-FPM unit sees nothing of `/etc/xpanel`, `/var/lib/xpanel` and `/var/log/xpanel` but its account's own `php-fpm`
folders, the settings read-only, and nothing of a folder of homes but its own home. The units name each `/homeN` that
holds an account, so every pool restarts when the first account comes to such a folder or the last one leaves it.

Moving a file is a change of the rendered path: the old path drops out of the generation manifest and is removed in the
same generation. When a generation removes an account, its folder goes after its files; a service folder the account
no longer uses goes the same way.

Not in the tree: systemd units stay full files in `/etc/systemd/system`; mail files stay in `/etc/postfix/xpanel` and
`/etc/dovecot/xpanel`, whose SELinux types keep the PHP pools (`httpd_t`) out on EL; DNS zones and server-scope files
stay where they are; OpenLiteSpeed vhost files stay in `/usr/local/lsws/conf/vhosts/<site>/`, where OpenLiteSpeed
requires them. Under `/etc/xpanel` every file is `etc_t` on EL, readable by nginx, Apache and the pools without a file
context rule.

## Logs of each account

Every log the host writes for one account lives under `/var/log/xpanel/accounts/<username>/`, one folder per part.
`rust/crates/xpanel-os/src/account_logs.rs` is the one module that spells these paths; the test
`rust/crates/xpanel-os/tests/account_logs_literals.rs` fails when any crate spells the tree, or a retired place of an
account log, by hand.

| Path | Contents | Folder mode |
|---|---|---|
| `nginx/<site>.access.log`, `nginx/<site>.error.log` | Access log (`xpanel_metrics` lines) and error log of each site, by its main name | `0750` root, group the nginx user |
| `php-fpm/<version>.error.log` | Error log of the account's PHP-FPM master of each version, written as the account | `0750` the account |
| `held/<site>-<YYYY-MM-DD>.gz` | Counted site access logs, compressed, waiting for their copy into `~/logs` | `0700` root |

`/var/log/xpanel/accounts` and each account folder are `0711` root: another account cannot list them, and the account
can write only its PHP-FPM folder. Root rotates it through logrotate as the account (`su <username>
<username>`), and reads an error log there for the slow pages without following a link. A generation creates the folders of the parts it writes (`nginx` with the account's site files, `php-fpm`
with each PHP-FPM instance, also named by the unit's `LogsDirectory=`); the agent's rotation creates `held` when it
first holds an archive. Server-wide logs stay where they are: `/var/log/xpanel/nginx/{access,default.access,error,
modsec_audit}.log`, `/var/log/xpanel/apache/*.log` (one file for every virtual host) and the Web Disk access log
`/var/log/nginx/xpanel-dav.access.log`. OpenLiteSpeed writes no log per account.

Readers and writers:

- nginx writes the site logs named in the account's `nginx/site.conf`; a generation removes the logs of sites the
  account no longer serves from its own `nginx` folder.
- The bandwidth meter reads each site access log from its cursor, keyed by the log's path. A log no site names any
  more, as after a change of this layout, is read on from its cursor after the named logs, so the lines nginx writes
  before the generation that names the new log is applied and reloaded count once; its cursor is dropped once the log
  has not been written for a day.
- The agent's daily rotation renames a counted site access log to `.1`, holds the compressed copy in `held` and copies
  it into `~/logs` (Raw Access) as the account. logrotate rotates the site error logs
  (`/var/log/xpanel/accounts/*/nginx/*.error.log`) with the server-wide nginx logs, and each account's PHP-FPM logs as
  the account.
- Web statistics and the security scan of a site read the same access log the meter reads.

Removing an account (`/host/accounts/<username>/cleanup`, after its units are stopped) removes its whole folder with
its archive staging in `/var/lib/xpanel-log-archive/<username>`; nothing outside these two folders is touched, and a
later account of the same name starts with no logs. On EL, `/var/log/xpanel(/.*)?` is `httpd_log_t`
(`scripts/install.sh`), so nginx, Apache and the pools (`httpd_t`) write the new folders without a further rule.

A host upgraded from the earlier layout keeps the files of that layout in place; nothing reads, rotates or removes
them: `/var/log/xpanel/nginx/<site>.access.log`, `<site>.access.log.1`, `<site>.error.log` and their rotated copies,
`/var/log/xpanel/nginx/held/<username>/`, and `/var/log/xpanel/php-fpm/<username>/`.


## Feature list keys

In xWHM, open **Plans → Feature lists**, choose a list, change the checkboxes, and save.
Accounts on plans using that list share its restrictions. Duplicate the list and assign a different
plan if only some accounts should change. Resellers can edit only their own lists.

Each element of `disabled` is a permission checked by the account API or host, or a namespaced
`plugin:<key>`. The editor and server share
[`account_features.json`](../rust/crates/xpanel-core/src/account_features.json); the editor's
labels are in the `xwhmAccounts` UI catalog under `features.items.<key>`. A feature's
`pages` names the xPanel pages that require it. Optional actions can have their own permissions,
such as browsing files in a Git repository. The `cpanel` field lists equivalent source keys.
Import review shows source settings without a match separately. When several source keys
supply the same feature, the source must disable all of them to disable it here.

`POST /api/feature-lists` and `PATCH /api/feature-lists/{id}` accept arrays such as
`["file-manager", "mysql-databases"]`. An unknown key, display label or malformed array fails
validation. Omit the field from a patch to keep the current restrictions. Send an empty array
to enable every feature. Updating a list applies the configuration to the host. A failed apply
reports whether the state was saved.

After an upgrade, the agent converts the saved server and reseller lists under the state writer
lock before opening its store. One transaction archives changed records in the server's
`feature-list-backups` folder, translates former labels and import ids, and removes duplicates.
Retired choices without an enforceable permission survive only in that archive. The next
startup leaves already converted lists and the state revision alone.

The same start renames a site's saved option `isolated` to `openBasedir`. The limit then takes effect, which it did not
before: PHP of such a site opens files only in the site's folder and the account's temporary folder.

`GET /api/auth/me` for xPanel returns `disabledFeatures` and `disabledPages`. The API checks
the current plan independently on each protected operation. A missing policy returns a
null feature list and hides all gated pages. For a team member, `disabledPages` also holds the
pages outside its roles, and `principal.username` is the hosting account's name.

An open xPanel session updates navigation, search and shortcuts in either theme.
Hosting users need a readable, matching, active account at WebSocket admission, on
each live delivery and on the 30-second heartbeat. A failed account lookup closes an
open subscription. Mailbox sessions follow their separate authorization path.
The heartbeat reuses the plan from that account check. Only a change
of plan, a policy write or a previously unreadable policy requires another feature
lookup. A change to the disabled keys emits a scoped `state.changed` hint with operation
`account.features.changed`. It includes no policy values. The visible tab reads its own
session again, including after reconnecting or returning to the tab. A failed refresh
can leave the menu out of date until a later refresh. Server checks still apply.

The WebSocket hub compares recent session reads with the initial subscription to
catch changes between the two requests. It keeps up to 256 pairs of in-memory
fingerprints for this comparison and ignores reads older than 30 seconds. A slow
initial connection or a burst beyond that bound can miss a change in that gap.
Returning to the tab refreshes the session.

A shared service login cannot be changed through the service user manager if one of
its enabled services is disabled.
`GET /api/catalog` filters linked tools using the same feature keys.

The account security summary skips SSH key and API token reads when those tools are disabled.
Their counts and the token management tab are hidden. The web statistics page is shared by
AWStats and Webalizer. Disabling both hides it and denies the reports API. Disabling one
withholds its stored results and prevents changing its selection in the Metrics Editor.
Disabling the editor still permits reports from an enabled engine.

Shared pages omit disabled actions independently. FTP sessions, anonymous access and reports
are separate permissions. Backup archives stay available without partial restore, website
backups or cron scheduling. Mailboxes and FTP accounts can still be listed without access
to domain management. The mailbox page checks device setup and disk cleanup separately.
