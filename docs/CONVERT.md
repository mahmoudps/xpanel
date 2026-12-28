# Converting a server that runs another control panel

`scripts/convert-server.sh` turns a server that runs cPanel & WHM, Plesk, HestiaCP or CyberPanel into an xPanel server
on the same machine. It ships in every release beside `scripts/install.sh` and uses that installer, the export a
transfer runs on a source server, the panel backup readers and the import record of xWHM → Transfers; it is an order
of work around them, not a second way to move accounts. DirectAdmin is recognised, and every step refuses it: its
accounts move to another xPanel server from xWHM → Transfers.

Converting in place stops every site, mailbox and database on the server until its account is imported again, upgrades
every package of the system, and needs free disk space of about twice what the accounts hold, plus the dumps of the
largest account's databases. When one of these is not
acceptable, install xPanel on another server ([INSTALL.md](INSTALL.md)) and move the accounts to it from
xWHM → Transfers, which needs no room on the old server and keeps it serving until you switch.

> **Qualification state.** `survey` ran on lab servers of all four panels, and `capture` of one account on each.
> `convert` runs in automated tests against fixture trees, with stand-ins for the package manager, the installer and
> xPanel's API: the checks, the question, the freeze, the retire order, the install, the imports, the comparison and
> `forget`. A whole conversion on a lab server of each panel is the next qualification step.
>
> **Until that is recorded here, this release only plans a conversion.** `convert --dry-run` and
> `scripts/install.sh --migrate-in-place --dry-run` show what would happen and change nothing; without `--dry-run`
> both refuse. On a test machine you can lose, `XPANEL_CONVERSION_TRIAL=1` in the environment opens the real run
> (`sudo` drops it: set it in root's own shell). To move accounts today, install xPanel on another server and
> transfer them from xWHM → Transfers.
>
> aaPanel is the exception: its conversion is open, with another program and a way back ([section 8](#8-aapanel)).

## 1. Before you start

- Take a snapshot of the machine if its host offers one. It is the only complete way back.
- Have a way in that does not depend on the old panel. The users of the old panel and of its accounts are removed.
  Run as root, or through `sudo` as an administrator that is none of those users. When the conversion runs as root
  or from a systemd unit, root must have a key in `/root/.ssh/authorized_keys` and `PermitRootLogin` must not be
  `no`. `convert` refuses otherwise, and it refuses a user it would remove.
- Run it in a session that survives a dropped connection: `tmux`, `screen` or `systemd-run --wait --collect`.
  `convert` refuses outside one. `sudo` hides `tmux` and `screen` from it; there, or where a connection cannot drop,
  add `--this-terminal`.
- Unmount what is mounted on or below a folder the conversion moves (an account's home, the database folder, the mail
  folders, the old panel's folders). A mounted filesystem cannot be moved aside, and `forget` would delete what is
  mounted inside a moved folder. The survey names each one. cPanel's own mounts below `/home/virtfs` are unmounted by
  the conversion.
- Extract the xPanel release on the server and prepare its trust files exactly as in
  [INSTALL.md, step 3](INSTALL.md#3-prepare-the-release-inputs). The commands below are run from that extracted copy.
- Supported systems are the installer's: Ubuntu 22.04, 24.04 and 26.04, Debian 12 and 13, AlmaLinux and
  Rocky Linux 8, 9 and 10, and CentOS Stream 9 and 10. On any other system the survey refuses and names the system.
- Choose the name the panel answers on. `scripts/install.sh --migrate-in-place` requires `--management-hostname=NAME`:
  its plan refuses without it before anything stops, and its dry run names the option. The name gives xPanel's API
  its three addresses, `https://NAME:2083`, `https://whm.NAME:2087` and `https://mail.NAME:2096`. Given alone, it asks
  for no certificate, and a name that is not public (a lab's `.test` name) is accepted. Until the certificate is set,
  ports 2083, 2087 and 2096 do not answer. The sites, mail and DNS do, and `xwhmapi` works as root on the server. Set
  the certificate later, with a public name and address:

  ```sh
  xpanel-ctl tls apply --management-hostname=NAME --management-address=<public address> \
    --acme-email=<email> --accept-acme-terms
  ```

  Give the conversion one of the three other options, and it requires all four, checked as `xpanel-ctl tls plan`
  checks them: a public name and a public address.
- Mail programs on customers' computers and phones can send only once a trusted certificate covers the server's host
  name: until then ports 587 and 465 stay closed to them, while they still read mail. The certificate above does it when
  NAME, `whm.NAME` or `mail.NAME` is that host name, so give all four options and choose NAME so. The plan warns with
  `mail-programs-cannot-send` when it will not be so, and the check `submission` after the conversion says it again,
  each with the step that ends it.
- The old panel's server settings become xPanel's before the first compile: its host name, nameservers and
  administrator's email (HestiaCP's administrator, cPanel's `/etc/wwwacct.conf`, DirectAdmin's `directadmin.conf`,
  Plesk's administrator and the NS records of its DNS template, CyberPanel's administrator and default nameservers), and
  as upload limit the largest one its web server or PHP allowed, so no site can upload less than before. One
  the old panel does not give, or gives in a form xPanel does not take, stops nothing: the plan warns and names the
  default it takes, which you can change in xPanel's server settings afterwards. The host name is then
  `--management-hostname`, the email `--acme-email` or `root@` the host name, and the nameservers those most of the
  server's own zones name. Look at that warning with Plesk, whose DNS template gives every domain nameservers of its
  own (`ns1.<domain>`), and with CyberPanel, which has none until its DNS page saves them.
- What the run finds wrong is critical or a warning. A critical one stops it before anything changes, or rolls it back;
  a warning is printed with the plan, stays in `xpanel-ctl inplace status <run>` and in xWHM, and the run goes on.
- The run keeps its temporary files in a folder of its own, `/var/lib/xpanel-inplace-tmp`, and removes it when it ends.
  Leave 1 GiB free in `/var` beside the snapshot; the plan says how much is missing.
- `scripts/install.sh --migrate-in-place` tries before it stops anything: it puts every account into a throw-away xPanel
  state through the import it will use, so an account xPanel would refuse ends the run while the old panel serves. The
  panel's service also reads the configuration the installer will give it, and one it refuses ends the run at the same
  point. Once the old services are down it also refuses to go on, and puts them back, when another program holds a web
  or panel port, and names that program.
- Afterwards it asks each site over HTTP and HTTPS again. A worse HTTPS answer fails the run where a certificate of the
  site's own named it, valid or expired; the old panel's default certificate is no site's own. An expired certificate the site was served with is therefore carried as it is; the report
  names it, the panel shows it as expired, and AutoSSL renews it. A domain no certificate names answers
  HTTPS with the server's own certificate, which browsers warn about, and a site that redirected to HTTPS answers over
  HTTP without the redirect; the plan and the report name it. AutoSSL starts as soon as the checks have passed, and the
  redirect returns with the certificate.
- A rollback deletes nothing it finds where an original goes back: it moves it to the run's quarantine folder
  `<run>.replaced`, and `xpanel-ctl inplace status <run>` lists each path. It sets all of `/etc` back to what it was
  before the run, so a setting you changed there after the conversion is in that folder too. Mail and files that
  arrived meanwhile stay in the homes. The last line of the rollback gives the folder, its size and the command that
  removes it. Where it also holds anything that is not known to be xPanel's or a package's, such as a site's file, mail,
  an account's crontab or a database, that line gives the number of these files and the first path instead of the
  command. It names the place of backups made after the conversion, which the old panel does not know. The
  cleanup of a later run removes the folders without such files; it keeps and names each other one, and the letters an
  old mail service had not sent. A file gets its set-user-ID and set-group-ID bits back only where the account
  itself owned it. Disk quotas xPanel turned on and kernel settings it changed are set back at once, without a restart.
- A rollback on Ubuntu or Debian gives each package the version it had, or the one the server's own sources offer now
  when that one is gone. It also installs again the packages a system update removed after the conversion. An old kernel
  no source offers any more, which the server does not run, stays away; any other missing package ends the run as
  `rollback-failed`, which names it.
- A site that does not answer as before also ends a rollback as `rollback-failed`, although every step is taken back.
  The message names it; put it right and run the rollback again, which closes the run.
- A service you wrote in `/etc/systemd/system` for an account's own program stops while the account's files change. It
  runs again after the conversion where its file still fits. One that names a login or a home folder the account has no
  more is switched off, and the plan names the file and what to write in it. A rollback starts every one that ran.
- CyberPanel's watchdogs, which start its web server and MariaDB again each minute, stop with its services. A rollback
  starts those that ran. The cleanup takes their two lines out of `/etc/rc.local` and leaves every other line there.
- What the accounts used at the old panel and xPanel does not give them by itself is named in the plan. After HestiaCP
  that is SFTP into the account's folder (xPanel gives FTP over TLS, Web Disk and the file manager) and HestiaCP's own
  phpMyAdmin (install phpMyAdmin from xWHM).
- An FTP login keeps its folder and its password. A login here ends in a domain of the account, so one without
  (`bob_docs`) gets it (`docs@example.test`); the plan and the report have both names.
- A database user signs in from this server. An address outside that every database user of the account could use goes on
  the account's Remote Database Access list; any other is named in the plan and left out.
- What another user owns in a home stays that user's. A link that root made to something of the account becomes the
  account's: the web server follows a site's link only when the link and what it names have one owner.
- A cPanel or Plesk wildcard (`*.<domain>`) that had a folder of its own keeps it. The plan names the two exceptions: a
  folder outside the account's home, where the wildcard serves its domain's folder (`wildcard-docroot`), and a wildcard
  that ran another PHP version than its domain, whose version it gets (`wildcard-php-version`).
- A site whose PHP version the old panel names nowhere runs on this server's default version; the plan names each one.

One step runs at a time: a `capture`, `convert` or `forget` started while another runs refuses at once.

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
| a folder to move is a mount point, has a mount below it, or is on a filesystem that cannot be written | unmount it for the conversion, or move the accounts server to server |
| a folder to move is one of the system's own (`/home`, `/etc`, `/var/lib`, ...) | correct what names it in the old panel |
| you are signed in as a user the conversion removes; root has no key; `PermitRootLogin no` | sign in as root with a key |
| DirectAdmin | move the accounts to an xPanel server from xWHM → Transfers |
| xPanel already installed, not root, `python3` missing | as the message says |

The survey lists the PHP versions in use and keeps no list of what can be installed: xPanel says which versions it
builds for this system once it is installed. A version it does not build is never a refusal (section 4, step 8).

## 3. Capture

```sh
bash /root/xpanel-src/scripts/convert-server.sh capture            # every account
bash /root/xpanel-src/scripts/convert-server.sh capture bob carol  # a rehearsal with some
```

The old panel keeps serving. Each account's backup is written into `/var/xpanel-conversion/accounts/`:

- a HestiaCP account, a Plesk subscription and a CyberPanel website are taken the way a transfer takes them from a
  source server: the export of the release (`rust/bin/xpanel-agent panel-stream-script`) writes one compressed
  archive, `<panel>-<account>.tar.gz`, with the account's settings in its panel's backup layout, a fresh dump of each
  database with its routines and events (on HestiaCP and CyberPanel also what each database user is granted), and the
  account's files as they lie on the disk. It takes what the
  panels' own backups leave out or refuse: a suspended HestiaCP account, and a CyberPanel site's forwarders, FTP
  accounts, scheduled jobs, the mail of its child domains and its suspension. It runs at the lowest CPU and disk
  priority, and stages only the settings and the database dumps, in a private folder that goes when the account is
  done;
- a cPanel account is packed by cPanel's own `pkgacct`, as a transfer from a cPanel server does.

The xPanel reader (`rust/bin/xpanel-agent read-backup <file>`, run from the release with nothing installed) then reads
each backup. An account whose backup fails or cannot be read is named with the reason, the others go on, and the step
ends with an error: nothing on the server was changed. Run it again after fixing the cause. Every run takes each
account's backup again, and the new file takes the place of the one made before: a backup is never older than the run
that made it. The panels' own backup folders and lists are not touched. When the backup's log says a file could not be
read, the account is marked `NOT IN THE BACKUP` with that log beside the backup: such a file stays in the old home
under `data/`.

A run of every account brings the record in line with the panel: an account the panel no longer lists is taken out
of the conversion with the backup made of it earlier, and a notice names it.

Capture also keeps, in `/var/xpanel-conversion/`:

- `server/`: the old panel's settings files, hosting packages, firewall rules, root's scheduled jobs, the list of
  enabled services and of installed packages;
- `probe-before.tsv`: what every site answers on the server itself (the status and the number of redirects before
  it), the number of messages in every mailbox and the number of tables and rows in every database, for the comparison
  after the conversion. The sites, mailboxes and databases are the ones the panel lists at that moment. One that gave
  no answer (a site that did not respond, a mailbox whose folder is not there, a table that could not be counted) is
  written as `not probed`: it is never called the same, and the report names it.

`capture` is optional: `convert` takes the last backups itself, whatever was captured before. Run it first to learn
how long the backups take and to see every account read before the day of the conversion. Once `convert` has begun
to retire the old panel, `capture` refuses.

## 4. Convert

See the whole plan first:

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

A dry run makes the same checks as the real run (step 1 below) and prints every stop, move, removal and deletion in
order. It changes nothing on the server but the package manager's own lists, which it refreshes to prove that the
sources answer. When a check refuses, the plan says `REFUSED` with each reason and the command ends with status 2.

Then run the same command without `--dry-run`. In order:

1. **Checks, before anything changes.** Everything the conversion would move is checked as in the survey (mount
   points, mounts below, filesystems that cannot be written, folders of the system itself), and so is the sign-in
   afterwards. The package manager must read its sources (`apt-get update`, `dnf makecache`) and must accept the
   removal of the old panel's packages in a simulation. A database server package that no list of the old panel
   holds (a MySQL from another vendor's repository, for one) is a refusal: xPanel's MariaDB could not be installed
   beside it. The installer's own dry run must accept the release, its manifest and the trust files; its output is
   kept in `install-plan.log`. Any refusal stops here with nothing changed.
2. **The question.** It names the panel, the number of accounts and sites, that every site, mailbox and database is
   offline from now until its account is imported again, that every package of the system is upgraded, what is kept
   and that there is no undo but a snapshot. `--yes` before `--` answers it; with no terminal and no `--yes` the run
   refuses.
3. **Freeze and last backups.** Every site is asked for its answer. Then cPanel's service monitor (`tailwatchd`,
   which would start a stopped server again), the web servers, the mail servers (SMTP and IMAP/POP), the FTP servers
   and the scheduler stop, so that nothing changes between a backup and the retire step. A server that cannot be
   stopped ends the run. The last backup of every account is made and read, then the mailboxes and database rows are
   counted. A failed backup, an interrupt or any other end before the next step starts the stopped services again,
   with nothing removed.
4. **Retire the old panel.** Its services stop and are disabled. The accounts' homes, the database folder and the
   mail folders are **moved** to `/var/xpanel-conversion/data/`; the settings folders, package sources and scheduled
   jobs of the old panel and its servers, their mail queues and their log folders to
   `/var/xpanel-conversion/old-panel/`. Only then are its packages and those of its web, mail, DNS, FTP and database
   servers removed with the package manager, and what no package owned of the old panel's program folders is moved
   to `old-panel/` too. A package that stays and owned a file in a moved settings folder gets that file back from
   its own package. The users of the old panel and of its accounts are deleted after `/etc/passwd`, `shadow`,
   `group` and `gshadow` are copied to `old-panel/etc/`. The old panel's lines leave root's schedule: the report
   lists each removed line, and the whole schedule as it was is in `old-panel/root-crontab`.
5. **Upgrade.** Every package of the system is upgraded (`apt-get dist-upgrade`, `dnf upgrade`).
6. **Install.** `install.sh --new-install` installs xPanel.
7. **Packages nothing needs any more** stay installed, and a notice names the command that lists them
   (`apt-get -s autoremove --purge`, `dnf autoremove --assumeno`). With `--autoremove` they are removed after the
   install (`apt-get autoremove --purge`, `dnf autoremove`; the list is in `tidy.log`).
8. **PHP.** xPanel is asked which versions it has and which it builds for this system (the list behind
   Software → PHP), and each version the sites use is installed through that page's own change. A version xPanel does
   not build, or one whose install fails, is a notice and never an error: the import puts those sites on the nearest
   installed version and names it in each account's notices.
9. **Import.** Every account is imported from its backup through the import record, as a file placed in the server
   inbox: user name, the passwords this server can keep, domains, databases, mail, DNS and certificates. The old
   panel's leftovers inside each home go to that account's Trash.
10. **Compare and report.** The sites are asked and the mailboxes and databases counted again, each answer is
    compared with the one before, and the report is written.

`convert` ends with an error when an account was not imported or an answer differs from the server before; the
accounts that were imported are live. A step that fails says why, with xPanel's own message when its API refused a
call. Run the same command again after fixing the cause: it goes on from the step that did not finish, never repeats
a finished one and never imports an account twice. An account whose import fails is reported with its reason and
with where its backup is: in xPanel's inbox when xPanel did not take it, with its import record (xWHM → Transfers)
when it did. The other accounts go on.

## 5. Report

```sh
bash /root/xpanel-src/scripts/convert-server.sh report
```

Prints the state of every step and account, the notices of each import (a password that was reset, a setting that
changed, an item that did not move, the PHP version a site runs on instead of one xPanel does not build), the lines
taken out of root's schedule, every notice raised on the way (they are kept in the record, so a later report still
has them) and the comparison with the server before. A difference is listed as `DIFFERENT` with the answer before and
now, and sets the comparison step to `differs`; what the server before gave no answer for is listed as `NOT PROBED`.
The same content is in `/var/xpanel-conversion/report.json`.

What the conversion does not do by itself, and the report says so:

- the old firewall goes with the old panel. Its rules are in `server/firewall/`; set the firewall in xWHM;
- PHP, MariaDB and mail tuning of the old server are kept in `server/files/` and are not applied;
- mail that waited in the old mail server's queue is kept and not sent; the report gives the number of messages;
- a new kernel or system library may wait for a restart.

## 6. What is kept until `forget`, and what is not

Kept: moved, and never deleted by the conversion.

- `/var/xpanel-conversion/old-panel/` holds what the old panel and its servers owned, at its old path below that
  folder: program and settings folders, package sources, scheduled jobs, mail queues, log folders, the user lists.
- `/var/xpanel-conversion/data/` holds the accounts' homes, the database folder and the mail folders as they were.
- A folder on another filesystem than `/var` stays on its own filesystem, in `.xpanel-conversion/` at its mount
  point, so that moving it is a rename and never a copy. That folder is open to root only, as the conversion folder
  is.
- `/var/xpanel-conversion/moved.tsv` lists every move: the old path and where it is now.

Not kept: what a package deletes with itself when it is removed. That is its caches and runtime state, such as
`/var/cache/apache2`, `/var/cache/nginx`, `/var/lib/apache2`, `/var/lib/nginx`, `/var/lib/postfix`, `/var/lib/php`
(the PHP sessions: visitors signed in to a site are signed out) and its folder below `/run`. Nothing an account owns
is among them.

Until the question of `convert` is answered, the server is as it was. After it, going back means restoring the
snapshot. Without one, reinstall the old panel and bring the accounts back: a cPanel account from its `pkgacct`
backup with cPanel's own restore; an account of the other panels by moving back by hand what `moved.tsv` lists, since
its backup is xPanel's import archive and its old panel cannot restore it. A backup is in
`/var/xpanel-conversion/accounts/` until xPanel takes it for the import; from then it is kept with its import record
(xWHM → Transfers) until that record is discarded.

When the result is accepted:

```sh
bash /root/xpanel-src/scripts/convert-server.sh forget
```

deletes the conversion folder and the `.xpanel-conversion/` folders on other filesystems, after its own question
(`--yes` answers it). It refuses:

- while the conversion is not finished (xPanel is not installed): the folder is the only copy, and no option
  overrides this;
- when something is mounted below a folder it would delete: unmount it first;
- when an account is not imported, when a backup left out a file it could not read, or when the comparison with the
  server before did not pass or did not run. It names each account, each such file and the state of the
  comparison. Finish the imports, copy the named files out of `data/` and run `convert` again for the comparison; or
  delete all the same with `forget --accept-loss`. `--yes` alone never does.

## 7. What each panel's conversion was read from

The lists of services, packages, package sources, folders and users in the script's panel table were read on a lab
server of each panel. A panel version or system that lays its files out differently shows in the dry run: read it.

| Panel | Read on | Accounts from | Backup |
|---|---|---|---|
| cPanel & WHM | 11.138 on AlmaLinux 9.9 | `/var/cpanel/users` (no licence or API needed) | `scripts/pkgacct` |
| Plesk | Obsidian 18.0.83 on Ubuntu 24.04 | `plesk bin subscription --list` and the `psa` database | the transfer's export; settings by `pleskbackup -c` |
| HestiaCP | 1.10.11 on Ubuntu 22.04 | `/usr/local/hestia/data/users` | the transfer's export; settings from the account's records |
| CyberPanel | 3.0 build 22 on Ubuntu 22.04 | the `cyberpanel` database | the transfer's export; settings from the panel's records |

DirectAdmin has no row: the conversion does not read it. The script recognises it and refuses.

Panel-specific steps:

- **cPanel.** Its service monitor stops before the last backups. cPanel keeps mail, FTP and PHP packages out of `dnf`
  with names in the `exclude=` line of `/etc/dnf/dnf.conf`: those names leave the line, what an administrator added
  to it stays, and the file as it was is kept beside it as `dnf.conf.bak.<time>`. The `cpanel_smtp_restrict`
  nftables tables are deleted, and what is mounted below `/home/virtfs` is unmounted before the homes move. A line of
  root's schedule is cPanel's when it calls something below `/usr/local/cpanel/`, `/var/cpanel/` or the top-level
  `/scripts/`; a job in `/root/scripts/` or in an account's own `scripts/` folder stays.
- **CyberPanel.** `firewalld` is removed with the panel, and packages it holds back are released.
- **HestiaCP.** Neither its backup limit nor a suspension stops a capture, and its own backups in `/backup` are not
  rotated: the export does not use `v-backup-user`.

## 8. aaPanel

A server with aaPanel is converted where it lies: the files, the databases and the logins stay on their disk, nothing is
copied, and until the clean-up a return brings aaPanel back. It is open for the shape that was tried: aaPanel 8 on
Ubuntu 24.04, Apache as the only web server, aaPanel's own MariaDB of the series the system offers, one PHP site with
its names and at most one database.

The plan refuses every other server before anything changes, and says why: another system or another version of the
panel; nginx or OpenLiteSpeed; more than one site, a project of another language than PHP, or folders with a site or a
name of their own; the mail plugin; FTP logins; Redis, Memcached, MongoDB or PostgreSQL of its app store; a name server,
Dovecot, Exim or another FTP server beside it; country rules, port forwards or rules for domain names in its firewall,
or its own firewall service (`BT-FirewallServices`); records without a table the check needs. Such a server moves to
another xPanel server from xWHM → Transfers.

Take a snapshot of the machine before you start. The return brings aaPanel back without it, but once the clean-up has
run the snapshot is the only way back.

The site is down for some minutes in the middle. In the lab (2 cores, 3 GB of memory, a site of 397,600 files and a
database of 6.5 million rows) it gave no right answer for 103 to 135 seconds in a conversion and for 93 to 118 seconds
in a return, and the whole conversion took 7 to 10 minutes.

The commands, for a root shell. Put in the newest version, this server's address and the name the panel gets:

```sh
VERSION=X.Y.Z ADDRESS=192.0.2.5 NAME=panel.example.com
curl --proto '=https' --tlsv1.2 -fsSL -o /root/xpanel-install.sh \
  https://github.com/mahmoudps/xpanel/releases/download/v$VERSION/xpanel-install.sh
CONVERT="/bin/bash /root/xpanel-install.sh --version=$VERSION --migrate-in-place --with-mail --with-dns \
  --dns-address=$ADDRESS --with-ftp --with-mariadb --management-hostname=$NAME"
CTL=/root/xpanel-release/$VERSION/source/rust/bin/xpanel-ctl
```

The script fetches the release into `/root/xpanel-release` and checks its signature first, as an installation does. Leave
that folder there until the clean-up is done: every later command comes from it. In a new shell, set the lines again.

1. **Look.** `$CONVERT --dry-run` changes nothing. It prints either what is critical, or every step and the warnings. Read
   the warnings: they name what is set aside, what gets a default and what stays untouched.
2. **Convert**, in a unit of its own, so that a dropped connection does not end it:

   ```sh
   systemd-run --unit=convert --collect -p StandardOutput=append:/root/convert.log \
     -p StandardError=append:/root/convert.log $CONVERT
   tail -F /root/convert.log
   ```

   The log gets a line as each step starts. The packages are fetched first, while the old site serves. A check that fails
   brings aaPanel back by itself. The log ends with `xPanel serves this server and every critical check passed` and the
   two commands for what can come next, the return and the clean-up, with the id of the run; or with the reason and `the
   server is as it was`.

   The checks open the first page of every name, look for every table, look at the services and write a file as each
   account. They do not open the other pages: open some of them in a browser before the conversion and again after it,
   with a form and a page behind a sign-in among them.
3. **When it was cut**: a killed program or a restart of the server in the middle leaves the site down, and nothing goes on
   by itself. Root's next sign-in on a terminal says so. `$CTL inplace status` shows where the run stands and prints both
   commands with their full path, to copy: `inplace apply --run-id=<id>` goes on, `inplace rollback <id>` goes back. After a
   restart while packages were being installed it prints the way back alone, since files written last may be empty: go
   back, then start the conversion again.
4. **Check again**: `$CTL inplace verify <id>`.
5. **Go back to aaPanel**, as long as the clean-up has not run:

   ```sh
   systemd-run --unit=convert-back --collect -p StandardOutput=append:/root/convert-back.log \
     -p StandardError=append:/root/convert-back.log $CTL inplace rollback <id>
   tail -F /root/convert-back.log
   ```

   Files and rows written since the conversion stay. It ends with `the run was rolled back and the server is as it
   was`; its exit code is then 5, since the conversion did not last. The last line names the folder with what the return
   moved aside: it gives the command that removes it, or says how many files in it are not xPanel's own and where the
   backups made after the conversion are, which aaPanel does not know. The addresses you blocked in aaPanel are blocked
   again some minutes later, when aaPanel's own task has filled its lists.
6. **What is different now.** The files of the site lie in `/home/<account>`, no longer in `/www/wwwroot`, and the
   databases in `/var/lib/mysql`: give a backup program these two folders. Tasks that ran as root run as the account. ufw
   keeps the ports of aaPanel and of its phpMyAdmin open, and nothing answers there: the plan prints the commands that
   shut them. Addresses blocked for good in aaPanel stay blocked, in ufw; those it blocked for a time are free after the
   next restart. aaPanel sets a site no limits, so the account has none; `xwhmapi account set-limits` gives it some. Rules
   that stood in Apache's own configuration are in the `.htaccess` of the site.
7. **Remove the old panel**, once you are content: `$CTL inplace cleanup <id> --dry-run` lists what goes and what stays,
   and the same command without `--dry-run` removes it and ends with `the old panel is removed and the final checks
   passed`. `/www/backup` stays, and so does each folder of an earlier return that holds a file which is not xPanel's own.
   After that a return is refused, and the machine's snapshot is the only way back.
