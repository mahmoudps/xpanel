# In-place restructure: what each panel holds and where it goes

Study of 2026-12-21 for the in-place engine (`SERVER-MIGRATION.md` section 18). The files and databases are already on
the server, so each object is restructured where it lies into xPanel's layout, with no copy and no loss, and the old
panel's leftovers go only after verification. This document is the reference for the implementation parts: one table
per panel of every object an account owns or that links to it, then the gaps, then the order of the steps.

## 1. How to read the tables

| Column | Meaning |
|---|---|
| Source | The exact path or table on the old panel. `<u>` is the login, `<d>` a domain, `<l>` a mailbox local part, `<db>` a database. |
| Linked by | What the object hangs on: the account, a domain, a mailbox, a database, a database user, the server. |
| xPanel | The state file (relative to `/var/lib/xpanel/state/`, written `state/...`) and the path on disk. |
| Method | `keep` (stays as it is), `rename` (rename on the same filesystem), `rewrite` (rewritten in place), `generate` (generated again from xPanel's state), `hash` (the hash is carried), `rename-table` (database restructured with `RENAME TABLE`), `drop` (not carried; the cell says why). |
| Import today | What the panel's reader (`rust/crates/xpanel-agent/src/cpanel_import.rs` and `cpanel_import/*.rs`) does now: `carried`, `named <code>` (the review code it emits), or `gap` (nothing carries it and nothing names it). |
| Check | The mapping report row that proves it (`Mapping.kind`, from `rust/crates/xpanel-lifecycle/src/inplace/model.rs`) or the verify probe (`Check.kind`). Kinds in italics are proposed in section 9.3. |
| Read | `hestiacp`, `cyberpanel`, `plesk`, `cpanel`: read on that lab guest (2026-12-21, read-only). `docs`: taken from the panel's documentation, not read on a server. |

No password, hash, key or token appears in this document: only schemes, lengths and where a secret lives.

## 2. xPanel's side: where each object lives

| Object | xPanel state | On disk, generated | Evidence |
|---|---|---|---|
| Login, uid, gid | `state/accounts/<u>/account.json` (`username`, `uid`, `gid`, `home`, `shell`, `owner_id`, `status`, `ipv4`, `ipv6`, `database_remote_access`); `state/uid-allocator.json` | `/etc/passwd`, `/etc/group`; slice `xpanel-<uid>.slice` | `xpanel-state/src/types.rs`, `store.rs` (allocator) |
| Login rule | 1 to 16 characters, lowercase letter first, then lowercase letters and digits | | `xpanel-state/src/validate.rs:18`, `:429` |
| uid range | 20000 to 60000; the allocator only hands out fresh uids no `/etc/passwd` user holds | | `validate.rs` (`MIN_ACCOUNT_UID`, `MAX_ACCOUNT_UID`), `store.rs` (`allocate_uid_in_state`) |
| Home | `account.json home` = `<home_base>/<u>` (default `/home`) | home 0750, `public_html` 0750, `tmp` 0700, `logs` 0750, `mail` 0700, owned by the account; `restorecon` on EL | `store.rs:1791`; `compiler.rs` (EnsureDir) |
| Shell | `ShellAccess` `none` or `jailed` only | `/usr/sbin/nologin` or the jail shell | `xpanel-core` |
| Reseller | `state/resellers/<r>/reseller.json` (acl, max_accounts, totals, oversell, nameservers, delegated_ips, package_limits) | | `types.rs` (`StoredReseller`) |
| Plan, features | `state/server/plans/<id>.json`, `state/resellers/<r>/plans/<id>.json`; `.../feature-lists/<id>.json` | | `types.rs` (`Plan`, `FeatureList`) |
| Domain | `state/accounts/<u>/domains/<d>.json` (kind `primary`, `addon`, `alias`, `subdomain`; `doc_root` relative to the home; `wildcard`, `wildcardDocRoot`; `redirect {to, code, keepPath}`; `php`) | | `types.rs` (`Domain`) |
| Response headers, cache paths | `state/accounts/<u>/userdata/<domain id>.json` (`customHeaders`, `cacheBypassPaths`) | `site.conf` | `types.rs` (`DomainCustomConfig`) |
| Web server | | `/etc/xpanel/accounts/<u>/nginx/site.conf`, `apache/site-<d>.conf`; OpenLiteSpeed `/usr/local/lsws/conf/vhosts/<site>/vhconf.conf` | `compiler.rs`, `xpanel-os/src/web_backend.rs:2364` |
| PHP | `domains/<d>.json php`; plan `caps.php_workers` | `/etc/xpanel/accounts/<u>/php-fpm/<version>.conf`; unit `xpanel-php-fpm-<u>-<version>.service` | `compiler.rs` |
| Web extras | `state/accounts/<u>/web/extras.json` (IP blocker, redirects, error pages, MIME), `edge/leech.json` | | STATE-LAYOUT.md |
| Protected folders | | `~/.htpasswds/<path>/passwd` and the folder's `.htaccess` block | `directory_privacy.rs` |
| Logs, stats | | `/var/log/xpanel/accounts/<u>/nginx/<site>.access.log`, `error.log`; reports in `~/tmp/awstats`, `~/tmp/webalizer` | `web_stats.rs` |
| Bandwidth | | `/var/lib/xpanel/bandwidth.json` | `bandwidth.rs` |
| Service users (mail, FTP, WebDAV) | `state/accounts/<u>/users/<id>.json` (`login`, `password_hash`, `services`, `mailbox_quota_mb`, `ftp_dir`) | | `types.rs` (`StoredServiceUser`) |
| Mailbox auth | | `/etc/dovecot/xpanel/domains/<d>.passwd`, line `addr:hash:uid:gid::home::userdb_mail=maildir:~/mail/<d>/<l> userdb_quota_rule=*:storage=<N>M`, root:dovecot 0640 | `compiler.rs:2977` |
| Maildir | | `~/mail/<d>/<l>/`, folder names in IMAP modified UTF-7 with `.` as separator (no UTF-8 option is rendered) | `compiler.rs:2977`, `xpanel-os/src/mail.rs:160` |
| Mail routing | `state/accounts/<u>/mail/<d>/{forwarders,domain-forwarders,default-addresses,filters,autoresponders,mailing-lists,spam-policies}.json`, `vacations/<mailbox>.json`, `mailboxes/<address>/boxtrapper.json` | | `xpanel-state/src/paths.rs:382-410` |
| Sieve | | `~/mail/<d>/<l>/sieve/`, active `~/mail/<d>/<l>/.dovecot.sieve`; before-scripts `/etc/dovecot/xpanel/sieve/<d>/<l>.sieve` (xPanel writes its own from the saved filters and autoresponders) | `xpanel-os/src/mail.rs` |
| Webmail (xMail) | | per mailbox `/var/lib/xpanel/mail/<account id>/<sha256(address)[..24]>/{identities,preferences,mailbox-settings}.json` | `mail_ops.rs:20-40` |
| Contacts, calendars | | `~/.caldav/collection-root/<principal>/<collection>/` (Radicale) | `compiler.rs:2279` |
| DKIM | `Domain.dkim_selector` | `/etc/opendkim/keys/`, `/etc/opendkim/signing.json`, KeyTable | `opendkim.rs` |
| Spam | `mail/<d>/spam-policies.json` | rspamd `/etc/rspamd/local.d/` or SpamAssassin | `xpanel-os/src/mail_policy.rs` |
| DNS zone | `state/accounts/<u>/zones/<zone>.json`, `state/server/zones/`; record types A, AAAA, CNAME, MX, TXT, NS, SRV, CAA | `/var/lib/powerdns/zones/<zone>.zone`, catalog `/etc/powerdns/named.conf.xpanel-zones` | `compiler.rs:3951`, `types.rs` (`DnsRecordType`) |
| DNSSEC | server settings store, `dns/dnssec/<zone>.json` (rollovers) | PowerDNS key store `/var/lib/powerdns/dnssec/bind-dnssec-db.sqlite3` (keys through `pdnsutil`) | `scripts/install.sh:388`, `dns_host.rs` |
| Certificate | `state/accounts/<u>/certificates/<id>.json` (`source` acme, upload, self-signed; `auto_renew`) | `/etc/xpanel/ssl/<certificate id>/`; SSL store `store.json` (0600 in a 0700 folder) | `ssl_store.rs` |
| IP addresses | `state/server/ip-pool.json` (`role` shared, dedicated, mail; `owner_kind`; `public_address` for NAT) | | `types.rs:1319` |
| Database | `state/accounts/<u>/databases/mariadb/<db>.json`; `.../postgresql/...` | the server's own data folder | `paths.rs:323` |
| Database user | `state/accounts/<u>/databases/mariadb/users/<user>.json` (`auth_plugin`, `auth_string`, grants) | users at `localhost` plus each `database_remote_access` host of the account; the reconciler revokes what the state does not hold | `mariadb_grants.rs:27-72` |
| FTP | service user with `services.ftp`, `ftp_dir` (default `public_html`) | `/etc/pure-ftpd/pureftpd.passwd`, then `pure-pw mkdb` | `compiler.rs:72`, `:3830` |
| Cron | `state/accounts/<u>/cron.json`; `server/cron/mailto/<account id>.json` | systemd units (`render_cron_units`) | `compiler.rs` |
| SSH keys | | `~/.ssh/authorized_keys` | `host_ops.rs` |
| Applications, Git | `state/accounts/<u>/web/apps.json`, `web/apps/<id>.json`, `git.json` | `~/.xpanel-apps/instances/<key>.json` | `site_applications.rs`, `account_git.rs` |

## 3. Facts that shape every panel

| # | Fact | Evidence | Consequence |
|---|---|---|---|
| F1 | Every source uid is outside xPanel's range. | Lab uids: HestiaCP 1002-1011, CyberPanel 1003-1013, Plesk 10000-10001, cPanel 1001. xPanel: 20000-60000, fresh only. | Each account gets a new uid and gid, and every file the old uid owns is given to the new one (G14). |
| F2 | Some logins break xPanel's rule. | HestiaCP lab login with capitals, `-`, `_` and 30 characters; Plesk FTP logins with `_`; CyberPanel panel logins with `.`, `@`, `-` and Arabic letters. CyberPanel site logins (`cyber3634`), `psrc1ftp`, `csrc1` pass. | Rename the user, group and home, and everything that embeds them (G13). A valid login is kept, so nothing that names it changes. |
| F3 | xPanel runs nginx (plus Apache mpm-itk or OpenLiteSpeed), per-account PHP-FPM, Postfix with OpenDKIM and Dovecot, PowerDNS with the BIND backend, Pure-FTPd and the system's MariaDB. | `scripts/install.sh:286-289` | Exim, BIND `named`, vsftpd, ProFTPD and qmail are replaced, never adopted. CyberPanel already runs Postfix, Dovecot, OpenDKIM, PowerDNS and Pure-FTPd: the packages stay and only their settings change. |
| F4 | xPanel's Maildirs keep folder names in modified UTF-7. | `userdb_mail=maildir:~/mail/<d>/<l>` with no UTF-8 flag. cPanel `UTF8MAILBOX=1` (a folder named in Arabic on disk); Plesk `mailbox_list_utf8 = yes`. HestiaCP is already modified UTF-7. | Rename each UTF-8 folder to its modified UTF-7 name and rewrite `subscriptions`. The copy import already does this (`cpanel_import.rs:1152-1260`). |
| F5 | Dovecot's own files sit in every Maildir. | `dovecot.index*`, `dovecot.list.index*`, `dovecot-uidlist`, `dovecot-uidvalidity*`, `dovecot-keywords`, `maildirsize`, `dovecot-quota` (cpanel). | Keep `dovecot-uidlist`, `dovecot-uidvalidity*` and `dovecot-keywords`: mail clients then keep their cached UIDs and labels. Move the indexes, `maildirsize` and `dovecot-quota` to the quarantine; Dovecot rebuilds them. |
| F6 | Password schemes seen. | HestiaCP: system yescrypt, mail `{BLF-CRYPT}` bcrypt. CyberPanel: mail `{CRYPT}` bcrypt, FTP sha512crypt, panel bcrypt, site users locked. Plesk: system and FTP yescrypt in `/etc/shadow`, mailboxes `sym` only (no hash on disk), protected folders MD5-crypt. cPanel: system, mail and FTP sha512crypt. Database users: `mysql_native_password` everywhere. | Hashes stay where `HashScheme::kept` (sha512crypt, bcrypt, yescrypt). Plesk mailboxes and MD5-crypt users are set again and named (G11, G12). |
| F7 | The MariaDB server is often newer than the system's own package. | HestiaCP 12.3.4 from `mariadb.list`; CyberPanel 10.11.20 from `mariadb.sources` on Ubuntu 22.04; cPanel 10.11.20 from `MariaDB1011.repo`; Plesk 10.11.14 from Ubuntu 24.04. | The server, its packages and its package source are adopted, not retired. The installer's `mariadb-server` request (`install.sh:286`, `:343`) is met by the installed package. Cleanup must keep that source (section 11). |
| F8 | Document roots stay where they are inside the home. | Readers keep relative roots: `httpdocs` (`plesk.rs:631`), `web/<d>/public_html` (`hestia.rs:311`), `public_html/<sub>`, `/home/<u>/<addon>`. | Only a home that is not at `<home_base>/<u>` moves: Plesk and CyberPanel. |
| F9 | xPanel has no full shell. | `ShellAccess` is `none` or `jailed`; the import always sets `none` (`xpanel-api/src/cpanel_imports.rs:1039`). Lab shells: `/bin/bash` on one HestiaCP user, all CyberPanel site users, Plesk `psrc1ftp` and cPanel `csrc1`. | Map bash to `jailed` and nologin to `none`, and report `shell converted` (G15). |
| F10 | xPanel can place a home below another base. | `home_base` in `NewAccount` (`store.rs:1791`). | A Plesk home on another filesystem than `/home` is renamed to `/var/www/vhosts/<u>` with `home_base=/var/www/vhosts`, instead of being refused. |
| F11 | The readers read a stream of the live tree, and the stream holds database dumps. | `cpanel_fetch/export.rs:240-330` (`PANEL_STREAM`): settings like the panel's backup takes them, a dump of each database, then the content folders. | In place, Stage builds the stream's `settings/` tree only (records, no dumps, no content) in the snapshot folder. Database facts come live from `information_schema`, `SHOW GRANTS` and `SHOW CREATE`. Plesk's settings come from `pleskbackup -c` (configuration only). |

## 4. HestiaCP (1.10.11, Ubuntu 22.04)

Records: `/usr/local/hestia/data/users/<u>/` (`user.conf`, `web.conf`, `dns.conf`, `dns/<d>.conf`, `mail.conf`,
`mail/<d>.conf`, `db.conf`, `cron.conf`, `backup.conf`, `ssl/`). Stack: Apache behind nginx, PHP-FPM 8.5, Exim, Dovecot,
MariaDB 12.3.4, bind9, vsftpd, Roundcube, AWStats.

### 4.1 Identity and ownership

| # | Object | Source | Linked by | xPanel | Method | Import today | Check | Read |
|---|---|---|---|---|---|---|---|---|
| HC-01 | System user | `/etc/passwd`, `shadow`, `group`: `<u>`, uid 1002-1011, own group, member of `hestia-users` | account | `account.json uid, gid`; `/etc/passwd` | rewrite: new uid and gid (F1); drop `hestia-users` | carried (new user) | `account` converted | hestiacp |
| HC-02 | Login | folder name under `data/users/` | account | `account.json username` | rename user, group and home when F2 refuses it | named `account-renamed` | `account` converted | hestiacp |
| HC-03 | Account password | `user.conf MD5` (the shadow hash, yescrypt) | account | system shadow | hash | carried | `account` same | hestiacp |
| HC-04 | Home | `/home/<u>`, mode 0751 with ACL `group:hestia-users:---`; `web/` root:`<u>`; `conf/` root and immutable (`chattr +i`) | account | `account.json home` | keep; remove the ACL entry (`setfacl -x g:hestia-users`); `conf/` goes to the Trash with its immutable flag cleared, and comes back with it | carried (copy) | check `site` | hestiacp |
| HC-05 | Shell | `/etc/passwd` shell; package `SHELL` | account | `account.json shell` | rewrite (F9) | gap: always `none` | `shell` converted | hestiacp |
| HC-06 | SSH keys | `~/.ssh/authorized_keys` (1 ed25519 key) | account | same file | keep | carried (home file) | *`ssh-key`* same | hestiacp |
| HC-07 | Owner | none: roles are admin, user and dns-cluster; no reseller | account | `owner_id` none (root) | keep | carried | `owner` same | hestiacp |
| HC-08 | Admin's own sites | `hadmin` (`ROLE='admin'`) can own web domains | server | an account of that login | generate | gap: not verified that the reader takes the admin | `account` | hestiacp |
| HC-09 | Suspension | `user.conf SUSPENDED*`; locked shadow | account | `account.json status` | rewrite | named `account-suspended` | `account` same | hestiacp |
| HC-10 | Contact and sign-in | `CONTACT`, `LOGIN_DISABLED`, `LOGIN_ALLOW_IPS`; secrets `RKEY` (reset key), `TWOFA` | account | `contact_email` | rewrite contact; drop the reset key; 2FA re-enrolled (optional) | carried (contact); gap (allow list) | `feature` not-carried | hestiacp |

### 4.2 Package and limits

| # | Object | Source | Linked by | xPanel | Method | Import today | Check | Read |
|---|---|---|---|---|---|---|---|---|
| HC-11 | Package | `/usr/local/hestia/data/packages/<pkg>.pkg`; `user.conf PACKAGE` | account | `state/server/plans/<id>.json` | generate | carried (`planFromSource`) | `limit` rows | hestiacp |
| HC-12 | Domain caps | `WEB_DOMAINS`, `WEB_ALIASES` | plan | `caps.addon_domains`, `caps.alias_domains` | rewrite | carried | `limit` converted | hestiacp |
| HC-13 | Mail caps | `MAIL_DOMAINS`, `MAIL_ACCOUNTS` | plan | `caps.mailboxes`; no mail-domain cap | rewrite; mail domains not carried | carried (mailboxes) | `limit` | hestiacp |
| HC-14 | Database, cron caps | `DATABASES`, `CRON_JOBS` | plan | `caps.databases`; no cron cap | rewrite | carried (databases) | `limit` | hestiacp |
| HC-15 | DNS caps | `DNS_DOMAINS`, `DNS_RECORDS` | plan | none | drop: no xPanel cap | gap | `limit` not-carried | hestiacp |
| HC-16 | Disk, bandwidth | `DISK_QUOTA` (MB; server `DISK_QUOTA=no`), `BANDWIDTH` (MB) | plan | `resources.disk_mb`, `bandwidth_mb_month` | rewrite | carried | `limit` same | hestiacp |
| HC-17 | CPU, memory | `CPU_QUOTA`, `CPU_QUOTA_PERIOD`, `MEMORY_LIMIT`, `SWAP_LIMIT` (server `RESOURCES_LIMIT=no`) | plan | `resources.cpu`, `memory` | rewrite when set | gap | `limit` | hestiacp |
| HC-18 | Send rate | `RATE_LIMIT` (200 an hour); `conf/mail/<d>/limits` | plan, domain | none | drop | gap | `limit` not-carried | hestiacp |
| HC-19 | Backup count | `BACKUPS`, `BACKUPS_INCREMENTAL` | plan | none | drop | gap | `limit` not-carried | hestiacp |
| HC-20 | Usage counters | `U_DISK`, `U_BANDWIDTH` in `user.conf` and `web.conf`; `/var/log/apache2/domains/<d>.bytes` | account, domain | `/var/lib/xpanel/bandwidth.json` | rewrite: seed the month | gap | *`bandwidth`* | hestiacp |

### 4.3 Web

| # | Object | Source | Linked by | xPanel | Method | Import today | Check | Read |
|---|---|---|---|---|---|---|---|---|
| HC-21 | Primary domain | a `web.conf` DOMAIN line (the reader picks one) | account | `account.json primary_domain`; `domains/<d>.json kind=primary` | keep | named `primary-domain-chosen` | `domain` same | hestiacp |
| HC-22 | Other sites | further `web.conf` lines | account | `domains/<d>.json kind=addon` | keep | carried | `domain` same | hestiacp |
| HC-23 | Aliases, parked, www | `web.conf ALIAS` | domain | aliases or `kind=alias` | keep | carried | `domain` | hestiacp |
| HC-24 | Wildcard | `*.<d>` in `ALIAS` | domain | `wildcard` | keep | carried | `domain` | hestiacp |
| HC-25 | Redirect | `REDIRECT`, `REDIRECT_CODE` (lab: 301) | domain | `redirect {to, code, keepPath}` | rewrite | carried, or named `redirect-not-imported`, `redirect-path-not-kept` | `domain` converted | hestiacp |
| HC-26 | Document root | `~/web/<d>/public_html`; `CUSTOM_DOCROOT` (lab: points into another site of the account) | domain | `doc_root` `web/<d>/public_html` | keep | carried | `domain` same; check `site` | hestiacp |
| HC-27 | Site folders | `web/<d>/{private,cgi-bin,document_errors,stats,logs}` | domain | stay in the home | keep; the reader offers `document_errors` and `stats` to the Trash | carried | - | hestiacp |
| HC-28 | IDN | `xn--` names | domain | same name | keep | carried | `domain` | hestiacp |
| HC-29 | IP | `web.conf IP`, `IP6`; `/usr/local/hestia/data/ips/<ip>` (OWNER, STATUS shared, NAT) | domain, server | `ip-pool.json` (shared, `public_address` = NAT); `account.json ipv4`, `ipv6` | rewrite | carried (the server's shared IP) | *`ip`* | hestiacp |
| HC-30 | PHP version | the socket `php8.5-fpm-<d>.sock` in the vhost, read with the site's record; `BACKEND` names a template, `default` on most servers | domain | `domains/<d>.json php` | rewrite; the state step installs a version this system builds | carried (`php-version-*`) | `php` | hestiacp |
| HC-31 | FPM pool | `/etc/php/8.5/fpm/pool.d/<d>.conf` (user `<u>`, ondemand, max_children 8, `open_basedir`, `upload_tmp_dir`, `sendmail_path`) | domain | one pool per account and version | generate; pool values not carried | gap (`php_workers` comes from the plan) | *`php-setting`* | hestiacp |
| HC-32 | PHP overrides | `.user.ini`, `php_value` lines in `.htaccess` | site | the `.user.ini` in place, `userdata user_ini` | keep `.user.ini`; rewrite `.htaccess` lines | named `htaccess-php-settings`, `php-settings-above-site` | - | hestiacp |
| HC-33 | Vhost files | `~/conf/web/<d>/{apache2.conf,apache2.ssl.conf,nginx.conf,nginx.ssl.conf,ssl/}`, linked from `/etc/nginx/conf.d/domains/`, `/etc/apache2/conf.d/domains/` | domain | `/etc/xpanel/accounts/<u>/nginx/site.conf`, `apache/site-<d>.conf` | generate; old files to the quarantine | carried (read for the PHP version) | check `site` | hestiacp |
| HC-34 | Custom includes | `~/conf/web/<d>/nginx.conf_*`, `apache2.conf_*`, `apache2.forcessl.conf*`; templates `/usr/local/hestia/data/templates/web/` | domain | `userdata nginx_include`, `apache_include` | rewrite after `nginx -t` | gap | *`web-config`* | hestiacp |
| HC-35 | Force HTTPS | `SSL_FORCE`, `SSL_HOME` | domain | the domain's TLS settings | rewrite | not verified | `domain` | hestiacp |
| HC-36 | .htaccess | in each document root | site | same file | keep; rewrite lines that answer 500 here | named `htaccess-block`, `htaccess-home-path` | check `site` | hestiacp |
| HC-37 | Protected folders | hand-written `.htaccess` with a `.htpasswd` in the site; no panel record | folder | same files | keep | carried (files) | check `site` (401) | hestiacp |
| HC-38 | Error pages | `web/<d>/document_errors/` | domain | `web/extras.json` | rewrite, or keep the files | named (cleanup offer) | - | hestiacp |
| HC-39 | Logs | `web/<d>/logs` links to `/var/log/apache2/domains/<d>.{log,error.log,bytes}`, `/var/log/nginx/domains/` | domain | `/var/log/xpanel/accounts/<u>/nginx/` | rename the old files into the account's log folder | gap | *`log`* | hestiacp |
| HC-40 | Statistics | `STATS` (awstats), `STATS_USER`, `STATS_CRYPT`; `web/<d>/stats` | domain | `~/tmp/awstats` | keep the reports; drop the stats login | gap | - | hestiacp |
| HC-41 | Site suspension | `web.conf SUSPENDED` | domain | `domains/<d>.json suspended` | rewrite | named `site-suspended` | `domain` | hestiacp |

### 4.4 DNS and certificates

| # | Object | Source | Linked by | xPanel | Method | Import today | Check | Read |
|---|---|---|---|---|---|---|---|---|
| HC-42 | Zone | `dns.conf` (TTL, SOA, SERIAL, DNSSEC, SLAVE, MASTER), `dns/<d>.conf`; `~/conf/dns/<d>.db` (root:bind), listed in `/etc/bind/named.conf` | domain | `zones/<d>.json`; `/var/lib/powerdns/zones/<d>.zone` | generate; the serial never goes down | carried, or named `zone-skipped` | `zone` same | hestiacp |
| HC-43 | Records | A, CNAME, MX, NS, SRV, TXT in the lab | zone | zone records | generate | carried | `zone` | hestiacp |
| HC-44 | DNSSEC | `DNSSEC='no'`; `/usr/local/hestia/data/keys` empty | zone | PowerDNS key store | none in the lab | gap (G8) | `zone` | hestiacp |
| HC-45 | Nameservers | package and `user.conf NS` | account | `server/settings.json` | rewrite | gap | *`ip`* | hestiacp |
| HC-46 | Certificate | `data/users/<u>/ssl/<d>.{crt,key,ca,pem}`; `web.conf SSL`; copies in `~/conf/web/<d>/ssl/` | domain | `certificates/<id>.json`; `/etc/xpanel/ssl/<id>/` | rewrite (the reader's job file hands the pair to the state step, which installs and binds it) | carried; one the host refuses `not-carried`; an expired one carried as it is and named (`certificate-expired`), unless a newer one names the domain | `certificate` same; check `certificate` (served fingerprint) | hestiacp |
| HC-47 | Renewal | `LETSENCRYPT='yes'` on web and mail domains | certificate | `auto_renew`, AutoSSL | rewrite: set `auto_renew` | gap (G17) | `certificate` converted | hestiacp |

### 4.5 Mail

| # | Object | Source | Linked by | xPanel | Method | Import today | Check | Read |
|---|---|---|---|---|---|---|---|---|
| HC-48 | Mail domain | `mail.conf` (ANTISPAM, ANTIVIRUS, DKIM, DKIM_SELECTOR, CATCHALL, RATE_LIMIT, WEBMAIL, SSL, LETSENCRYPT); `~/conf/mail/<d>/`, linked from `/etc/exim4/domains/<d>` | domain | `mail/<d>/` | generate | carried | `domain` | hestiacp |
| HC-49 | Mailbox | `mail/<d>.conf` ACCOUNT, QUOTA (MB or unlimited), SUSPENDED; `~/conf/mail/<d>/passwd` (Dovecot passwd-file, `{BLF-CRYPT}`, quota in field 7; a suspended box has a placeholder hash) | domain | `users/<id>.json`; `/etc/dovecot/xpanel/domains/<d>.passwd` | hash; generate the passwd file | carried; named `mailbox-suspended` | `mailbox` same; `quota` same | hestiacp |
| HC-50 | Maildir | `~/mail/<d>/<l>/` (owner `<u>:mail`, 0770); `~/mail` root:root 0751 | mailbox | `~/mail/<d>/<l>/` | keep the path; chown to the account; modes 0700 | carried (copy) | check `mailbox` count | hestiacp |
| HC-51 | Folders | modified UTF-7, `.` separator; `subscriptions` | mailbox | same | keep (F5 for the index files) | carried | check `mailbox` | hestiacp |
| HC-52 | Forwarders | `ALIAS`, `FWD`, `FWD_ONLY`; `~/conf/mail/<d>/{aliases,fwd_only}` | mailbox | `forwarders.json` | rewrite | carried | `forwarder` | hestiacp |
| HC-53 | Catch-all | `CATCHALL`; `*@<d>` in `aliases` | domain | `default-addresses.json` | rewrite | carried, or named `default-address-skipped` | `forwarder` | hestiacp |
| HC-54 | Autoresponder | `AUTOREPLY`; `data/users/<u>/mail/<l>@<d>.msg`; `~/conf/mail/<d>/autoreply.<l>.msg` | mailbox | `autoresponders.json` | rewrite | named `autoresponder-not-imported` | `autoresponder` | hestiacp |
| HC-55 | DKIM | `data/users/<u>/mail/<d>.{pem,pub}`; `~/conf/mail/<d>/{dkim.pem,selector}`; selector `mail` | domain | `/etc/opendkim/keys/`, `signing.json`; `dkim_selector` | rewrite: the key and selector stay, so the published record stays valid | carried | *`dkim`* | hestiacp |
| HC-56 | Spam, antivirus | `ANTISPAM`, `ANTIVIRUS` per domain | domain | `spam-policies.json` | rewrite | gap | *`spam`* | hestiacp |
| HC-57 | Sieve | none on the guest | mailbox | `~/mail/<d>/<l>/sieve/` | - | - | - | hestiacp |
| HC-58 | Webmail data | Roundcube database `roundcube` in the same MariaDB (tables users, contacts, contactgroups, identities, responses); connection in `/etc/roundcube/config.inc.php` (holds a password; not read) | mailbox | contacts to Radicale; identities to xMail state | rewrite (G3) | gap | *`webmail`* | hestiacp |

### 4.6 Databases, FTP, cron and the rest

| # | Object | Source | Linked by | xPanel | Method | Import today | Check | Read |
|---|---|---|---|---|---|---|---|---|
| HC-59 | Database | `db.conf` (DB, DBUSER, HOST, TYPE, CHARSET); data in `/var/lib/mysql/` | account | `databases/mariadb/<db>.json` | keep; rename-table when the name cannot stay (SERVER-MIGRATION 17.1) | carried; named `database-renamed` | `database` same or converted | hestiacp |
| HC-60 | Schema objects | view, procedure, function, trigger, event and one MyISAM table in `hdb1_main` | database | same | keep; on a rename recreate from `SHOW CREATE` | carried (the stream dumps routines and events) | check `database` counts | hestiacp |
| HC-61 | Database user | `db.conf DBUSER`, `MD5`; rows `@'%'` and `@localhost`, `mysql_native_password` | database | `databases/mariadb/users/<user>.json` | hash | carried | `database-user` same | hestiacp |
| HC-62 | Users made beside the panel | `hdb1_ro@localhost` with SELECT only | database | users json | hash | carried (stream `hestia/grants.sql`) | `grant` | hestiacp |
| HC-63 | Hosts | `%` on every panel user | database user | `account.json database_remote_access` | rewrite (G9) | named `remote-mysql-hosts` | `grant` converted | hestiacp |
| HC-64 | Collations | server default `utf8mb4_unicode_520_ci`; schemas `utf8mb4_uca1400_ai_ci` (MariaDB 11 and newer only) | database | same server | keep (F7) | named `database-collations` | - | hestiacp |
| HC-65 | PostgreSQL | service inactive | - | - | - | named `postgresql-unsupported` | - | hestiacp |
| HC-66 | FTP users | extra `/etc/passwd` rows sharing the account's uid (`<u>_uploader`, `<u>_docs`; home = the folder; yescrypt); `web.conf FTP_USER`, `FTP_MD5`, `FTP_PATH`; vsftpd | domain | `users/<id>.json` (`services.ftp`, `ftp_dir`); `pureftpd.passwd` | hash; the rows go at cleanup, never with `userdel -r` | carried with its old name (`ftp_login`); else named `ftp-account-renamed` | `ftp` same | hestiacp |
| HC-67 | Cron | `cron.conf` (JOB, MIN, HOUR, DAY, MONTH, WDAY, CMD, SUSPENDED); `/var/spool/cron/crontabs/<u>`; `CRON_REPORTS` | account | `cron.json`, systemd units | generate; the spool goes to the quarantine | runs again once verified (18.3 phase 4); the others named | `cron` converted | hestiacp |
| HC-68 | Backups | `/backup/<u>.<date>.tar` (outside the home); `backup.conf` | account | no record | rename into the home (G2) | gap | *`backup`* | hestiacp |
| HC-69 | Firewall | `/usr/local/hestia/data/firewall/rules.conf`, unit `hestia-iptables` | server | xPanel's firewall settings | rewrite the server rules | gap (server) | - | hestiacp |
| HC-70 | History | `history.log`, `stats.log` | account | none | drop: to the quarantine | - | - | hestiacp |

Retired at cleanup: `/usr/local/hestia`; units `hestia`, `hestia-iptables`, `exim4` (and `exim4-base.timer`), `named`,
`vsftpd`, `php8.5-fpm` pools of the sites; `/etc/exim4/domains`, everything in `/etc/nginx/conf.d` (the sites, the
server IP's own site with its certificate in `/usr/local/hestia/ssl`, `main/`, the `.inc` files: xPanel's nginx reads
every `conf.d/*.conf`), `/etc/apache2/conf.d` and the `hestia-*` Apache modules, `/etc/dovecot` (every file its own,
its certificate in `/usr/local/hestia/ssl` and its passwd files in `/etc/exim4` named; the installer has Dovecot's
package lay its own back before its package install, whose Dovecot packages write into `conf.d`), `/etc/php/*/fpm/pool.d/<d>.conf`,
`/etc/roundcube` (after HC-58); package sources
`hestia.list`, `nginx.list`, `apache2.list`. Kept: `mariadb.list` (F7) and `php.list` (the same `ppa:ondrej/php`
xPanel uses, `install.sh:246`). HestiaCP's own `apache2.conf` reads `conf.d` and no `sites-enabled`; xPanel writes
the Debian one (`debian_apache_main`), as it writes `httpd.conf` on Enterprise Linux.

## 5. CyberPanel (3.0 build 22, Ubuntu 22.04)

Records: MariaDB database `cyberpanel`. One panel user owns websites; each website has its own Linux user and home.
Stack: OpenLiteSpeed with lsphp 7.4-8.6, Postfix and Dovecot with MySQL maps, PowerDNS `gmysql`, Pure-FTPd (MySQL),
MariaDB 10.11.20, OpenDKIM, firewalld, user and group quotas.

### 5.1 Identity and ownership

| # | Object | Source | Linked by | xPanel | Method | Import today | Check | Read |
|---|---|---|---|---|---|---|---|---|
| CY-01 | Site user | `/etc/passwd` `<prefix><4 digits>` (uid 1003-1013, `/bin/bash`, shadow locked); `websiteFunctions_websites.externalApp` | website | `account.json` (one account per website) | rewrite uid (F1); keep the login (valid under F2) | carried (the reader names the account after the domain) | `account` converted | cyberpanel |
| CY-02 | Panel user | `loginSystem_administrator` (userName, password bcrypt, type, owner, state, initWebsitesLimit, acl_id; secrets token, api, secretKey, twoFA) | websites (`admin_id`) | none for a user that owns several sites | drop the login; carry the bcrypt hash to each site account it owns | named `password-not-kept` when no hash is kept | `owner` | cyberpanel |
| CY-03 | Reseller | `loginSystem_acl` row `reseller`; `owner` of panel users | panel users | `resellers/<r>/reseller.json`; `owner_id` of its accounts | rewrite (G16) | gap (`owner_id` always none) | `owner` | cyberpanel |
| CY-04 | Permissions | `loginSystem_acl` (permission columns and a JSON config) | panel user | reseller `acl`, feature list | rewrite | gap | `feature` | cyberpanel |
| CY-05 | Home | `/home/<domain>/` (`public_html`, `logs` root:nogroup, `backup`, `.ssh`) | website | `/home/<u>` | rename `/home/<domain>` to `/home/<u>` | carried (copy) | check `site` | cyberpanel |
| CY-06 | Shell, SSH keys | `/bin/bash`; `/home/<domain>/.ssh/authorized_keys` (3 keys) | website | `shell`; `~/.ssh` | rewrite the shell (F9); keep the keys | gap (shell) | `shell`, *`ssh-key`* | cyberpanel |
| CY-07 | Suspension | `state` 0 of `websiteFunctions_websites` and of `websiteFunctions_childdomains` | website | `domains/<d>.json suspended` | rewrite | named `site-suspended` | `domain` | cyberpanel |

### 5.2 Package and limits

| # | Object | Source | Linked by | xPanel | Method | Import today | Check | Read |
|---|---|---|---|---|---|---|---|---|
| CY-08 | Package | `packages_package` (diskSpace, bandwidth, emailAccounts, `dataBases`, ftpAccounts, allowedDomains, allowFullDomain, enforceDiskLimits, admin_id) | website `package_id` | `server/plans/<id>.json`, or the reseller's plans when `admin_id` is a reseller | generate | gap: the reader takes no package limits | `limit` rows | cyberpanel |
| CY-09 | Resource limits | memoryLimitMB, cpuCores, ioLimitMBPS, inodeLimit, maxConnections, procSoftLimit, procHardLimit | plan | `resources.memory`, `cpu`, `io`, `procs` | rewrite | gap | `limit` | cyberpanel |
| CY-10 | Disk quota | `usrquota,grpquota`; usage only, no limits set | site user | plan `disk_mb` | keep (usage follows the new uid) | - | `limit` | cyberpanel |
| CY-11 | Mail limits | `emailPremium_*` | domain | none | drop | gap | `limit` not-carried | cyberpanel |

### 5.3 Web, DNS and certificates

| # | Object | Source | Linked by | xPanel | Method | Import today | Check | Read |
|---|---|---|---|---|---|---|---|---|
| CY-12 | Website | `websiteFunctions_websites` (domain, adminEmail, phpSelection, ssl, state, externalApp, package_id, admin_id) | panel user | `primary_domain`; `domains/<d>.json kind=primary` | keep | carried | `domain` | cyberpanel |
| CY-13 | Child domains | `websiteFunctions_childdomains` (domain, path, ssl, phpSelection, master_id); paths inside `public_html` or elsewhere in the home (`sites/addon2`) | website | `kind=addon` or `subdomain`, relative `doc_root` | keep | carried; named `docroot-outside-home` | `domain` | cyberpanel |
| CY-14 | Aliases | `websiteFunctions_aliasdomains`; vhost `vhAliases` | website | `kind=alias` | keep | carried | `domain` | cyberpanel |
| CY-15 | Vhost | `/usr/local/lsws/conf/vhosts/<d>/vhost.conf` (docRoot, vhAliases, lsphp `extprocessor`, `phpIniOverride`, rewrite and `autoLoadHtaccess`, keyFile, certFile, logs); listeners in `/usr/local/lsws/conf/httpd_config.conf` | domain | nginx `site.conf`, or xPanel's OpenLiteSpeed `vhconf.conf` | generate | carried (read) | check `site` | cyberpanel |
| CY-16 | PHP | `phpSelection`; lsphp socket | domain | `domains/<d>.json php` | rewrite | carried (`php-version-*`) | `domain` | cyberpanel |
| CY-17 | PHP overrides | `phpIniOverride` (`php_admin_value open_basedir`); `.user.ini`, `.htaccess` | domain | `userdata user_ini` | rewrite | gap (`phpIniOverride`) | *`php-setting`* | cyberpanel |
| CY-18 | Rewrite rules, contexts | `rewrite` and `context` blocks of `vhost.conf` | domain | `userdata` includes | rewrite | gap | *`web-config`* | cyberpanel |
| CY-19 | Logs | `/home/<d>/logs/<d>.access_log`, `error_log` (root:nogroup) | domain | `/var/log/xpanel/accounts/<u>/nginx/` | rename | gap | *`log`* | cyberpanel |
| CY-20 | Zone | `cyberpanel.domains`, `records` (A, CNAME, MX, SOA, TXT) | website | `zones/<d>.json`; zone file | generate | carried; named `zone-skipped` | `zone` | cyberpanel |
| CY-21 | DNSSEC | `cryptokeys`, `domainmetadata` (0 rows) | zone | PowerDNS key store | `pdnsutil export-zone-key`, then `import-zone-key` (G8) | gap | `zone` | cyberpanel |
| CY-22 | Certificate | `/etc/letsencrypt/live/<d>/{fullchain,privkey}.pem` (nobody); referenced by `vhost.conf` | domain | `certificates/<id>.json`; `/etc/xpanel/ssl/<id>/` | rewrite | carried | `certificate` | cyberpanel |
| CY-23 | Renewal | acme.sh in `/root/.acme.sh` with root cron lines; `/usr/local/CyberCP/plogical/renew.py` | certificate | `auto_renew`, AutoSSL | rewrite | gap (G17) | `certificate` converted | cyberpanel |

### 5.4 Mail

| # | Object | Source | Linked by | xPanel | Method | Import today | Check | Read |
|---|---|---|---|---|---|---|---|---|
| CY-24 | Mail domain | `e_domains` | website | `mail/<d>/` | generate | carried | `domain` | cyberpanel |
| CY-25 | Mailbox | `e_users` (email, password `{CRYPT}` bcrypt, `mail=maildir:/home/vmail/<d>/<l>/Maildir`, DiskUsage) | domain | `users/<id>.json`; Dovecot passwd | hash | carried | `mailbox` | cyberpanel |
| CY-26 | Quota | no per-mailbox quota | mailbox | `mailbox_quota_mb` from the plan | rewrite | named `mail-quota-unknown` | `quota` converted | cyberpanel |
| CY-27 | Maildir | `/home/vmail/<d>/<l>/Maildir/` (owner `vmail`, uid 5000; `.Archive`, `.Sent`); log `/home/vmail/dovecot-deliver.log` | mailbox | `~/mail/<d>/<l>/` | rename the inner `Maildir` into the account (same filesystem `/home`); chown | carried (copy, `child-vmail`); in place gap (G1) | check `mailbox` count | cyberpanel |
| CY-28 | Sieve | `/home/vmail/<d>/<l>/sieve/*.sieve`, `.dovecot.sieve`; `wm_sieve_rules` (1 row) | mailbox | `filters.json`; xPanel writes the Sieve files | rewrite (G6) | rules and autoresponder | `mail-filter` | cyberpanel |
| CY-29 | Forwarders | `e_forwardings` (source, destination; a row to itself keeps a copy) | mailbox | `forwarders.json` | rewrite | named `forwarder-keeps-copy`, `forwarder-unsafe`, `forwarder-skipped` | `forwarder` | cyberpanel |
| CY-30 | Catch-all, pipes, patterns | `e_catchall`; `@<d>` source rows; `e_pipeprograms`; `e_pattern_forwarding` | domain | `default-addresses.json`; pipes not carried | rewrite; drop pipes | named `default-address-skipped`, `forwarder-unsafe` | `forwarder` | cyberpanel |
| CY-31 | DKIM | `/etc/opendkim/keys/<zone>/default.{private,txt}`; KeyTable, SigningTable (selector `default`) | domain | `/etc/opendkim/keys/`, `signing.json` | rewrite the tables; keep the keys | not verified | *`dkim`* | cyberpanel |
| CY-32 | Webmail data | `wm_contacts`, `wm_contact_groups`, `wm_settings`, `wm_sieve_rules`, `wm_sessions` in `cyberpanel` | mailbox | Radicale contacts; xMail state | rewrite (G3) | gap | *`webmail`* | cyberpanel |
| CY-33 | Spam | no spam daemon installed | - | - | - | - | - | cyberpanel |

### 5.5 Databases, FTP, cron and the rest

| # | Object | Source | Linked by | xPanel | Method | Import today | Check | Read |
|---|---|---|---|---|---|---|---|---|
| CY-34 | Database | `databases_databases` (dbName, dbUser, website_id); `/var/lib/mysql/` | website | `databases/mariadb/<db>.json` | keep, or rename-table | carried | `database` | cyberpanel |
| CY-35 | Database user | `databases_databasesusers`; `mysql.user` | database | users json | hash | carried (stream `SHOW GRANTS`); a backup alone: `grants-not-in-backup` | `database-user`, `grant` | cyberpanel |
| CY-36 | Routines, events | in the schema | database | same | keep | carried (stream); a backup alone: `routines-not-dumped` | check `database` counts | cyberpanel |
| CY-37 | FTP | table `users` (User, Password sha512crypt, Uid, Gid, Dir, QuotaSize, Status, domain_id) | website | `users/<id>.json`; `pureftpd.passwd` | hash | carried with its old name (`<owner>_<name>`); named `ftp-account-skipped` | `ftp` | cyberpanel |
| CY-38 | Cron | `/var/spool/cron/crontabs/<site user>` (with MAILTO and `@daily`) | website | `cron.json` | generate | runs again once verified (18.3 phase 4); the others named, `cron-variable-skipped` | `cron` | cyberpanel |
| CY-39 | WordPress, Git | `websiteFunctions_wpsites`, `websiteFunctions_gitlogs` | website | `web/apps.json`, `git.json` | rewrite | gap | *`app`* | cyberpanel |
| CY-40 | Backups | `/home/<d>/backup/` (inside the home); backup tables in `cyberpanel` | website | stay in the home | keep | - | - | cyberpanel |
| CY-41 | Bandwidth | root cron `findBWUsage`; counters in `cyberpanel` | website | `bandwidth.json` | rewrite | gap | *`bandwidth`* | cyberpanel |

Retired at cleanup: `/usr/local/CyberCP`, `/usr/local/lsws` (unless the OpenLiteSpeed engine is chosen), units `lscpd`,
`lshttpd`, `firewalld` (xPanel's firewall replaces it), root cron lines under `/usr/local/CyberCP/` and acme.sh's,
`/root/.acme.sh`, `/home/vmail` (after CY-27), the database `cyberpanel` (after CY-20, CY-32 and CY-41), source
`lst_debian_repo.list`. Kept, settings replaced: `postfix`, `dovecot`, `opendkim`, `pdns` (from `gmysql` to the BIND
backend), `pure-ftpd` (from MySQL to PureDB). Kept: `mariadb.sources` (F7).

## 6. Plesk (18.0.83, Ubuntu 24.04)

Records: MariaDB database `psa`, `/etc/psa/psa.conf`. One subscription is one account. Stack: Apache behind nginx,
Plesk PHP-FPM 8.3 and 8.4, Postfix, Dovecot 2.4, MariaDB 10.11.14 (distribution), BIND in `/var/named/run-root`.

### 6.1 Identity and ownership

| # | Object | Source | Linked by | xPanel | Method | Import today | Check | Read |
|---|---|---|---|---|---|---|---|---|
| PL-01 | Subscription user | `sys_users` (login, home, shell, account_id) and `/etc/passwd` (`psrc1ftp` uid 10000, `pwp1` 10001); group `psacln` (1003); the home's group `psaserv` | subscription | `account.json` | rewrite uid (F1); keep a valid login, rename otherwise (F2) | carried | `account` converted | plesk |
| PL-02 | Password | `accounts.type sym` in `psa`; `/etc/shadow` yescrypt | subscription | shadow | hash (from the shadow) | named `account-password-kept` | `account` same | plesk |
| PL-03 | Customer | `clients` type `client` (login, parent_id, status) | subscriptions (`domains.cl_id`) | none: nothing sits between an account and its reseller | drop the login; carry the contact | gap | `owner` | plesk |
| PL-04 | Reseller | `clients` type `reseller`; its `Templates` | customers | `resellers/<r>/reseller.json`, its plans | rewrite (G16) | gap | `owner` | plesk |
| PL-05 | Home | `/var/www/vhosts/<domain>/` (`httpdocs`, subdomain and site folders, `error_docs`, `logs`, `.php-ini`, `.php-version`, `.ssh`, `sites/custom-root/public`, `wildcard.<d>`) | subscription | `/home/<u>`, or `/var/www/vhosts/<u>` (F10) | rename | carried (copy) | check `site` | plesk |
| PL-06 | Shell, SSH keys | `sys_users.shell` (`/bin/bash` in the lab); `.ssh/authorized_keys` in the subscription root | subscription | `shell`; `~/.ssh` | rewrite (F9); keep | gap (shell) | `shell`, *`ssh-key`* | plesk |
| PL-07 | Suspension | `domains.status` 16; `clients.status` | subscription | `status` | rewrite | named `account-suspended`, `site-suspended` | `account` | plesk |

### 6.2 Service plan and limits

| # | Object | Source | Linked by | xPanel | Method | Import today | Check | Read |
|---|---|---|---|---|---|---|---|---|
| PL-08 | Service plan | `Templates`, `TmplData`, `PlansSubscriptions`, `Subscriptions` | subscription | `server/plans/<id>.json` | generate | carried (the dump's `limits-and-permissions`) | `limit` rows | plesk |
| PL-09 | Limits | `SubscriptionProperties.limitsId` to `Limits` (disk_space, max_traffic, max_box, max_db, max_dom_aliases, max_maillists, max_mn, max_site, max_subdom, max_subftp_users, max_wu, mbox_quota, expiration, WP Toolkit limits) | subscription | plan caps, resources, `default_mailbox_quota_mb` | rewrite; `expiration`, `max_wu` and WP Toolkit limits dropped | partly carried (mailbox quota default is fixed at 1024 MB, `cpanel_imports.rs:1236`) | `limit` | plesk |
| PL-10 | Permissions | `SubscriptionProperties.permissionsId` to `Permissions` (`manage_*`, `ext_permission_*`) | subscription | feature list | rewrite | gap | `feature` | plesk |
| PL-11 | Mail send limits, overuse | `SubscriptionProperties` outgoing limits, `Overuse*` | subscription | none | drop | gap | `limit` not-carried | plesk |

### 6.3 Web

| # | Object | Source | Linked by | xPanel | Method | Import today | Check | Read |
|---|---|---|---|---|---|---|---|---|
| PL-12 | Main site | `domains` (htype `vrt_hst`) and `hosting` (www_root `httpdocs`, php, php_handler_id, ssl, cgi, webstat, certificate_id, phpSettingsId) | subscription | `kind=primary`, `doc_root` `httpdocs` | keep | carried (`www-root`) | `domain` | plesk |
| PL-13 | Other sites, subdomains | `domains.webspace_id`, `parentDomainId`; folders in the subscription root | subscription | `kind=addon`, `subdomain` | keep | carried | `domain` | plesk |
| PL-14 | Aliases | `domain_aliases` (name, dom_id, mail, web and dns flags, seoRedirect) | domain | `kind=alias` | keep | carried (`domain-alias`, `seo-redirect`) | `domain` | plesk |
| PL-15 | Forwarding | `domains.htype std_fwd` and `forwarding` (lab: 301 to a path) | domain | `redirect` | rewrite | carried; named `redirect-not-imported`, `redirect-path-not-kept` | `domain` | plesk |
| PL-16 | Wildcard | wildcard subdomain, folder `wildcard.<d>` | domain | `wildcard`, `wildcardDocRoot` | keep | carried; `wildcard-docroot` for a folder outside the home, `wildcard-php-version` | `domain` | plesk |
| PL-17 | PHP | `hosting.php_handler_id` (`plesk-php84-fpm`); `.php-version`; pool `/opt/plesk/php/<v>/etc/php-fpm.d/<d>.conf` (user `<u>`, group `psacln`) | domain | `php`; xPanel's pool | rewrite | carried | `domain` | plesk |
| PL-18 | PHP settings | `PhpSettingsParameters` (disable_functions, error_reporting, open_basedir, `pm.*`); `/var/www/vhosts/system/<d>/etc/php.ini`; `.php-ini` | domain | `domains/<d>.json php`; a value not every site of that PHP version has goes to the `.user.ini` of the site's folder | rewrite | carried; `pm.*` named `php-settings-not-carried` | *`php-setting`* | plesk |
| PL-19 | Web server settings | `WebServerSettingsParameters` (nginxProxyMode, restrictFollowSymLinks); `system/<d>/conf/vhost.conf`, `vhost_ssl.conf`, `vhost_nginx.conf` (none in the lab); generated `httpd.conf`, `nginx.conf` | domain | `userdata` includes; generated `site.conf` | rewrite the custom files; generate the rest | named `web-config-not-imported`, `apache-files` | *`web-config`* | plesk |
| PL-20 | Protected folders | `protected_dirs` (path, realm, dom_id), `pd_users`; `/var/www/vhosts/system/<d>/pd/d..httpdocs@<name>` (MD5-crypt) | folder | `~/.htpasswds/<path>/passwd` and the `.htaccess` block | rewrite; hash only for a kept scheme (G12) | named `protected-directory-users`, `protected-directory-open` | *`protected-directory`* | plesk |
| PL-21 | Hotlink protection | `hotlink_prot`, `hotlink_friends` (empty) | domain | `edge/leech.json` | rewrite | gap | - | plesk |
| PL-22 | Error pages | `/var/www/vhosts/<d>/error_docs/` | domain | `web/extras.json` | rewrite, or keep the files | named `error-page-not-set` | - | plesk |
| PL-23 | Logs, statistics | `system/<d>/logs/{access_log,access_ssl_log,error_log,proxy_*}`; `system/<d>/statistics/`, `goaccess/`; `hosting.webstat` | domain | `/var/log/xpanel/accounts/<u>/`; `~/tmp/awstats` | rename the logs; drop the reports | named `plesk-stat` (its protected folder) | *`log`* | plesk |
| PL-24 | IP | `IP_Addresses` (ip_address, mask, iface, ssl_certificate_id, default_domain_id, ftps, status, public_ip_address, main); `ip_pool` shared | subscription | `ip-pool.json` | rewrite | carried (`ip-address`) | *`ip`* | plesk |

### 6.4 DNS, certificates and mail

| # | Object | Source | Linked by | xPanel | Method | Import today | Check | Read |
|---|---|---|---|---|---|---|---|---|
| PL-25 | Zone | `dns_zone`, `dns_recs` (NS, A, CNAME, MX, TXT, SRV; no other type in the lab) | domain | `zones/<d>.json` | generate | carried; named `dns-record-skipped` | `zone` | plesk |
| PL-26 | DNSSEC | the DNSSEC extension (not installed in the lab) | zone | PowerDNS key store | export and import the keys (G8) | gap | `zone` | docs |
| PL-27 | Certificate | `certificates` (key held in `psa`, cert_file names); `/usr/local/psa/var/certificates/scf*`; `hosting.certificate_id` | domain | `certificates/<id>.json` | rewrite | carried (`certificate-data`, `private-key`, `ca-certificate`) | `certificate` | plesk |
| PL-28 | Renewal | `/usr/local/psa/var/modules/letsencrypt/letsencrypt.sqlite3` | certificate | `auto_renew` | rewrite | gap (G17) | `certificate` | plesk |
| PL-29 | Mailbox | `mail` (mail_name, postbox, mail_group, autoresponder, spamfilter, virusfilter, mbox_quota in bytes, account_id); passwords `sym` only; Dovecot `passdb plesk`, quota from `mailbox_quota` | domain | `users/<id>.json` | set again (G11) | named `mailbox-password-not-kept` | `mailbox`, `quota` | plesk |
| PL-30 | Maildir | `/var/qmail/mailnames/<d>/<l>/Maildir/` (popuser), beside `.qmail` and `@attachments` | mailbox | `~/mail/<d>/<l>/` | rename the inner `Maildir` (refusal when `/var` and the home are on different filesystems) | carried (copy); in place gap (G1) | check `mailbox` count | plesk |
| PL-31 | Folder names | UTF-8 on disk (`mailbox_list_utf8 = yes`) | mailbox | modified UTF-7 | rename each folder; rewrite `subscriptions` (F4) | carried (copy) | check `mailbox` | plesk |
| PL-32 | Forwarders, aliases | `mail_redir`, `mail_aliases`, `mail.mail_group` | mailbox | `forwarders.json` | rewrite | carried (`forwarding-enabled`) | `forwarder` | plesk |
| PL-33 | Catch-all | `Parameters` through `DomainServices.parameters_id` (`nonexist_mail` catch or reject, `catch_addr`) | domain | `default-addresses.json` | rewrite | carried (`catch-all`) | `forwarder` | plesk |
| PL-34 | Autoresponder | `mail_resp` (subject, ans_freq, endDate, content_type), attachments | mailbox | `autoresponders.json`, `vacations/` | rewrite | carried; named `autoresponder-end-not-kept`, `autoresponder-subject-changed`, `autoresponder-limit` | `autoresponder` | plesk |
| PL-35 | Sieve | `/var/qmail/mailnames/<d>/<l>/{sieve/*.sieve,.dovecot.sieve}` | mailbox | `filters.json` | rewrite (G6) | rules and autoresponder | `mail-filter` | plesk |
| PL-36 | Spam | `spamfilter`, `spamfilter_preferences` (required_score, rewrite_header) | mailbox | `spam-policies.json` | rewrite | gap | *`spam`* | plesk |
| PL-37 | DKIM | `/etc/domainkeys/<d>/default` (root:popuser); `Parameters activeDkimSelector`, `domain_keys_sign` | domain | `/etc/opendkim/keys/`, `signing.json` | rewrite (the key and selector stay) | carried (`domain-keys`, `active-selector`) | *`dkim`* | plesk |
| PL-38 | Webmail data | Roundcube database `roundcubemail` (0 rows), `/usr/share/psa-roundcube` | mailbox | Radicale, xMail state | rewrite (G3) | gap | *`webmail`* | plesk |
| PL-39 | Mailing lists | Mailman (not installed): `/var/lib/mailman/lists/<list>/config.pck` | domain | `mailing-lists.json` | rewrite (G4) | carried; one whose file is not readable with its members and owners only | *`mailing-list`* | docs |

### 6.5 Databases, FTP, cron and the rest

| # | Object | Source | Linked by | xPanel | Method | Import today | Check | Read |
|---|---|---|---|---|---|---|---|---|
| PL-40 | Database | `data_bases` (name, type, dom_id, db_server_id); `DatabaseServers` (localhost:3306) | subscription | `databases/mariadb/<db>.json` | keep (capitals stay, decided 2026-12-19), or rename-table | carried | `database` | plesk |
| PL-41 | Database users | `db_users` (`sym`); `mysql.user` hosts `%`, `203.0.113.7`, `localhost` | database | users json; `database_remote_access` | hash (from `mysql.user`, never from `psa`); hosts per G9 | carried | `database-user`, `grant` | plesk |
| PL-42 | Remote database server | a `DatabaseServers` row other than localhost | database | not supported | drop | named `database-skipped` | `database` not-carried | docs |
| PL-43 | Extra FTP users | `/etc/passwd` rows sharing uid 10000 (`psrc1_uploader`, `psrc1_media`; home = the folder; `/bin/false`; yescrypt) | subscription | `users/<id>.json`; `pureftpd.passwd` | hash; the rows go at cleanup, never with `userdel -r` | carried with its old name; named `ftp-account-skipped` | `ftp` | plesk |
| PL-44 | Cron | `/var/spool/cron/crontabs/<u>`; `ScheduledTasks` | subscription | `cron.json` | generate | runs again once verified (18.3 phase 4); the others named, `scheduled-task-not-imported`, `cron-notify-not-imported`, `cron-off-at-source` | `cron` | plesk |
| PL-45 | WP Toolkit | `/usr/local/psa/var/modules/wp-toolkit/wp-toolkit.sqlite3` | domain | `web/apps.json` | rewrite | gap | *`app`* | plesk |
| PL-46 | Git | `/usr/local/psa/var/modules/git/git_db.db` | domain | `git.json` | rewrite | gap | *`app`* | plesk |
| PL-47 | Node.js | the Passenger lines of the site's web server files | domain | `runtime.json` (SERVER-MIGRATION 14.12) | rewrite | carried | `app` | plesk |
| PL-48 | Backups | `/var/lib/psa/dumps` (server and subscription dumps), `BackupsScheduled` | subscription | no record | rename the subscription's dumps into its home (G2) | gap | *`backup`* | plesk |
| PL-49 | Traffic | `DomainsTraffic` | domain | `bandwidth.json` | rewrite | gap | *`bandwidth`* | plesk |

Retired at cleanup: `/usr/local/psa`, `/opt/plesk/php` (once no site uses it), `/var/www/vhosts/system`, `/var/qmail`
(after PL-30), `/etc/domainkeys` (after PL-37), `/var/lib/plesk/mail`, `/var/named/run-root`; units `psa`, `sw-engine`,
`sw-cp-server`, `sw-collectd`, `plesk-php8*-fpm`, `plesk-*`, `named`, `imunify*`; the databases `psa`, `apsc`,
`roundcubemail` (after PL-38) and Plesk's phpMyAdmin database. Kept, settings replaced: `postfix`, `dovecot`.

## 7. cPanel (11.138.0.46, AlmaLinux 9.9)

No licence on the guest: `whmapi1`, `uapi` and `cpapi2` refuse, `cpsrvd` and `named` are inactive; `mariadb`, `pdns`,
`exim`, `dovecot` and `httpd` run. Everything below was read from files. Records: `/var/cpanel/users/<u>`,
`/var/cpanel/userdata/<u>/`, `/etc/trueuserowners`, `/etc/userdomains`. Stack: EA4 Apache 2.4.72, ea-php 8.3 and 8.4,
cPanel's Exim and Dovecot, PowerDNS reading `/var/named`, ProFTPD, MariaDB 10.11.20.

### 7.1 Identity, package and features

| # | Object | Source | Linked by | xPanel | Method | Import today | Check | Read |
|---|---|---|---|---|---|---|---|---|
| CP-01 | System user | `/etc/passwd` `<u>` (uid 1001, gid 1002, `/bin/bash`); shadow sha512crypt | account | `account.json` | rewrite uid (F1) | carried | `account` converted | cpanel |
| CP-02 | Password | shadow sha512crypt | account | shadow | hash | named `account-password-kept` | `account` same | cpanel |
| CP-03 | Owner | `/etc/trueuserowners` (`<u>: root`), `users/<u> OWNER`; `/var/cpanel/resellers` (empty in the lab) | account | `owner_id`; `resellers/<r>/reseller.json` | rewrite (G16) | gap: `owner_id` none; reseller files skipped | `owner` | cpanel |
| CP-04 | Home | `/home/<u>` 0711; `public_html` `<u>:nobody` 0750; `etc` `<u>:mail`; `mail` 0751; `www` link to `public_html`; `access-logs` link to the domain logs | account | `/home/<u>` | keep; the `access-logs` link goes to the quarantine | carried; named `access-logs-skipped` | check `site` | cpanel |
| CP-05 | Shell | `/bin/bash`; jailed accounts use `/usr/local/cpanel/bin/jailshell` | account | `shell` | rewrite (F9) | gap | `shell` converted | cpanel |
| CP-06 | SSH keys | `~/.ssh/authorized_keys` (1 key) and a public key file | account | same | keep | carried | *`ssh-key`* | cpanel |
| CP-07 | Suspension | `users/<u> SUSPENDED`; `/var/cpanel/suspended/<u>` | account | `status` | rewrite | named `account-suspended` | `account` | docs |
| CP-08 | Contact, locale | `CONTACTEMAIL`, `CONTACTEMAIL2`, `LOCALE` | account | `contact_email`; preferences | rewrite | carried (contact) | - | cpanel |
| CP-09 | Package | `PLAN=default` (the built-in default; `/var/cpanel/packages/` holds only `extensions`) | account | `server/plans/<id>.json` | generate | carried | `limit` rows | cpanel |
| CP-10 | Caps | `MAXADDON`, `MAXPARK`, `MAXSUB`, `MAXPOP`, `MAXSQL`, `MAXFTP`, `MAXLST` | plan | `caps` | rewrite | carried | `limit` | cpanel |
| CP-11 | Disk, bandwidth | `DISK_BLOCK_LIMIT`, `BWLIMIT` (0 means unlimited) | plan | `resources.disk_mb`, `bandwidth_mb_month` | rewrite | carried | `limit` | cpanel |
| CP-12 | Other limits | `MAX_EMAILACCT_QUOTA`, `MAX_EMAIL_PER_HOUR`, `MAXPASSENGERAPPS`, `MAX_TEAM_USERS` | plan | `default_mailbox_quota_mb`; none for the rest | rewrite the quota; drop the rest | gap | `limit` | cpanel |
| CP-13 | Feature list | `FEATURELIST=default`; `/var/cpanel/features/{default,disabled,Mail Only}` | account | `server/feature-lists/<id>.json` | rewrite | gap (the default list is used) | `feature` | cpanel |
| CP-14 | Flags | `HASCGI`, `HASDKIM`, `HASSPF`, `HASDMARC`, `UTF8MAILBOX`, `MAILBOX_FORMAT=maildir` | account | features, mail settings | rewrite | partly | `feature` | cpanel |
| CP-15 | IP, nameservers | `IP=`; `/etc/ips`; `/etc/wwwacct.conf` (ADDR, ADDR6, NS to NS4) | account, server | `ip-pool.json`; `server/settings.json` | rewrite | carried (IP) | *`ip`* | cpanel |
| CP-16 | Disk quota | XFS `uquota` on `/`; usage only, no limit | account | plan `disk_mb` | keep (usage follows the new uid) | - | `limit` | cpanel |

### 7.2 Web, DNS and certificates

| # | Object | Source | Linked by | xPanel | Method | Import today | Check | Read |
|---|---|---|---|---|---|---|---|---|
| CP-17 | Domain map | `userdata/<u>/main` (main_domain; addon_domains as addon to subdomain; parked_domains; sub_domains); `/etc/userdomains` | account | `domains/*.json` kinds | keep | carried | `domain` | cpanel |
| CP-18 | Domain file | `userdata/<u>/<d>` (documentroot, serveralias, ip, phpversion `ea-php83`, hascgi, phpopenbasedirprotect); `<d>_SSL`; `.cache` files | domain | `domains/<d>.json` | keep the roots (`public_html/<sub>`, `/home/<u>/<addon>`) | carried | `domain` | cpanel |
| CP-19 | Wildcard | `userdata/<u>/*.<sub>` or `_wildcard_.<sub>` file | domain | `wildcard`, `wildcardDocRoot` | keep | carried; `wildcard-docroot` for a folder outside the home, `wildcard-php-version` | `domain` | cpanel |
| CP-20 | Redirects | `.htaccess` rewrite rules (cPanel keeps redirects there) | site | `web/extras.json`, or the `.htaccess` as it is | keep | carried (the file) | check `site` | docs |
| CP-21 | PHP | `phpversion`; `<d>.php-fpm.yaml` (only `_is_present` in the lab); `/opt/cpanel/ea-php83/root/etc/php-fpm.d/<d>.conf`; `.user.ini`, `php.ini` in the roots | domain | `php`; generated pool | rewrite | carried (`php-version-installable`, `php-version-not-built`, `htaccess-php-*`) | `domain` | cpanel |
| CP-22 | Custom includes | `/etc/apache2/conf.d/userdata/{std,ssl}/2_4/<u>/<d>/*.conf` (none in the lab) | domain | `userdata` includes | rewrite | named `web-config-not-imported` | *`web-config`* | cpanel |
| CP-23 | Protected folders | `~/.htpasswds/<path>/passwd` (two in the lab) and `.htaccess` | folder | same layout | keep | carried | *`protected-directory`* | cpanel |
| CP-24 | Hotlink | `.htaccess` `HTTP_REFERER` rules (none in the lab) | site | `edge/leech.json` | rewrite | carried, or named `leech-protection-unreadable` | - | cpanel |
| CP-25 | Error pages | `public_html/404.shtml` | site | `web/extras.json` | rewrite | named `error-page-not-set` | - | cpanel |
| CP-26 | Logs | `/etc/apache2/logs/domlogs/<d>`, `<d>-ssl_log` (root:`<u>` 0640), `domlogs/<u>/`; `~/logs` (archives) | domain | `/var/log/xpanel/accounts/<u>/nginx/` | rename | gap | *`log`* | cpanel |
| CP-27 | Statistics | `~/tmp/{awstats,webalizer,analog,webalizerftp}` | domain | `~/tmp/awstats`, `~/tmp/webalizer` | keep | carried | - | cpanel |
| CP-28 | Bandwidth | `/var/cpanel/bandwidth/<u>.sqlite` (bandwidth_5min, bandwidth_hourly, bandwidth_daily, domains) | account | `bandwidth.json` | rewrite | gap (`pkgacct --skipbwdata`; `bandwidth` skipped) | *`bandwidth`* | cpanel |
| CP-29 | Zone | `/var/named/<zone>.db` (A, CNAME, MX, NS, SOA, SRV, TXT in the lab); `.bak` copies | domain | `zones/<d>.json` | generate | carried | `zone` | cpanel |
| CP-30 | Wildcard record | `*.<sub>` names in the zone | zone | `zones/<d>.json` | keep | carried | `zone` | cpanel |
| CP-31 | DNSSEC | `/var/cpanel/pdns/dnssec.db` (PowerDNS `bind-dnssec` schema; 0 keys) | zone | `/var/lib/powerdns/dnssec/bind-dnssec-db.sqlite3` | rename after a schema check (G8) | gap | `zone` | cpanel |
| CP-32 | Certificates | `~/ssl/{keys,certs,csrs,ssl.db}`; installed `/var/cpanel/ssl/apache_tls/<d>/{certificates,combined}` (3 domains); service certificates `/var/cpanel/ssl/{cpanel,dovecot,exim,ftp}` | domain | `certificates/<id>.json`; SSL store | rewrite | carried | `certificate` | cpanel |
| CP-33 | AutoSSL | `/var/cpanel/autossl.json` (provider Let's Encrypt), `/var/cpanel/autossl_problems.sqlite` | certificate | `auto_renew`, AutoSSL | rewrite | gap (G17) | `certificate` | cpanel |

### 7.3 Mail

| # | Object | Source | Linked by | xPanel | Method | Import today | Check | Read |
|---|---|---|---|---|---|---|---|---|
| CP-34 | Mailbox | `~/etc/<d>/passwd` (local:x:uid:gid::maildir:home), `~/etc/<d>/shadow` (sha512crypt; a disabled box is locked), `~/etc/<d>/quota` (bytes), `@pwcache` | domain | `users/<id>.json`; Dovecot passwd | hash | carried | `mailbox`, `quota` | cpanel |
| CP-35 | Maildir | `~/mail/<d>/<l>/`, already xPanel's path; links `~/mail/.<l>@<d with _>` | mailbox | `~/mail/<d>/<l>/` | keep; the links go to the quarantine | carried | check `mailbox` count | cpanel |
| CP-36 | Default inbox | `~/mail/{cur,new,tmp,.Sent,.Drafts,.Junk,.Trash}`, the account's own address | account | `~/mail/<primary>/<u>/` | rename into a mailbox `<u>@<primary>`; password set again | carried (`passwordResetRequired`) | `mailbox` converted | cpanel |
| CP-37 | Folder names | UTF-8 on disk (`UTF8MAILBOX=1`), `.` separator; `subscriptions` | mailbox | modified UTF-7 | rename each folder; rewrite `subscriptions` (F4) | carried (copy) | check `mailbox` | cpanel |
| CP-38 | Dovecot files | `dovecot.index*`, `dovecot-uidlist`, `dovecot-uidvalidity*`, `maildirsize`, `dovecot-quota`, `dovecot-keywords` | mailbox | - | F5 | partly (indexes dropped, keywords kept) | - | cpanel |
| CP-39 | Forwarders | `/etc/valiases/<d>` (`address: target,target`) | mailbox | `forwarders.json` | rewrite | carried | `forwarder` | cpanel |
| CP-40 | Catch-all | `*:` line in `/etc/valiases/<d>` | domain | `default-addresses.json` | rewrite | carried, or named `default-address-skipped` | `forwarder` | cpanel |
| CP-41 | Filters | `~/etc/<d>/<l>/filter.yaml` and `filter` (Exim filter); `/etc/vfilters/<d>` (empty in the lab) | mailbox, domain | `filters.json` | rewrite (G6) | `filter.yaml` as rules; Exim lines without one named `filters-not-imported` | `mail-filter` | cpanel |
| CP-42 | Autoresponder | `~/.autorespond/<address>` (headers and body), `<address>.json` (interval, start, stop) | mailbox | `autoresponders.json` | rewrite | carried | `autoresponder` | cpanel |
| CP-43 | DKIM | `/var/cpanel/domain_keys/private/<d>` (root:mail); the public key in the zone | domain | `/etc/opendkim/keys/`, `signing.json` | rewrite | carried, or named `dkim-keys-not-imported` | *`dkim`* | cpanel |
| CP-44 | Spam | `~/.spamassassin/user_prefs`, `.spamassassinenable`, `.spamassassinboxenable` | account | `spam-policies.json` | rewrite | gap | *`spam`* | cpanel |
| CP-45 | Calendars, contacts | `~/.caldav/<principal>/{calendar,addressbook,.metadata}` (one per mailbox and one for the login) | mailbox | `~/.caldav/collection-root/<principal>/` | rename into `collection-root`; rewrite the metadata (G3) | gap | *`dav`* | cpanel |
| CP-46 | Webmail data | Roundcube per mailbox `~/etc/<d>/<l>.rcube.db` (none on the guest) | mailbox | Radicale, xMail state | rewrite (G3) | gap | *`webmail`* | docs |
| CP-47 | Mailing lists | `/usr/local/cpanel/3rdparty/mailman/lists/<list>_<d>` and archives (only the site list `mailman` in the lab) | domain | `mailing-lists.json` | rewrite (G4) | carried; one whose file is not readable named `mailing-list-skipped` | *`mailing-list`* | cpanel |
| CP-48 | BoxTrapper | `~/etc/<d>/<l>/boxtrapper/` | mailbox | `mailboxes/<address>/boxtrapper.json` | rewrite | gap | - | docs |

### 7.4 Databases, FTP, cron and the rest

| # | Object | Source | Linked by | xPanel | Method | Import today | Check | Read |
|---|---|---|---|---|---|---|---|---|
| CP-49 | Database map | `/var/cpanel/databases/<u>.json` (MYSQL dbs, dbusers), `grants_<u>.yaml`, `dbindex.db.json`; `/var/lib/mysql/` | account | `databases/mariadb/<db>.json` | keep, or rename-table | carried | `database` | cpanel |
| CP-50 | Database users | `mysql.user`: the login and `<u>_*`, `mysql_native_password`; hosts `localhost`, the server's IP, the server's hostname, `203.0.113.7` | database | users json; `database_remote_access` | hash; hosts per G9 | carried; named `remote-mysql-hosts` | `database-user`, `grant` | cpanel |
| CP-51 | Grants | `mysql.db` rows (escaped names such as `<u>\_shop`), per host | database user | grants | keep | carried | `grant` | cpanel |
| CP-52 | FTP | `/etc/proftpd/<u>` (`login@domain`, sha512crypt, uid 1001, home = the folder, `/bin/ftpsh`; `<u>_logs` pointing at the domain logs; anonymous `ftp` in `public_ftp`); `passwd.vhosts` | account | `users/<id>.json`; `pureftpd.passwd` | hash; drop `<u>_logs` and the anonymous login | carried, the account's own name too | `ftp` | cpanel |
| CP-53 | Cron | `/var/spool/cron/<u>` (MAILTO lines, `@daily`) | account | `cron.json` | generate | runs again once verified (18.3 phase 4); the others named, `cron-variable-skipped`, `cron-source-program` | `cron` | cpanel |
| CP-54 | Backups | `~/backup-<date>_<u>.tar.gz` in the home; `/var/cpanel/backups/config` absent | account | stays in the home | keep | - | - | cpanel |
| CP-55 | Applications | Passenger apps (`MAXPASSENGERAPPS`), `userdata/<u>/applications.json` (absent), Git Version Control, WP Toolkit (`wp-toolkit-cpanel.repo` present) | account | `runtime.json` for the applications (SERVER-MIGRATION 14.12), `git.json` | rewrite | applications carried; the rest: gap | `app` | docs |
| CP-56 | Team users | `MAX_TEAM_USERS`; `/var/cpanel/team/<u>` | account | `team.json` | rewrite | gap (`team` skipped) | - | docs |
| CP-57 | PostgreSQL | not set up | - | - | - | named `postgresql-unsupported` | - | docs |

Retired at cleanup: `/usr/local/cpanel`, `/var/cpanel` (after CP-28, CP-31, CP-33 and CP-49 are carried), `/etc/proftpd`,
`/etc/valiases`, `/etc/vfilters`, cPanel's Exim and Dovecot packages, `cpanel-pdns` settings, EA4 Apache (unless the
Apache engine keeps the system's `httpd`), `/opt/cpanel/ea-php*` (once no site uses them); units `cpanel`, `cpsrvd`,
`tailwatchd`, `cpanel-onboot`, `cpanelquotaonboot`, `queueprocd`, `cpdavd`, `cphulkd`, `imunify*`; sources `EA4.repo`,
`cpanel-plugins.repo`, `wp-toolkit-cpanel.repo`, `imunify*.repo`. Kept: `MariaDB1011.repo` (F7).

## 8. DirectAdmin and a server with no panel (not read on a server)

This table is DirectAdmin's documented layout, written before a lab server had the panel. What was read on that server
since is in SERVER-MIGRATION.md: the accounts in 18.4.1, the panel and the servers it compiles in 18.9.

### 8.1 DirectAdmin

| # | Object | Source | Linked by | xPanel | Method | Import today | Check | Read |
|---|---|---|---|---|---|---|---|---|
| DA-01 | System user, login | `/etc/passwd` `<u>`; `/usr/local/directadmin/data/users/<u>/user.conf` (usertype, creator, package, ip, ns1, ns2, email, suspended) | account | `account.json` | rewrite uid (F1) | carried | `account` | docs |
| DA-02 | Reseller, admin | `data/users/<r>/users.list`, `reseller.conf`; `user.conf creator` | accounts | `resellers/<r>/reseller.json`; `owner_id` | rewrite (G16) | gap | `owner` | docs |
| DA-03 | Package | `data/users/<r>/packages/<pkg>.pkg`, `data/admin/packages/<pkg>.pkg`; `user.conf` limits (bandwidth, quota, vdomains, nsubdomains, nemails, nemailf, nemailml, nemailr, mysql, domainptr, ftp, inode) | account | plan | generate | carried (quota, caps) | `limit` | docs |
| DA-04 | Features | `user.conf` (cgi, php, spam, ssl, ssh, dnscontrol, cron, sysinfo, login_keys) | account | feature list; `shell` | rewrite | gap | `feature`, `shell` | docs |
| DA-05 | Home, sites | `/home/<u>/domains/<d>/{public_html,private_html,public_ftp,stats,logs}` | account | `/home/<u>`; `doc_root` `domains/<d>/public_html` | keep | carried | check `site` | docs |
| DA-06 | Domains | `data/users/<u>/domains.list`, `domains/<d>.conf` (php, ssl, cgi, suspended, ip, bandwidth, quota) | account | `domains/<d>.json` | keep | carried | `domain` | docs |
| DA-07 | Subdomains, pointers | `domains/<d>.subdomains`; `domains/<d>.pointers` (alias or redirect) | domain | `kind=subdomain`, `alias`, `redirect` | keep | carried; a redirecting pointer is an alias with its redirect | `domain` | lab |
| DA-08 | Custom web config | `domains/<d>.cust_httpd`, `.cust_nginx`; `data/users/<u>/httpd.conf`, `nginx.conf` (generated) | domain | `userdata` includes | rewrite | named `unsupported-item` | *`web-config`* | docs |
| DA-09 | PHP | `php1_select` in the domain file; CustomBuild `/usr/local/php<v>/etc/php-fpm.d/<u>.conf` | domain | `php` | rewrite | carried; named `php-version-unknown` | `domain` | docs |
| DA-10 | Protected folders | `/home/<u>/domains/<d>/.htpasswd/<path>/.htpasswd` and `.htaccess` | folder | `~/.htpasswds/<path>/passwd` | rewrite | gap | *`protected-directory`* | docs |
| DA-11 | Logs, bandwidth | `/var/log/httpd/domains/<d>.{log,error.log,bytes}`; `data/users/<u>/bandwidth.tally` | domain | log folder; `bandwidth.json` | rename; rewrite | gap | *`log`*, *`bandwidth`* | docs |
| DA-12 | Zone, DNSSEC | `/var/named/<d>.db`; keys `/var/named/K<d>.+*` | domain | zones; key store | generate; import keys (G8) | carried (`dns-record`); DNSSEC gap | `zone` | docs |
| DA-13 | Certificate | `data/users/<u>/domains/<d>.{cert,key,cacert}`; Let's Encrypt `<d>.san_config`, `<d>.cert.creation_time` | domain | certificates; `auto_renew` | rewrite | carried (pair); renewal gap | `certificate` | docs |
| DA-14 | Mailbox | `/etc/virtual/<d>/passwd`, `/etc/virtual/<d>/quota`; Maildir `/home/<u>/imap/<d>/<l>/Maildir/`; the login's inbox `/home/<u>/Maildir/` | domain | users json; `~/mail/<d>/<l>/` | hash; rename the inner `Maildir` (G1) | carried (copy) | `mailbox`, check `mailbox` | docs |
| DA-15 | Forwarders, catch-all | `/etc/virtual/<d>/aliases` (`*:` is the catch-all); `/etc/virtual/domainowners` | mailbox, domain | `forwarders.json`, `default-addresses.json` | rewrite | carried; named `forwarder-unsafe` | `forwarder` | docs |
| DA-16 | Autoresponders, vacations | `/etc/virtual/<d>/autoresponder.conf`, `reply/<l>.msg`, `vacation.conf` | mailbox | `autoresponders.json` | rewrite | named `autoresponders-not-imported` | `autoresponder` | docs |
| DA-17 | Filters, lists | `/etc/virtual/<d>/filter`; `/etc/virtual/<d>/majordomo/` | domain | `filters.json`, `mailing-lists.json` | rewrite (G4, G6) | gap | *`mail-filter`*, *`mailing-list`* | docs |
| DA-18 | DKIM | `/etc/virtual/<d>/dkim.private.key`, `dkim.public.key` | domain | opendkim keys | rewrite | carried | *`dkim`* | docs |
| DA-19 | Spam, webmail | `~/.spamassassin/user_prefs`; Roundcube database `da_roundcube` | account, mailbox | `spam-policies.json`; Radicale, xMail state | rewrite (G3) | gap | *`spam`*, *`webmail`* | docs |
| DA-20 | Databases | `<u>_<name>` databases and users; admin login in `/usr/local/directadmin/conf/mysql.conf` (a secret; never read) | account | databases, users | keep | carried; named `grant-dropped`, `remote-mysql-hosts` | `database`, `grant` | docs |
| DA-21 | FTP | `/etc/proftpd.passwd` or `/etc/pureftpd.passwd`; `domains/<d>.ftp` | domain | users json | hash | carried, the account's own name too; named `ftp-account-skipped` | `ftp` | docs |
| DA-22 | Cron | `data/users/<u>/crontab.conf`; `/var/spool/cron/<u>` | account | `cron.json` | generate | carried; named `cron-variable-skipped` | `cron` | docs |
| DA-23 | Backups | `/home/<u>/backups/`; `/home/admin/admin_backups/` | account | stays in the home; admin's moved (G2) | keep, rename | gap | *`backup`* | docs |

Retired at cleanup: `/usr/local/directadmin`, `/etc/virtual` (after DA-14 to DA-18), units `directadmin`, `exim`,
`named`, `proftpd` or `pure-ftpd`, CustomBuild's PHP once no site uses it, and the servers CustomBuild compiled into the
system's folders, which no package owns (SERVER-MIGRATION.md, 18.9).

### 8.2 A server with no panel

| # | Object | Source | Linked by | xPanel | Method | Import today | Check | Read |
|---|---|---|---|---|---|---|---|---|
| NP-01 | Account | a user in `/etc/passwd` (uid 1000 or above) that owns a document root | account | `account.json` | rewrite uid (F1) | gap: no reader; the plan is built from the facts below | `account` | docs |
| NP-02 | Sites | `/etc/nginx/sites-enabled/*`, `/etc/nginx/conf.d/*.conf`, `/etc/apache2/sites-enabled/*`, `/etc/httpd/conf.d/*.conf` (server_name, root, aliases, PHP socket) | account (owner of the root) | `domains/<d>.json`; roots kept | keep; custom directives are named in the report | gap | `domain`, check `site` | docs |
| NP-03 | Certificates | `/etc/letsencrypt/live/<name>/`, `renewal/<name>.conf`; paths named by the vhosts | domain | certificates; `auto_renew` | rewrite | gap | `certificate` | docs |
| NP-04 | Databases | MariaDB databases; their owner is inferred from `SHOW GRANTS` and the site's config | account | databases, users | keep | gap (no ownership record) | `database`, `grant` | docs |
| NP-05 | Mail | `doveconf -n` (`mail_location`, passdb), `postconf -n` (virtual maps); Maildirs wherever `mail_location` says | domain | users json; `~/mail/<d>/<l>/` | hash; rename (G1) | gap | `mailbox` | docs |
| NP-06 | Zones | `/etc/bind/named.conf*`, zone files | domain | zones | generate | gap | `zone` | docs |
| NP-07 | Cron, FTP | `/var/spool/cron/crontabs/<u>` or `/var/spool/cron/<u>`; vsftpd system users | account | `cron.json`; FTP users | generate; hash | gap | `cron`, `ftp` | docs |

## 9. Gaps, ordered by what loses customer data first

### 9.1 Data that can be lost

| # | Gap | Where (rows) | How to restructure it |
|---|---|---|---|
| G1 | Mail stores outside the home have no in-place step. The copy import carries them; nothing renames them. Cleanup then removes the old mail root. | CY-27 (`/home/vmail`), PL-30 (`/var/qmail/mailnames`), DA-14 (`imap/`, `~/Maildir`), CP-36 (the default inbox), NP-05 | Rename each `<root>/<d>/<l>/Maildir` (the inner folder, not its parent) to `~/mail/<d>/<l>`, on the same filesystem only (otherwise a refusal). Then rename folders to modified UTF-7 and rewrite `subscriptions` (F4), and apply F5. One `Undo::Rename` per mailbox. Cleanup's protected list holds every source mail root until verification passes. Check: `mailbox` count before and after, and `doveadm user`. |
| G2 | Customers' backups live in folders the panel owns, and cleanup removes those folders. | HC-68 (`/backup/<u>.*`), PL-48 (`/var/lib/psa/dumps`), DA-23 (`/home/admin/admin_backups`) | Rename each account's archives into `~/backups/<panel>/` on the same filesystem. If the filesystem differs, leave them and name them in the plan. Server-wide archives stay where they are. Cleanup never removes a backup archive: it lists them. Check: proposed kind `backup`. |
| G3 | Webmail contacts, identities and settings sit in the panel's own databases or files. Cleanup drops "its own databases". | HC-58 (`roundcube`), PL-38 (`roundcubemail`), DA-19 (`da_roundcube`), CY-32 (`wm_*`), CP-46 (`.rcube.db`), CP-45 (`~/.caldav`) | Contacts become vCards in Radicale's `~/.caldav/collection-root/<principal>/<addressbook>/`. Identities and signatures go to xMail's `identities.json` and settings to `preferences.json` (`/var/lib/xpanel/mail/<account id>/<hash>/`). cPanel's `~/.caldav/<principal>/` renames into `collection-root/` with its metadata rewritten to Radicale's properties. The Roundcube database is in the snapshot's dump (it is the panel's) and is dropped only after its rows are carried. Check: proposed kinds `webmail` and `dav`, each a count of contacts and events. |
| G4 | The old messages of mailing lists are named but not carried. | CP-47, PL-39 | Members and rules go to `mailing-lists.json` (SERVER-MIGRATION.md 6.2). A list here has no page of old messages, so Mailman's archives stay behind. |
| G5 | A finished database restructure has no `Undo`. The design renames tables back only on a failure during the step (18.4). `Undo` has no variant for a database that was already moved and dropped (`model.rs:389`). | HC-59, every `rename-table` | Proposed `Undo::Database { from, to, tables }`: create `from` again, `RENAME TABLE` each table back, recreate views, routines, triggers and events from the saved `SHOW CREATE` text, then grants. Not added to `model.rs` (rules: only the part that needs it adds it). Cleanup must also check each database it would drop against the accounts' databases. Plesk lists them in `data_bases`, cPanel in `/var/cpanel/databases/<u>.json`. |
| G6 | DirectAdmin's Exim filters are not translated. cPanel's `filter.yaml` and the Sieve scripts of Plesk and CyberPanel are: a rule that does not translate is named and its text is kept in the import. | DA-17 | Read `/etc/virtual/<d>/filter` on a licensed server. Check: `mail-filter`. |
| G7 | Web log history and statistics outside the home are not carried. | HC-39, CY-19, PL-23, CP-26, DA-11 | Rename the files into `/var/log/xpanel/accounts/<u>/nginx/` as rotated logs (same filesystem as `/var/log`). Statistics reports in the home stay. Check: proposed kind `log`. |
| G8 | DNSSEC keys are not moved. A signed zone without its keys fails validation at the registrar's DS record: every service of the domain goes down. No zone is signed in the lab. | HC-44, CY-21, PL-26, CP-31, DA-12 | cPanel's `/var/cpanel/pdns/dnssec.db` uses PowerDNS's own schema: rename it to `/var/lib/powerdns/dnssec/bind-dnssec-db.sqlite3` after a schema check. Others: `pdnsutil import-zone-key` from the exported key, or from BIND's `K*` files. Check: `zone` plus a `dns` probe that the signature validates. |

### 9.2 Access, service and settings lost

| # | Gap | Where (rows) | How to restructure it |
|---|---|---|---|
| G9 | Database hosts. xPanel keeps users at `localhost` plus the account's `database_remote_access` hosts, and the reconciler revokes the rest (`mariadb_grants.rs:33`). Source hosts: `%` (every HestiaCP user, Plesk), the server's own IP and hostname (cPanel), remote `203.0.113.7`. Apps that connect over TCP to the server's address lose access. | HC-63, PL-41, CP-50 | Each host other than localhost that every database user of the account had becomes an account `database_remote_access` entry before the reconciler first runs. The account-wide model would widen any other host to all the account's users: name it with its users and leave it out. `%` is named and kept only when the plan says so. The server's own addresses become `127.0.0.1` and that address. Check: `grant` converted with the hosts listed. |
| G10 | DNS types outside xPanel's set (CERT, LOC, the SPF type) are dropped. | PL-25 | Each record is `not-carried` with `dns-record-skipped`. |
| G11 | Plesk mailbox passwords exist only encrypted with the server's own key (`sym`). No hash is on disk, so every Plesk mailbox needs a new password. | PL-29 | Today: set again and named. a decision is needed for the alternative: the engine decrypts in its own process with Plesk's key and writes only a yescrypt hash, never logging or returning the value. |
| G12 | Protected-folder users with MD5-crypt hashes are dropped. nginx and Apache would accept the hashes. | PL-20 | Rewrite into `~/.htpasswds/<path>/passwd` keeping only kept schemes, as now. Or accept MD5-crypt for this file only, which is weaker security: a decision. |
| G13 | Login renames and uid changes leave old paths in customer files: cron commands and `.htaccess` are rewritten (`rehome`), application configs are not (absolute paths in `wp-config.php`, cache plugins, `.user.ini` `open_basedir`). | HC-02, PL-01, CY-05, PL-05 | Search each renamed home for the old home path in text files below 1 MB and rewrite in place, each file with a `Restore` undo from a per-file copy in the snapshot. Name the files changed. |
| G14 | uid renumbering touches files outside the home: cron spool, `/var/mail/<u>`, PHP session folders, `/tmp`, `/var/tmp`, quota records. | every account (F1) | Before the change, record `find <mount> -xdev -uid <old>` for each local filesystem in the snapshot owner list. Chown with `--from=<old>:<oldgid>` so other owners in the tree stay. One `Undo::Owners` per tree. Old-uid quota limits are cleared at cleanup. |
| G15 | Shell access is lowered to `none`. | HC-05, CY-06, PL-06, CP-05, DA-04 | Map bash and other full shells to `jailed`, nologin and false to `none`, and report `shell converted`. A customer whose tools need a full shell is told in the plan: lost access is a danger-line item. |
| G16 | Resellers and owners are not linked: the import always sets `owner_id: None` (`cpanel_imports.rs:1032`). | HC-07, CY-02, CY-03, PL-03, PL-04, CP-03, DA-02 | Create `resellers/<r>/reseller.json` and the reseller's plans first, then each account with `owner_id`. A CyberPanel or Plesk customer above several accounts has no xPanel equivalent: their accounts go under the reseller (or root), and the customer's login is named. |
| G17 | Certificate renewal stops. Certificates are carried as uploaded pairs, and the source's renewal is retired, so a Let's Encrypt certificate expires within 90 days. | HC-47, CY-23, PL-28, CP-33, DA-13, NP-03 | Mark each certificate whose issuer is Let's Encrypt (or another ACME issuer) as `source=acme`, `auto_renew=true`, so AutoSSL renews it before expiry. Check: `certificate` converted. |
| G18 | Custom web server configuration is dropped. | HC-34, CY-18, PL-19, CP-22, DA-08, NP-02 | Translate to `userdata/<domain id>.json` `nginx_include` or `apache_include`. Validate each with `nginx -t` or `apachectl -t` in the staging folder. One that fails is named with its text kept in the plan. Check: proposed kind `web-config`. |
| G19 | Applications (WordPress toolkits, Git, Node.js and Python apps) lose their records. Their files stay. Node.js, Python and Ruby applications are registered and started (SERVER-MIGRATION 14.12). | CY-39, PL-45 to PL-47, CP-55 | Create `web/apps/<id>.json` for each app with a start command, and `git.json` for each repository. WordPress toolkit records become site applications. Check: proposed kind `app`. |
| G20 | Limits and features are partly carried. The forwarders cap, PHP workers, CPU, memory, I/O, processes, send rates, mail-domain and DNS caps are not; the mailbox quota default is fixed at 1024 MB; feature lists and permissions are not read. | HC-13 to HC-19, CY-08 to CY-11, PL-09 to PL-11, CP-12 to CP-14, DA-04 | Read every source limit into `Limit { source_name, source_value, xpanel_name }`. Write the ones with an xPanel field. Report every other one as `limit not-carried` with the reason. Feature lists map to `FeatureList.disabled`. |
| G21 | Spam settings, cron mail and bandwidth counters are not carried. | HC-56, PL-36, CP-44, DA-19; `MAILTO` lines; HC-20, CY-41, PL-49, CP-28, DA-11 | Spam to `spam-policies.json`. `MAILTO` to `server/cron/mailto/<account id>.json`. This month's bytes per account seed `/var/lib/xpanel/bandwidth.json`, so bandwidth enforcement counts from the right base. |
| G22 | PHP settings in pools and vhosts are dropped. | HC-31, CY-17, PL-18 | Values a site can set go to `userdata user_ini`. Pool sizes go to the plan's `php_workers`. `open_basedir` is generated by xPanel. |
| G23 | Small leftovers: HestiaCP's ACL entry on each home and cPanel's mailbox links. | HC-04, CP-35 | Remove the entry (`setfacl -x g:hestia-users`) and move the links to the quarantine. |

### 9.3 Proposed mapping kinds

`Mapping.kind` is a `String`, so no type changes: only its doc comment in `model.rs` lists more values. Proposed
values: `ssh-key`, `ip`, `web-config`, `php-setting`, `protected-directory`, `log`, `bandwidth`, `dkim`, `spam`,
`mail-filter`, `mailing-list`, `webmail`, `dav`, `app`, `backup`. A `webmail`, `dav`, `mailing-list` or `backup` row
that is not carried is critical, like a mailbox: it is customer data.

## 10. Restructure order

Each line must finish before the next one that depends on it. Lines marked "while serving" run before any site stops.

| # | Step | Must come before | Why |
|---|---|---|---|
| O1 | Preflight, while serving. For every rename pair, check source and target are on one filesystem: homes, mail roots, log folders, backup archives. Record the MariaDB version and its package source, every source uid and every login. | O2 | A rename across filesystems is a copy: refuse it in the plan. |
| O2 | Snapshot, while serving. Identity files, settings, the panel's databases (`psa`, `cyberpanel`, the Roundcube database), the owner list of every file each source uid owns on every local filesystem (G14), each text file G13 rewrites. | O3 | Rollback needs the owner list and the panel databases. |
| O3 | Stage, while serving. Build the settings tree (F11), run the readers, resolve renames (logins F2, databases section 17), reserve uids in `uid-allocator.json`, render every setting, and test it in a staging folder (`nginx -t`, `apachectl -t`, `postfix check`, `doveconf -n -c`, `named-checkzone`). | O4 | Every name and uid is fixed before anything live changes. |
| O4 | (The system's own package updates are paused from before O2 until the command ends, whatever its result; one that already runs ends first.) Cutover starts: the `before` probes, then stop the scheduler (cron), the MTA, then IMAP and POP, then the web, PHP and FTP. The database server keeps running. | O5 | Nothing writes into a tree while it is renamed or chowned. Mail stops before Dovecot's files move. |
| O5 | Move the old crontab spools of the accounts to the quarantine. | O14 | Otherwise jobs run twice, from cron and from xPanel's units. |
| O6 | Quarantine the panel's own folders, never a mail root, a backup or a home. Remove the conflicting packages: Exim, BIND, vsftpd, ProFTPD, the panel daemons. Install xPanel, keeping MariaDB and its source (F7). | O7 | The installer must not start Postfix or Dovecot on an empty layout: its units stay stopped until O14. |
| O7 | Identity: rename the login and group (`usermod -l`, `groupmod -n`) where F2 needs it, then set the new uid and gid in `/etc/passwd` and `/etc/group`. Do not use `usermod -u`: it chowns only the home. | O8 | The new user must exist before the files are given to it. |
| O8 | Rename the homes: Plesk `/var/www/vhosts/<d>` and CyberPanel `/home/<domain>` to `<home_base>/<u>`, and HestiaCP homes whose login changed. | O9, O10 | Mail and logs are renamed into the new home. |
| O9 | Chown each tree in the owner list, re-based on the renamed paths, with `--from=<old>:<oldgid>`. | O10 | Maildirs moved in O10 already belong to the account. |
| O10 | Mail: rename Maildirs into `~/mail/<d>/<l>` (G1), rename folders to modified UTF-7 and rewrite `subscriptions` (F4), apply the index rule (F5), give everything to the account, modes 0700. | O14 | Dovecot or LMTP would create an empty Maildir at the target, and the rename would then collide. |
| O11 | Databases: `RENAME TABLE` restructures, recreated views, routines, triggers and events, users and hashes, hosts as `database_remote_access` (G9), counts compared, old schemas dropped. | O12 | The reconciler revokes any grant the state does not hold. |
| O12 | Write xPanel's state in dependency order: server settings and the IP pool, resellers, plans and feature lists, accounts (with the fixed uid), domains, `userdata`, service users, mail lists, zones, certificates (`auto_renew`, G17), databases and their users, cron (paused, or active by the plan), applications. | O13 | The compiler renders only from the state. |
| O13 | DNSSEC keys into PowerDNS's key store (G8). Webmail rows to xMail state and Radicale (G3). Bandwidth seed (G21). | O14 | PowerDNS must not serve a signed zone without its keys. |
| O14 | Start in order: database (already running), PowerDNS, OpenDKIM, Postfix and Dovecot, xPanel's own units. Compile and apply through xPanel's API (a forced reconcile): web, PHP-FPM pools, Dovecot passwd files, Pure-FTPd database, OpenDKIM tables, zone files, cron units, slices; the agent starts each server it configured. Then start what is still stopped: PHP-FPM, the web server, Pure-FTPd, cron. The web server never starts before the agent wrote its base files: without them Apache has no address to listen on. | O15 | Certificates are installed before the web server starts, so no site answers with the default certificate. |
| O15 | Verify: the `after` probes and the mapping report (section 18.3 phase 4) with the kinds of 9.3. | O16 | |
| O15a | Switch on the tasks that ran before (section 18.3 phase 4). | O16 | The old schedule is gone since O5; a task that cannot run here stays paused and is named. |
| O16 | Cleanup, only after O15 passed: the quarantine, the panel's packages and sources (never MariaDB's), its cron lines and units, its databases (only after G3 is carried and each database is checked against the accounts' databases, G5), the FTP system rows that shared an account's uid (`userdel` without `-r`), old-uid quota records. | | Cleanup is the point after which rollback is gone (18.5). |

## 11. Corrections to SERVER-MIGRATION.md section 18

| Section | Text now | Correction |
|---|---|---|
| 18.3 phase 2 | "HestiaCP and a server with no panel use the system's own nginx, Apache, Exim, Dovecot and BIND", checked with `exim -bV -C` | xPanel installs Postfix, PowerDNS (BIND backend) and Pure-FTPd (F3). On HestiaCP, Exim, bind9 and vsftpd are replaced, not checked. The staging checks are `nginx -t`, `apachectl -t`, `postfix check` against a staging folder, `doveconf -n -c` and `named-checkzone` (PowerDNS's BIND backend reads the same zone files). |
| 18.3 phase 1 | Owner list of every adopted tree | It also covers every file of a source uid outside the homes (G14), and the Roundcube database dump (G3). |
| 18.3 phase 2 | "Each account is read by the panel readers ... from the live tree, as an archive of it would be read" | The stream holds database dumps (F11). In place, the settings tree is built without dumps and content, and database facts are read live. Plesk's settings come from `pleskbackup -c`. |
| 18.3 phase 5 | Removes the old panel's package sources and its own databases | Except MariaDB's source (F7), and a panel database only after its customer rows are carried (G3). Never a backup archive (G2), a mail root before verification (G1), or a database that is an account's (G5). |
| 18.4 Files | "a Plesk `/var/www/vhosts/<domain>` moves to `/home/<user>`"; another filesystem is a refusal | Use `home_base` (F10): `/var/www/vhosts/<u>` on the same filesystem. Refuse only when no target on the same filesystem exists. |
| 18.4 Databases | "A failure on the way renames the tables back" | Also an `Undo` for the finished step (G5). |
| 18.4 Passwords | "every other one is named and set again" | Plesk mailboxes have no hash at all (G11). |

## 12. What was not read, and the remaining risk

- DirectAdmin and the server with no panel: documentation only (section 8). Their rows need a guest read before their
  parts are written.
- cPanel: no licence, so no API output; files only. Not present on the guest: PostgreSQL, Passenger apps,
  Git Version Control, Roundcube databases per mailbox, BoxTrapper, team users, suspension, resellers.
- No signed zone, IPv6 account address, PostgreSQL database or spam daemon setting with values exists in the lab, so G8
  and the IPv6 rows are from documentation.
- Not verified in code: whether the HestiaCP reader takes the admin user's own sites (HC-08), `SSL_FORCE` handling
  (HC-35), CyberPanel DKIM (CY-31).
- The modified UTF-7 rename and the index rule (F4, F5) are taken from the copy import and Dovecot's behaviour. They
  are not yet measured in place on a guest with an IMAP client that keeps a cache.
