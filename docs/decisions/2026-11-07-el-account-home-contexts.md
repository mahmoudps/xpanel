# SELinux contexts of account homes on EL

Date: 2026-11-07. Scope: Enterprise Linux hosts with SELinux enabled. Debian and Ubuntu take none of these paths.

## Problem

The agent runs as `unconfined_service_t`, which has no file transition, so every directory it creates under `/home` inherits `home_root_t`. Apache runs as `httpd_t` and may search that type but not read it. A measured AlmaLinux 9 host in Enforcing mode showed `home_root_t` on `/home/<user>` and `public_html`, `httpd_enable_homedirs` off, no file context rule for homes, and 3705 `httpd_t` read denials on `public_html`.

`restorecon` alone would not fix it. The base policy gives `public_html` the read-only `httpd_user_content_t`, a home outside `public_html` gets `user_home_t`, and addon and subdomain document roots sit at `/home/<user>/<domain>`, outside `public_html`.

## Decision

| Path | Type | Why |
|---|---|---|
| `/home/<user>` | `user_home_dir_t` (base policy) | sshd and Dovecot expect it. `httpd_enable_homedirs` lets `httpd_t` search it. |
| Entries of the home that do not start with a dot, and their trees, except `mail`, `etc`, `ssl`, `backups` | `httpd_sys_rw_content_t` | Everything PHP may open under `open_basedir`: document roots in any accepted place, `tmp` for sessions and uploads, `logs`, files beside the document root such as `wp-config.php`. |
| `~/.htpasswds` | `httpd_sys_content_t` | Apache reads the Directory Privacy password files. PHP has no reason to change them. |
| `~/mail` | `user_home_t` (base policy) | `dovecot_t` manages it through `userdom_manage_user_home_content_*`. Postfix delivers over LMTP and does not open Maildirs. |
| `~/etc`, `~/ssl`, `~/backups`, other dot entries | base policy | No web process needs them. nginx and Apache read certificates from `/etc/xpanel/ssl`, not `~/ssl`. |

The exclusion is one negative lookahead in one rule. Two overlapping rules would depend on the order of `file_contexts.local`, which `semanage` does not promise. A document root can never sit in an excluded directory because `validateDocRoot` refuses `PROTECTED_HOME_DIRS` and dot segments. A test keeps the two lists in step.

## Why `httpd_sys_rw_content_t` and not `httpd_user_rw_content_t`

Read against the CentOS Stream 9 policy source (`apache.if`, `apache.te`, `userdomain.if`):

- Apache under mpm-itk stays in `httpd_t` after it changes UID. PHP-FPM runs in `httpd_t` when its binary is labelled `httpd_exec_t`, and `init_nnp_daemon_domain(httpd_t)` admits that transition under `NoNewPrivileges`. Otherwise it runs unconfined. Both content templates give `httpd_t` manage rights on their `rw_content` type under `httpd_builtin_scripting`, so the two types are equal for these two.
- Reads differ. `httpd_sys_rw_content_t` is an `httpd_content_type`, readable with `httpd_builtin_scripting` alone. `httpd_user_rw_content_t` is an `httpd_user_content_type`, tied to `httpd_enable_homedirs` for reads.
- CGI decides it. suexec wrappers live under `/var/www`, so they run as `httpd_sys_script_t`, which manages `httpd_sys_rw_content_t` and has no rights on `httpd_user_rw_content_t`.
- The file manager helper, Git, tar during a restore, and the terminal run from the agent as `unconfined_service_t`, so neither type limits them. A file they create inherits the type of its directory.
- `httpd_unified` stays off: neither type needs it, and it would widen `httpd_t` to every content type.

## Isolation

Type enforcement never separated accounts here: all accounts share one type under either choice. Isolation stays what it was: one UID per account, 0750 homes, mpm-itk, and FPM units with `ProtectHome=tmpfs` and `BindPaths=<home>`. `httpd_enable_homedirs` grants search and no DAC access. The rule matches every `/home/*`, so an operator's own login under `/home` gets the same type on a relabel, with the same DAC limits.

Every relabel runs as the account through `runuser`. A home is tenant-writable, so a root walk could be steered outside the home through a swapped symlink. `restorecon` uses `-F` because every type above is customizable: without it, a tree that already holds `httpd_user_content_t` would keep it.

## How the policy reaches a host

- Fresh install: `configure_selinux` runs `scripts/selinux-account-homes.sh`.
- Upgrade: the installer does not run, so the rules stay as the install wrote them. A release that changes `scripts/selinux-account-homes.sh` must ship the step that applies it to installed hosts.
- New account: the generation that creates it runs `restorecon -F` on the home, `public_html`, `tmp`, `logs` and `mail`, as the account and without recursion, after creating them. Files the account then writes inherit the right type. Later generations read the type of these folders and run it again only for an account with a folder that has the type it was created with (`home_root_t`, below the home `user_home_dir_t`, or `user_home_t` where the rules name another type) or none, so a change does not start a program for every account.
- New document root outside `public_html`: the account creates it with `mkdir -p`, which gives it `user_home_t`, and Apache answers 403 for it. So below a folder the rules give to the web, `user_home_t` counts as the type a folder was created with too: the account's directories are relabelled as above, then the first folder of that path below the home, recursively and as the account. That also repairs the files and the parent folders of a document root made before this rule, once, at the first saved change or `xwhmapi config apply` after the update.
- Restore and transfer: the home is relabelled recursively after extraction, as the account.
- Directory Privacy: when it creates a password file, `~/.htpasswds` is relabelled recursively, as the account, before the `.htaccess` block names the file. Without it Apache answers 500 (`AH01620`).

## Known limits

- A file created directly in a home inherits `user_home_dir_t`, and `mv` keeps a label. A file that the file manager creates in `~` and then moves into a document root stays unreadable to Apache until `restorecon -RF` runs on it. Files created inside a document root are correct.
- A hidden file directly in the home, such as `~/.env`, stays unreadable to PHP. `httpd_read_user_content` would allow it, but it also opens `~/etc`, `~/ssl` and `~/backups`.
- `/home` is the only home base: the executor admits no other.

## Open, needs a live EL run

Measured on AlmaLinux 9, Rocky Linux 9 and CentOS Stream 9 in Enforcing mode with 0.1.159 (2026-12-18): `semanage` accepts the lookahead, `matchpathcon` returns the types above, `restorecon -F` run as the account succeeds and changes the SELinux user, and a PHP file the account writes in `public_html` is served. Still to confirm from real AVCs:

- `httpd_builtin_scripting` is on, and PHP-FPM's domain (`ps -eZ`), including inside `ProtectHome=tmpfs`.
- pure-ftpd's domain. The base policy has no rule for its binary, so it should run unconfined. If `ftpd_t`, it needs `ftpd_full_access`.
- Account Redis and memcached sockets in `~/.xpanel-cache`. `redis_t` or `memcached_t` may refuse that directory, and no rule covers it.
- suexec wrappers under `/var/www/xpanel-cgi` may need `httpd_sys_script_exec_t`.
- PHP `mail()` and MariaDB over its socket may need `httpd_can_sendmail` and `httpd_can_network_connect_db`. Neither is about homes, and neither is set.
