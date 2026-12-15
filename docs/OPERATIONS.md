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
| `xpanel-ctl cutover-from-0.1.82 --apply --yes ...` | Authenticated `0.1.82 -> 0.1.83+` Pure-Rust Stage cutover |
| `xpanel-ctl cutover-rollback [--snapshot DIR] --apply --yes` | Restore pre-`0.1.83` snapshot on cutover failure |

Local CLI API operations run through `xwhmapi` / `xuapi` over `AF_UNIX` sockets (for example `xwhmapi server reconcile`, `xwhmapi server upgrade_preflight`, `xwhmapi server upgrade_start`, `xwhmapi setup wizard_create`).

## Upgrades and Stage cutover

An upgrade installs the new release (`rust/bin/*` + `apps/ui/dist/` + `deploy/systemd/`) beside the running one and switches over only after its checks pass. The release must be signed by a key in `/etc/xpanel/release-keys.json` and authenticated with the archive key in `/etc/xpanel/release-hmac.key`.

The upgrade machine (`xpanel-lifecycle::transition`):

1. runs the preflight: free space, supported OS, a newer version, a compatible schema, and no active transfer or package job;
2. drains writers under lifecycle admission and snapshots the state files, index and units;
3. applies expand-only SQLite migrations;
4. switches `/opt/xpanel/current` to the new release, reconciles, and restarts `xpanel-agent` and `xpanel-api`;
5. passes the health gate, or rewinds the release link, state files, index and units from the snapshot and runs the health checks again.

- **From xWHM:** **Server > Upgrade** (`xwhmapi server upgrade_preflight` / `xwhmapi server upgrade_start`) displays staged releases, runs preflight, and triggers the upgrade over `/run/xpanel-lifecycle/upgrade.sock`, waking the socket-activated `xpanel-lifecycle` coordinator.
- **From Stage `0.1.82` to `0.1.83+`:** Stage currently reflects the measured `0.1.82` baseline; the `0.1.83` Pure-Rust cutover (`xpanel-ctl cutover-from-0.1.82 --apply --yes ...`) snapshots `control.db` and files before migrating, installs `rust/bin/*` and `apps/ui/dist/`, removes legacy Node/addon artifacts, and supports `xpanel-ctl cutover-rollback` if cutover fails prior to pruning.

After an upgrade settles, the agent installs any OS packages the new release declares in one host job (`system.packages.release:<version>`); `xwhmapi server upgrade_packages_retry` retries a failed job.

## Rollback and recovery

| Situation | Action |
|---|---|
| An upgrade failed its health checks | `xpanel-lifecycle` rewinds to the previous release automatically and reports `rolled_back`. |
| An upgrade or recovery was interrupted | `xpanel-ctl status` reports retained attention. Run `xpanel-ctl recover --apply --yes`. Do not delete lifecycle barrier files by hand. |
| A committed release must be withdrawn | Run `xpanel-ctl rollback-release --release X.Y.Z` (`--plan` first, then `--apply --yes` if prerequisites hold), or restore the off-host recovery set. |
| A `0.1.82 -> 0.1.83+` cutover failed before pruning | Run `xpanel-ctl cutover-rollback --apply --yes`. |
| A configuration change broke a service | Roll back to an earlier generation via xWHM or `xwhmapi` generation rollback (`POST /api/generations/{id}/rollback`). |

Configuration generations and releases are separate: a generation rollback never changes the installed release, and a release rewind restores its own snapshot.

## Release retention

Installed releases live side by side under `/opt/xpanel/releases`. After an upgrade settles successfully, `xpanel-ctl releases prune` removes releases nothing needs any more. It never prunes after a failed or rolled-back upgrade. A release stays when a verified record or live reference names it: the current release, the rollback target, an open transition, a newer or unfinished prepared release, a unit file, or a running process.

```sh
xpanel-ctl releases prune --dry-run   # what would be removed, and why each kept release stays
xpanel-ctl releases prune --apply     # remove them (root, under the lifecycle writer lock)
```

The prune fails closed: if any record disagrees or cannot be read, nothing is removed and a stable `RELEASE_RETENTION_*` code names the reason.

## Backups

### Scheduled backups in the product

The backup tools are implemented in source and subject to native qualification ([status](STATUS.md)):

- **xWHM > Backups & transfers:** schedules, account selection and compression; destinations; account and file restore.
- **xPanel > Files > Backup:** the account owner's own backups and file restoration.

Each scheduled run writes one archive per account and a control-state snapshot (`xpanel-control-<timestamp>.tar.gz` or `.tar.zst`) holding a copy of the control database, under `/var/lib/xpanel/backups`. An archive is verified by a full read-back (gzip CRC or zstd frame checksum) before upload. Destinations are a separate local disk, S3-compatible storage, and SFTP with pinned host keys.

### Control-plane recovery set

The control plane is recovered as one consistent set:

- `/var/lib/xpanel/control.db` with its `-wal` and `-shm` files: identity, sessions, MFA, tokens, jobs and audit;
- `/var/lib/xpanel/state` and `/var/lib/xpanel/generations`: desired state and configuration generations;
- `/etc/xpanel`: environments, protected credentials (`agent.token`, `server.secret`, `ingress.secret`), release trust and management TLS configuration;
- `/var/lib/xpanel-lifecycle`: installation receipt, lifecycle journal, and cutover snapshots.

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

## Diagnostics

- Disk full: check `df -h` and `df -i` for `/`, `/var/lib/xpanel` and `/home` before cleaning anything; keep current and rollback generations, the database with its WAL, backups and audit.
- Agent unreachable: compare `systemctl status xpanel-agent.service`, `journalctl -u xpanel-agent.service`, and `stat -c '%a %U:%G %n' /run/xpanel /run/xpanel/agent.sock`. Never widen the socket permissions.
- Every step-by-step procedure is in the [operational runbooks](operations/runbooks.md).
