# Installing xPanel

This guide describes the Pure-Rust installer contract of this source revision: `scripts/install.sh` and `rust/bin/xpanel-ctl` (`rust/crates/xpanel-lifecycle`).

> The [releases page](https://github.com/mahmoudps/xpanel/releases) lists the signed releases the command below installs. The installer requires **zero** Node.js, pnpm, or C compiler on target production hosts. Install it on a fresh server dedicated to it, and keep backups elsewhere. [Status](STATUS.md) says what was tried on which system.

## Quick install

Check the host first ([step 1](#1-check-the-host)) and point the DNS names at it ([step 2](#2-plan-dns-and-the-firewall)). Then run, as root on the server:

```sh
curl --proto '=https' --tlsv1.2 -fsSL https://github.com/mahmoudps/xpanel/releases/latest/download/xpanel-install.sh | sudo bash
```

It opens the [setup page](#the-setup-page). To install in the terminal instead, give options after `| sudo bash -s --`: `--dry-run` shows the plan, `--management-hostname=NAME` installs. Add the options of [step 5](#5-install), or build the whole command with the **[install command generator](https://xpanel.atyaf.co/install/)**; it offers exactly the options of `scripts/install.sh`. `--migrate-in-place --dry-run` plans the conversion of a server that runs another panel, or none, and changes nothing. [CONVERT.md](CONVERT.md#1-what-is-open) names the panels and systems this release converts.

`xpanel-install.sh` stops at the first problem. It:

1. refuses unless it runs as root on x86_64 with a supported system;
2. resolves the release once (the newest, or `--version=X.Y.Z`) and downloads it over HTTPS from that release's own address into `/root/xpanel-release/X.Y.Z`. The script of an older release does the same: it installs the newest release, not its own, unless you give `--version=X.Y.Z`;
3. checks the archive's SHA-256 against the signed publisher manifest and the manifest's Ed25519 signature against the publisher keys pinned in the script, before it extracts or runs anything;
4. without options, starts that release's setup page; with options, runs its `scripts/install.sh` with `--new-install`, the verified release inputs of [step 3](#3-prepare-the-release-inputs) and your options. The installer verifies the release again before it changes the host.

When a release publishes no archive key, pass the key file you received from the publisher with `--archive-key=/root/xpanel-trust/archive.key`.

To read the script before it runs, download it, check it against the release's checksums, then run it:

```sh
curl --proto '=https' --tlsv1.2 -fsSLO https://github.com/mahmoudps/xpanel/releases/latest/download/xpanel-install.sh
curl --proto '=https' --tlsv1.2 -fsSLO https://github.com/mahmoudps/xpanel/releases/latest/download/SHA256SUMS
sha256sum --check --ignore-missing SHA256SUMS
sudo bash xpanel-install.sh --dry-run
```

### The setup page

`rust/bin/xpanel-setup` of the verified release serves the page as the transient unit `xpanel-setup.service`, so neither a closed browser nor a dropped SSH session ends an install. The terminal shows:

- the address, `https://<server address>:2085/#code=XXXX-XXXX` (`--setup-port=N` picks another port), and the code by itself;
- the SHA-256 of the page's certificate. A new server has no public certificate yet, so the browser warns once: compare that line with the certificate the browser shows, then continue;
- the way round a closed port: `ssh -L 2085:127.0.0.1:2085 root@<server address>`, then `https://127.0.0.1:2085/`.

The steps are:

1. **Server**: the system, memory, free space, account isolation, disk limits, ports and public address, measured. A point that would stop the install is named here, and nothing can be started until it is repaired.
2. **Name and certificate**: the panel's name, taken from the server's own name when it has a public one, and whether it points here, looked up again and again. A server without a domain takes its public IPv4 address instead. The Let's Encrypt terms are never accepted for you.
3. **Services** and the PHP version, chosen by the measured memory and system.
4. **Review**: every choice with a way back, the same install as one command, and an optional trial that runs the installer's dry run and changes nothing.
5. **Install**: the stages, the share done by finished stages and handled packages, and the installer's own output. `/var/log/xpanel-setup.log` keeps it. At the end the page links to xWHM and shows the administrator's first password when asked, which the panel replaces at the first sign-in; if only the certificate is missing, it asks for it again.

A code opens one browser and is then replaced; the terminal shows the next one. The port is opened in a running firewalld or ufw while the page is there and closed after it. The page ends an hour after its last use, 15 minutes after a finished install, or with Ctrl+C in the terminal while nothing is being installed.

Steps 3 to 5 below describe the same installation by hand, from release files you already hold.

## 1. Check the host

| Requirement | Detail |
|---|---|
| Operating system | Ubuntu 22.04 LTS, Ubuntu 24.04 LTS, Ubuntu 26.04 LTS, Debian 12, Debian 13, AlmaLinux or Rocky Linux 8, 9 or 10, or CentOS Stream 9 or 10. These are the qualification profiles. On 2026-12-24 the public release 0.1.266 was installed on a clean lab guest of each system except the three of version 10 with MariaDB, mail, DNS and FTP, then updated to 0.1.267 while every one of these services kept answering. This includes mail with Dovecot 2.4 on Ubuntu 26.04 and Debian 13. Mail to and from other hosts was not part of these trials. AlmaLinux 10, Rocky Linux 10 and CentOS Stream 10 joined them the same day: the public release 0.1.268 installed on a clean lab guest of each with the same services and SELinux enforcing, ran a site on every PHP version from 7.4 to 8.6 across them, and kept every service after a restart. On CentOS Stream 10, a 0.1.267 installed with the installer of 0.1.268 was updated to 0.1.268 while every service kept answering. Install 0.1.268 or later on version 10: earlier releases stop there with "SELinux refused the xpanel-account-probe context". AlmaLinux 8.10 and Rocky Linux 8.10 followed that day with a lab build of 0.1.269, which they need: see [Enterprise Linux 8](#enterprise-linux-8). |
| Server | A fresh server dedicated to xPanel, with root access and a running systemd. A server that runs another panel keeps it: install xPanel on another one and transfer the accounts from xWHM → Transfers. HestiaCP, CyberPanel, DirectAdmin, CloudPanel and aaPanel can also be converted in place, with a way back, on [these systems](CONVERT.md#1-what-is-open). |
| cgroups | The cgroup v2 unified hierarchy with the `cpu`, `memory`, `io` and `pids` controllers. The installer refuses without them. AlmaLinux 8 and Rocky Linux 8 start with cgroup v1: see [Enterprise Linux 8](#enterprise-linux-8). |
| IPv6 | A kernel with IPv6; the server needs no IPv6 address. The installer refuses a kernel that starts with `ipv6.disable=1`. To switch IPv6 off, set `net.ipv6.conf.all.disable_ipv6=1` in `/etc/sysctl.d/` instead. |
| Size | The control plane targets 1 vCPU and 1 GB of memory. This is an acceptance budget, not a measured guarantee; hosted services and accounts need more. See [standards](STANDARDS.md#resource-targets). |
| `/home` | ext4, where the installer enables journaled user quota, or XFS mounted with `uquota` at boot. An account is created on a filesystem without user quota too, but its disk limit is then not in force: the answer of the change, the account list and **Site health** in xWHM say so until quotas are on (step 4 of [First start](#6-first-start)). Disk limits for single sites also need XFS mounted with `prjquota`; they are optional. |
| Kernel | The installer makes sure every bootable kernel carries the quota format modules. On Ubuntu 22.04 and 24.04 it adds `linux-modules-extra` when needed, with the meta-package that brings the modules of every later kernel. That one asks for the firmware of real devices, 625 MB on disk. On 24.04 the empty `linux-firmware-minimal` takes its place unless the server has the firmware already. Ubuntu 22.04 has no such package, so the firmware is installed there: without the meta-package the next kernel would start without disk quotas. Ubuntu 26.04 and Debian ship these modules with every kernel. |
| SELinux | On Enterprise Linux, SELinux stays enforcing; the installer sets the ports, booleans and file contexts xPanel needs, and loads three small rule modules from `/etc/xpanel/*.cil`: the account probe connection, the OpenDKIM spool lookup, and the pipes the agent hands to systemd when it starts a confined helper. Version 8 with `--with-dns` gets a fourth, for the zones and DNSSEC keys of PowerDNS. |
| Package updates | Many new servers run their own package update right after their first start. The installer waits up to 10 minutes for it and says what it waits for, then ends with the reason and the program that still holds the lock; run it again once the update ended. |
| Package source | When a source of Debian or Ubuntu does not give every package, the installer asks for the missing ones up to 6 times, 30 seconds apart, then ends with their names and the reason. What arrived is kept in `/var/cache/apt/xpanel-install`, so a later run asks only for the rest. The folder is removed once every package is installed, and the server's own apt cache stays as it was. A source that gives no list, such as one of a program that is gone, is left out, and the end names it when a package is missing. On AlmaLinux, Rocky and CentOS Stream it is the same, except that dnf itself removes the packages it installed. |
| Existing services | The xPanel API and agent must not be running. Existing DNS configuration and zones are preserved, and the installer refuses to take them over without a reviewed migration. An existing MariaDB data directory is kept; it must be running with local root socket access. |

The live installer provisions Apache with `mpm-itk` behind nginx. It refuses other web engine or MPM choices, so no account ever shares an identity.

### Package sources

| Profile | Repositories the installer enables |
|---|---|
| Ubuntu 22.04 and 24.04 | `universe` and the `ppa:ondrej/php` PHP archive |
| Ubuntu 26.04 | `universe` and Sury's PHP repository, added as on Debian: the PPA has no packages for 26.04. Its suite for 26.04 has no keyring package, so the pinned key, valid until 2028-02-04, is not renewed by apt there. |
| Debian 12 and 13 | Sury's PHP repository, `https://packages.sury.org/php/`, as `/etc/apt/sources.list.d/php.sources`. The installer unpacks the vendor's keyring package without running its scripts. It installs the key only if the keyring holds exactly the pinned primary key `1505 8500 A023 5D97 F5D1 0063 B188 E2B6 95BD 4743`. apt then installs `debsuryorg-archive-keyring` from the signed source, which keeps the key current. Another entry for the same repository, as another panel or an administrator leaves in a `.list` or `.sources` file, is switched off with a copy beside it: apt refuses two keys for one address. |
| Enterprise Linux | CRB (`powertools` on 8), EPEL and Remi. Packages the repositories lack, such as `mpm-itk`, are built from pinned upstream sources, in `/var/lib/xpanel/source-builds`, so a server may mount `/tmp` `noexec`. |

### Enterprise Linux 8

AlmaLinux 8 and Rocky Linux 8 get security fixes until 2029-05-31. Prefer version 9 or 10 for a new server. On 8:

- Tried on 2026-12-24 on a clean lab guest of each, with a lab build of 0.1.269, SELinux enforcing and no refusal: the
  install with MariaDB, mail, DNS and FTP; a site on every PHP version from 5.6 to 8.6; a self-signed certificate, Web
  Disk, a calendar, a static application with a build step, a scheduled task with its message, a terminal, a backup, the restore of a
  deleted file and a virus scan; and the same services after a restart. The panel's pages in a browser, a Let's Encrypt
  certificate, a move from another server, and mail to and from other hosts were not part of it.
- The system starts with cgroup v1, and xPanel needs v2. Switch it on before the install; the server restarts:

  ```bash
  grubby --update-kernel=ALL --args=systemd.unified_cgroup_hierarchy=1 && grub2-mkconfig -o /etc/grub2.cfg && reboot
  ```

- The installer enables the module streams `nginx:1.24`, `mariadb:10.11`, `postgresql:16`, `redis:6` and `php:8.2`. The
  default streams are years older.
- With mail, `gcc-toolset-14` is installed beside the system compiler (225 MB): the mail search index needs a newer one.
- The installer adds `Include /etc/ssh/sshd_config.d/*.conf` to the top of `/etc/ssh/sshd_config`, which does not read that
  folder by itself, and keeps the earlier file beside it.
- An FTP login limited to a folder follows links: if the folder is a link, the login opens what it points to. On the other
  systems it follows none ([OPERATIONS.md](OPERATIONS.md)).
- **Isolation is weaker than on 9 and 10.** The kernel has no Landlock and systemd 239 no `SocketBindDeny=`, so a program
  of an account can listen on a free TCP port above 1023. The firewall still decides what the outside reaches. systemd
  239 also ignores `ProtectProc=`, so a program of an account can see the process list of the server. A terminal, a build
  or an import, which runs in a short-lived unit, also goes without `LockPersonality=` and `RestrictSUIDSGID=`;
  `NoNewPrivileges=` holds there. Separate users,
  private homes, resource limits and disk quotas hold as on the other systems.
- **A background program ends with its SSH login while login isolation hides other users and their processes** (*Account
  isolation* in xWHM, off on a new server). The kernel needs a separate process space for each login there, so a program
  left running with `nohup` or in `screen` stops at logout. Scheduled tasks, running applications and the panel's
  terminal go on. With the switch off, such a program goes on as on the other systems.
- The proxy in front of Web Disk and of an account's application stays running after its first use: the one of systemd 239
  has no limit on idle time.
- `/proc/pressure` does not exist, so the pressure figures say they are unavailable, and so does the list of systemd timers.
- The system's Python is 3.6. An account's Python application can use 3.9, 3.11 or 3.12 from the software center.

### Ubuntu 26.04: `sudo` while login isolation is on

`sudo` on Ubuntu 26.04 is `sudo-rs`. While at least one login isolation switch is on (*Account isolation* in xWHM, all off on a
new server), it does not know some settings of the rule file `/etc/sudoers.d/xpanel-shell-jail`. For an administrator:

- Every `sudo` prints a three-line warning on standard error. The command, its output and its exit status are right. A
  script that reads both outputs as one value (`$(sudo … 2>&1)`) reads the warning too.
- `visudo -c` says `invalid sudoers file` and ends with status 1, although the rules work. `visudo.ws -c`, which belongs to the
  original `sudo.ws` that the rule is written for, ends with status 0.

An account's login shows no warning. Both effects end when the login isolation switches are off: the rule file is removed then.

### PHP versions

The versions a server can install are the ones its PHP package source builds, read on 2026-12-21, for
Ubuntu 26.04 on 2026-12-27:

| Profile | Source | PHP versions |
|---|---|---|
| Ubuntu 22.04 and 24.04 | `ppa:ondrej/php` | 5.6, 7.0, 7.1, 7.2, 7.3, 7.4, 8.0 to 8.6 |
| Ubuntu 26.04, Debian 12 and 13 | `packages.sury.org/php` | 5.6, 7.0, 7.1, 7.2, 7.3, 7.4, 8.0 to 8.6 |
| Enterprise Linux 9 and 10 | Remi (`remi-safe`) | 7.4, 8.0 to 8.6 |
| Enterprise Linux 8 | Remi (`remi-safe`) | 5.6, 7.0, 7.1, 7.2, 7.3, 7.4, 8.0 to 8.6 |

- **Software, PHP** offers that list for the server it runs on, and PHP 5.4, which the server builds itself (below).
  Asking for another version is refused with the range the system builds ("PHP 5.6 is not built for this system: its package source builds PHP 7.4 to 8.6").
- An account chooses among the versions with PHP-FPM installed on its server
  (`GET /api/domains`, `phpVersions`); a request that puts a site on another version is refused.
- `php` in a scheduled task or a shell is the server's default version, whichever others are installed: xPanel writes
  it as `/usr/local/bin/php`; a program already there stays as it is. Name a version (`php8.3` on Debian and Ubuntu,
  `php83` on Enterprise Linux) where a task needs one.
- Each version is listed with its upstream state from php.net: active support, security fixes only, or end of life,
  with the date security fixes end. A version past its end of life stays listed and installable, because a moved
  site may need it; the mark is the warning.
- The package set follows what each version builds in: `json` is its own package below PHP 8.0 and `opcache` below
  8.5; on Enterprise Linux `zip` is `pecl-zip` below 8.6 and `zip` from 8.6, `sodium` is
  `pecl-libsodium` below 7.2, and `json` is `pecl-jsonc` on 5.6.
- **PHP 5.4** is in no package source, and its makers ended all fixes for it in September 2015. A server that needs it
  for an old site builds it from pinned sources with the published security fixes of later versions, and installs it as
  one package beside the others: `xwhmapi php install 5.4` or **Software, PHP**. The build needs a compiler, which is
  installed with it, 700 MB of free memory, 1200 MB of free disk and 15 to 20 minutes. It
  works at the lowest priority and leaves nothing behind when it is stopped. PHP 5.4 is never the server's default and
  never stands in for a version from 5.5 on; a moved site that ran 5.4 or older gets it. `short_open_tag` is off in it
  as in every other version, so that a change of version never shows a page's code to visitors; a move turns it on for
  each site whose code opens with `<?`, and a site uploaded by hand needs it in its own PHP settings. On Enterprise Linux 9
  and 10 a site on PHP 5.4 cannot make or check signatures with SHA-1 (`openssl_sign()` and `openssl_verify()` without
  an algorithm), because the system refuses them, as it does for every other PHP version there. A release that
  changes the fixes builds it again by itself. `scripts/php-source/SOURCES.md` lists the sources, every fix, what it does not have
  and the faults that stay open.
- **ionCube Loader** runs PHP files that were encoded with the ionCube PHP Encoder, as WHMCS is. It is the extension
  `ioncube_loader` of **Software, PHP**, or `xwhmapi php-extension enable ioncube_loader version=8.3`, for PHP 5.6 to 8.5
  without 8.0, which ionCube left out. It is ionCube's own closed program and free of charge; nothing of it is in xPanel.
  On Enterprise Linux it is Remi's package. On Debian and Ubuntu, whose package sources have none, the server fetches the
  pinned release 15.5.1 from ionCube (30 MB), compares its SHA-256 and makes the package `php8.3-ioncube-loader` with it
  and its licence (`/usr/share/doc/php8.3-ioncube-loader/copyright`). It is then on in every PHP program of that version,
  scheduled tasks included; the switch on the page is for the sites. No package source updates that package: a later
  release of xPanel with a newer Loader installs it where the old package was removed first (`apt purge`).
- The panel's own PHP tools (phpMyAdmin, phpPgAdmin) run on a version from 7.4 to 8.4, the range their packaged
  releases support, whatever versions the sites use. The phpMyAdmin package of Ubuntu 26.04 and Debian 13 starts on 8.2
  at least, and only such versions are offered for it there. OpenLiteSpeed's PHP is offered for 7.4 to 8.4.
- A server that an earlier release installed on Ubuntu 26.04 has only the PHP 8.5 of Ubuntu. The first start of this
  release adds Sury's repository, in the package job of the update, and **Software, PHP** then installs the other
  versions. The first of them brings Sury's `libpcre2` and `php-common`; PHP 8.5 goes on with its files. The next system
  update replaces its packages with Sury's newer 8.5 build.

The installer always installs the web stack (nginx, Apache, PHP-FPM), PostgreSQL, Redis, nftables, quota tools, the Web Disk and calendar servers, and the statistics engines. Ubuntu 26.04 and Debian 13 no longer package Webalizer, so AWStats is their statistics engine. Redis is installed as the program each account runs its own cache from; the server-wide Redis service of a new installation is off until the administrator starts it under Databases, and one the server had before stays as it was. The `--with-*` options add the optional services listed in [step 5](#5-install). Target hosts do **not** require Node.js, pnpm, or a C compiler; release archives carry compiled Rust binaries (`rust/bin/*`) and the prebuilt static SPA (`apps/ui/dist/`).

## 2. Plan DNS and the firewall

Choose one management host name, for example `panel.example.com`, and point it at the server's management address before installing. Without a domain, use the server's public IPv4 address as the name ([an address instead of a name](#an-address-instead-of-a-name)). The three products open there, each on its own port:

| Product | URL |
|---|---|
| xPanel | `https://panel.example.com:2083` |
| xWHM | `https://panel.example.com:2087` |
| xMail | `https://panel.example.com:2096` |

Any other name of the server leads to these addresses on the same ports, the names of the hosted sites too: `https://site.example:2083` answers with the certificate of that site, so the browser shows no warning. With `/cpanel`, `/whm` or `/webmail` after it, `https://panel.example.com` leads to them without a port. Two more names are optional: `whm.panel.example.com` and `mail.panel.example.com` lead to xWHM and xMail without a port or a path once they point at the server; the next certificate then covers them too. [The ingress guide](../deploy/nginx/README.md#which-address-leads-where) lists every case.

### An address instead of a name

A server without a domain gives its public IPv4 address as the name, once more as the address:
`--management-hostname=203.0.113.10 --management-address=203.0.113.10 --accept-acme-terms`. The panel opens at
`https://203.0.113.10:2087` with a certificate that browsers trust. Let's Encrypt gives an address about six days, and the
server renews it by itself, so port `80` stays open. An IPv6 address, a private address and an
[in-place conversion](CONVERT.md) need a name. Move the panel to a name later in xWHM under **Service certificates**, or with
`xwhmapi ssl panel name=panel.example.com acceptTerms:=true`.

Make these ports reachable from the internet:

| Port | Use |
|---|---|
| `80` | ACME HTTP-01 challenges for the management certificate, and hosted sites |
| `443` | Hosted sites |
| `2083`, `2087`, `2096` | xPanel, xWHM and xMail |
| `22` | SSH |
| `2078`, `2080` | Web Disk, and calendars and contacts |
| `25`, `465`, `587`, `110`, `995`, `143`, `993` | Mail, when installed with `--with-mail` |
| `53` (TCP and UDP) | Authoritative DNS, when installed with `--with-dns` |
| `21` and the passive range | FTP, when installed with `--with-ftp` |

The private API listeners `12083`, `12087` and `12096` bind to loopback only; nginx terminates TLS in front of them.

## 3. Prepare the release inputs

The installer works only from authenticated inputs. Keep every input on durable root-owned storage: paths under `/tmp`, `/var/tmp` or `/home` are refused.

| Input | Description |
|---|---|
| Release archive | `xpanel-release-X.Y.Z.tar.gz` containing compiled `rust/bin/*`, static `apps/ui/dist/`, `deploy/systemd/`, and `scripts/` |
| Publisher manifest | `xpanel-release-X.Y.Z.manifest.json`, beside the archive. It carries the Ed25519 signature over the version, schema version, archive SHA-256 and unpacked size. |
| Archive SHA-256 | Obtained from the publisher through a separate channel |
| Archive authentication key | The key that authenticates the archive inventory. Root-owned, mode `0600`, at least 32 bytes. |
| Release trust file | Root-owned JSON, mode `0600` |
| Publisher keys file | Root-owned JSON with the trusted Ed25519 public keys |

The release trust file names the archive key:

```json
{
  "keyId": "<archive key id>",
  "signingKeyPath": "/root/xpanel-trust/archive.key"
}
```

The publisher keys file lists between 1 and 8 Ed25519 public keys:

```json
{
  "schemaVersion": 1,
  "keys": [
    { "keyId": "<publisher key id>", "algorithm": "ed25519", "publicKey": "-----BEGIN PUBLIC KEY-----\n...\n-----END PUBLIC KEY-----\n" }
  ]
}
```

The installer keeps copies of the trust in `/etc/xpanel` (`release-trust.json`, `release-hmac.key` and `release-keys.json`). Later releases are authenticated with those copies via `xpanel-ctl`.

Verify the archive digest and unpack into a root-owned directory before running the installer:

```sh
sha256sum -c <<< "<archive sha256>  /root/xpanel-release/xpanel-release-X.Y.Z.tar.gz"
install -d -m 0755 /root/xpanel-src
tar -xzf /root/xpanel-release/xpanel-release-X.Y.Z.tar.gz -C /root/xpanel-src
```

Run the installer from this extracted copy. It prefers the bundled controller. If the bootstrap needs to extract the controller from a digest-checked archive, it uses a private directory under `/root` so every parent passes the trust checks. It verifies the archive and compiled Rust runtime (`rust/bin/*` and `apps/ui/dist/index.html`) before changing the host.

## 4. Inspect the plan

A dry run renders the package list, directory layout, service units and management TLS plan without changing the host. It also checks that the archive, its manifest (`xpanel-release-X.Y.Z.manifest.json` beside it) and the trust files exist and are root-owned; the live run verifies the archive and copies the trust into `/etc/xpanel`:

```sh
bash /root/xpanel-src/scripts/install.sh --dry-run --new-install \
  --artifact=/root/xpanel-release/xpanel-release-X.Y.Z.tar.gz \
  --artifact-sha256=<archive sha256> \
  --release-trust-file=/root/xpanel-trust/release-trust.json \
  --release-keys-file=/root/xpanel-trust/release-keys.json \
  --with-mail --with-dns --dns-address=<management address> --with-ftp --with-mariadb \
  --management-hostname=panel.example.com --management-address=<management address> \
  --accept-acme-terms
```

Review the output before continuing. A dry run does not certify package availability, services or host permissions.

## 5. Install

Run the same command as root without `--dry-run`. Consider running it in a transient unit, for example with `systemd-run --wait --collect`, so a dropped SSH session cannot interrupt it.

| Option | Effect |
|---|---|
| `--new-install` | Required for live provisioning: an authenticated, versioned release under `/opt/xpanel/releases/<version>` with the `/opt/xpanel/current` link |
| `--artifact`, `--artifact-sha256`, `--release-trust-file`, `--release-keys-file` | The authenticated release inputs from [step 3](#3-prepare-the-release-inputs) |
| `--php=8.3` | PHP version for the default pool (default `8.3`): any version this system builds, see [PHP versions](#php-versions); another is refused before anything is installed |
| `--with-mail` | Postfix, Dovecot with LMTP, Sieve and full-text search, and OpenDKIM. Ubuntu 26.04 and Debian 13 ship Dovecot 2.4, and xPanel writes its configuration form there; the other systems ship Dovecot 2.3. The software center adds it later to a server installed without it |
| `--with-dns --dns-address=IP` | PowerDNS with the BIND backend on an address assigned to this host |
| `--with-ftp` | Pure-FTPd. The software center adds it later to a server installed without it |
| `--with-mariadb` | MariaDB with protected local administrator access |
| `--with-modsecurity` | ModSecurity for nginx. The OWASP Core Rule Set comes with the panel, the same long-term edition on every system. The software center installs the same packages later, from the same system profile. Refused on Ubuntu 22.04 before anything is installed ("ModSecurity for nginx is not packaged for Ubuntu 22.04"): jammy builds `libmodsecurity3` but no nginx connector, `libnginx-mod-http-modsecurity`, in jammy, jammy-updates, jammy-security or `ppa:ondrej/php` (read 2026-12-21), and the ondrej nginx PPA no longer exists. The software center lists ModSecurity there as unavailable and refuses to install it. Enterprise Linux 8 and 10 have no nginx connector either (EPEL 9 builds `nginx-mod-modsecurity`, EPEL 8 and 10 do not, read 2026-12-31) and are refused the same way. |
| `--management-hostname=NAME` | Required: the name the panel answers on, `panel.example.com` in [step 2](#2-plan-dns-and-the-firewall), or the server's public IPv4 address when it has no domain. Without it the installer refuses before it changes the host. Given alone, the panel is installed and started, `xwhmapi` works as root on the server, and ports `2083`, `2087` and `2096` answer after `xpanel-ctl tls apply` with the three options of the next row. `--migrate-in-place` requires it as well ([CONVERT.md](CONVERT.md#2-before-you-start)) |
| `--management-hostname`, `--management-address`, `--accept-acme-terms` | The management TLS step, all three together: a Let's Encrypt certificate for the management name or address and the nginx ingress. Repeat `--management-address` for each address. By passing `--accept-acme-terms` you accept the certificate authority's terms. |

The installer runs in numbered phases and records each one in `/var/lib/xpanel/install-journal.json.log`. It:

1. prepares the kernel quota modules, then verifies the Rust binaries (`rust/bin/*`), static SPA (`apps/ui/dist/index.html`), and release;
2. creates the `xpanel` and `xpanel-agent` service identities and the directory layout, and sets `/home` to `0711`;
3. installs the packages, applies the OS profile, sets SELinux policy on Enterprise Linux, and configures the optional services;
4. installs the jailed shell and the compiled Rust helpers/CLIs (`xpanel-account-files`, `xpanel-terminal-pty`, `xpanel-ctl`, `xpanel-mcp`, `xpanel-cli` as `xuapi`/`xwhmapi`, `xpanel-boxtrapper`, `xpanel-list-gate`, `xpanel-host-task`; `xpanel-bind-guard`, `xpanel-sendmail` and `xpanel-file-rules` run from the release itself, `/opt/xpanel/current/rust/bin`);
5. applies kernel link protection, writes the systemd slice, units, and socket-activated `xpanel-lifecycle.socket`, initializes `control.db` via `xpanel-ctl db migrate`, and enforces user disk quota on `/home` via `xpanel-ctl quota-setup --apply --yes`;
6. finalizes installation via `xpanel-ctl install --apply --yes`, plans/applies management TLS (`xpanel-ctl tls plan/apply`), configures nginx for static `apps/ui/dist/` + `xpanel-api`, and enables `xpanel.slice`, `xpanel-lifecycle.socket`, `xpanel-agent.service`, and `xpanel-api.service`.

Before selecting an existing release directory the installer verifies its complete file inventory, modes and digests against the signed archive. If a file is missing, changed, linked or unexpected, preserve the directory for investigation.

An install that ends with status 4 is complete and running, and only its certificate is missing: the installer prints the reason and the `xpanel-ctl tls apply` command that asks for it again.

If the run stops, correct the cause it names and run the same command again. The repeated run keeps the credentials and certificates of the stopped one. It takes over the DNS files that run left: the package's own as they came, or the installer's without a zone. Any other DNS configuration is kept and stops the install ("An existing DNS configuration requires a reviewed backend migration"). `--resume-prepared` replaces `--new-install` only where a kernel package was prepared from a snapshot.

## 6. First start

1. The installer started the services. If you installed with the name alone, point it at the server, then get the certificate:

   ```sh
   xpanel-ctl tls apply --management-hostname=panel.example.com --management-address=<public address> \
     --accept-acme-terms
   ```

2. Open `https://panel.example.com:2087/login`, sign in as `root` with the password the installer saved in `/root/xpanel-root-password` (mode `0600`), and set a new password when prompted. The API took that password from `/var/lib/xpanel/root-password.request` at its first start and deleted the request. Without a browser, set the new password as root in the server's shell, which needs neither a session nor the saved password:

   ```sh
   read -rs -p "New root password: " p; printf %s "$p" | xwhmapi root set-password password=@-; unset p
   ```

3. Complete the first-run setup (host name, nameservers and contact address) in xWHM under **Server configuration > Set up this server**, or with `xwhmapi server setup` (`hostname=`, `nameservers:=[...]`, `adminEmail=` and the web server fields that `xwhmapi server settings` shows). Saving them also makes the server's default-route IPv4 its primary shared address when the IP pool has none; accounts take that address. Creating, importing or moving in an account is refused until these settings are saved, and an account without an address of its own until a shared IPv4 exists. Behind NAT the default-route address is the private one: set the public address under **IP Addresses** before hosting sites.
4. If quota was reported as pending, enable it (on XFS, add the `uquota` mount option first and reboot), then run:

   ```sh
   xpanel-ctl quota-setup --apply --yes /home
   ```

Two-factor sign-in is optional: an account with an enrolled TOTP factor must present it at every sign-in, and an account without one signs in with its password.

## 7. Finalize or cut over an existing host

If `--artifact` / `--artifact-sha256` / `--key-id` were omitted during provisioning, finalize a fresh installation before creating accounts:

```sh
xpanel-ctl install --apply --yes \
  --artifact /root/xpanel-release/xpanel-release-X.Y.Z.tar.gz --sha256 <archive sha256> \
  --signing-key /etc/xpanel/release-hmac.key --key-id <archive key id>
```

A populated installation uses `xpanel-ctl adopt --apply --yes ...` instead.

`xpanel-ctl install --apply --yes` reports `installationActive: true` on success. `xpanel-ctl doctor` reports the installed version and observed prerequisites.

## 8. Verify

- `systemctl is-active xpanel-lifecycle.socket xpanel-agent.service xpanel-api.service` shows active units (`xpanel-lifecycle.service` starts on demand via `xpanel-lifecycle.socket` and exits cleanly after `15s` idle grace).
- The three management URLs serve a trusted certificate, static `apps/ui/dist/` assets, and their own sign-in page.
- `xpanel-ctl status` and `xpanel-ctl doctor` report healthy lifecycle state and host prerequisites.
- `xpanel-ctl tls verify`, run as root, observes the management ingress.

## Files and locations

| Path | Contents |
|---|---|
| `/root/xpanel-release/<version>` | The release `xpanel-install.sh` downloaded and verified: archive, publisher manifest, publisher keys, archive key and the extracted copy it ran the installer from |
| `/opt/xpanel/releases/<version>`, `/opt/xpanel/current` | Installed releases (`rust/bin/*`, `apps/ui/dist/`, `deploy/systemd/`) and the active release link |
| `/opt/xpanel/bin` | `xpanel-ctl`, `xuapi`, `xwhmapi`, `xpanel-account-files` (`.sha256`), `xpanel-terminal-pty` (`.sha256`) |
| `/usr/local/sbin/xpanel-sieve-execute/`, `/usr/local/sbin/xpanel-host-task` | Confined Rust host programs (`xpanel-boxtrapper`, `xpanel-list-gate`, `xpanel-host-task`) |
| `/etc/xpanel` | Runtime and API environment (`runtime.env`, `api.env`), protected credentials, release trust, management TLS configuration |
| `/var/lib/xpanel/state` | Desired hosting state: accounts, domains, plans, resellers and server settings |
| `/var/lib/xpanel/control.db` | SQLite control database: identity, sessions, MFA, tokens, jobs, audit and the derived index |
| `/var/lib/xpanel/state/generations` | Configuration generations used for rollback |
| `/var/lib/xpanel-lifecycle` | Installation receipt, lifecycle journal and upgrade snapshots |
| `/run/xpanel/`, `/run/xpanel-api/`, `/run/xpanel-lifecycle/` | Runtime sockets (`agent.sock`, `xuapi.sock`/`xwhmapi.sock`, `upgrade.sock`/`operator.sock`) |
| `/var/log/xpanel` and the systemd journal | Logs; each account's logs in `/var/log/xpanel/accounts/<username>/` ([state layout](STATE-LAYOUT.md#logs-of-each-account)) |

Next: [operations](OPERATIONS.md).
