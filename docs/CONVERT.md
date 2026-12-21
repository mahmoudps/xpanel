# Converting a server that runs another control panel

`scripts/convert-server.sh` turns a server that runs cPanel & WHM, Plesk, HestiaCP or CyberPanel into an xPanel server
on the same machine. It ships in every release beside `scripts/install.sh` and uses that installer, the panel backup
readers and the import record of xWHM → Transfers; it is an order of work around them, not a second way to move
accounts. DirectAdmin is recognised and surveyed, and its conversion is refused until it is verified against a
licensed server.

Converting in place stops every site, mailbox and database on the server until its account is imported again, and
needs free disk space of about twice what the accounts hold. When either is not acceptable, install xPanel on another
server ([INSTALL.md](INSTALL.md)) and move the accounts to it from xWHM → Transfers, which needs no room on the old
server and keeps it serving until you switch.

> **Qualification state.** `survey` ran on lab servers of all four panels, and `capture` of one account on each. The
> HestiaCP, CyberPanel and Plesk backups were read; the cPanel account's backup was made and then refused by the
> reader, because it holds hard links (two mailboxes sharing one message), which the reader cannot read yet. `convert`
> has automated tests of its plan against fixture trees; a whole conversion on a lab server of each panel is the next
> qualification step. Convert a server of your own only from a machine snapshot until that is recorded here.

## 1. Before you start

- Take a snapshot of the machine if its host offers one. It is the only complete way back.
- Have root access that does not depend on the old panel (an SSH key in `/root/.ssh/authorized_keys`). The users
  of the old panel and of its accounts are removed; `convert` refuses when you are signed in as one of them.
- Extract the xPanel release on the server and prepare its trust files exactly as in
  [INSTALL.md, step 3](INSTALL.md#3-prepare-the-release-inputs). The commands below are run from that extracted copy.
- Supported systems are the installer's: Ubuntu 22.04 and 24.04, AlmaLinux 9, Rocky Linux 9, CentOS Stream 9 and their
  Enterprise Linux 10 packages. On any other system the survey refuses and names the system.

## 2. Survey

```sh
bash /root/xpanel-src/scripts/convert-server.sh survey
```

Changes nothing. It names the panel and its version, lists every account with its domains, databases, mailboxes and
disk use, the PHP versions the sites use, the space the conversion needs against the space there is, and what
`convert` will stop, remove and move. It ends with either "This server can be converted" or the reasons it cannot:

| Refusal | What to do |
|---|---|
| a system xPanel does not install on | move the accounts to an xPanel server from xWHM → Transfers |
| more than one control panel | remove the one that is not in use |
| a container (LXC, OpenVZ, Docker) | xPanel needs a machine or a virtual machine with its own kernel |
| not enough free space | free space, or move the accounts server to server |
| the accounts cannot be listed | repair the old panel first: its own tools must answer |
| DirectAdmin | move the accounts to an xPanel server from xWHM → Transfers |
| xPanel already installed, not root, `python3` missing | as the message says |

A PHP version that this system's package sources do not hold is not a refusal. Ubuntu holds PHP 5.6 and 7.0 to 8.6,
Enterprise Linux 9 holds 7.4 and 8.0 to 8.6. The survey names each version outside that range and the version its
sites will run on (the nearest one at or above it), and the report repeats it for every account after the import.

## 3. Capture

```sh
bash /root/xpanel-src/scripts/convert-server.sh capture            # every account
bash /root/xpanel-src/scripts/convert-server.sh capture bob carol  # a rehearsal with some
```

The old panel keeps serving. For each account its own backup tool writes a backup into
`/var/xpanel-conversion/accounts/` (`pkgacct`, `pleskbackup`, `v-backup-user`, `cyberpanel createBackup`), and the
xPanel reader (`rust/bin/xpanel-agent read-backup <file>`, run from the release with nothing installed) reads it. An
account whose backup fails or cannot be read is named with the reason, the others go on, and the step ends with an
error: nothing on the server was changed. Run it again after fixing the cause; backups already made and read are kept.
When the old panel's tool says it could not read a file (a file its owner may not open, for one), the account is
marked `NOT IN THE BACKUP` with the tool's log beside the backup: such a file stays in the old home under `data/`.

Capture also keeps, in `/var/xpanel-conversion/`:

- `server/`: the old panel's settings files, hosting packages, firewall rules, root's scheduled jobs, the list of
  enabled services and of installed packages;
- `probe-before.tsv`: what every site answers on the server itself (the status and the number of redirects before
  it), the number of messages in every mailbox and the number of tables and rows in every database, for the comparison
  after the conversion.

`capture` is optional: `convert` takes the last backups itself. Run it first to learn how long the backups take and to
see every account read before the day of the conversion.

## 4. Convert

See the whole plan first. A dry run changes nothing:

```sh
bash /root/xpanel-src/scripts/convert-server.sh convert --dry-run -- \
  --artifact=/root/xpanel-release/xpanel-release-X.Y.Z.tar.gz --artifact-sha256=<archive sha256> \
  --release-trust-file=/root/xpanel-trust/release-trust.json --release-keys-file=/root/xpanel-trust/release-keys.json \
  --management-hostname=panel.example.com --management-address=<management address> \
  --acme-email=hostmaster@example.com --accept-acme-terms
```

Everything after `--` goes to `scripts/install.sh` unchanged. The converter adds `--new-install`, the roles the old
panel served (`--with-mail --with-ftp --with-mariadb`, and `--with-dns --dns-address=<this server's address>`); add
`--with-modsecurity` or `--php=` yourself when you want them.

Then run the same command without `--dry-run`, in a session that survives a dropped connection (`tmux`, `screen` or
`systemd-run --wait --collect`). It asks once, naming the effect and the way back; `--yes` before `--` answers it.
In order:

1. the installer's own dry run checks the release, its manifest and the trust files. A refusal stops here with
   nothing changed;
2. every site is asked for its answer, then the web, mail and FTP servers stop and the last backup of every account
   is made and read. A failed backup starts the servers again and stops the conversion with nothing removed;
3. the old panel is retired: its services stop and are disabled; the accounts' homes, the database folder and the
   mail folders are **moved** to `/var/xpanel-conversion/data/`, and the settings folders, package sources and
   scheduled jobs of the old panel and its servers to `/var/xpanel-conversion/old-panel/`; its packages and those of
   its web, mail, DNS, FTP and database servers are removed with the package manager; what no package owned of the
   old panel's program folders is moved to `old-panel/` too; the users of the old panel and of its accounts are
   deleted after `/etc/passwd`, `shadow`, `group` and `gshadow` are copied to `old-panel/etc/`;
4. the system's packages are updated;
5. `install.sh --new-install` installs xPanel;
6. the packages nothing needs any more are removed (`apt-get autoremove --purge`, `dnf autoremove`; the list is in
   `tidy.log`);
7. the PHP versions the sites use are installed through the product's own PHP function;
8. every account is imported from its backup through the import record, as a file placed in the server inbox: user
   name, the passwords this server can keep, domains, databases, mail, DNS and certificates. The old panel's leftovers
   inside each home go to that account's Trash;
9. the sites are asked and the mailboxes and databases counted again, and the report is written.

A step that fails says why. Run the same command again after fixing the cause: it goes on from the step that did
not finish and never repeats a finished one. An account whose import fails is reported with its reason, its backup
stays in xPanel's import records (xWHM → Transfers) and the other accounts go on.

## 5. Report

```sh
bash /root/xpanel-src/scripts/convert-server.sh report
```

Prints the state of every step and account, the notices of each import (a password that was reset, a setting that
changed, an item that did not move), the PHP versions that could not be installed with the version used instead, and
the comparison with the server before. A difference is listed as a difference. The same content is in
`/var/xpanel-conversion/report.json`.

What the conversion does not do by itself, and the report says so:

- the old firewall goes with the old panel. Its rules are in `server/firewall/`; set the firewall in xWHM;
- PHP, MariaDB and mail tuning of the old server are kept in `server/files/` and are not applied;
- a new kernel may wait for a restart.

## 6. Nothing is deleted before `forget`

- `/var/xpanel-conversion/old-panel/` holds everything the old panel owned, at its old path below that folder.
- `/var/xpanel-conversion/data/` holds the accounts' homes, the database folder and the mail folders as they were.
  A folder on another filesystem than `/var` stays on its own filesystem, in `.xpanel-conversion/` at its mount point,
  so that moving it is a rename and never a copy.
- `/var/xpanel-conversion/moved.tsv` lists every move: the old path and where it is now.
- Until `convert` is confirmed, the server is exactly as it was. After it, going back means restoring the snapshot, or
  reinstalling the old panel and restoring each account from its backup with its own restore tool. A backup is in
  `/var/xpanel-conversion/accounts/` until xPanel takes it for the import; from then it is kept with its import
  record (xWHM → Transfers) until that record is discarded.

When the result is accepted:

```sh
bash /root/xpanel-src/scripts/convert-server.sh forget
```

deletes the conversion folder after naming what goes with it, including any account that was not imported. It
refuses while a conversion is under way.

## 7. What each panel's conversion was read from

The lists of services, packages, package sources, folders and users in the script's panel table were read on a lab
server of each panel. A panel version or system that lays its files out differently shows in the dry run: read it.

| Panel | Read on | Accounts from | Backup tool |
|---|---|---|---|
| cPanel & WHM | 11.138 on AlmaLinux 9.9 | `/var/cpanel/users` (no licence or API needed) | `scripts/pkgacct` |
| Plesk | Obsidian 18.0.83 on Ubuntu 24.04 | `plesk bin subscription --list` and the `psa` database | `plesk bin pleskbackup --domains-name` |
| HestiaCP | 1.10.11 on Ubuntu 22.04 | `/usr/local/hestia/data/users` | `v-backup-user` |
| CyberPanel | 3.0 build 22 on Ubuntu 22.04 | the `cyberpanel` database | `cyberpanel createBackup` |
| DirectAdmin | not read: no licensed server | `/usr/local/directadmin/data/users` | not converted |

Panel-specific steps: on cPanel the `exclude=` line that keeps mail and PHP packages out of `dnf` is removed, the
`cpanel_smtp_restrict` nftables tables are deleted and what is mounted below `/home/virtfs` is unmounted before the
homes move. On CyberPanel `firewalld` is removed with the panel and packages it holds back are released. HestiaCP
deletes an account's oldest backups when the account is at its backup limit: the converter moves the existing backups
out of its sight for the run and puts them and the panel's list back. An account whose package allows no backup at
all gets none: the capture names it; raise its limit and capture again.
