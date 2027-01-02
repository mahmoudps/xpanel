# Converting a server that runs another control panel

`scripts/install.sh --migrate-in-place` turns a server that runs another control panel into an xPanel server where it
stands. The files, the databases, the mail and the logins stay on their disk: they are renamed into place, never copied.
Everything the conversion takes away is kept until you remove it, and until then one command brings the old panel back.
A run that fails goes back by itself.

To move the accounts to another machine instead, install xPanel there ([INSTALL.md](INSTALL.md)) and move them from
xWHM → Transfers. The old server keeps serving until you switch.

## 1. What is open

A conversion starts only where a whole one, its checks and its way back have passed on servers of that panel and system.
In the lab each held ten sites of different kinds with their mail, databases, FTP logins, DNS zones and scheduled tasks.

| Panel | Systems, and the versions of the panel that were converted |
|---|---|
| HestiaCP | Ubuntu 22.04 (1.6.14, 1.7.8), Ubuntu 24.04 (1.9.9, 1.10.11), Ubuntu 26.04 (1.10.11), Debian 12 (1.8.12), Debian 13 (1.10.0) |
| CyberPanel | Ubuntu 22.04 (2.4.3), Ubuntu 24.04 (2.4.9), Ubuntu 26.04 (3.0.22), AlmaLinux 8 (2.3.1), Rocky Linux 8 (2.3.4), AlmaLinux 9 and AlmaLinux 10 (3.0.22) |
| DirectAdmin | AlmaLinux 9 (1.718), with Apache, PHP-FPM, Exim, Dovecot, ProFTPD, BIND and MariaDB; its other servers were not tried |
| aaPanel | Ubuntu 22.04 (7.65.0), Ubuntu 24.04 (8.0.2), Debian 12 and Rocky Linux 9 (8.0.9), see [section 5](#5-aapanel) |
| CloudPanel | Ubuntu 24.04 (2.5.4), with nginx, PHP-FPM, ProFTPD and MariaDB, see [section 6](#6-cloudpanel) |

On any other system, and for cPanel & WHM, Plesk and a server without a panel, this release only plans: `--dry-run`
shows every step and what it would refuse, and changes nothing. Move those accounts to a new server from xWHM →
Transfers, or there with `xwhmapi import server <old server> --all`. This is also the way for a system xPanel does not
install on, such as CentOS 7: the refusal names it. On a machine you can lose, `XPANEL_CONVERSION_TRIAL=1` opens the real
run: give it to the unit of [section 3](#3-convert) with
`systemd-run --setenv=XPANEL_CONVERSION_TRIAL=1`, which takes nothing over from root's shell.

## 2. Before you start

- Take a snapshot of the machine if its host offers one. The return works without it, but once the clean-up has run the
  snapshot is the only way back.
- Have a way in that does not depend on the old panel: run as root with a key in `/root/.ssh/authorized_keys`, or through
  `sudo` as an administrator the old panel does not own. The plan refuses otherwise (`sign-in-lost`).
- Unmount what is mounted on or below a folder that moves (an account's home, its mail, the old panel's folders). The
  plan names each one (`mount-point-moves`).
- Choose the name the panel answers on. `scripts/install.sh --migrate-in-place` requires `--management-hostname=NAME`:
  its plan refuses without it before anything stops, and its dry run names the option. The name gives xPanel's API
  its three addresses, `https://NAME:2083`, `https://NAME:2087` and `https://NAME:2096`. Given alone, it asks
  for no certificate, and a name that is not public (a lab's `.test` name) is accepted. Until the certificate is set,
  ports 2083, 2087 and 2096 do not answer. The sites, mail and DNS do, and `xwhmapi` works as root on the server. Set
  the certificate later, with a public name and address:

  ```sh
  xpanel-ctl tls apply --management-hostname=NAME --management-address=<public address> \
    --accept-acme-terms
  ```

  Give the conversion one of the two other options, and it requires all three, checked as `xpanel-ctl tls plan`
  checks them: a public name and a public address.
- Mail programs on customers' computers and phones can send only once a trusted certificate covers a name they use: a
  mail name of a domain with mailboxes (`<domain>`, `mail.`, `smtp.`, `imap.` or `pop.<domain>`), or the server's host
  name. Until then ports 587 and 465 stay closed to them, while they still read mail. The certificates of the old
  panel count, and AutoSSL orders `mail.<domain>` where that name points to this server. The certificate above covers
  the host name when that is NAME, so give all three options and choose NAME so: programs set
  to the host name refuse it otherwise. The plan warns with `mail-programs-cannot-send` when it will not be so, and the
  check `submission` after the conversion says it again, each with the step that ends it.
- The old panel's server settings become xPanel's before the first compile: its host name, nameservers and
  administrator's email (HestiaCP's administrator, cPanel's `/etc/wwwacct.conf`, DirectAdmin's `directadmin.conf`,
  Plesk's administrator and the NS records of its DNS template, CyberPanel's administrator and default nameservers), and
  as upload limit the largest one its web server or PHP allowed, so no site can upload less than before. One
  the old panel does not give, or gives in a form xPanel does not take, stops nothing: the plan warns and names the
  default it takes, which you can change in xPanel's server settings afterwards. The host name is then
  `--management-hostname`, the email `root@` the host name, and the nameservers those most of the
  server's own zones name. Look at that warning with Plesk, whose DNS template gives every domain nameservers of its
  own (`ns1.<domain>`), and with CyberPanel, which has none until its DNS page saves them.
- The plan runs the installer's own checks on this server and refuses with their words, before anything changes. It
  names everything it refuses at once. An Enterprise Linux 8 server usually needs two steps of yours first: the switch
  to cgroup v2 with its restart ([INSTALL.md](INSTALL.md#enterprise-linux-8)), then the upgrade of its MariaDB.
- The database server keeps its series, because no return undoes an upgrade. One older than MariaDB 10.5, as Enterprise
  Linux 8 brings it, is refused. First make a dump of every database or a snapshot of the server: the upgrade has no way
  back. Then upgrade it under the old panel. Without the upgrade, the accounts can still move to an xPanel server from
  xWHM (Transfers, server to server). On Enterprise Linux 8:

  ```sh
  systemctl stop mariadb && dnf module switch-to -y mariadb:10.11 && systemctl start mariadb && mariadb-upgrade
  ```

- On Enterprise Linux a package of another source that holds a file of one xPanel installs leaves with the old panel's
  packages, such as `postfix3` of GhettoForge for the system's `postfix`. The plan names it and a rollback puts it back.
- A package of the system may need one of the old panel's, as `apr-util` needs cPanel's `ea-apr` and `net-snmp` its
  `cpanel-mariadb-connector`. It leaves with them, and a return puts it back. The plan names each one
  (`packages-removed-with-panel`): install those you use again afterwards. One the server cannot do without, such as its
  database server, `sudo` or `dnf`, refuses the run instead (`removal-takes-needed`).
- On Debian and Ubuntu the installer checks the package database and repeats the removal simulation with the
  sources that will remain. If apt selects a replacement such as a new mail server for an installed mail client,
  the installer verifies and caches that package and checks the resulting dependencies in a private copy of the
  package database. Removal uses that cache with downloads disabled. A broken dependency, a change to the list of
  packages covered by the snapshot or an unavailable replacement stops the run before services stop.
- When replacing a database server built by DirectAdmin, the conversion sets aside its unowned, regular
  `directadmin-*.cnf` files in `/etc/my.cnf.d`, `/etc/mysql/conf.d` and `/etc/mysql/mariadb.conf.d`. This keeps old
  client socket settings out of the new server. Package files, directories and symbolic links stay in place.
  A symbolic link in the path to one of these folders stops the plan before any changes.
- When a package takes over a database built by a panel, the plan reserves the name `80-previous-server.cnf`
  in the new server's settings folder. If that name is already in use, the plan stops before services stop.
- nginx modules of the system (`nginx-mod-*` on Enterprise Linux) leave as well, because each fits only the build of
  nginx it came with. xPanel's nginx comes with those it needs.
- An nginx in front of cPanel's Apache, cPanel's own or Engintron's, leaves with cPanel, and so do its settings in
  `/etc/nginx/conf.d`. The plan names the files (`front-server-leaves`). Rules you wrote there or in Engintron's
  `/etc/nginx/custom_rules` do not come along: look through them first.
- Every package xPanel needs is downloaded and tested while the old panel still serves. A package source that does not
  answer is asked again for up to 20 minutes. When a package does not come, the run ends there: no site stopped, and the
  reason names the package. The packages of the mail, FTP, name and database servers that stay come with them, because
  their settings files go with the old panel: once the sites stop, no package source is asked for anything.
- A system file or a folder of the old panel that is write-protected (`chattr +i`, which security plugins set on
  `/etc/passwd` and others) refuses the run (`write-protected`): the plan gives the command that takes the protection
  off. `/etc/resolv.conf` may stay protected. A filesystem with room for fewer than 100,000 more files (`df -i`) refuses
  it too (`files-short`).
- The server needs a resolver besides its own name server. xPanel's name server answers for the zones here alone, so a
  server that asks only itself is refused (`resolver-own`): name your provider's resolver first, in `/etc/resolv.conf`
  or where the system keeps it.
- A connection that drops does not end a run. When the server restarts while the sites are down, the run goes on by
  itself after the start, or back where it cannot go on: `xpanel-ctl inplace status` says where it stands.
- What the run finds wrong is critical or a warning. A critical one stops it before anything changes, or rolls it back;
  a warning is printed with the plan, stays in `xpanel-ctl inplace status <run>` and in xWHM, and the run goes on.
- The run keeps its temporary files in a folder of its own, `/var/lib/xpanel-inplace-tmp`, and removes it when it ends.
  Leave 1 GiB free in `/var` beside the snapshot, and 2 GiB in `/` for xPanel's own packages; on one filesystem it is
  the sum. The plan says for each how much is missing. The run holds 512 MiB of it for its way back, so a disk that
  fills meanwhile does not stop the return.
- `scripts/install.sh --migrate-in-place` tries before it stops anything: it puts every account into a throw-away xPanel
  state through the import it will use, so an account xPanel would refuse ends the run while the old panel serves. The
  panel's service also reads the configuration the installer will give it, and one it refuses ends the run at the same
  point. Once the old services are down it also refuses to go on, and puts them back, when another program holds a web
  or panel port, and names that program.
- Afterwards it asks each site over HTTP and HTTPS again. A worse HTTPS answer fails the run where a certificate of the
  site's own named it, valid or expired; the old panel's default certificate is no site's own. An expired certificate
  the site was served with is carried unchanged. The expiry warning names the sites covered by the certificate
  and records the source file separately. The panel shows the expiry and AutoSSL renews the certificate.
  If a site serves a different certificate after conversion, the run fails when the original was valid and named
  the site, regardless of who signed it. A proxy in front of the site may require that exact certificate.
  The plan flags a certificate that expired or named another site (`certificate-not-trusted`), and
  its change is a warning. A domain no certificate names answers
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
- A Node.js, Python or Ruby program that answers a site becomes an application of the account, on the **Applications**
  page, and the panel starts it from then on. Its own service in `/etc/systemd/system` is switched off. A service that
  starts several programs, such as pm2's, goes on: the plan names it, and you take the site's program out of its list.
  The program goes on with the packages that lie in its folder (`node_modules`, `.venv`, `vendor/bundle`). Where it has
  none, they are installed, and a rollback moves aside what was installed.
  A program of another kind (Java, Go, .NET) keeps its files, the line above says what becomes of its service, and the
  plan names its site.
- CyberPanel's watchdogs, which start its web server and MariaDB again each minute, stop with its services. A rollback
  starts those that ran. The cleanup takes their two lines out of `/etc/rc.local` and leaves every other line there.
- What the accounts used at the old panel and xPanel does not give them by itself is named in the plan. After HestiaCP
  that is SFTP into the account's folder (xPanel gives FTP over TLS, Web Disk and the file manager) and HestiaCP's own
  phpMyAdmin (install phpMyAdmin from xWHM).
- An account here needs a domain. A user of HestiaCP or DirectAdmin without one is named in the plan and gets none: its
  login, files, databases and tasks stay on the server as they are. Give it a domain in the old panel before the
  conversion if it should have an account.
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

## 3. Convert

The sites are down for some minutes in the middle. In the lab (2 cores, 3 GB of memory, a site of 397,600 files and a
database of 6.5 million rows) it gave no right answer for 103 to 144 seconds in a conversion and for 93 to 143 seconds
in a return, and the whole conversion took 7 to 11 minutes.

The commands, for a root shell. Put in the newest version, this server's address and the name the panel gets:

```sh
VERSION=X.Y.Z ADDRESS=192.0.2.5 NAME=panel.example.com
curl --proto '=https' --tlsv1.2 -fsSL -o /root/xpanel-install.sh \
  https://github.com/mahmoudps/xpanel/releases/download/v$VERSION/xpanel-install.sh
CONVERT="/bin/bash /root/xpanel-install.sh --version=$VERSION --migrate-in-place --with-mail --with-dns \
  --dns-address=$ADDRESS --with-ftp --with-mariadb --management-hostname=$NAME"
CTL=/root/xpanel-release/$VERSION/source/rust/bin/xpanel-ctl
```

The plan compares these options with what the accounts have, and refuses one that is missing by its name:

- `--with-mail` where there are mailboxes;
- `--with-dns` where there are DNS zones, with `--dns-address`; write `--without-dns` where other name servers answer for
  all of them;
- `--with-ftp` where there are FTP logins; write `--without-ftp` where nobody uses them any more.

`--with-mariadb` counts only where MariaDB is the database server afterwards. A server with MySQL 5.7, as cPanel brings
it, keeps it: the option is then left out by itself, and the plan says so (`mariadb-option-left-out`). The plan refuses
a server with MySQL 8 (`database-mysql8`): move its accounts to a new server.

xPanel turns off the PHP functions `exec`, `shell_exec`, `system`, `passthru`, `proc_open`, `popen`, `putenv`, `symlink`
and `link` for every website, and the plan says so (`php-functions-off`). A site that calls one may answer with an error;
when its first page does, the old panel comes back. Add `--keep-php-functions` to leave on those that the old panel
allowed. Afterwards turn them off in xWHM under *Account isolation* and allow an account the ones its sites need under
*PHP*, *Function exceptions*.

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

   The log gets a line as each step starts. The packages are fetched first, while the old panel serves. A check that
   fails brings the old panel back by itself. The log ends with `xPanel serves this server and every critical check
   passed`, the two commands for what can come next, the return and the clean-up, with the id of the run, and the
   command of step 3; or with the reason and `the server is as it was`.

   The checks open the first page of every name and up to six of the pages and files it names, look for every table,
   look at the services and write a file as each account. One inner page that no longer answers is named as a warning;
   when most of a site's do not, the old panel comes back. No check fills in a form or signs in: try one of each in a
   browser before the conversion and again after it.
3. **Get the panel its certificate.** The sites answer already; ports 2083, 2087 and 2096 answer only with the
   certificate. Give `$NAME` an A record with `$ADDRESS` and no AAAA record that names
   another machine, let port 80 in, and run the command the log ends with:

   ```sh
   xpanel-ctl tls apply --management-hostname=$NAME --management-address=$ADDRESS \
     --accept-acme-terms
   ```

   Then sign in at `https://$NAME:2087/login` as `root` with the password in `/root/xpanel-root-password`, and set a
   new one.
4. **When it was cut.** A connection that drops ends nothing. After a restart of the server in the middle the run goes on
   by itself, some seconds after the start; `journalctl -fu server-conversion` follows it. When packages were being
   installed at that moment it goes back instead, since files written last may be empty: start the conversion again
   then. A run that was killed without a restart waits for you, and so does one the server restarted in four times.
   Root's next sign-in on a terminal says so. `$CTL inplace status` shows where the run stands and prints the commands
   with their full path, to copy: `inplace apply --run-id=<id>` goes on, `inplace rollback <id>` goes back.
5. **Check again**: `$CTL inplace verify <id>`. It ends with `every critical check passed`, or names those that failed.
6. **Go back to the old panel**, as long as the clean-up has not run:

   ```sh
   systemd-run --unit=convert-back --collect -p StandardOutput=append:/root/convert-back.log \
     -p StandardError=append:/root/convert-back.log $CTL inplace rollback <id>
   tail -F /root/convert-back.log
   ```

   Files and rows written since the conversion stay. It ends with `the run was rolled back and the server is as it was`;
   its exit code is then 5, since the conversion did not last. The conversion takes some packages of the system to a
   newer version. The return brings back the old one; a package whose old version no source offers any more stays at a
   newer one, and the return names it with both versions. The last line names the folder with what the return moved
   aside: it gives the command that removes it, or says how many files in it are not xPanel's own and where the backups
   made after the conversion are, which the old panel does not know.
7. **Remove the old panel**, once you are content: `$CTL inplace cleanup <id> --dry-run` lists what goes and what stays,
   and the same command without `--dry-run` removes it and ends with `the old panel is removed and the final checks
   passed`. The backups the old panel made stay, and so does each folder of an earlier return that holds a file which is
   not xPanel's own. After that a return is refused, and the machine's snapshot is the only way back.

## 4. What is different afterwards

- Letters that waited in Exim's queue, or in that of a mail service that was off, are kept aside and not sent. The plan
  gives their number.
- PHP, MariaDB and mail tuning of the old server is not applied, except where the plan names it.
- A PHP version xPanel does not build for the system is named in the plan with the version those sites get instead.
- The command `php` of root's shells and tasks is this server's default PHP version; the plan says what it ran before.
- The lines cPanel adds to `/etc/profile` and `/etc/bashrc` are gone, because they take the search path of every shell
  from cPanel's own perl. Your own lines there stay. The check `shell` says whether a new shell finds its programs.
- A log rotation file in `/etc/logrotate.d` that names a login which is gone afterwards is set aside, since it would make
  every rotation end as failed. The plan names it, and the tasks in `/etc/cron.d` and `/etc/crontab` that run as such a
  login: give those another one.
- A new kernel or system library may wait for a restart.
- A program of an account cannot make a folder with the set-group-ID bit. Moodle asks for it by default, so the
  conversion sets `directorypermissions` in its `config.php` to the same rights without that bit.
- A database user keeps its rights on single tables and routines. The panel shows the rights on whole databases only.
- A task that gives the path of PHP to a script of yours as an argument stays as it is. The script then runs PHP without
  the old server's `short_open_tag`, `default_charset` and `date.timezone`: add them there when your code needs them.

## 5. aaPanel

It is open for what was tried: aaPanel 7.65 and 8 on Ubuntu 22.04 and 24.04, Debian 12 and Rocky Linux 9, with aaPanel's
Apache or nginx, its own MariaDB of a series that the system or MariaDB's own source offers, and any number of PHP sites
with their names, folders, databases and FTP logins, and the mail and zones of its mail plugin and its DNS manager. Each
site becomes an account of its own, and so does a domain that has mail and no site.

The plan refuses every other server before anything changes, and says why: another system or another version of the
panel; OpenLiteSpeed; a project of another language than PHP; a site whose folder is another site's or lies inside it;
sites or databases on a disk of their own, as where `/www` is a data disk; Redis, Memcached, MongoDB or PostgreSQL of
its app store; a zone of its name server that no site has; a mail or name server that aaPanel did not install, Exim or
another FTP server beside it; country rules, port forwards or rules for domain names in its firewall, or its own
firewall service (`BT-FirewallServices`); records without a table the check needs. Where one site is in the way, the
reason names it and says what to change in aaPanel first. Every other server moves to another xPanel server from xWHM →
Transfers.

A server with 21 small sites and nginx gave no answer for 122 to 194 seconds in a conversion of 4 to 14 minutes, and for
50 to 146 seconds in a return.

What is different afterwards, besides section 4:

- Each site is an account with a login of its own, its name without dots and dashes, 16 characters at most:
  `shop.example.com` becomes `shopexamplecom`, with a number where the server has that name already.
- The files of a site lie in `/home/<account>`, no longer in `/www/wwwroot`, and a folder that was served as a whole is
  the `public_html` in it. The databases lie in `/var/lib/mysql`: give a backup program these two folders. `/www/backup`
  stays at the clean-up.
- A database that aaPanel records with no site stays in the server and belongs to no account; the plan names it.
- An FTP login gets the name of its domain (`name@shop.example.com`) and keeps its password.
- Tasks that ran as root run as the account.
- The firewall (ufw, or firewalld on Rocky Linux) keeps the ports of aaPanel and of its phpMyAdmin open, and nothing
  answers there: the plan prints the commands that shut them.
- Addresses blocked for good in aaPanel stay blocked in it; those it blocked for a time are free after the next restart.
  After a return, the addresses you blocked in aaPanel are blocked again some minutes later, when its own task has
  filled its lists.
- aaPanel sets a site no limits, so the account has none; `xwhmapi account set-limits` gives it some.
- Rules that stood in the web server's own configuration are in the `.htaccess` of the site.

## 6. CloudPanel

CloudPanel runs its own builds of nginx, PHP, Varnish and ProFTPD under the names of the system's packages. The
conversion takes them out and installs the system's in their place, and keeps a copy of every file of them for the
return, since CloudPanel's source offers the newest build only.

Never remove the package `cloudpanel` yourself on a server with sites: its removal script deletes every site, and a purge
deletes the folder of the databases. The conversion takes those scripts out before it removes the package.

What is different afterwards, besides section 4:

- Each site is an account under the login it had. xPanel's logins hold letters and digits only, 16 characters at most, so
  `shop-web` becomes `shopweb` and its home `/home/shopweb`. The links and the settings files of the site follow. A service
  of yours in `/etc/systemd/system` that runs as the old login or from its folder is stopped and switched off, and a file
  in `/etc/cron.d` that names the login is skipped by cron: the plan names each one. Give it the new login and folder, then
  enable it. Do the same for whatever deploys to the old folder from outside.
- `/etc/nginx` leaves with CloudPanel. The rules in a site's own configuration, and in files it includes, come along as far
  as the account's report names them. Apache, which serves the sites here, also reads the `.htaccess` files among the
  site's files, which nginx never did: look at each site after the conversion. A `DirectoryIndex`
  in the `.htaccess` of the site's own folder gets the pages nginx opened a folder with; one in a folder below counts
  as it is written.
- The PHP limits of a site are in its PHP settings in the panel, over the values of the old `php.ini`.
- The cache of Varnish is off, and nginx passes every visitor to the site itself.
- Extra SSH users of a site are not taken over; the plan names them.
- The database server stays as CloudPanel set it up, with its data in `/home/mysql`.
