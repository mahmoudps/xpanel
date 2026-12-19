# Operating xPanel

This guide covers day-to-day operation of an installed server: services, command-line tools, upgrades, cutover, rollback, recovery, backups and TLS. It describes the Pure-Rust contracts of this source revision; there is **no** Node.js or TypeScript runtime on production servers. Detailed procedures with preconditions and verification steps are in the [operational runbooks](operations/runbooks.md). Installation is in [INSTALL.md](INSTALL.md).

Run administrative commands below as root.

## Services

| Unit | Runs as | Role |
|---|---|---|
| `xpanel-api.service` | `xpanel` | Compiled Rust API (`rust/bin/xpanel-api`) on loopback `12083/12087/12096` + CLI sockets, behind nginx serving `apps/ui/dist/` |
| `xpanel-agent.service` | `root` | Compiled Rust reconciler & host daemon (`rust/bin/xpanel-agent`), on `/run/xpanel/agent.sock` |
| `xpanel-lifecycle.socket` / `.service` | `root` | Socket-activated lifecycle coordinator (`rust/bin/xpanel-lifecycle`, `LISTEN_FDS=2` on `/run/xpanel-lifecycle/{upgrade,operator}.sock`, exits after `15s` idle grace, `0 MB` idle RSS) |
| `xpanel-management-tls.service` / `.timer` | `root` | Renews the management certificate (`xpanel-ctl tls renew`) |
| `xpanel.slice` | — | Parent cgroup v2 slice of the per-account slices |

```sh
systemctl status xpanel-agent.service xpanel-api.service xpanel-lifecycle.socket --no-pager
journalctl -u xpanel-agent.service -n 100 --no-pager
```

## Command-line tools

| Tool | Purpose |
|---|---|
| `xpanel-ctl` (`rust/bin/xpanel-ctl`) | Lifecycle state, diagnostics, release verification/packaging, installation, upgrades, cutover, management TLS, kernel quotas, DB migrations |
| `xuapi`, `xwhmapi` (`rust/bin/xpanel-cli`) | The account and server APIs over `/run/xpanel-api/{xuapi,xwhmapi}.sock` using `SO_PEERCRED`, with the same authorization and audit as the web |

`xpanel-ctl` change commands default to `--plan` (dry-run). Mutating host actions require `--apply --yes` and the required authenticated inputs, and every outcome emits a stable code (with `--json` supported):

| Command | Effect |
|---|---|
| `xpanel-ctl version` | Runtime version and mode (`rust-native`) |
| `xpanel-ctl status` | Whether a lifecycle operation holds attention |
| `xpanel-ctl doctor` | Installed version and observed native prerequisites |
| `xpanel-ctl update --check --artifact FILE --sha256 HEX --signing-key FILE --key-id ID` | Authenticate a release archive without changing anything |
| `xpanel-ctl verify-install-source ... --artifact-dir DIR` | Compare an archive with an extracted tree |
| `xpanel-ctl verify-install-ready ... --artifact-dir DIR` | Verify full host runtime readiness |
| `xpanel-ctl install --apply --yes ...` | Finalize a prepared installation that has no accounts |
| `xpanel-ctl adopt --apply --yes ...` | Adopt an existing populated host preserving data |
| `xpanel-ctl upgrade --apply --yes ...` | Apply an explicit major/minor upgrade |
| `xpanel-ctl rollback-release --release VER [--apply --yes]` | Plan or roll back to an installed release |
| `xpanel-ctl recover [--apply --yes]` | Recover an interrupted lifecycle operation |
| `xpanel-ctl releases prune [--dry-run\|--apply]` | Inspect or remove unneeded old releases |
| `xpanel-ctl tls <plan\|configure\|prepare\|verify\|renew\|reset-access>` | Management TLS lifecycle and ingress access recovery |
| `xpanel-ctl release <package\|verify\|...>` | Pure-Rust release packaging and verification |
| `xpanel-ctl quota-setup [path] [--apply --yes]` | Verify and enable user disk quota on `/home` |
| `xpanel-ctl db migrate [--check]` | Verify or apply SQLite operational migrations |

Local CLI API operations run through `xwhmapi` / `xuapi` over `AF_UNIX` sockets (for example `xwhmapi server reconcile`, `xwhmapi server upgrade_preflight`, `xwhmapi server upgrade_start`, `xwhmapi server settings_update`).

## Upgrades

An upgrade installs the new release (`rust/bin/*` + `apps/ui/dist/` + `deploy/systemd/`) beside the running one and switches over only after its checks pass. The release must be signed by a key in `/etc/xpanel/release-keys.json` and authenticated with the archive key in `/etc/xpanel/release-hmac.key`.

The upgrade machine (`xpanel-lifecycle::transition`):

1. runs the preflight: free space, supported OS, a newer version, a compatible schema, and no active transfer or package job;
2. drains writers under lifecycle admission and snapshots the state files, index and units;
3. applies expand-only SQLite migrations;
4. switches `/opt/xpanel/current` to the new release, reconciles, and restarts `xpanel-agent` and `xpanel-api`;
5. passes the health gate, or rewinds the release link, state files, index and units from the snapshot and runs the health checks again.

- **From xWHM:** **Server > Upgrade** (`xwhmapi server upgrade_preflight` / `xwhmapi server upgrade_start`) displays staged releases, runs preflight, and triggers the upgrade over `/run/xpanel-lifecycle/upgrade.sock`, waking the socket-activated `xpanel-lifecycle` coordinator.

After an upgrade settles, the agent installs any OS packages the new release declares in one host job (`system.packages.release:<version>`); `xwhmapi server upgrade_packages_retry` retries a failed job.

`GET /api/server/upgrade/packages` lists, per release feature, the declared packages and source builds that are missing, with a revision. `POST /api/server/upgrade/packages/retry` with that `expectedRevision` queues one job that installs only the missing packages (a list refresh first on Debian, one install per feature, then the EL source builds through `install.sh --el-source-build=<id>`); it refuses a stale revision, a release with nothing missing, a running job of the release, another running package manager, or a package database that needs repair. The job succeeds only when a re-read of the package database finds nothing missing.

### Operating system updates

**Server > Updates** reads the plan from `apt-get -s upgrade` (security, kernel and version of each package, a revision, the reboot flag) and the package safety: package manager processes running now and `dpkg --audit` (`rpm -q rpm` on EL). `POST /api/server/updates/refresh` queues `apt-get update` (`dnf makecache` on EL); `POST /api/server/updates/apply` with the plan `revision` and `mode` `security`, `all` or `selected` (`packages`, each a planned package) re-reads the plan, refuses a changed one, and queues `apt-get install --only-upgrade` of exactly those names. Both run as host jobs and are refused while another package manager runs or the database needs repair. An apply job is verified by a new plan that no longer lists its packages.

## Rollback and recovery

| Situation | Action |
|---|---|
| An upgrade failed its health checks | `xpanel-lifecycle` rewinds to the previous release automatically and reports `rolled_back`. |
| An upgrade or recovery was interrupted | `xpanel-ctl status` reports retained attention. Run `xpanel-ctl recover --apply --yes`. Do not delete lifecycle barrier files by hand. |
| A committed release must be withdrawn | Run `xpanel-ctl rollback-release --release X.Y.Z` (`--plan` first, then `--apply --yes` if prerequisites hold), or restore the off-host recovery set. |
| The root password is lost | As root: `(umask 077; read -rs -p "New root password: " p; printf %s "$p" > /var/lib/xpanel/root-password.request)`, then `chown xpanel:xpanel /var/lib/xpanel/root-password.request` and `systemctl restart xpanel-api`. At start the API takes the request once (a regular file of `xpanel`, mode `0600`, at most 4 KiB), deletes it, ends every root session and API token, clears the sign-in lockout and asks for a new password at the next sign-in (audit `server.root_password.reset_from_host`). |
| A configuration change broke a service | Roll back to an earlier generation via xWHM or `xwhmapi` generation rollback (`POST /api/generations/{id}/rollback`). |
| A reconciliation was interrupted (crash, kill, dropped request) | The agent recovers `generations/journal/active-journal.json` at start and before the next reconcile: before activation the generation is marked failed; from activation on the backed-up files are restored and the generation rolled back (audit `reconcile.recovered`). Do not delete the journal by hand. |
| Reconcile refuses: the generation "needs operator attention" | The rollback did not complete, or host prerequisites new to the host were running. Check the host, then run `xwhmapi generations resolve_failed id=<generation>` (`POST /api/generations/{id}/resolve-failed`). It refuses unless every backed-up file equals its backup or the failed candidate and the previous generation is still active. Add `attestPreActions:=true` only after verifying the users, directories and quotas; the attestation is audited (`reconcile.attention_resolved`). |

Configuration generations and releases are separate: a generation rollback never changes the installed release, and a release rewind restores its own snapshot.

## Release retention

Installed releases live side by side under `/opt/xpanel/releases`. After an upgrade settles successfully, `xpanel-ctl releases prune` removes releases nothing needs any more. It never prunes after a failed or rolled-back upgrade. A release stays when a verified record or live reference names it: the current release, the rollback target, an open transition, a newer or unfinished prepared release, a unit file, or a running process.

The upgrade reports the result as `releaseRetention` in its outcome. Retention reads only the schema 2 transition journals the upgrade writes; any other file in `/var/lib/xpanel-lifecycle/installation-transitions` stops it with `RELEASE_RETENTION_RECORD_UNVERIFIED`, naming the file, and nothing is removed.

```sh
xpanel-ctl releases prune --dry-run   # what would be removed, and why each kept release stays
xpanel-ctl releases prune --apply     # remove them (root, under the lifecycle writer lock)
```

The prune fails closed: if any record disagrees or cannot be read, nothing is removed and a stable `RELEASE_RETENTION_*` code names the reason. It waits up to 15 seconds for the writer lock, which the API and agent hold shared while they serve a request; after that it reports `RELEASE_RETENTION_BUSY`.

## Account applications

Node.js, Python and Ruby apps (account owner, *Applications*) and Go and Java projects (root, xWHM *Application projects*) are saved per account in `state/accounts/<username>/runtime.json`. Each enabled entry compiles into three units: `xpanel-app-<user>-<app>.service` runs the app as the account with the per-account slice and sandbox, `xpanel-appproxy-<user>-<app>.socket` is the root-owned front socket `/run/xpanel-app-proxy/<user>-<app>.sock` (group of the nginx user, `0660`), and `xpanel-appproxy-<user>-<app>.service` runs `systemd-socket-proxyd` as the account. The account's nginx site routes the app's domain path to the front socket. Environment values are in `/etc/xpanel/accounts/<user>/runtime/<app>.env` (`0600`, root; see [State layout](STATE-LAYOUT.md#generated-configuration-of-each-account)). Stopping or removing an app removes its units through the generation diff; a change that fails the configuration tests is undone and answers `CONFIG_TEST_FAILED`.

Projects listen on a private port from `20000` to `29999`. nftables lets only the owning uid connect to or answer from it on loopback; *Open port* also accepts it from outside. Python environments are created as the account with `python<version> -m venv ~/python-envs/<name>` by a host job. Dependency installs, account caches and containers are not run by the panel.

## Backups

### Scheduled backups in the product

The backup tools are implemented in source and subject to native qualification ([status](STATUS.md)):

- **xWHM > Backups & transfers:** schedules, account selection and compression; destinations; account and file restore.
- **xPanel > Files > Backup:** the account owner's own backups and file restoration.

Each scheduled run writes one archive per account and a control-state snapshot (`xpanel-control-<timestamp>.tar.gz` or `.tar.zst`) holding a copy of the control database, under `/var/lib/xpanel/backups`. An archive is verified by a full read-back (gzip CRC or zstd frame checksum) before upload.

### Backup types and retention

**Run backup now** runs the saved schedule at once (its type, contents, retention and destinations) without moving its next due time. The schedule's **backup type** decides what each run writes per account, under `/var/lib/xpanel/backups/<username>/`:

- **Compressed:** a whole archive every run, `xpanel-backup-<user>-<stamp>.tar.gz` (or `.tar.zst`).
- **Uncompressed:** a whole archive every run as a plain tar, `xpanel-backup-<user>-<stamp>.tar`: larger on disk and at destinations, but made and restored without compression work. The compression setting does not apply.
- **Incremental:** a full archive `xpanel-backup-<user>-<stamp>-full.tar.*` on the *full archive day* (UTC weekday), then each run a differential `xpanel-backup-<user>-<stamp>-diff-<full stamp>.tar.*` holding only what changed since that full. A new full is also made when none exists in the schedule's compression, when its level file is missing, and when the newest full is seven days old (a missed full day).

Every archive is built as the account with GNU tar `--listed-incremental` under `nice -n 19 ionice -c3`; the account's tar rewrites a copy of the level file staged in its root-owned folder under `/run/xpanel-account-restores`, and root keeps the full's level beside it as `<full>.level` (`0600`, never listed or uploaded). Database dumps and zones are written whole into every archive. Rootless Podman storage the image rebuilds (`~/.local/share/containers/storage/` `overlay*`, `libpod`, `db.sql`, `cache`, `tmp`) is left out, because Podman makes its overlay work folders unreadable even to the account; named volumes (`storage/volumes`) are kept. A differential restores together with its full only: browse, file, mail, database and home restores read the files it holds from it, and the files its directory records name as unchanged from the full; files deleted before the differential was made are not restored. A differential whose full is gone is refused.

**Retention** keeps, per account, the newest archive, the newest *daily copies*, the newest archive of each of the last *weekly* ISO weeks and *monthly* months, and the full of every kept differential (`chain_base`). It runs after each scheduled account backup:

- Without **strict retention**, only after the account's archive was made and sent to every destination of the run; a failed run never removes older archives.
- With **strict retention**, after every run, also when an archive or upload failed.

Each run then applies each destination's retention plan to the archives listed there, with the destination's *retention days* as a floor (archives newer than it are kept), under the same rule: a destination that missed an archive of the run is skipped unless retention is strict. The run record lists each destination's outcome, and **Run history** shows it as *Remote cleanup*: removed archives, nothing due, held after a failed upload, or failed. *Prune expired archives* on a destination shows the same plan and deletes exactly the reviewed one.

### Remote destinations

A scheduled run sends each archive to every enabled destination of the schedule, under `<folder>/<username>/` (`<folder>/_control/` for the control snapshot). The local archive stays either way; a failed upload marks the run `partial`.

- **Kinds:** S3-compatible storage (`s3`, `backblaze`; path-style `https://` requests signed with AWS Signature Version 4) and SFTP (OpenSSH `sftp` in batch mode). Retention lists and deletes archives at the destination (see above); free space is read where the transport can tell.
- **Credentials:** profiles live in `/etc/xpanel/backup-credentials.json` (mode `0600`, refused otherwise). An SFTP profile is an ed25519 key pair generated into `/etc/xpanel/backup-keys` (`0700`); install its public key on the remote account. An S3 profile holds an access key pair; the panel shows `secretSet`, never the secret. A profile no destination uses can be deleted from *Credential profiles*; an SSH profile's key pair is deleted with it, and a profile a destination still names is refused. curl reads the signed headers from standard input, so no key or signature appears in a process list.
- **Verification:** *Test* writes, reads back and deletes a random probe object. The first SFTP test pins the host keys the server offers into `/var/lib/xpanel/backup-known-hosts/<target digest>` and shows their SHA-256 fingerprints: compare them with the remote host before activating. Later connections use `StrictHostKeyChecking=yes` against that file only.
- **Binding:** a passed test records a proof bound to the destination's target digest (endpoint, bucket, region, folder, user, credential) and the credential revision. Editing any of these, or rotating the key, makes the destination unverified; it is skipped until tested again. Only tested and activated destinations can be added to the schedule.

### Control-plane recovery set

The control plane is recovered as one consistent set:

- `/var/lib/xpanel/control.db` with its `-wal` and `-shm` files: identity, sessions, MFA, tokens, jobs and audit;
- `/var/lib/xpanel/state` and `/var/lib/xpanel/generations`: desired state and configuration generations;
- `/etc/xpanel`: environments, protected credentials (`agent.token`, `server.secret`, `ingress.secret`), release trust and management TLS configuration;
- `/var/lib/xpanel-lifecycle`: installation receipt, lifecycle journal and upgrade snapshots.

Never copy a live `control.db` alone. Stop `xpanel-api` and `xpanel-agent`, or use the scheduled control snapshot (`VACUUM INTO`). `server.secret` seals stored authentication material: a database restored without its matching secret cannot unseal it. Keep the set off the host and protected; it holds credentials.

## TLS

### Management certificate

The installer issues one Let's Encrypt certificate for the three management names through HTTP-01 on port `80`, and writes the nginx ingress for ports `2083`, `2087` and `2096` serving static `apps/ui/dist/` behind `auth_request /_xpanel_gate`.

| Path | Contents |
|---|---|
| `/etc/xpanel/management-tls.json` | Host name, addresses and ACME contact |
| `/etc/xpanel/management-acme` | ACME account and certificate store |
| `/var/lib/xpanel-management-tls` | Lifecycle state, challenge webroot and logs |
| `/etc/nginx/conf.d/xpanel-management.conf` | The managed ingress |

```sh
xpanel-ctl tls verify
xpanel-ctl tls renew
xpanel-ctl tls reset-access
```

`xpanel-management-tls.timer` triggers `xpanel-ctl tls renew`. `verify` observes the ingress without changes. `reset-access` returns the default ports and host names after a panel-access change locked you out; it restarts the panel and rolls back on failure. `active-command.json` and `active-transition.json` in the state directory mark an unresolved transition: inspect them, do not delete them. The [ingress guide](../deploy/nginx/README.md) has the full contract.

### Site and service certificates

Certificates for hosted sites, mail and Web Disk are separate from the management certificate. They are managed through the xWHM **Domains, DNS & SSL** tools and the AutoSSL policy.

| Path | Contents |
|---|---|
| `/etc/xpanel/ssl/<certificate id>/fullchain.pem`, `privkey.pem` | An installed certificate (AutoSSL or manual). Folder `0700`, files `0600`, root only |
| `/etc/xpanel/ssl/accounts/<account id>/store.json` | An account's SSL storage: private keys, signing requests and certificates (`0600`) |
| `/etc/xpanel/ssl/host/store.json` | The server's SSL storage in xWHM (`0600`) |
| `/var/lib/xpanel/state/accounts/<username>/certificates/<id>.json`, `/var/lib/xpanel/state/server/certificates/<id>.json` | The certificate record the web and mail configuration read (an account's, or one no account owns) |

- **SSL storage.** The agent generates RSA 2048/4096 and ECDSA P-256/P-384 keys, signing requests and self-signed certificates with `/usr/bin/openssl`, and imports pasted keys and certificates. Key material reaches openssl on stdin only. Lists never carry PEM text; viewing one item returns its PEM to its own account, its reseller and root.
- **Manual install.** A pasted certificate chain and key, or a stored certificate with its stored key and an optional CA bundle, is checked before anything is written: strict PEM, the site certificate first and each issuer after it (signatures verified), valid now, DNS names only, the key matching the certificate (RSA from 2048 bits, EC P-256 or P-384), and every name belonging to the account. The pair is written under a new certificate id, recorded as an upload bound to the domain, and applied to the web server in the same request; a failed apply is reported as an error.
- **Removal** unbinds the certificate from its domains, deletes the record and applies the change. The files stay on disk and nothing is revoked at the issuer.
- **DKIM.** Every reconcile gives each hosted domain and mailbox domain a 2048-bit RSA key, `/etc/opendkim/keys/<domain>/<selector>.private` (`0600`, owner `opendkim`), generated with `/usr/bin/openssl`; a domain keeps its selector (`xpYYYYMM` when first signed). `/etc/opendkim/signing.json` holds only the public keys and a SHA-256 of each private key (so an unchanged key is not re-read with openssl), and `KeyTable`, `SigningTable`, `TrustedHosts` and the managed block of `/etc/opendkim.conf` name them. Postfix passes SMTP and local submissions, webmail included, to the OpenDKIM milter, which signs them. The zone of each domain publishes the key, and email authentication repair publishes a key only when the private key on disk still matches it. A host without `/usr/sbin/opendkim` gets no keys.
- **Mail.** Installing a stored server certificate for `mail` records it for the server hostname. Dovecot and Postfix use the latest-expiring certificate that covers the hostname and is not self-signed: Dovecot gets `ssl = required`, and the Postfix fragments get the smtpd certificate with client submission on public `587` (STARTTLS) and `465` (implicit TLS). Without one, submission stays on loopback `587` for webmail. The panel listener keeps the management certificate, and FTP takes no certificate.

### Mail configuration backups

`/api/server/mailx-config/backups` keeps up to 20 copies of the saved mail policy in `server/mailx/backups/` (`0600`, since a relay section carries its password); a download never includes the password. Restore (a stored id, or an uploaded copy that keeps the saved password of the same relay user) and reset (`advanced` drops the raw Postfix settings, `full` rewrites every saved section with its defaults) check the composite revision, save a safety backup first and apply the result like any mail policy change.

## Host security

These tools change how the server can be reached. Test them on a lab guest with console access before Stage.

- **Firewall.** Rules, prefix lists, imports and staged drafts are saved in `/var/lib/xpanel/state/server/firewall.json` and rendered into one `table inet xpanel` generation, checked with `nft -c -f` and loaded with `nft -f`. SSH, `80`, `443`, `2083`, `2087`, `2096` and the panel port are always accepted before any operator rule, so a rule cannot close them; ban sets still drop listed addresses first. Backend ports `12083`, `12087`, `12096` accept loopback sources only. Every change is applied at once and kept pending in `server/firewall/pending.json`; unless it is confirmed within 120 seconds the API restores the last confirmed rules and applies them again, also after an API restart. Port forwards enable IP forwarding through `/etc/sysctl.d/90-xpanel-forward.conf`.
- **Root SSH keys.** xWHM adds and removes keys in `/root/.ssh/authorized_keys`. Each change first copies the file to `authorized_keys.bak.<timestamp>`, writes the new file root-owned with mode `0600` and reads it back, restoring the old file on a mismatch. Only keys the panel added (`/var/lib/xpanel/state/security/root-managed-keys.json`) can be removed, and never the last key.
- **Root password.** The agent sends `root:<password>` to `/usr/sbin/chpasswd` on stdin and reports success only when the root hash in `/etc/shadow` changed.
- **SSH auto-ban.** When enabled, the agent reads sshd failures in the policy window from the journal every minute and adds each address over the threshold to `xpanel_banned`/`xpanel_banned6` (SSH and panel ports) with an nftables timeout of the ban length. Panel bans are listed in `server/security-tools/ssh-autoban-bans.json`; every firewall apply runs `nft add element` with each running ban's remaining time right after `nft -f`, so a rule change never lifts a ban. A boot loads `/etc/nftables.conf` with empty ban sets and the next pass restores them within a minute. Loopback and the xWHM panel-access allowlist (`server/sec-panel-access.json`, `listeners.xwhm`) are never banned; an operator outside that allowlist who fails too often is locked out of SSH and the panel until the ban ends or is lifted from another address. Firewall accept rules do not exempt an address from auto-ban.
- **Firewall rule order.** `POST /api/firewall/rules/{id}/move` with `position` (0-based) and `expectedRevision` reorders a rule through the same pending-confirm window. Rules read back with the page's actions: `allow` (accept), `deny` (drop) and `reject`; export keeps the stored `accept`/`drop`/`reject`.
- **IP Blocker.** Each account's blocks are saved in `accounts/<username>/web/extras.json` (`ipBlocker`) and rendered as `deny` lines in every nginx site of the account; ranges and IPv4 prefixes become the exact covering CIDR blocks, a host name blocks the addresses it resolves to when added, and loopback is refused at save and again at render. The traffic monitor's block action adds one address or CIDR block to the same list.
- **Service passwords.** Mailbox, FTP and Web Disk passwords are stored as `{SHA512-CRYPT}` hashes, the one scheme every supported Dovecot and Pure-FTPd reads (EL 9 Dovecot has no `ARGON2ID`). Panel sign-ins stay Argon2id. Hashes saved as `{ARGON2ID}` before this still verify in the panel and on Dovecot builds with libsodium; a new password replaces them.
- **Directory Privacy.** The folder's `.htaccess` gets a `# BEGIN xPanel directory-privacy` block and the users go to `~/.htpasswds/<folder>/passwd` as SHA-512-crypt hashes. Both files are written by the confined account file helper, as the account and beneath its home, never by root. A hand-edited block, other access rules at the same level or an unknown password file line stop the save until reviewed.

## Diagnostics

- Disk full: check `df -h` and `df -i` for `/`, `/var/lib/xpanel` and `/home` before cleaning anything; keep current and rollback generations, the database with its WAL, backups and audit.
- Agent unreachable: compare `systemctl status xpanel-agent.service`, `journalctl -u xpanel-agent.service`, and `stat -c '%a %U:%G %n' /run/xpanel /run/xpanel/agent.sock`. Never widen the socket permissions.
- Every step-by-step procedure is in the [operational runbooks](operations/runbooks.md).

## xPanel Ops Assistant

The **Server health** page in xWHM links to **xPanel Ops Assistant** at
`/whm/monitoring/health/ops-assistant`. This is a built-in administrative page. The plugin
generator packages links for account panels and cannot register a server-side handler.

### Enable and revoke

The API reads its configuration at process startup. In an isolated Stage environment set
`XPANEL_OPS_ASSISTANT=1` for the API, reload through the normal release procedure, then
sign in to xWHM as root. The switch is off by default in every environment. It does not
change MFA, role assignments or the environment mode. A reseller, account, mailbox,
impersonated session, team member, API token or CLI peer cannot use the assistant.
The server checks each read, preview and execution. Query strings cannot enable it.

With no `XPANEL_OPS_ACTIONS`, no changes are available. Grant exact operations using a
comma-separated list, for example `XPANEL_OPS_ACTIONS=rebuild-index,restart:nginx.service`.
One malformed entry, a wildcard or over 64 entries disables the entire list.
Remove this setting to revoke all operations. Remove both settings to hide the page and
deny its API. Apply configuration changes through the same startup procedure and refresh
the UI. Pending reviews are local to the API process and expire on replacement or restart.
Disabling the feature cannot undo an operation already dispatched.

| Grant | Reviewed effect and remaining risk |
|---|---|
| `rebuild-index` | Rebuilds the local search index from saved state. |
| `backup` | Runs the saved account selection and optional control backup. Check account count and configured destinations. Data may leave the server and normal retention can delete older archives. An unsaved, empty or strict-retention plan is refused. Verify delivery and perform a separate restore test. |
| `restart:<unit>` | Restarts one loaded service permitted by Service Manager. Connections may drop. Verify its state afterward. |
| `enable:<unit>`, `disable:<unit>` | Changes boot activation for one editable unit. Disabling a critical service can prevent access after reboot. |
| `repair:dpkg-configure`, `repair:apt-fix-broken`, `repair:dnf-cache-refresh` | Requires a current Repair Center diagnosis and ready preview. May configure or install packages, restart services or refresh repository metadata. Package removals are refused. Check the queued job. |

Select **Review operation** and read the impact. Type the exact action and confirm within
60 seconds. The selection, target and revisions stay on the server. A new review replaces
the previous review in that session. The API consumes a matching approval once, records
`ops.approved` before dispatch, and invokes the existing route with the caller's own
session and CSRF proof. A failed approval audit blocks dispatch. Check the audit and jobs
when an outcome is unconfirmed. Never assume a retry is safe. The interpreter cannot
select, approve or submit an operation. There is no unattended execution.

### Evidence and interpretation

`GET /api/server/ops-assistant` returns UTC epoch seconds, measurements, local checks,
an optional plain-text explanation and the granted action IDs. The two POST endpoints
under this path are `/preview` (action) and `/execute` (preview ID and exact confirm text).
The server accepts no free-form command, URL, service arguments or model instructions.

- The request proves this API instance answered. Trusted HTTPS ingress establishes
  transport for this xWHM request only. No public certificate probe runs. Certificate
  expiry and other surfaces remain unknown without approved evidence. Expired certificates
  and those with at most 14 days remaining need attention.
- Host history supplies root disk and memory usage. At least 90% triggers review.
  Samples older than 5 minutes, future timestamps and missing values cannot pass.
- A validated listening Unix socket is passive evidence, independent of an agent PID.
  This check neither opens the socket nor proves that the agent will execute a request.
- The latest successful backup completion in the audit history is a run timestamp.
  A gap over 24 hours calls for schedule review. It does not demonstrate restorability.
- A failed explanation leaves the local checks visible. A future Hermes provider could
  run on a separate host behind the interpreter interface after a separate review of
  transport, authentication, retention and timeouts. Its only input would be the bounded
  summary. No raw logs, customer records, credentials, actions or privileged handles
  enter that interface. This build has no external interpreter connection.

### Local verification

From the repository root, build the UI with `pnpm --filter @xpanel/ui build`. Run
`node tests/ui/ops-assistant.mjs` for the offline browser simulation or append
`--preview` on a graphical test machine to explore it. The simulation intercepts
requests, uses synthetic measurements, labels them on screen and offers no actions.
Run `cargo test --locked -p xpanel-api ops_assistant` for the rule and router tests.
With matching local Rust fixture binaries as described in [Testing](TESTING.md),
`node tests/ui/ops-assistant.mjs --rust` uses temporary state and rebuilds only its
search index. These checks do not exercise installed services on a live server.
