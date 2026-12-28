# Server configuration wizard (server tuning)

Date: 2026-12-19. Scope: xWHM **Server tuning** (`/whm/server/tuning`), the agent's read-only host
profile (`GET /host/tuning/profile`, `xpanel-agent/src/host_tuning.rs`), the sizing and its routes
(`/api/server/tuning`, `xpanel-api/src/server_tuning.rs`).

## Problem

A fresh server runs with package defaults that fit neither a 1 GB VPS nor a 64 GB host: nginx
and Apache worker counts, PHP-FPM pool sizes and MariaDB buffers do not follow the CPU, memory or
number of sites. xPanel already stores each of these settings and applies it through its own
validated path, but the operator has to know every value and every page. Other panels either
size one value from memory (cPanel), offer one "optimize" switch without saying what changes
(Plesk), or set fixed defaults (CloudPanel, Virtualmin). None shows current against recommended
with the reason before anything changes.

## What others do (study)

| Product | What it derives from the hardware | Source |
|---|---|---|
| cPanel & WHM Tweak Settings » SQL | Only `innodb_buffer_pool_size` (off by default): 8 MB under 512 MB RAM, proportional 8–128 MB up to 4 GB, 128 MB above; `open_files_limit` from the open tables | [Tweak Settings: SQL](https://docs.cpanel.net/whm/server-configuration/tweak-settings/sql/), [Auto-adjust MySQL limits](https://docs.cpanel.net/whm/scripts/the-auto-adjust-mysql-limits-script/) |
| cPanel PHP-FPM | Fixed pool defaults: `pm = ondemand`, `max_children = 5`, `max_requests = 20`, `process_idle_timeout = 10` | [PHP-FPM configuration values](https://docs.cpanel.net/knowledge-base/php-fpm/configuration-values-of-php-fpm/) |
| cPanel Initial Setup Assistant | Contacts, nameservers, quotas; no sizing (not confirmed from an official page) | — |
| Plesk Performance Booster | "Optimize the web server", "Optimize PHP settings", server-wide database optimisation that can be previewed and reverted; the directives and the hardware inputs are not published | [Website performance optimization](https://docs.plesk.com/en-US/obsidian/administrator-guide/website-management/websites-and-domains/plesk-for-linux-website-performance-optimization.80018/) |
| CloudPanel | Fixed pool `pm = ondemand`, `max_children = 250`, `max_requests = 100` | [Domains](https://www.cloudpanel.io/docs/v1/frontend-area/domains/) |
| Virtualmin post-install wizard | MariaDB size chosen from the old `my-small/medium/large/huge.cnf` presets; the page is being dropped | [Virtualmin forum](https://forum.virtualmin.com/t/mariadb-configuration-size-what-number-is-this/131185) |
| MySQLTuner | Read-only advice after at least 24 h of uptime: peak memory under 85 % of RAM + swap, used connections under 85 %, buffer pool larger than data + indexes, around 75–80 % of memory on a dedicated server | [README](https://github.com/major/MySQLTuner-perl), [INTERNALS](https://github.com/major/MySQLTuner-perl/blob/master/INTERNALS.md) |

Rules and defaults the sizing uses:

- **MySQL/MariaDB.** "On dedicated servers, up to 80 % of physical memory is often assigned to the
  buffer pool" ([MySQL buffer pool](https://dev.mysql.com/doc/refman/8.4/en/innodb-buffer-pool.html));
  `innodb_dedicated_server` uses 128 MB under 1 GB, half from 1 to 4 GB, three quarters above
  ([dedicated server](https://dev.mysql.com/doc/refman/8.4/en/innodb-dedicated-server.html)). The
  pool is a multiple of the 128 MB chunk size ([InnoDB parameters](https://dev.mysql.com/doc/refman/8.4/en/innodb-parameters.html)).
  MariaDB's `max_connections` defaults to 151 ([server variables](https://mariadb.com/kb/en/server-system-variables/)).
  A hosting server is not dedicated to the database, so xPanel spends a share of the memory budget
  on it and caps the pool at three quarters of memory.
- **PHP-FPM.** `pm.max_children` "sets the limit on the number of simultaneous requests"; `ondemand`
  ends idle workers after `process_idle_timeout`
  ([FPM configuration](https://www.php.net/manual/en/install.fpm.configuration.php)).
  `max_children = (memory available for PHP) / (average worker memory)`
  ([Liquid Web](https://www.liquidweb.com/help-docs/server-administration/linux/troubleshooting-guide-php-fpm-and-max_children/)).
- **nginx.** `worker_processes` "the number of available CPU cores would be a good start (`auto`)";
  `worker_connections` counts every connection, proxied ones twice, and is capped by the open-file
  limit ([core module](https://nginx.org/en/docs/ngx_core_module.html)).
- **Apache.** Prefork-style MPMs (mpm-itk is one) run one process per request; `MaxRequestWorkers`
  defaults to 256 and `ServerLimit` must be at least as large
  ([mpm_common](https://httpd.apache.org/docs/2.4/mod/mpm_common.html)). Behind nginx, Apache only
  serves dynamic requests that nginx has already buffered, so fewer workers are needed.
- **OPcache.** `memory_consumption` 128 MB, `interned_strings_buffer` 8 MB, `max_accelerated_files`
  10000 rounded up to the next prime ([OPcache configuration](https://www.php.net/manual/en/opcache.configuration.php)).
- **Redis.** `maxmemory` 0 is unlimited; `allkeys-lru` "is a good default" for a cache
  ([eviction](https://redis.io/docs/latest/develop/reference/eviction/)); the shipped policy is
  `noeviction`.
- **Kernel.** `net.core.somaxconn` defaults to 4096 since Linux 5.4 (was 128)
  ([ip-sysctl](https://docs.kernel.org/networking/ip-sysctl.html)); `vm.swappiness` 0–200, default 60
  ([vm](https://docs.kernel.org/admin-guide/sysctl/vm.html)); `fs.file-max` has no fixed default
  ([fs](https://docs.kernel.org/admin-guide/sysctl/fs.html)).
- **Swap.** Red Hat's table: twice the memory up to 2 GB, equal to it up to 8 GB, at least 4 GB
  above (read from search results; the RHEL page refused automated fetches).
- **journald.** `SystemMaxUse` defaults to 10 % of the file system, at most 4 G
  ([journald.conf](https://www.freedesktop.org/software/systemd/man/latest/journald.conf.html)).

## What xPanel already has

| Area | Store and validator | Apply path |
|---|---|---|
| nginx workers (`workerProcesses`, `workerConnections`, `workerRlimitNofile`) | `ServerSettings.nginx` in `server.json`; checked by `xpanel_os::validate::validate_nginx_workers` (rlimit at least twice the connections) | `PUT /api/server/settings` → `store_mutate("server.settings.put")` → agent `/state/apply` (new generation); `server_settings::Undo` restores the file if the host apply fails |
| Apache workers (mpm-itk) | `ServerSettings.apache`; `validate_apache_workers` | same as nginx |
| PHP-FPM pool defaults | `ServerSettings.php_pool_defaults`; `validate_fpm` | `PUT /api/server/php/pool-defaults` with `expectedRevision` (`php-pool-defaults`) → `store_mutate("server.php.dispatch")` → `/state/apply` |
| MariaDB tuning | Agent drop-in `95-xpanel-tuning.cnf` (`db_tuning.rs`, bounded keys) | `POST /host/databases/tuning/apply` with the drop-in revision: write, restart, read back the effective values, restore on failure; one rollback copy (`tuning/rollback`) |
| Tweak Settings » SQL | `server/tweak-settings.json` (`sql.autotuneLimits`, `sql.innodbBufferPoolByRam` = a quarter of memory, `sql.defaultCollation`, `sql.defaultMode`) rendered into `90-xpanel.cnf` | The `95-` drop-in wins over it |
| Host facts | `/host/info` (memory, cores, kernel, OS, disks), `server_health` (swap) | — |
| Firewall, SSH auto-ban, backups | `firewall` state (`enabled`), `security-tools/ssh-autoban.json`, `BackupSchedule` | Their own pages |
| Kernel, journald and OPcache | `ServerSettings.host_tuning` in `server.json` (`swappiness`, `somaxconn`, `fileMax`, `journalMaxUseMib`, `opcacheMemoryMib`, `opcacheFiles`), bounded by the state validator | same as nginx; `xpanel_os::host_tuning` renders `/etc/sysctl.d/99-xpanel-tuning.conf` (loaded with `sysctl -p`), `/etc/systemd/journald.conf.d/99-xpanel-tuning.conf`, and `-d` options on each account's PHP-FPM unit, since OPcache sizes its memory when the master starts |
| Redis memory limit | `redis.conf` | `POST /host/databases/services/redis/memory {maxMemoryBytes, expectedBytes}`: 409 when the limit changed, then the file and `CONFIG SET`, without a restart that would empty an unsaved cache |

Config-as-code export/preview/apply covers `server.json` (and so nginx, Apache and pool defaults)
but not the MariaDB drop-in; a generation rollback restores `server.json` only.

## Decision

1. **One read-only host profile.** `GET /host/tuning/profile` returns cores, memory, swap, the root
   and home disks with their type (`lsblk ROTA`: `ssd`/`hdd`), OS, kernel, virtualization
   (`systemd-detect-virt`), installed services and their versions (nginx, Apache, Redis, MariaDB),
   `vm.swappiness`, `net.core.somaxconn`, `fs.file-max`, the merged journald `SystemMaxUse`, and
   MariaDB's effective variables with the tuning drop-in and its revision. A fact the host does not
   report is `null`.
2. **One pure sizing function.** `server_tuning::plan(facts, goals)` gives every row: setting,
   current, recommended, unit, state and reason (an i18n key with its values). Goals are the
   workload (small sites, WordPress-heavy, app hosting, mail-heavy), the expected site count and a
   safety margin (10–50 %, default 20).
   - Memory budget: memory minus 384 MiB for the system and the panel (plus 256 MiB on a
     mail-heavy server, never more than half the memory), minus the safety margin; split database /
     PHP / web / cache by workload (small 25/45/15/5, WordPress 30/45/10/10, app 35/35/10/10,
     mail 25/30/10/5). The rest stays for the page cache.
   - nginx: `worker_processes auto`; `worker_connections` 1024 under 2 GiB, 2048 under 8 GiB, 4096
     above; `worker_rlimit_nofile` four times that, at least 8192. nginx gets more than the saved
     value when its sites need it (`nginx_open_files`): each site has two log files, and a reload holds them twice.
   - Apache (when the engine is Apache): `MaxRequestWorkers = ServerLimit` = web budget / 15 MiB,
     between 25 and 50 per core; spare servers from the core count.
   - PHP-FPM pool defaults: `ondemand` (`dynamic` only for app hosting with no more sites than
     cores); `max_children` = PHP budget / worker size (40, 64 or 96 MiB) shared by the sites
     assumed busy at once (one in 8, 4 or 2), between 2 and 8 per core (at most 64);
     `max_requests 500`.
   - MariaDB drop-in: buffer pool = database budget in 128 MiB steps (at least 128 MiB, at most three
     quarters of memory); `max_connections` = 50 + 2–4 per site, limited to the database budget at
     4 MiB a busy connection, 50–2000; `tmp_table_size = max_heap_table_size` = budget / 32 in
     16 MiB steps, 16–256 MiB; `table_open_cache` 200 + 20 per site, 400–8000.
   - Host rows: OPcache memory and files, Redis `maxmemory` (the cache budget, never below its use plus
     a quarter), `vm.swappiness 10`, `somaxconn` at least 4096, `fs.file-max` at least 262144, journald
     cap 5 % of the root file system (256 MiB–2 GiB).
   - Advisory rows (shown, never written): swap by the Red Hat table (at most a tenth of the free
     disk), firewall on, SSH auto-ban on, a backup schedule on. Each is changed on its own page.
   - On 1 vCPU / 1 GB (960 MiB reported): nginx 1024/8192, Apache 25, PHP `ondemand` 2 per pool,
     buffer pool 128 MiB, 50 connections, 16 MiB temporary tables, OPcache 64 MiB, swap 1920 MiB.
3. **Review before change.** `POST /api/server/tuning/plan {goals}` returns the plan and its
   revision (a hash of the goals and every row's current and recommended value).
   `POST /api/server/tuning/apply {goals, items, expectedRevision}` names rows, never values: the API
   reads the facts again, makes the plan again and refuses with 409 if its revision differs, refuses
   a row that is unknown, advisory or already at its value, and checks every new value with the
   validator of its owning path before the first change.
4. **Existing apply paths only.** Database rows go to the agent's tuning apply (merged into the
   drop-in's current rows; restart and read-back; restore on failure); nginx and Apache rows to
   `server.settings.put`; PHP rows to the pool-defaults put with its revision. Each is applied to
   the host before the next; a failed step takes back the steps before it and answers with
   `rolledBack`. No new configuration file or parallel writer exists.
5. **One-action revert.** The run (`server/panel/server-tuning.json`, mode 600) keeps every row's
   before and after, the sections it replaced and the drop-in revision it wrote.
   `POST /api/server/tuning/revert {expectedRevision}` first checks that each part still holds what
   the run wrote (otherwise 409, nothing changes), then restores the sections through the same paths
   and rolls the drop-in back. Both apply and revert write an audit entry (`server.tuning.apply`,
   `server.tuning.revert`, target `server:tuning`).
6. **No lock-out risk.** The wizard never touches the firewall, the SSH port or the panel binding;
   those stay on their pages with their staged auto-revert.

## Open

- Swap is advisory here: its size changes on its own page.
- The worker sizes (40/64/96 MiB PHP, 15 MiB Apache, 4 MiB per MariaDB connection) are planning
  figures; measuring the host's real RSS per pool would replace them.
- Covered by unit tests (four host sizes) and an API feature test with the test agent; not yet run
  against a real host.

Review fetches a fresh plan when leaving the goals step. A repeated review of the
same revision preserves the operator's selection. Apply and revert serialize in the
API process. Duplicate, unmanaged and malformed rows are rejected before writes.
The wizard requires the database agent to confirm changes and return a revision
before continuing. A failed web restore prevents reporting a successful rollback.
