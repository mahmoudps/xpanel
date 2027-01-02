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
| `xpanel-recover.service` | `root` | At boot, only when a change of the release was cut: ends it or goes back (`xpanel-ctl recover --apply --yes`) |
| `xpanel.slice` | — | Parent cgroup v2 slice of the per-account slices |

```sh
systemctl status xpanel-agent.service xpanel-api.service xpanel-lifecycle.socket --no-pager
journalctl -u xpanel-agent.service -n 100 --no-pager
```

During generation activation, Apache and Dovecot reload when their managed files change, including removals and repairs to missing or edited files. A forced apply with identical inputs keeps a running service up and still starts a stopped one. Apache log rotation retains its separate reload to reopen the logs.

A change that writes the PHP pools of many accounts restarts them several at a time, as many as the server has processors and at most eight, for up to 60 seconds. The pools after that restart once the change is applied: the answer and the audit entry `reconcile.applied` say how many (`poolsWaiting`, `accountPoolsWaiting`), and `generations/waiting.json` keeps them over a restart of the agent. Until its turn a pool runs on with its settings from before. The first three pools of each PHP version decide over the change: when none of them starts, the change is refused and undone. Otherwise a pool that does not start is recorded as a problem of its account, and the change goes on. A change that is refused also restarts what already ran with it: the shared services at once, the pools after the answer.

systemd holds the socket of every pool (`xpanel-php-fpm-<user>-<version>.socket`), so visitors wait while the pool restarts. A pool that stops, restarts or reloads first lets its running pages end, for up to 10 seconds; a page that takes longer is cut. New visitors wait as long. To keep a pool stopped by hand, stop its `.socket` as well: a visitor starts the service of an open socket again.

A site that gets another PHP version loses no page: the pool of the new version starts first, then the web server reads its new address, and the pool of the old version ends only when no Apache process with the earlier configuration is left, 3 seconds after the reload at most. When the new pool does not start, the change is refused and not saved, the site stays on the version it had and the answer says so with the reason. A request that changed other settings of the site as well stays saved, and the server tries it again.

Every change also gives MariaDB the saved databases, users and rights. When it does not take them within 60 seconds, because it is stopped, hangs or refuses, the rest of the change stays applied and they wait: `generations/waiting.json` holds the reason, and Server health shows it under System services. The panel sends them again every minute and records `databases.applied` once MariaDB took them. A change of a database, a database user or its remote hosts, and moving an account to the trash or back, answers with a failure in that case: it is saved, but not yet in MariaDB.

## Command-line tools

| Tool | Purpose |
|---|---|
| `xpanel-mcp` (`rust/bin/xpanel-mcp`) | Local MCP server over standard input and output using the caller's CLI permissions |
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
| `xpanel-ctl tls <plan\|apply\|renew\|status\|verify\|access>` | Management TLS lifecycle and ingress access recovery |
| `xpanel-ctl release <package\|verify\|...>` | Pure-Rust release packaging and verification |
| `xpanel-ctl quota-setup [path] [--apply --yes]` | Verify and enable user disk quota on `/home` |
| `xpanel-ctl db migrate [--check]` | Verify or apply SQLite operational migrations |

Local CLI API operations run through `xwhmapi` / `xuapi` over `AF_UNIX` sockets (for example `xwhmapi server reconcile`, `xwhmapi server upgrade_preflight`, `xwhmapi server upgrade_start`).

In bash, Tab completes `xwhmapi`, `xuapi` and `xpanel-ctl`: the nouns, the verbs, what a verb takes, and the names the server has now (accounts, plans, domains, databases). A shell that was open before the installation or the update learns it at the next login.

Everyday commands read `xwhmapi <noun> <verb> [<target>] [key=value ...]` (`xuapi` for an account's own): the server's settings and updates, PHP versions and extensions, accounts, plans, resellers, domains, databases, mailboxes, backups, imports, certificates, addresses and the firewall. `xwhmapi --help` lists them and `xwhmapi <noun> --help` one noun's. Each is one API change with the same authorization, validation and audit as the web, and values given after the target replace its defaults. A target, plan or domain may be given by name: the command reads the matching list first, and refuses a name that fits none or several. It also reads the `expectedRevision` a change needs, unless one is given, so a change made elsewhere in between is still refused.

```bash
xwhmapi php install 8.1
xwhmapi feature-list create Everything
xwhmapi plan create Small featureList=Everything
xwhmapi plan update Small resources:='{"diskMb":20480}'
xwhmapi account create alice domain=alice.example plan=Small password=@- < password.txt
xwhmapi domain create shop.example account=alice kind=addon
xwhmapi database create alice_shop account=alice
xwhmapi backup create alice
xwhmapi firewall block 203.0.113.9 && xwhmapi firewall confirm
xwhmapi firewall ban 203.0.113.9 hours:=24
xwhmapi firewall enable && xwhmapi firewall confirm
xwhmapi waf level shop.example level=adaptive
```

Every other function reads `xwhmapi <Module> <function> [key=value ...]`; `xwhmapi list` shows them with their addresses. A `{name}` in the address is a parameter of the call, and `{*rest}` takes the rest of the address with its slashes: `xwhmapi server php_get rest=manage`.

A new server has its firewall switched off: rules, closed services and countries are saved then and hold from `firewall enable` on, while `firewall ban`, the flood limits and attack mode work without it. A firewall rule (`firewall allow`, `firewall block`) is undone after two minutes unless it is confirmed, so a rule that locks you out goes away by itself. `firewall ban` blocks an address for a time and needs no confirmation; a trusted address is refused, and in xWHM the one you are signed in from. The command does not know where you sit: put your own address on the trusted list (`firewall trust`) first.

A call that starts a job (a backup, a restore, a scheduled run started by hand) waits for it and shows its progress on standard error: a list of steps with their size and time on a terminal, where only the running step is redrawn: its share, its figures, the path of the file on its way, and a word when a copy brings nothing new for ten seconds or a stop was asked (`NO_COLOR` switches the colors off), one line a step otherwise. `--json` writes the progress as one JSON object a line on standard output (`{"event":"progress","job":{...}}`), then the result line; `--no-wait` prints the `202` reply with the job and returns at once. The result is what the work answered, and the exit status is the job's: `0` done, `2` refused (the job failed with a `4xx` reason), `3` failed or its state could not be read, `4` stopped before it finished. Ctrl-C stops following, never the job: the command prints how to go on and exits `130`. `xwhmapi job watch <id>` (`xuapi job watch <id>` for the account's own) follows it again, `job log <id>` prints its log and `job stop <id>` stops it at its next safe point (an account archive between its steps, a database restore between databases, a home restore while its recovery archive is made and before its files are extracted; a mail or file restore is one archive run and cannot stop, and a job that cannot stop safely refuses), after which the job reports how it ended.

| Command | Does |
|---|---|
| `server status` | Health, load and counts (`GET /api/server/overview`) |
| `config check`, `config apply` | Compare the services with the saved configuration; write it again (`/api/server/drift`, `/api/server/reconcile`). `notApplied` in the answer of the check says why the server refused the last saved change; the sites run as before it until `config apply` succeeds. A check during another change waits up to 10 seconds for its end, then answers `409` |
| `service list`, `service restart <id>` | The services and their state; restart one |
| `account list`, `account show <id>`, `account suspend <id>`, `account unsuspend <id>` | Hosting accounts, by id or user name |
| `account set-limits <account> resources:=<json> caps:=<json>` | Limits of an account's own, over those of its plan: `'resources:={"memoryMb":4096,"cpuPercent":"unlimited"}'`, `'caps:={"phpWorkers":30}'`; the others stay as they are, and `null` takes the plan's value again |
| `reseller list`, `reseller create <username>`, `reseller suspend <reseller>`, `reseller unsuspend <reseller>`, `reseller delete <reseller>` | Resellers, by id or user name. Deleting one ends its reseller access; it is refused while it owns other accounts, and an account of its name stays |
| `account check`, `account repair <name>` | Check the accounts' saved state and host files; repair one account (`fixes` defaults to `["ownership","rerender"]`). Files its containers wrote as one of its sub-ids keep their owner |
| `ssl renew` | Issue and renew the certificates that are due |
| `ssl request <account> domain=example.com` | Order a certificate for one domain; `domain='*.example.com'` covers every subdomain too (`POST /api/accounts/{username}/certificates`). An account does it for itself with `xuapi ssl request example.com` |
| `ssl panel name=panel.example.com acceptTerms:=true` | Order the panel's certificate for that name, or for an IPv4 address of this server that has no domain (`name=203.0.113.10`), and open the panel there (`POST /api/server/panel-access/certificate`). `acceptTerms` accepts the terms of Let's Encrypt |
| `mailbox set-password <address> password=@-`, `ftp-login set-password <login> password=@-`, `database-user set-password <user> password=@-` | Set the password of a mailbox, an FTP login or a database user, read from standard input; without one the command is refused. `xuapi` has the same three for an account's own. A mailbox with FTP or Web Disk has one password for all of them. The report of an import names every login that needs a new one, and ends each line with its command |
| `software list`, `software install components:=["composer"]`, `software remove components:=[..]` | The software center: each component with its id and state; install or remove 1 to 16 of them |
| `backup run`, `backup-schedule show`, `backup-schedule set enabled:=true frequency=daily` | Run the backup schedule now; show it; change the settings given and keep the others |
| `root set-password password=@-` | Set root's own password for the panel, read from standard input; the system's root password stays. Root's sessions and API tokens end (`POST /api/auth/change-password`) |
| `login create`, `login list`, `login revoke <id>` | A one-time root sign-in link (15 minutes unless `lifetimeMinutes:=` 5 to 1440); the reply carries the link once |
| `panel-gate show`, `panel-gate set entrance:=null basicAuth:=null` | The secret entrance and the extra password in front of the panels, and the way back in when either is forgotten; settings that are not given stay |
| `token create <name>`, `token list`, `token revoke <id>` | API tokens; `scopes:=[..]`, `readOnly:=true`, `expiresInDays:=`, `allowedIps:=[..]` |
| `node list`, `node invite`, `node link <code> label=<name> role=<web\|dns\|mail\|db\|all>` | Linked servers: make a link code on one, link with it on the other (`code=@-` reads it from standard input; the code names its server) |
| `node unlink <node>` | Ends a link on both servers; `force:=true` ends it here when the other one is gone |
| `node allow <node> hours:=24`, `node disallow <node>` | On the source server: let a linked server copy the accounts for 1 to 168 hours (`standing:=true` until withdrawn), or end it |
| `transfer create <node>`, `transfer read`, `transfer select`, `transfer resolve`, `transfer review`, `transfer start` | Move accounts from a linked xPanel server, step by step (below) |
| `transfer list`, `transfer check`, `transfer stop`, `transfer retry`, `transfer cancel`, `transfer delete` | The transfers with their conflicts and results; check both servers; end, go on with or remove one |
| `import key`, `import accounts <host>`, `import server <host> --all`, `import stop <host>`, `import fetch <account> host=<host>` | Bring accounts from a server of another panel over SSH: show the key to add there, list its accounts, move them all or some of them with the settings of the server, or fetch one (below) |
| `import start <import>`, `import sync <import>`, `import discard <import>`, `import list`, `import report` | Import a fetched or added backup, bring over what changed since, remove one, list them, and show what needs work by hand |
| `import switch-plan <import>`, `import switch <import>`, `import switch-back <import>` | The steps, commands and checks that move an imported account over from its cPanel server and back; record that it runs here, or there again (below) |
| `xuapi cron-job list`, `xuapi cron-job enable <id>`, `xuapi cron-job disable <id>`, `xuapi cron-job run <id>` | An account's scheduled tasks; let one run, pause it, or run it once now. An import leaves every task paused, except in an account that arrives suspended: there the tasks that ran run again once it is unsuspended; an in-place conversion switches those that ran on again once it was verified |
| `xuapi postgresql-database list`, `xuapi postgresql-database create <name> owner=<user>`, `xuapi postgresql-database delete <database>`, `xuapi postgresql-user create <name> password=@-`, `xuapi postgresql-user set-password <user> password=@-`, `xuapi postgresql-user delete <user>` | The PostgreSQL databases and users of the account; names start with `<account>_` |
| `xuapi database-snapshot list <database>`, `xuapi database-snapshot create <database> label=<name>`, `xuapi database-snapshot restore <id> database=<database>`, `xuapi database-snapshot delete <id> database=<database>` | The snapshots of one database; take, restore and delete one. A PostgreSQL database is given by its id, `databaseId=` |
| `xuapi database-snapshot schedule <database> every=<off\|daily\|weekly> keep:=7` | Take snapshots of a database by itself and keep the newest 1 to 10 of them |
| `xuapi database import <database> path=<file>` | Load a `.sql` or `.sql.gz` file of the home directory; a snapshot is taken first unless `snapshot:=false` |
| `xuapi backup list`, `xuapi backup preview <file>`, `xuapi backup restore <file>` | An account's backups; what a restore adds and replaces; restore the files (mail stays; the replaced files are backed up first) |

A transfer between two xPanel servers, on the server that receives the accounts. First, on both servers: set root's own password, at the first sign-in to xWHM or with `xwhmapi root set-password`, and give the panel a trusted certificate for its management name; without them the servers refuse to link. Then `node invite` on one and `node link` on the other. A linked server answers to its label, its own name (`new.example`) or the name of its panel (`whm.new.example`). A moved account keeps its panel password: the source sends the stored hash over the pinned connection. Two-factor sign-in stays behind, and the log of the transfer names each account whose owner turns it on again. From a source before 0.1.281 no password comes; set one with `xwhmapi account set-password`.

A move preserves the suspension and expiry of the primary domain and of each additional domain and alias.
An expired or suspended alias cannot serve the active site's content. The receiving server rejects invalid
restriction fields before it can bring the account online.

```bash
xwhmapi node allow new.example hours:=24          # on the source
xwhmapi transfer create old.example               # live:=true also cuts the accounts over
xwhmapi transfer list                             # shows the id of the transfer, later its conflicts
xwhmapi transfer read <id>                        # the accounts and plans of the source
xwhmapi transfer select <id> 'accounts:=["alice"]' 'plans:=["Small"]'
xwhmapi transfer resolve <id> conflictId=<conflict> 'resolution:={"action":"skip"}'
                                                  # or rename an account: {"action":"rename","to":"newname"}
                                                  # or use a plan here: {"action":"map-plan","to":"Small"}
xwhmapi transfer review <id>                      # what is created here and what stays behind
xwhmapi transfer start <id>                       # moves the accounts and shows the progress
xwhmapi transfer list                             # what arrived, account by account
```

A `transfer start` that leaves an account behind ends as failed and prints the reason of each such account.
After `transfer read` the source's hostname names the transfer too. `transfer start` moves exactly what was reviewed: the
command sends the digest of the review it reads, and a change in between is refused.

### Moving a server of another panel

On the server that receives the accounts. `import key` prints `addCommand`: run that command as root on the source
first. It adds the key of this server to `/root/.ssh/authorized_keys` there. Remove the key after the move.

```bash
xwhmapi import key                                        # the command to run on the source
xwhmapi import accounts old.example                       # what the source holds; port=2222 for another SSH port
xwhmapi import server old.example --all                   # every account
xwhmapi import server old.example --account shop.example  # one account, by its name or one of its domains
xwhmapi import server old.example --webserver             # the PHP settings of the server (cPanel)
xwhmapi import server old.example --all --settings        # the server settings first, then every account
xwhmapi import stop old.example                           # end the move after the account it works on
xwhmapi import report                                     # what each import moved and what needs work by hand
```

| Option | What it does |
|---|---|
| `--all` | Moves every account. An account that was imported before and deleted here since stays out. |
| `--account <name>` | Moves one account, by its name on the source or by one of its domains. Repeat it for more. A name the source does not have stops the command before anything is moved. |
| `--webserver` | Takes the default PHP version and the values of each `php.ini`. cPanel only. |
| `--settings` | Takes every server setting this server can use, the PHP settings among them, and the default collation and SQL mode of its database server while no site here has a database. cPanel only. |
| `--plan <name>` | Gives the accounts this plan of this server in place of their own. |
| `--port <number>` | The SSH port of the source, when it is not 22. |

Without `--all`, `--account`, `--webserver` or `--settings` the command lists them and changes nothing. `--all` alone never
changes a setting of this server. `cleanup=none` keeps the leftovers of the old panel in the accounts, and
`importMailRouting:=false` leaves forwarders and default addresses behind. `--no-wait` starts the move and ends the
command.

An account whose name is in use here stays out, and the table says so. Fetch it alone under another name with
`xwhmapi import fetch shop host=old.example targetUsername=shop2`, then import it with
`xwhmapi import start shop2 planFromSource:=true importMailRouting:=true`.

The same move is on a page in xWHM, **Transfers > Move a server**: the list of accounts and domains with search and
filters, the settings, the progress, and the log of every account that was moved.

The first command for a source shows the fingerprint of its SSH host key and the command that prints the same
fingerprint on the source (`ssh-keygen -lf /etc/ssh/ssh_host_ed25519_key.pub`, or the file of the key's type). Compare
the two and type `yes`; any other answer stops the command and changes nothing. A fetch keeps the confirmed fingerprint
with its import, and later commands for the same host and port use it without asking. Until something was fetched from
the source, each command asks again. Without a terminal nothing is confirmed: the command exits with `1` and prints the
`hostKeyFingerprint=` to add. If the source shows another key later, the command is refused and does not ask for the new
one: read the new fingerprint on the source, and only if its administrator changed the key give it as
`hostKeyFingerprint=`.

The panel makes the move, not the command: it goes on when the connection to this server is lost or Ctrl-C ends the
command. The same command shows it again and starts what is left.

- An account is fetched and imported before the next one starts, or two at once when both servers have the room. Its
  archive is removed once the account is in place. The space for all chosen accounts is checked before the first.
- The PHP versions the sites of an account need are installed before the account is created, each once, and are a step in
  its log. When one cannot be installed the move goes on: the account's report says why and which version its sites run on.
- Virtualmin and CloudPanel (version 2) are sources over SSH too. A Virtualmin account is a top-level virtual server with
  its sub-servers and aliases; a CloudPanel account is one site. CloudPanel has no mail or name server, so mailboxes and
  DNS records are made here. Both were moved from a real installation on Debian 12, Virtualmin 8.3 with Apache and
  CloudPanel 2.5; on another version or system move one small site first and read its report.
- A database that the sites of two accounts use, on aaPanel or a server without a panel, comes once, with the first of
  them that is moved. The other account's sites go on using it there, and its report names the account that has it.
  Removing that account removes the database.
- Each account keeps the plan it had on the source, which is made here when it is missing. An account whose source names
  no plan, as on aaPanel and a server without a panel, gets the plan `default`. Neither of the two limits
  what a site may use, so the account stands without limits here too, whatever the plan says; `account set-limits` gives
  it some. When a source states what the account may use, as Plesk does for a subscription without a
  service plan, the account gets a plan of its own, named after it.
- An account that was imported from this source before is passed over. One that was fetched is imported. A fetch that
  failed is made again.
- These accounts stay out and are named with the reason: one whose name is in use here or cannot be used here, one larger
  than an import takes, and a folder of a server without a panel that no web server serves. Fetch that folder alone and
  choose its domain in xWHM.
- An account that fails does not stop the others. After 3 failures in a row the move ends, because a source that is away
  or a full disk fails every account that is left.
- A restart of the panel ends the move. The same command goes on. An account whose import was cut in the middle stays
  here unfinished: delete it first.

The command first says how many accounts it chose, how many of them are already here and how many it moves; `[1/218]`
counts those it moves. It ends with a table of the accounts: the result, the time and the reason. The settings come in a table of
their own: the value before, the value now and the reason one was left; more than ten left for one reason share a row.
With `--json` the last line is one JSON document with every one of them, `{"data":{"host":"old.example","settings":[],"accounts":[{"account":"alice","result":"moved","seconds":724,"reason":null}]}}`.
A result is `moved`, `already here`, `skipped`, `failed`, `stopped`, `started` or `goes on`. The exit status is `0` when
every account was moved or is already here, `130` after Ctrl-C and `3` otherwise.

One account alone:

```bash
xwhmapi import fetch alice host=old.example       # reviews the fetch and makes it
xwhmapi import list                               # its plan, its conflicts and what stays behind
xwhmapi import start alice planFromSource:=true
```

`import fetch` sends the digest of the review it reads. When a check blocks the fetch, nothing is fetched and the answer
says what is missing. To see the review without fetching, make the call without a digest:
`xwhmapi transfers cpanel_imports_ssh host=old.example port:=22 hostKeyFingerprint=<fingerprint> cpanelUser=alice`.
Repeat it with `reviewDigest=` to fetch exactly what was reviewed, on `import fetch` too.

`import start` finds a fetched account by its name at the source; while its backup is still being read it says that only
a reviewed import can start.
An account whose review shows mail routing (forwarders, default addresses) also needs the choice
`importMailRouting:=true` or `importMailRouting:=false`; without it `import start` is refused.

`import add`, `import fetch`, `import start` and `import sync` end when the import's record is settled, not when the
host's part ends: the last step records the certificates, brings the contacts and identities of the old webmail (6.1 of
`docs/planning/SERVER-MIGRATION.md`), checks the sites and suspends an account that was suspended. When any step fails, the command exits with a failure and the record's reason; a failed
`import start` has then removed the partial account, with the plan and the reseller access that this import made and no
other account uses. A restart of the panel during an import ends its job as failed too.
A failed import keeps its archive, and `import start` runs it again from there. The archive of a finished import is removed
once the account was read back whole; its record and its report stay (`docs/planning/SERVER-MIGRATION.md`).

An account has one list of addresses its databases can be reached from (**Remote database access**), and an address on it
lets in every database user of the account. An import puts an address there only when the source let all of them in from
it; any other one is named in the report with the users that had it.

A domain keeps the DKIM key of its old server when that is an RSA key of at least 2048 bits. A shorter one does not move:
the report names it under DNS, and the new DKIM TXT record has to be published where the domain's DNS is elsewhere.

Sites, databases, mailboxes and FTP logins keep their passwords where this server can check them; the report names every other login with the command that sets a new one. The owner of a moved account signs in to xPanel with the password of the old panel when its hash is one that sign-in checks here: SHA-512-crypt, as cPanel writes it, or bcrypt. The report says so for each account; one with another hash needs a new password before its owner signs in.

Sign-in links, link codes and API tokens are issued only by a signed-in session or by root on the server's own command line, which the kernel proves over the local socket; an API token or a borrowed session never issues them. Treat a printed link or token as a password: it is shown once and the server keeps only its hash. `root set-password` works in the same place only. It follows the rules of the sign-in page (at least 8 characters, not the password already set) and leaves the same audit entry, `auth.password_changed`.

### Switch an account over from its cPanel server

An imported account runs on both servers until its visitors and its mail are sent here. `import switch-plan` prints the
way, one step after another, with the commands for this account:

```bash
xwhmapi import switch-plan alice
```

Each step names its server: `old` or `here`. This server changes nothing on the old one by itself: root runs those
commands there. **Transfers > Transfer tool** has the same plan under **Switch** in the row of the account.

1. `mail`: the old server passes new mail on to this one.
2. `close`: the scheduled tasks are put aside in `/root/xpanel-switch/` on the old server and the account is suspended
   there, so that nothing changes during the last copy. Its sites show the page of a suspended account from here to step 4.
3. `sync`: `import sync` brings over what changed since the last copy.
4. `hand-on`: the old server passes web visitors and mail programs on to this one, and the account is opened there again,
   so that programs which send mail through the old server go on. `retain-service-proxies=1` is needed: cPanel stops
   passing them on when it opens an account without it.
5. `switch`: `import switch` starts the scheduled tasks here that ran there, and refuses every later sync.
6. `dns`: the zones of the old server get the address of this one. A domain whose DNS is elsewhere is changed there.
7. `check`: the plan again, whose checks now open the sites.
8. `renew`, for as long as a name stays on the old address: copies the certificate of this server to the old one. Its
   visitors get the certificate of the old server, which may not be able to renew it once the site is served here. The
   *certificate* alert of the account comes 14 days before the one there ends.

The plan begins with its checks. `attention` stands in the way: something of the last copy did not arrive; a name has no
valid certificate here, and the old server passes visitors on over HTTPS only to a certificate it accepts; or the old
server is no trusted proxy here, so all visitors it passes on would share one address and could be blocked together.

**What is written here before the switch.** A sync puts the source's version in the place of a file that was changed here,
and loads each database anew. It therefore stops before it restores anything when a file that it would replace or a table
of an imported database was written here since the last copy, and names them. For the tables it has MariaDB write their
rows to the disk and reads the time of their files, so a restart of MariaDB hides nothing; visitors of the copy wait for a
moment. It also stops when it is not known when the last copy ended. New mail and new files here are no reason to stop: a
sync keeps them. `xwhmapi import sync alice replaceChanges:=true` takes the source's versions. An `.htaccess` or
`.user.ini` changed here is only named after the sync, so do not work on the copy before the switch. To open the copy of
a site is already work on it: WordPress and most shops write into their database at a visit, and the next sync stops.
When the tables it names are of such a visit, `replaceChanges` is the answer. The checks of the plan open no site before
the switch.

**The way back** stands in the same plan: `carry`, `open` (the old server serves the account again and its tasks run
there), `dns-back` and `switch-back`. After that the account can be synced and switched again. `carry` takes what was
written here to the old server: files changed since the last copy, every message this server took in, and every database as
a whole. Leave it out only when the account took no mail and nobody wrote anything here. The plan counts the files,
messages and tables written since the last copy; mail that was passed on before that copy ended is not in the count, but
`carry` takes it along. Suspend the account here before, so that nothing changes meanwhile. A changed `.htaccess` or
`.user.ini`, calendars, address books, new mailboxes, new passwords and what was deleted here are not carried. The
commands need the SSH key of the import on the old server, so remove that key only when no way back is needed any more.
They stop when that server shows another host key than the import saw.

These commands follow the documentation of cPanel and the programs of an installed cPanel 11.138. Try them with an account
of your own first.

### What a trusted server in front changes

An address or network in the list of **Trusted proxies** in xWHM is believed when it names the address of a
visitor, and is not counted in the limits for new connections of one address. For mail, only an entry that is one address
counts, as the old server of moved accounts is; a network is one of a CDN, which passes on no mail. For such an address
this server also

- gives Dovecot the visitor's address when the old server's Dovecot sends it, so sign-in limits count people, not the
  old server;
- lets rspamd read the sender's address from the header of the old server, so SPF and block lists judge the real sender;
- never bans it for failed sign-ins over mail or SSH, and lifts a ban it already had. A ban of a visitor closes the ports
  of mail and SSH to the address that visitor connects from, so it does not reach one who comes through the old server;
- reads the certificate the old server shows for each name of an account that still points there, for the *certificate*
  alert.

Take the address out of the list when no name points at the old server any more.

### Check the mail of a domain from outside

Before mail leaves this server for a domain, ask what other servers will find:

```bash
xwhmapi server mail_quality_check_create 'domains:=["alice.example"]'
```

It reads the MX, SPF, DKIM and DMARC records, the reverse name of each sending address and three block lists: Spamhaus
ZEN, SpamCop and PSBL (IPv6 addresses in ZEN only). Each answer is `pass`, `warn`, `fail` or `unknown` with its cause.
`unknown` with `block_list_refused` means that the list does not answer this server's DNS resolver, as Spamhaus does not
answer the large public ones, or that the resolver changes the answer; use a resolver of your own for it. **Mail quality** in xWHM shows the same results for all
domains. It does not replace a message to an inbox at Gmail, Outlook and Yahoo.

### Spam filter

A new server has no spam filter: it is optional, because it takes memory. Install **Rspamd** in xWHM → Software →
Software center. When the package job ends, the panel connects Postfix to it and applies the saved spam settings, or the
defaults the pages show when nothing is saved. No other step is needed.

| System | Rspamd in its own package sources |
|---|---|
| Debian 12, Debian 13 | 3.4, 3.12 |
| Ubuntu 22.04, 24.04, 26.04 | 2.7, 3.8, 3.8 (`universe`) |
| AlmaLinux, Rocky Linux 8, 9 and 10; CentOS Stream 9 and 10 | none, nor in EPEL: the page lists it as unavailable |

- **What it costs.** About 140 to 180 MB of memory with one worker and its store, and up to 170 MB of disk. More workers
  (xWHM → Email → Inbound spam protection → *Spamd daemon*) take about 65 MB each.
- **What happens to a message.** Incoming mail from the marking score on (6 by default) gets the header
  `X-Spam-Status: Yes` and goes to the Junk folder of the mailbox, where the quarantine page lists it. From the rejection
  score on (15 by default) it is refused. A filter that does not answer stops no mail: Postfix delivers it unchecked.
- **Whose scores apply.** An account without settings of its own follows the server. A message to several domains is judged
  by one set of scores, because Rspamd applies one rule to a message.
- **Greylisting** asks an unknown sender to come again after five minutes. A domain in the greylisting list delays every
  unknown sender. For the others only doubtful mail waits, from the greylisting score on (4 by default); mail over the
  marking score waits as well before it goes to Junk. Clear the score to stop that.
- **Training** has an effect once the filter has seen 200 messages of each kind. One training takes the newest 500 messages
  of the folder. The accounts of a server share what it learned.
- **Closed doors.** The packaged controller of Rspamd takes orders from every local user. The panel moves it to a socket of
  root alone, and gives the filter a Redis store of its own (`xpanel-spam-store.service`, 64 MB at most) that no account
  can reach. The store needs the Redis or Valkey program of the server; without one there is no greylisting and no
  training. A `worker-controller.inc` or `redis.conf` of your own in `/etc/rspamd/local.d` stays as it is.
- **Outside requests.** Rspamd's packaged rules ask public block lists over DNS and the fuzzy-hash servers of its project.
- **Removal.** Remove the package on the same page: the panel takes the filter out of Postfix. What it learned stays in
  `/var/lib/xpanel-spam`.

### Reputation

*Email → Mail quality → Reputation* asks the same block lists every night about each public address mail leaves from,
and the registry of each hosted domain when its registration ends (over RDAP; at most 200 domains a night, those near
their end every night and the others once a week). Many country registries publish no date: the page says how many
domains that leaves out. A listed address and a registration that ends within 30 days open an alert; the days are one of
its limits.

Take an address off a list only after what sent the unwanted mail is stopped, or it comes back.

```bash
xwhmapi reputation show
xwhmapi reputation check
```

### Large accounts

A fetch over SSH reads the list of the home first and then its files in portions of up to 4 GiB or 50,000 entries, each
over a connection of its own. A connection that breaks costs that portion only: it is asked for again after 5 seconds,
then after longer waits, for about half an hour in all. Packing and unpacking have no limit for the whole; they fail when
nothing moves for a long time. The page shows the file it is at. What still starts again from the beginning: a fetch
during which the agent itself is restarted, and the settings and databases that `pkgacct` packs on the old server.

### Limits of a CloudLinux server

The limits CloudLinux keeps for an account come with it: CPU, memory, processes, disk speed, disk operations and entry
processes, which become its PHP workers. A disk speed under 1 MiB/s becomes 1 MiB/s, the least this server sets. A limit
that is off there stays open here. The review shows each one before the import starts.

### PostgreSQL beside the old panel

A cPanel server can run a PostgreSQL that cPanel does not manage. No backup of an account holds its databases. The review
names the settings files of the account that use it. Bring each database before the site opens here:

1. Make the database and its user in **Databases > PostgreSQL**, with the name and password you put into the settings file.
2. Load it from the old server. The line `SET transaction_timeout` of a newer PostgreSQL is left out, because an older one
   refuses it:

```bash
ssh root@old.example "runuser -u postgres -- pg_dump --no-owner --no-privileges shop" | grep -v '^SET transaction_timeout' | psql -v ON_ERROR_STOP=1 "host=127.0.0.1 user=alice_shop dbname=alice_shop"
```

3. Put the new name, user and password into the settings file the review names, and open the site.

## Upgrades

An upgrade installs the new release (`rust/bin/*` + `apps/ui/dist/` + `deploy/systemd/`) beside the running one and switches over only after its checks pass. The release must be signed by a key in `/etc/xpanel/release-keys.json` and authenticated with the archive key in `/etc/xpanel/release-hmac.key`.

When an upgrade introduces new host tools or database migrations, use the installed controller to verify and extract the signed archive into a fresh root-owned directory outside the release tree. Use the authenticated candidate's `rust/bin/xpanel-ctl upgrade` with the same archive, digest, signing key path and key ID. Keep this controller available for recovery until the upgrade settles. An older controller can verify a newer archive without knowing how to install its new tools or migrations.

The upgrade checks the active release's signed inventory and schema, verifies any existing candidate tree and compares the candidate's migration names, versions and checksums with the controller. It fences writers, saves a checked SQLite backup and the previous receipts, then migrates the database, installs the tools, renders units and switches the release. It publishes the journal only after checking the installed binaries and links, starting the services and timer, getting an answer from the agent and the API and completing SQLite `quick_check`. When one of them does not answer within 120 seconds, the previous release comes back with its database backup and the upgrade is reported as failed. A release that answers there and fails only afterwards is not undone: `xpanel-ctl rollback-release --release <version> --apply --yes` brings the previous one back.

- **From xWHM:** **Server > Upgrade** (`xwhmapi server upgrade_preflight` / `xwhmapi server upgrade_start`) lists the newer releases, fetches one, runs preflight, and triggers the upgrade over `/run/xpanel-lifecycle/upgrade.sock`, waking the socket-activated `xpanel-lifecycle` coordinator.

### Learning of a new release

Once a night, at a random moment of the nightly hour, the agent reads one file over HTTPS: `https://xpanel.atyaf.co/releases/index.json`, the signed list of releases. The request carries nothing about the server: no version, no identifier and no address beyond the connection itself. No service runs for it.

- The list is taken only when a publisher key in `/etc/xpanel/release-keys.json` signed it and its sequence number is not lower than that of the last accepted one. A list with a wrong signature, a malformed one or an older one is refused, the last accepted list stays, and the audit log keeps `panel.release.index` as denied.
- The list has no expiry. When someone keeps an old list in front of a server, the server sees no error, only no news: `issuedAt` in `xwhmapi update show` says when the publisher last signed it.
- The server only tells: **Server > Upgrade** opens on the tab **Newer releases** with the published and the staged ones, and an alert goes out on the channels of **Alerts**. A release that fixes a security problem is marked, raises an alert `security-update` of its own as a warning, and keeps it open until the server runs a release with the fix. Other releases raise `update-available`.
- **Check now** on the page, or `xwhmapi update check`, reads the list at once.

Bring a published release to the server from the page, or by its number (the newest one unless named):

```sh
xwhmapi update fetch 0.1.290
```

The job downloads the archive, checks its digest, the publisher signature and the archive key, extracts it into a closed folder and then puts it at `/opt/xpanel/releases/<version>`. A failure at any step leaves nothing there. Fetching changes nothing of what runs: the upgrade is a step of its own.

### Staging a release by hand

A server without a way to the Internet takes a release from its signed archive. The command makes the same checks first:

```sh
xpanel-ctl release extract --archive <archive> --manifest <manifest> --sha256 <digest> \
  --hmac-key-file /etc/xpanel/release-hmac.key --keys-file /etc/xpanel/release-keys.json \
  --dest /opt/xpanel/releases/<version>
```

A release that is already in that folder, as after a rollback, is compared file by file and found there (`alreadyThere: true`). A folder that holds anything else is refused (`RELEASE_FOLDER_DIFFERS`) and stays as it is.

Release retention keeps a staged release until it has been installed here once.

The card **Upgrade status** names the last change of the release: its versions, when it ended, whether it succeeded or failed, and why a failed one was undone. `xwhmapi server upgrade_status` prints the same as `latest`, and the 25 newest changes as `history`. Both are read from the transition journals in `/var/lib/xpanel-lifecycle/installation-transitions/`, so a change made with `xpanel-ctl` is there too, and from the host jobs of the upgrades started from the panel, which tell who asked and why one was refused before it began.

### Automatic updates

The default is manual: the server tells, and you start each upgrade. **Update policy** offers two more: every release the policy admits, or only those that fix a security problem. With one of them on, the agent fetches the release right after the nightly check. It then serves the updater time of **Server > Scheduled tasks** (UTC, `30 3 * * *` unless saved). It starts the newest release on the server that the policy admits: patches of the running minor version, releases of the running major version, or every newer release. A release of another major version also waits the saved number of days after this server first saw it staged. The upgrade is the same one the page starts, with the same preflight, database backup and restore on failure.

- It never starts while another job, a backup transfer or a lifecycle operation is active. It tries again every five minutes for one hour after the scheduled time, then waits for the next one.
- A release that ran here before, or whose upgrade was already started here, is never taken again automatically. After a rollback or a failed upgrade, start it from the page.
- The start is audited as `panel.upgrade.dispatch` by `system:updater`. The administrator address gets a mail when the update finishes, fails or could not start; the last result is also on the page and in `/var/lib/xpanel/updater.json`.
- The security choice takes only the releases the signed list marks. The range of versions and the delay for a major version hold for them as well.

### Verifying API readiness after a release

The lifecycle coordinator can start the API before it publishes the final journal entry and
releases its writer barrier. During that interval the API can answer `GET /api/health` with
HTTP 200, `lifecycle: "quarantined"` and `writable: false`. Other requests receive 503 and
the local CLI sockets are not available. The systemd API requires admission even if the writer lock is missing at startup.
It retries admission while serving
these maintenance responses. It waits for the barrier to clear and obtains the shared
writer lock before initializing the database or starting the normal listeners. A missing
lock after managed startup, a malformed barrier or an exclusive lock cannot grant access.

After the coordinator reports the selected revision and a retired operation, check the
health response body and request `/api/auth/context` and `/login` through HTTPS on each
configured surface. Confirm `xwhmapi GET /api/access` succeeds and verify the service
executables against the selected release. A persistent maintenance response requires
inspection of lifecycle status and recovery, especially after rolling back to a build
that made its admission decision only once. Never remove a barrier or change lock
permissions to restore access.

A browser tab that stays open across an upgrade checks the served page every 5 minutes and when the
tab comes back into view. When the release has changed, the next page change loads it, so a form is
never cut off mid-edit and no screen keeps running code of the previous release.

When the agent starts on another release than the one that applied the configuration last, it applies the configuration once by itself, so what the new release renders differently reaches the server without a change in the panel. This runs after the upgrade has settled, as the job `system.configuration` ("Apply the configuration of release …") in **Jobs**. A unit of one account that does not start is passed and named in the audit entry. When the host refuses the configuration, the previous one is restored, the job ends as failed with the reason, the release stays, and the agent tries again an hour later or at its next start. Other changes wait while it runs.

A folder or a file inside an account's home (a document root, `tmp`, `logs`, `mail`, the filter rules of a mailbox, the folder of an FTP or Web Disk login) belongs to the account, which can put a file, a link or a folder without permission in its place, or fill its quota. A step there that fails is passed, so the changes of every other account and of the administrator go through; the audit entry names the paths (`accountPathsNotDone`), the answer of a change names those of its own account (`hostWarnings`) and the panel shows them as a warning, and **Site health** in xPanel and the account's health check in xWHM show the path with the reason until the folder is back or the next change makes it. The account's own change is refused with the same words. A step in one home that hangs is given up after 10 seconds, and the rest of that home is then left. The root agent opens every path name by name: in a folder an account can write it follows a link only to that account's own folders, so a document root may link to another folder of the same home, and refuses one that leads anywhere else. A failure outside a home, or a configuration a service's own test refuses, still stops the change and restores the previous configuration.

A saved value of a site is checked by the rule its nginx, Apache or PHP file is written with: `xpanel-os` holds the rule, and the save in `xpanel-state` calls it for each value the change touches, so a wrong one is refused with its field named. A value that got into the state another way (an older release, a restored file, a smaller plan) is still read. The part of the configuration it belongs to (the account's nginx file, its Apache or OpenLiteSpeed sites, a PHP version, a scheduled task, a container stack, a DNS zone, a database) then keeps its last files, and every other account's changes go through. The failure is recorded beside the units that did not start: the audit entry names the file in `accountPathsNotDone`, and **Site health** and the account's health check show the site, the field and the reason until the value is right. A change of that same account is refused with that reason. A suspended account keeps no such file, since it may be what the suspension closes. A part that every account shares, such as the nginx main file or a zone of the server, refuses the change.

An FTP login limited to a folder of the home works through a view of the homes that follows no links (`/run/xpanelftp`, one `run-xpanelftp-*.mount` unit for each folder of homes). When that folder, or a folder on the way to it, is a link, the login is refused; a link inside it is listed but does not open. A login of the whole home follows the links its account may read. Enterprise Linux 8 has no such mount, so there a folder login opens the folder directly and a link in its place is followed.

An FTP login is an address (`bob@bob.example`). One that a move or a conversion brought also signs in with the name it had on the old server (`bob`, `bob_ftp`), with the same password and folder, when no other login of this server has that name; the FTP accounts page shows the name and removes it. It is never typed in by hand, and the plan's FTP limit does not count the login that has the account's own name.

When the agent starts on a new release, as soon as the units of that release are in place, and every hour after, it installs the OS packages the release declares and the host lacks, in one host job (`system.packages.release:<version>`, scheduler `release-packages`). It starts that job once per release, again when a restart cut it off, and only when the agent runs as root; `xwhmapi server upgrade_packages_retry expectedRevision=<revision>` retries a failed one, with the `revision` that `xwhmapi server upgrade_packages` shows.

`GET /api/server/upgrade/packages` lists, per release feature, the declared packages and source builds that are missing, with a revision. `POST /api/server/upgrade/packages/retry` with that `expectedRevision` queues one job that installs only the missing packages (a list refresh first on Debian, one install per feature, then the EL source builds through `install.sh --el-source-build=<id>`, or Sury's PHP repository through `install.sh --add-php-repository` where Ubuntu 26.04 was installed without it); it refuses a stale revision, a release with nothing missing, a running job of the release, another running package manager, or a package database that needs repair. The job succeeds only when a re-read of the package database finds nothing missing.

### Closing an unstarted upgrade job

An old `lifecycle.upgrade` queue entry can remain visible even though upgrades now run through
the lifecycle socket. First check **Server > Upgrade** for any active transition or recovery.
As root, inspect the exact job with `GET /api/jobs/{id}` and choose **Cancel** for that row
in xWHM Jobs (`POST /api/jobs/{id}/cancel`). Re-read the same ID and verify `cancelled`,
zero progress, an empty `startedAt` and a populated `finishedAt`.

The agent requires an unfenced queue entry with no account, runner, execution plan or log.
It checks the unchanged queued record and its runtime lease in one write transaction.
Missing lease metadata, a claim or prior attempt, any execution evidence, a pending or
running upgrade, or a previous cancellation prevents this action. Age alone proves nothing.
The job keeps its reference, original actor and summary. The cancellation reason records
the authenticated operator. Closing this record never stops, starts or rolls back an upgrade.

### Operating system updates

xWHM → **System updates** reads the plan from `apt-get -s upgrade`, or on EL from the saved `dnf` lists (`repoquery --upgrades` and the security advisories of `updateinfo`): security, kernel and version of each package, a revision and whether a restart is due (`/run/reboot-required`, or `needs-restarting -r` on EL) and the package safety: package manager processes running now and `dpkg --audit` (`rpm -q rpm` on EL). The package list is read again only when the installed packages, the package lists or the sources changed since the last read; otherwise the page shows the last list at once. `POST /api/server/updates/refresh` queues `apt-get update` (`dnf makecache` on EL); `POST /api/server/updates/apply` with the plan `revision` and `mode` `security`, `all` or `selected` (`packages`, each a planned package) re-reads the plan, refuses a changed one, and queues `apt-get install --only-upgrade` (`dnf upgrade` on EL) of exactly those names. Both run as host jobs and are refused while another package manager runs or the database needs repair. An apply job is verified by a new plan that no longer lists its packages.

**Daily security updates** (System updates, `GET`/`PUT /api/server/sec/security-updates`, `xwhmapi package-update automatic enabled:=true hour:=4`) installs, once a day at an hour in UTC, only what the maker of the system marks as a security fix. The scheduler `security-updates` reads the package lists again, then queues the same apply job as the page. The switch is on in a new installation and off on a server that updates to this release or is converted from another panel, until its administrator chooses; the repair center shows the same switch, saved in `server/repair-center.json`. While another package manager, a job of the panel or a damaged package database stands in the way, the run waits, for at most six hours, and is then recorded as missed. Held packages stay. On Debian and Ubuntu the kernel is left out while `/boot` has less than 300 MB free. A run never restarts the server: it says when a restart is needed. The page and `xwhmapi package-update history` show the last 30 runs with each package and its versions (`/var/lib/xpanel/svc/security-updates.json`); root gets a mail after a run that installed something, failed or was missed. The updates of the distribution (`unattended-upgrades`, `dnf-automatic`) are named where they are on, and are left alone.

A running PHP keeps the program and the extensions it opened. Every minute the agent looks whether the package database changed, whoever changed it: this page, the unattended updates of the system or a shell. Once no package manager runs any more, it looks for the PHP pools (the accounts' and phpMyAdmin's) that run a program or a library whose file was replaced, and queues one host job for each PHP version (`php.refresh`, scheduler `php-refresh`): `php-fpm -t` with the new files, then a reload that lets the running pages end. The job succeeds only when none of these pools runs a replaced file any more; when the test fails, they go on as they are. On OpenLiteSpeed one job tests each replaced `lsphp` and reloads the server, which starts an account's PHP from the new files with its next page.

Held packages come from `apt-mark showhold`, or from `dnf versionlock list` on EL, where a server without that plugin has none. A held package with an update stays in the list as held, with its new version, and no apply names it: the package manager would fail the whole run. Lift the hold on the host first. `holds`, `counts.held` and each `held` are `null` when the package manager did not answer. The MariaDB upgrade reads the same list: a held MariaDB package with an update turns `canApply` off with the reason `held-packages` and its name in `blocked`, and holds that could not be read do so with `holds-not-read`.

## Rollback and recovery

| Situation | Action |
|---|---|
| An upgrade failed its health checks | The upgrade returns an error. It checks the backup digest and integrity, restores the previous database, release, tools, receipts and any recorded state layout backup, then restarts the previous services. Failed recovery retains the writer barrier and reports `UPGRADE_RECOVERY_REQUIRED`. |
| An upgrade, a rollback of a release or a recovery was interrupted, also by a power cut | The sites go on, and the panel may stay closed: its address shows the page "The panel is closed for a moment", as it does for some seconds in every update. `xpanel-ctl status` reports retained attention. After a restart of the server `xpanel-recover.service` does the recovery by itself: a release that was whole and only lacked its start is started, any other goes back to the release before (`journalctl -u xpanel-recover.service`). Without a restart, use the authenticated candidate controller to run `recover --apply --yes`. Recovery requires one pending journal matching the writer barrier for a restore. Do not delete lifecycle barrier files by hand. |
| A committed release must be withdrawn | Run `xpanel-ctl rollback-release --release X.Y.Z` (`--plan` first, then `--apply --yes`), or restore the off-host recovery set. It works like an upgrade in the other direction: a backup of the control database, a journal, the tools, units, receipts and management pages of the older release, and the release that ran before comes back when a step fails. It requires the same database schema and a complete tool inventory. `settingsDropped` in the plan and in the result names every saved setting the older release does not know, with the files that hold it: the older release leaves such a file alone until its next save of it, which drops the setting. The flood limits are the exception: a release without levels refuses a record that has one, so the rollback writes the numbers of the level into it and leaves out what came with the levels (`level`, `networkConnectionsPerSecond`, `signInPerMinute`, `quietSeconds`, `blockMinutes`); after an update choose the level again. End the attack mode before a rollback: an older release does not end it at Cloudflare. Releases up to 0.1.278 read `/etc/xpanel/management-tls.json` only with an email address in it: the rollback puts one back (`root@` the host name) where it is missing, so the renewal of the panel's certificate goes on; it keeps its account, and the address is not used. The plan and the rollback refuse (`ROLLBACK_VALUES_REFUSED`) while a record holds a value the older release does not take, because one such record stops its lists of every account: a domain with a hyphen inside its `xn--` label, a database or database user with `-` or `.` in its name, an empty `default_charset`, an alert channel of the type `ntfy` or `browser` (an older release reads no channel of a list that holds one). The message names each file, setting and value: delete or change it in the panel, then plan again. |
| The root password is lost | As root: `(umask 077; read -rs -p "New root password: " p; printf %s "$p" > /var/lib/xpanel/root-password.request)`, then `chown xpanel:xpanel /var/lib/xpanel/root-password.request` and `systemctl restart xpanel-api`. At start the API takes the request once (a regular file of `xpanel`, mode `0600`, at most 4 KiB), deletes it, ends every root session and API token, clears the sign-in lockout and the security questions of root and asks for a new password at the next sign-in (audit `server.root_password.reset_from_host`). |
| A configuration change broke a service | Roll back to an earlier generation: **Server > Upgrade** in xWHM, tab **Rollback generations**, or `POST /api/generations/{id}/rollback`. |
| A reconciliation was interrupted (crash, kill, dropped request) | The agent recovers `generations/journal/active-journal.json` at start and before the next reconcile: before activation the generation is marked failed; from activation on the backed-up files are restored and the generation rolled back (audit `reconcile.recovered`). Do not delete the journal by hand. |
| Reconcile refuses: the generation "needs operator attention" | The rollback did not complete, or host prerequisites new to the host were running. Check the host, then run `xwhmapi generations resolve_failed id=<generation>` (`POST /api/generations/{id}/resolve-failed`). It refuses unless every backed-up file equals its backup or the failed candidate and the previous generation is still active. Add `attestPreActions:=true` only after verifying the users, directories and quotas; the attestation is audited (`reconcile.attention_resolved`). |

An upgrade leads only to a newer release: `update`, `upgrade` and the panel refuse an older one, however it is signed (`UPGRADE_OLDER_RELEASE`). `rollback-release` is the only way back. Both refuse while a backup, a restore, a transfer or another job runs that they would cut (`LIFECYCLE_JOB_RUNNING`, with the name of the job): wait until it ends, or cancel it in the panel. Both wait up to five minutes for a saved change the server still applies, such as the first one after a start, and refuse after that without having started (`LIFECYCLE_WRITER_LOCK_BUSY`). An upgrade also asks nginx to test its settings before it stops anything, because the panel is served through nginx: when nginx refuses them, the upgrade ends with `LIFECYCLE_NGINX_REFUSED` and the reason, and nothing has changed.

Configuration generations and releases are separate: a generation rollback never changes the installed release, and a release rewind restores its own snapshot.

A generation keeps every record of the state it applied, whole. A rollback puts all of them back in one step, or none: accounts, sites, mailboxes and settings added after that generation leave the panel, and their users, files, databases and mail stay on the server. Rolling back to the generation that was live before brings them back. It is refused with `409` when an account was moved to or from the Trash in between, when the generation holds an account deleted for good, and when an earlier release saved the generation without every field of its records.

The newest 50 generations that went live are kept, with at most 50 failed ones among them; older ones are removed by themselves, and a rollback to a removed one answers `404`. The live generation and one that needs operator attention always stay. Permanently deleting an account also removes the kept generations that still hold it, as soon as a generation without it is live, so they are no longer there to roll back to ([which generations stay](STATE-LAYOUT.md#which-generations-stay)). A removal that fails is logged by the agent (`old generations were not all removed`) and repeated with the next change.

## Release retention

Installed releases live side by side under `/opt/xpanel/releases`. After an upgrade settles successfully, `xpanel-ctl releases prune` removes releases nothing needs any more. It never prunes after a failed or rolled-back upgrade. A release stays when a verified record or live reference names it: the current release, the rollback target, an open transition, a newer or unfinished prepared release, a newer staged release that was never installed here, a unit file, or a running process.

The upgrade reports the result as `releaseRetention` in its outcome. Retention reads only the schema 2 transition journals the upgrade writes; any other file in `/var/lib/xpanel-lifecycle/installation-transitions` stops it with `RELEASE_RETENTION_RECORD_UNVERIFIED`, naming the file, and nothing is removed.

Before it switches, an update copies the control database to `/var/lib/xpanel-lifecycle/backups/pre-<version>-<stamp>-<operation>.db`. The same rule removes these copies: the one of the update that made the running release stays, and so does one an open transition names. The room an update asks for includes the copy.

```sh
xpanel-ctl releases prune --dry-run   # what would be removed, and why each kept release stays
xpanel-ctl releases prune --apply     # remove them (root, under the lifecycle writer lock)
```

The prune fails closed: if any record disagrees or cannot be read, nothing is removed and a stable `RELEASE_RETENTION_*` code names the reason. It waits up to 15 seconds for the writer lock, which the API and agent hold shared while they serve a request; after that it reports `RELEASE_RETENTION_BUSY`.

## Software center

Root can review software, runtime and module changes in xWHM. Expand **Choose packages** on
a partial component to see installed versions and missing packages. **Complete install** selects
the missing packages by default. Check individual packages to install fewer or remove installed
ones. Review the requested names, changes and additional removals before confirming. Resource
estimates describe the whole component.

**Mail service** and **FTP service** add a service the server was installed without, as after a conversion
from a panel that had none. The job runs `install.sh --add-service=mail` or `--add-service=ftp`: the packages
and settings of a new install, and the service's ports in ufw or firewalld where one of them runs (mail 25,
465, 587, 993 and 995; FTP 21 and 30000 to 35000). Then the agent applies the saved configuration, so mailboxes
and FTP accounts that are already saved start to work. Both become part of the panel and are not removed here.
DNS is not offered: it needs an address of its own and a registered name server, which `--with-dns` of a new
install sets up. `GET /api/auth/me` names what is absent in `missingServices` (`mail`, `ftp`, `dns`), and the
pages that need the service say so above their content, with a way to the Software center for root.

`GET /api/server/software-center` returns the installed package revision and each component's
`activeJob` or null. When inventory is unreadable, only active components are returned with
state `unavailable`. The catalog disables package changes (`actions.manage`), while a fresh job
snapshot keeps progress, logs and cancellation (`actions.cancel`) available.
Both `POST /api/server/software-center/preview` and `/apply` accept `action`,
`componentIds`, `expectedRevision` and optionally `packageNames` (distinct names from exactly
one selected component). Apply rechecks the revision, catalog, package protections and any
`acceptExtraRemovals` fingerprint. An overlapping queued or running change returns a conflict.

The progress bar follows each download or transaction phase reported by APT or DNF. Where
the manager reports no percentage, the bar stays indeterminate. The final job result requires
a successful package inventory check. **Logs** reads the last 64 KiB of filtered package events
from `GET /api/jobs/{id}/log`. The agent omits free-form installer output and repository URLs.
**Cancel** sends `POST /api/jobs/{id}/cancel`. Queued jobs skip execution. A running manager
receives an interrupt and can finish a critical transaction. Check the final job status and
installed versions before retrying. Cancellation does not undo changes already made.

On Debian and Ubuntu a job's package step first waits up to 10 minutes while another program,
such as the system's own daily update, holds a package lock. The job log names that program and
its process. **Cancel** ends the wait; at the limit the job fails before the step starts.

An account's **Perl Modules** change runs `cpanm` as the account in the transient unit
`xpanel-perl-<user>.service`. systemd removes the unit when it ends, so a failed run never
stays a failed unit of the host; the page reads the outcome of the latest run from the
unit's journal and shows **Last operation failed** until the next change. Removing a module
that is not in the account's `~/perl5` library is refused with `module_not_installed`
before any unit starts.

An account's **Composer** page (feature `composer`) runs `install` or `update` for one of its PHP
sites, as the account and in its slice, with the PHP version of the site. The project is the
document root or, when that has no `composer.json`, the folder above it. The project's own scripts
and plugins stay off unless the run asks for them. The program itself is the server's:
`xwhmapi` and xWHM → *Composer* show and update it. On the command line: `xuapi composer list`,
`xuapi composer install <domain>` and `xuapi composer update <domain>`; `scripts:=true` runs the
scripts too.

### Slow pages of PHP

An account names the pages of a site that run longer than a limit of 1 to 299 seconds (xPanel → *PHP*
→ *Slow pages*, or `xuapi slow-log set <domain> seconds:=5`; `seconds:=null` is off). Sites of the
account on one PHP version share a PHP-FPM pool and so the limit. `xuapi slow-log show <domain>`
prints the script, the request without its query, and the seconds after which PHP-FPM named or
stopped the page; it may have run longer. The rows come from the account's own PHP-FPM error log and
rotate with it.

PHP-FPM can also write which function a slow page was in. That needs `ptrace`, which the panel keeps
from every program without that capability (`kernel.yama.ptrace_scope = 2`), so the slow log has no
such trace and the error log says `failed to ptrace(ATTACH)` beside each named page. The page itself
goes on.

### RabbitMQ

Installing RabbitMQ keeps its ports (5672, 25672) and the Erlang name service (4369) on `127.0.0.1`. The panel writes its own block at the end of `/etc/rabbitmq/rabbitmq-env.conf`, removes other `NODE_IP_ADDRESS` lines and leaves every other line as it is; `/etc/rabbitmq/xpanel-inetrc` leads the node's host name to the loopback address. A node keeps the name its stored data has under `/var/lib/rabbitmq/mnesia`. A server that had RabbitMQ before keeps its listeners, settings and node name: neither an upgrade nor a change in the panel touches them, only a new installation after a removal does.

## Long changes and short memory

One change is applied at a time, and an activation may take 10 minutes. The agent answers a change after at most 12 minutes, and the API, the command line and the panel's nginx each wait a little longer. When the wait ends first, the answer says that the host may still be working. Applies and jobs have 32 places of their own, so waiting changes do not keep the panel from answering reads.

After a crash in the middle of an activation the agent serves at once and settles the interrupted change beside that; a new change waits for it. Then it applies the saved state, so what was saved while the agent was away reaches the server without another change; one the host refuses is a failed `system.configuration` job with the reason, tried again every hour.

At the first start after an update the agent also writes the panel's units and its nginx site as the new release has them. When a unit changed, the agent and the API start once more to take it, so the panel is away for some seconds a second time; the sites keep answering.

The job of an update that was cut, as by a power failure, ends within 15 minutes of the next start: as succeeded when the release it asked for runs, otherwise as failed.

The agent samples each account's usage every pass in one transaction. Samples older than a day keep one per account and quarter of an hour, and all go after 8 days.

`OOMScoreAdjust=-500` makes the agent one of the last processes the kernel ends when memory is short. The programs it starts, such as `tar` and `mariadb-dump`, are ordinary candidates, and the loss of one does not stop the agent (`OOMPolicy=continue`, from systemd 243). Before execution, the command executor raises a negative OOM score adjustment to 0. It preserves any nonnegative adjustment set by the service manager. If the child cannot check its score or remove inherited protection, the command fails to start with the operating system error.

## Account limits

Every apply sets each account's plan disk limit as a kernel quota on the filesystem that holds the
homes (`setquota`), so a changed plan reaches existing accounts at the next apply. Run
`xpanel-ctl quota-setup` once to turn quotas on. Until then no disk limit is in force: a change of an
account or a plan names the accounts it leaves without one (`hostWarnings`), xWHM marks them in the
account list and under **Site health**, and the enforced disk value reads as unavailable. A limit the
server refuses is named the same way, with the reason `setquota` gave.
CPU, memory, process and I/O limits come from the account's cgroup v2 slice. **Resource limits** in
xWHM and **Resources** in xPanel show each value as the kernel reads it, with IOPS and CPU rates
from the change between two readings (the previous one when it is under a minute old, otherwise one taken a second earlier); a value the kernel does not report stays empty.

Both panels show an account's disk use as the kernel counts it against that limit: every file its user owns on that
filesystem, also outside the home. Without quotas the account's page shows the size of its home.

Before an account is created, the preflight in **Create account** checks the same room the create
does: a reseller's account count, disk and bandwidth allowance and whether the reseller may use the
plan. The **Traffic monitor** shows this month's HTTP requests, errors and bytes per site, busiest
first, read from the sites' access logs by the bandwidth meter.

Shell access is part of the plan. An account has a jailed shell only on a plan with shell access:
asking for one on another plan is refused, and a plan change gives the account its new plan's shell.
The jailed shell also serves SFTP and `scp`, with the account's own rights and inside its login isolation when that is on.
An account that xPanel creates has no system password, so it signs in with an SSH key.

## Account applications

Node.js, Python and Ruby apps (account owner, *Applications*) and Go and Java projects (root, xWHM *Application projects*) are saved per account in `state/accounts/<username>/runtime.json`. Each enabled entry compiles into three units: `xpanel-app-<user>-<app>.service` runs the app as the account with the per-account slice and sandbox, `xpanel-appproxy-<user>-<app>.socket` is the root-owned front socket `/run/xpanel-app-proxy/<user>-<app>.sock` (group of the nginx user, `0660`), and `xpanel-appproxy-<user>-<app>.service` runs `systemd-socket-proxyd` as the account. The account's nginx site routes the app's domain path to the front socket. The app listens on the socket in `PORT`; the first port a Node.js app opens becomes that socket (`/etc/xpanel/runtime/node-listen.cjs`), so one with a port of its own needs no change, and a Python app's startup file gives a WSGI callable named `application` or `app`. An import registers the apps a site had on its old server here (*Transfers*). Environment values are in `/etc/xpanel/accounts/<user>/runtime/<app>.env` (`0600`, root; see [State layout](STATE-LAYOUT.md#generated-configuration-of-each-account)). Stopping or removing an app removes its units through the generation diff; a change that fails the configuration tests is undone and answers `CONFIG_TEST_FAILED`.

**Versions of Node.js and Python.** xWHM → *Application runtimes* → *Node.js and Python versions* (or
`xwhmapi node-version install 24`, `xwhmapi python-version install 3.13`, `list`, `remove`) adds
versions beside the server's own. Node.js comes from `nodejs.org`; its list of digests must carry
the signature of a Node.js release key. Python is downloaded by `uv`, which the server fetches first
by a pinned digest. Each version lies once in `/opt/xpanel-runtimes/<language>/<line>`, owned by root
and readable by every account. An application or worker names its version and keeps the server's own
when it names none. A version that something uses is not removed, and one its makers no longer support
is marked so. An application's *Install packages* makes its Python environment again when the version
changed.

**Permanent programs** (xPanel → *Applications* → *Workers*, or `xuapi worker list`, `save`, `start`,
`stop`, `restart`, `remove`, `log`) run without a port, such as a queue. Each is the unit
`xpanel-worker-<user>-<name>.service`, as the account, in its slice and sandbox, so it counts toward
the memory, processor and process limits of the plan. It starts again after a failure, always, or
never, as chosen. An account has up to 10.

Projects listen on a private port from `20000` to `29999`. nftables lets only the owning uid connect to or answer from it on loopback; *Open port* also accepts it from outside. Python environments are created as the account with `python<version> -m venv ~/python-envs/<name>` by a host job. An application's *Install packages* runs `npm install`, `pip install -r requirements.txt` or `bundle install` as the account, in its slice. The account's container units run rootless Podman in its slice.

A project from a Git address is fetched over HTTPS or SSH from a public host on the standard port. The host is looked up before each fetch, every address of it must be public and of another server, and an HTTPS fetch is held to the address that was checked (from Git 2.37; Ubuntu 22.04 has an older one). Redirects are not followed; an HTTPS address without `.git` that fails is tried once more with it, as GitLab wants. A project saved with another address stays listed and cannot be fetched again.

The variables of an application are given in its form, one `NAME=value` per line, by the account owner and by root. A name the server sets itself, such as `PORT`, is refused, and a value is one line.

**Deployment webhook of a repository** (xPanel → *Git deployments*). A call pulls the tracked branch first, then runs `deployment.tasks` of `.cpanel.yml` on the new commit. The pull is the one of the *Pull* button: as the account, fast-forward only, from a clean working tree. When it is refused nothing is deployed, and the call answers with the reason; a repository without a remote deploys what it holds. One call runs at a time and one more waits, which then takes the newest commit; a call that comes while one waits already answers `"waiting": true`. The run goes on when the sender hangs up. Each run is in the audit log (`git.repo.deployed`), a failed one with its reason, and a deployed commit is in the list of releases.

A container image the account lacks is downloaded before the change is applied, for at most 5 minutes, so a slow registry does not hold the other changes of the server; a download that fails changes nothing. A new stack or app whose apply is undone leaves no units and no `~/containers/<name>` folder, unless that folder was there before. *Start* and *Restart* clear the failed state of the units first, so they also work after a crash loop made systemd give up, and *Start* starts again what is on but stopped for good.

The health check of an image (`HEALTHCHECK`) is not run: Podman runs it from a timer of the user's own systemd, which no account has. Its unit starts a container that ended again, by the restart policy of the container.

The variables of a container are given in its form (xPanel → *Containers* → *Run container*), one `NAME=value` per line; a value is one line. The server sets none of its own there, so `PORT` is taken as the image needs it. A refusal names the variable and leaves the form as it was. A container or stack takes no variable that the server's own programs read, such as `PATH`, `HOME`, `LD_*`, `XDG_*`, `PODMAN_*`, `CONTAINERS_*`, `STORAGE_DRIVER` or `STORAGE_OPTS`. One saved before this rule still reaches its container and never Podman. The list of trusted registries governs what the panel pulls; it is no barrier against programs an account runs itself.

On Debian 13 and Ubuntu 26.04 rootless containers reach the network through `slirp4netns`, which `/etc/containers/containers.conf.d/90-xpanel.conf` selects: AppArmor there keeps Podman's default, `pasta`, out of an account's network folder.

On Ubuntu 22.04 and Debian 12 xPanel writes `/etc/containers/storage.conf`, so that a new account's images lie in the kernel's overlay, as on every other system: Podman 3.4 and 4.3 choose `vfs` by themselves, which keeps a full copy of each layer. An account that already has images keeps `vfs`, and its containers go on as before. A `storage.conf` you wrote yourself stays as it is.

### Applications from the signed index

The applications a server offers come from one signed file, the application index
(`https://xpanel.atyaf.co/applications/index.json`), not from the panel's code. The agent asks for it once a day, and each hour
while the server has none. xWHM → *App catalog* shows its date, number and key, and why the last look brought nothing:

```bash
xwhmapi server applications_get
xwhmapi server applications_check
```

- A server without a way out takes the file by hand: *Import a file*, or `xwhmapi server applications_index_import`. The
  signature is checked the same way. An index older than the last accepted one is refused.
- *Accounts can install it* withholds an application from the accounts. What is installed stays, and root can still install it
  for an account.
- An account installs in xPanel → *App catalog* (`xuapi applications change`). Its files belong to the account, its database
  has a user of its own, and its program runs with the PHP of the site; a site whose PHP does not fit is named before
  anything changes. The panel does not keep the administrator's password.
- An update keeps a recovery copy and goes back by itself when the application does not answer afterwards. WordPress is
  updated on its own page.
- Applications of containers are installed for an account in xWHM → *Containers* → *Install Catalog App*, or with
  `xwhmapi container-application install gitea account=alice`. It comes with its newest version, its own port and its own
  name; `version=`, `port:=` and `name=` choose others, and `bind=0.0.0.0` opens the port to everyone.
- *Update* there (`container-application update <name> account=`) copies the data folder first, and brings back data and
  version when the new one does not answer. `container-application remove` leaves the data in `containers/<name>` of the home.
- Some of them come with passwords the panel made up. They are shown after the installation and again by *Passwords* of the
  stack (`container-application secrets <name> account=`).

### WordPress

xPanel → *WordPress* finds every WordPress in the account's sites (`xuapi wordpress list`) and manages its version, plugins,
themes, people and health. WP-CLI is downloaded once for the server, on first use, to `/usr/share/xpanel`, and checked by its
digest; it runs as the account.

- *Sign in* opens the dashboard as a chosen person. The link works once, for 60 seconds, in the browser that asked. The audit
  log holds who asked and who came in. A site that is not served by this server's nginx cannot be entered this way.
- *Page cache* adds a small plugin of the panel. It lets nginx keep each public page for ten minutes, for visitors who send no
  cookie, and tells the panel which pages to drop when something changes. Not kept: a page that WordPress or a plugin keeps out
  of caches, one with a query in its address, a search, an error, and anything for a signed-in person. An update, a restore or
  a push of a copy empties the cache of the account's sites. A theme that sends phones a different page needs it off.
- *Object cache* keeps repeated database answers in the account's own Redis, and turns Redis on when it is off.

### Copies of a site

xPanel → *Staging sites* copies a site with its databases to a new subdomain or to an empty site of the same account
(`xuapi site-copies create`). A staging copy can be refreshed from the live site or pushed to it; an independent copy cannot.
The copy counts in the plan of the account, and a copy that does not fit is refused first. A push replaces the live site,
with the orders and comments that came since the copy was made. The recovery copy made before it puts the live site back when
the push fails and is dropped when it succeeds, so take a website backup first if you may want to return later.

For a staging site such as `stage.shop.example`, give each active alias a matching alias on the copy.
For example, pair `store.example` with `stage.store.example`. The copy rewrites these names in both directions,
including the `www.` names nginx serves. Add DNS records for them if the zone is kept elsewhere. If the names
cannot be paired, the operation stops before replacing the site's files. Repair the alias configuration and retry.
A refresh from live can replace a previous copy that lost the distinction between names. Save any edits first.
An independent clone can still combine the original names under its new address.

Data that an application keeps outside the site's folder is copied beside it (`moodledata` to `moodledata-<copy>`), or below
`application-data/<copy>/` for an application the panel installed; a push brings it back to the live site's folder. A copy
that is deleted takes these folders to the trash with it.

### Rootless container reads

If the first account container listing in xWHM fails with Podman's exact missing pause process error, the agent can run one [`podman system migrate`](https://docs.podman.io/en/latest/markdown/podman-system-migrate.1.html) in that account's sandbox and retry the listing once. Migration can stop running containers. The agent requires lifecycle admission, the runtime write lock, unchanged account and registry data, an idle job runner, no enabled containers or stacks, and a complete process listing with no processes owned by the account UID. A busy account or an inconclusive check leaves the store unavailable. Check the agent journal for `stale-pause`, `account-task-limit` or `engine-unreachable` and retry when the account is idle. The journal records the failure category and exit code without raw command output.

### Folders of any size in the File Manager

The File Manager opens a folder whole while it holds up to 10,000 entries. A larger one, such as the `new` folder of a busy
mailbox, comes one page at a time from the server, folders first and then by name, and the search covers all of it; its columns
do not sort. From the command line the same reading is `{"op":"browse","path":"mail/example.com/info/new","showHidden":true,"search":"","page":1,"pageSize":100}`
for `xuapi accounts files`: `total` counts the entries that match and `paged` says that `entries` is one page of them.
`{"op":"list"}` is for programs: it answers every entry or refuses.

### File names in an old encoding

A name that is not UTF-8 (old sites wrote Windows-1256) or holds a line break works as every other name does in the File
Manager: open, download, rename, copy, move, compress, trash, restore and delete. The page shows it as people read it, with the
label "Old encoding" or "Hidden character"; Rename offers that reading, and Apply saves it as UTF-8. Links in a site that point to
the old name need the same change. The bytes on the disk stay as they are until then. In the API and in
`xuapi accounts files` each such byte stands as one character, U+10FF00 plus the byte: `{"op":"list"}` gives the name in this
form, and every operation takes it back as it came. A tar archive holds the bytes themselves. A zip holds this form, because zip
names are UTF-8: Extract here gives the old bytes back, another program shows characters it cannot draw.

A backup holds the bytes too. Every restore gives them back: the whole home, a differential on its full archive, and single files,
which the restore pages list in the readable form.

## Backups

### Scheduled backups in the product

The backup tools are implemented in source and subject to native qualification ([status](STATUS.md)):

- **xWHM > Backups & transfers:** schedules, account selection and compression; destinations; account and file restore.
- **xPanel > Files > Backup:** the account owner's own backups and file restoration.

Backups and restores run as jobs: the request answers `202` with the job, and its meter (steps, current item, done of total units, bytes, speed, and the time left only when the total is known) updates live through `job.changed`. A scheduled or manual run can be stopped between accounts (`POST /api/jobs/{id}/cancel`); the accounts not reached are recorded as cancelled and no retention runs. A job left running when the agent stopped is marked failed with an unknown outcome on the next start: check the result before running it again. A server transfer run (`transfer.run`, started by `run` or `retry` on `PATCH /api/transfers/sessions/{id}`) is a job of the API: `202` answers the session with its job, which the session keeps as `job`. Its meter is the session's own: the account that moved last (its steps, bytes, speed and time left) and the accounts moved of all in the run; it ends as the run ends (done, stopped, or failed with the run's reason) with `moved`, `failed` and `accounts` as its result. Stopping it (`POST /api/jobs/{id}/cancel`, `xwhmapi job stop <id>`) is the run's stop after the current account. A run the API restart left running is marked failed with an unknown outcome when the API starts, with the reason its session gives.

Every long job carries the same meter in its `detail.meter`, written at most once a second; a measure not taken yet (bytes, speed, time left, a count) is left out of it, never sent as `null`. Jobs of the host job runner (package installs and removals, PHP versions and extensions, database engine changes, containers, Composer, the web stack, repairs, antivirus scans, system updates, swap, home moves, in-place verify, rollback and cleanup) show their steps, done of total steps, and the package manager's own percent during a package transaction; every one can be stopped before its next step. Website snapshots, restores and extracts (`backup.website`, `restore.website`, `restore.website-extract`), a snapshot of one database, its restore and an import into it (`backup.database`, `restore.database`, `restore.database-import`), a manual AutoSSL run (`ssl.autossl.run`, domains checked of total), one certificate request (`ssl.issue`: names, the certificate authority's order with its HTTP-01 validation, install, web server reload), the restore of an imported cPanel archive (`restore.cpanel-import`: archive check, unpack with bytes, files, comparison, databases done of total, certificates, DKIM), the steps around it (`restore.cpanel-import.fetch`: packing on the source, the copy, a home streamed apart, digest; `restore.cpanel-import.inspect`: digest and the read of the archive; `restore.cpanel-import.sync`: the fetch of what changed and its restore in one job), mailbox maintenance (mailboxes done of total) and the server benchmark run as jobs of the agent too, and a run left behind by a stopped agent is marked failed with an unknown outcome. The install, update and removal of an application in a site (`application.install`, `application.update`, `application.remove`) and every change of a WordPress (`application.wordpress`) answer `202` once what they need is checked; a second change of the same place while one runs answers `409`. They download, unpack, keep a recovery copy, change and then open the page that shows the application works; a failed update puts the copy back. When the job ends, the API takes back the database of a failed installation and moves that of a removed application to the trash; a job that ended while the API was away is settled at the next look at the page. A certificate request is one order at the certificate authority and an archive restore is one account restored whole (the import removes the account when it fails), so neither can be stopped, nor can the fetch, inspection or sync of an archive; a request the host refuses (a name it does not serve, a changed archive) answers at once and starts no job. An account owner reads its own jobs at `/api/account/jobs` and `/api/account/jobs/{id}` (`xuapi jobs list`, `xuapi jobs get_item`). A File Manager compress or extract (`files.compress`, `files.extract`) answers its checks at once (names, paths, the destination, a zip's directory, the scan of the sources against the size and quota limits), then runs as an account job: archive entries done of their total, bytes done (of the sources' size for a compress, of the declared size for a zip, of the archive read for a tar or a single compressed file) and the entry worked on. It can be stopped between whole entries; a stopped run publishes nothing (no archive under its name, no extracted item). `xuapi accounts files` and `xwhmapi accounts files` follow the job.

Each scheduled run writes one archive per account and a control-state snapshot (`xpanel-control-<timestamp>.tar.gz` or `.tar.zst`) holding a copy of the control database, under `/var/lib/xpanel/backups`. An account archive takes its name only after tar, the compressor and the writer all ended without an error and the file was flushed to the disk; then it is uploaded. It is not read back at that point: a restore, or a look into the archive, is what reads it.

An account of any size can be backed up, restored and transferred: one archive may be 1 TiB, a step may run 12 hours, and the writer stops before the free space of its disk falls under a tenth of the disk, and never under 1 GiB (the archive is then removed and the backup names the reason). The account reads its home and root writes the archive straight into `/var/lib/xpanel/backups`, so an account at its disk quota is backed up too. A folder or file the account had closed even to itself (such as a `public_ftp` of mode 0) is opened to its owner first, and to nobody else. A restore reads the archive where it lies. An account transferred from another server is staged on the disk under `/var/lib/xpanel-account-restores`; the agent empties that folder when it starts. The restore review compares every file; the page lists the first 10,000 of them and its counts cover all.

### Backup types and retention

**Run backup now** runs the saved schedule at once (its type, contents, retention and destinations) without moving its next due time. The schedule's **backup type** decides what each run writes per account, under `/var/lib/xpanel/backups/<username>/`:

- **Compressed:** a whole archive every run, `xpanel-backup-<user>-<stamp>.tar.gz` (or `.tar.zst`).
- **Uncompressed:** a whole archive every run as a plain tar, `xpanel-backup-<user>-<stamp>.tar`: larger on disk and at destinations, but made and restored without compression work. The compression setting does not apply.

A schedule that an earlier release saved as *incremental* writes compressed whole archives. Differential archives made before stay readable, restore on their full, and expire by the same retention, each full after its last differential.

Every archive is built as the account with GNU tar under `nice -n 19 ionice -c3`. Database dumps and zones are written whole into every archive. Rootless Podman storage the image rebuilds (`~/.local/share/containers/storage/` `overlay*`, `libpod`, `db.sql`, `cache`, `tmp`) is left out, because Podman makes its overlay work folders unreadable even to the account; named volumes (`storage/volumes`) are kept. An account with containers is read and restored in its own user namespace (`podman unshare`), because a database container writes its files as one of the account's sub-ids; those files take the same owners back. The files are copied while the container runs. A database that is written to at that moment starts from the copy, but a row in it can be damaged without a message, so the account also saves a dump of it under `~/containers`, or stops the container before the backup. A home restore, or a restore of files under `~/containers`, stops the containers that run and starts them again when it ends. A backup does not stop them: the files of a running database are copied as they change, so an app that must be whole at one moment also needs a dump of its own database. A differential of an earlier release restores together with its full only: browse, file, mail, database and home restores read the files it holds from it, and the files its directory records name as unchanged from the full; files deleted before the differential was made are not restored. A differential whose full is damaged or gone is refused, and the list, the browse and the restore say which of the two it is.

A file the account writes while tar reads it is in the archive as tar read it. The run names such files (`changedFiles`, at most 100), because a database file or a large log among them may not be usable on its own. A restore of chosen files or mail gives every name of a hard-linked file its content, also when the archive keeps the content under a name that was not chosen. A whole home is restored only when the plan's disk limit and the disk have room for it; otherwise nothing changes. A site may go on writing meanwhile: a recovery archive of the home is made first, and what is written to a restored file after that is replaced by the archive's copy.

**Retention** keeps, per account, the newest archive, the newest *daily copies*, the newest archive of each of the last *weekly* ISO weeks and *monthly* months, and the full of every kept differential (`chain_base`). An archive that cannot be restored, a damaged full or a differential whose full is damaged or missing, takes the place of no good one: it is deleted once *daily copies* newer archives can be restored. It runs after each scheduled account backup:

- Without **strict retention**, only after the account's archive was made and sent to every destination of the run; a failed run never removes older archives, except when the disk has no room for a new one: the run then removes what these rules no longer keep of its accounts, once, and tries that account again.
- With **strict retention**, after every run, also when an archive or upload failed.

Each run then applies each destination's retention plan to the archives listed there, with the destination's *retention days* as a floor (archives newer than it are kept), under the same rule: a destination that missed an archive of the run is skipped unless retention is strict. The run record lists each destination's outcome, and **Run history** shows it as *Remote cleanup*: removed archives, nothing due, held after a failed upload, or failed. *Prune expired archives* on a destination shows the same plan and deletes exactly the reviewed one.

### Archives of a removed account

When an account is deleted for good, its archives move from `/var/lib/xpanel/backups/<username>/` to `/var/lib/xpanel/backups/_removed/<username>-<stamp>/`, so a new account of the same name neither sees nor restores them. Retention does not touch them. Root lists them in xWHM → Restore accounts, or with `xwhmapi backups workspace_removed_list`. To use them, create the account and give them to it, there or with `xwhmapi backups workspace_removed_give_back folder=<folder>`. Archives at a remote destination stay under the username; only administrators reach them.

### Remote destinations

A scheduled run sends each account to every enabled destination of the schedule. The local archive stays either way; a failed upload marks the run `partial`. A destination receives one of two forms:

| Form | Destinations | At the destination |
|---|---|---|
| Encrypted repository | S3 (`s3`, `backblaze`), Azure Blob Storage (`azure`), Google Cloud Storage (`google`), a REST server of restic (`rest`), SFTP and rsync (both over SFTP), a separate local disk | `<folder>/xpanel-repository`, a [restic](https://restic.net) repository. A run stores the uncompressed archive as one snapshot; only blocks the repository does not hold yet are sent |
| Encrypted archive | FTP over TLS | `<folder>/<username>/<archive>.age`, the whole archive encrypted with [age](https://age-encryption.org) |

Both open with one key, the server's [recovery key](#recovery-key), and never without it. The account's tar is made as the account; restic, which holds the key, runs as root and reads that stream alone, never a home.

- **restic:** one pinned version, fetched from its release on GitHub on first use, compared with a built-in SHA-256 and kept under `/opt/xpanel/bin`. It uses one processor, bounded memory, and low CPU and disk priority.
- **Room and time:** every run reads the whole home and sends what is new. Retention removes the snapshots of its plan and then the blocks nothing else uses.
- **Requirements:** the storage must let this server delete, or the trial and the retention fail; an append-only REST server is refused at the test. SFTP needs the right to rename and remove files. FTP uses TLS up to 1.2, because some servers lose the end of a large upload with TLS 1.3. Give an S3 bucket a lifecycle rule that aborts incomplete multipart uploads.
- **Credentials:** profiles live in `/etc/xpanel/backup-credentials.json` (mode `0600`, refused otherwise). An SFTP profile is an ed25519 key pair generated into `/etc/xpanel/backup-keys` (`0700`); install its public key on the remote account. An S3 profile holds an access key pair and serves `s3` and `backblaze` destinations; an Azure profile holds an account key, a Google profile the JSON key of a service account, a REST profile a user and a password. They are saved from *Backup destinations* → *Credential profiles*; the panel shows `secretSet`, never the secret. A profile no destination uses can be deleted from *Credential profiles*; an SSH profile's key pair is deleted with it, and a profile a destination still names is refused. curl reads the signed headers from standard input, so no key or signature appears in a process list.
- **Verification:** *Test* needs a saved recovery sheet. It makes or opens the repository (for FTP, a file), stores random data, restores it, compares it and removes it: a destination is active only after a restore passed. The first SFTP test pins the host keys the server offers into `/var/lib/xpanel/backup-known-hosts/<target digest>` and shows their SHA-256 fingerprints: compare them with the remote host before activating. Later connections use `StrictHostKeyChecking=yes` against that file only. A local destination must lie on another disk than the local archive store, which the first backup makes: a test before that answers *No backup yet* and is repeated after it.
- **Binding:** a passed test records a proof bound to the destination's target digest (endpoint, bucket, region, folder, user, credential) and the credential revision. The proof names the recovery key too. Editing any of these, or rotating the credential, makes the destination unverified; it is skipped until tested again. Only tested and activated destinations can be added to the schedule.

| Command | Does |
|---|---|
| `xwhmapi backup-credential add <name> label=<text>` | Makes the key pair of an SFTP destination and prints the public key; with a `kind` and its secret it saves another sign-in |
| `xwhmapi backup-destination add <name> kind=sftp endpoint=<host>[:port] username=<user> credentialRef=<name>` | Adds a destination |
| `xwhmapi backup-destination test <name>`, then `activate <name>` | Writes there, restores it and compares it; lets backups go there |
| `xwhmapi backup-destination list`, `archives <name>`, `fetch <name> archive=<file>` | Shows the destinations and what one holds; brings one archive back |
| `xwhmapi backup-destination deactivate <name>`, `delete <name>` | Sends nothing more there; forgets the destination. What it holds stays there |

A destination that was active before the server had a recovery key goes on receiving plain archives, so that an update never stops off-site backups. The page marks it *Not encrypted yet*; save the sheet and test it again to change it. The archives already there stay in its retention until they expire.

#### Recovery key

xWHM → Backups → **Recovery** makes one key for the server, in `/etc/xpanel/backup-recovery.key` (root, `0600`). The **recovery sheet** shows it to root in person only: the key, its fingerprint and a check code. Save the sheet away from the server, then type its check code to confirm. **Without this key nobody can open the backups**, and a lost key cannot be replaced: a server whose key file is gone refuses to make a second one. The key never appears in a log, in the audit or in a process list, which name it by its fingerprint.

| Command | Does |
|---|---|
| `xwhmapi backup-key show` | Whether there is a key and its sheet is saved, never the key |
| `xwhmapi backup-key sheet` | Prints the sheet, and makes the key the first time |
| `xwhmapi backup-key confirm <check code>` | Confirms the saved sheet |
| `xwhmapi backup-key import recoveryKey=@-` | Puts the key of a saved sheet on a server that has none, read from standard input |

The stock tools open both forms without xPanel: `restic -r <repository> --password-file <file with the key> snapshots`, and `age -d -i <file with the key> <archive>.age` (age 1.3 or later).

An archive that an administrator downloads for a server with a saved key is encrypted too. `xwhmapi backup open <path>` puts an archive file that lies on a server, encrypted or not, among the archives of its account.

#### Fetching an archive back

*Destinations > Archives and retention* lists what a tested and active destination holds; **Fetch to this server** brings one archive back, as does `xwhmapi backups workspace_destinations_recover id=<destination id> archive=<folder>/<file>`. It runs as a `backup.fetch` job that can be stopped and waits for a running backup.

- The account must exist here. On a new server, fetch the `_control` snapshot first and restore the panel settings, which bring the accounts back. When accounts come back this way the backup schedule is turned off, because an archive of an empty home would push the good ones out of its keep counts: turn it on after the files are restored.
- A differential of an earlier release brings its full with it, unless a whole one is here. A full that is damaged here is replaced; any other archive that is already here is kept.
- The archive must leave a tenth of the backup disk free, and at least 1 GiB. Each file arrives under a temporary private name and takes its own only when its size and checksum are right, so an archive in the list is whole.
- restic and age prove each block they read. A plain archive of an earlier release was sent with its sha256 beside it (`<file>.sha256`), which retention removes together with it. It proves that the archive is the one that was sent, not who wrote it: anyone who can write at the destination can replace both. An archive without one, as earlier releases sent them, is fetched and reported as not proven.
- The next scheduled run applies the local keep counts to a fetched archive like to any other, so restore an old one before that.

### Control-plane recovery set

The control plane is recovered as one consistent set:

- `/var/lib/xpanel/control.db` with its `-wal` and `-shm` files: identity, sessions, MFA, tokens, jobs and audit;
- `/var/lib/xpanel/state`: desired state, with the configuration generations in `generations/`;
- `/etc/xpanel`: environments, protected credentials (`agent.token`, `server.secret`, `ingress.secret`), release trust, management TLS configuration and the certificates of the sites (`ssl/`). A site whose certificate files are gone or damaged answers HTTPS with the server's own certificate, and browsers warn; the next AutoSSL run orders a new one, and one that you uploaded is uploaded again;
- `/var/lib/xpanel/backup-known-hosts`: the host keys of SFTP destinations; without them each one is tested again before a backup goes there;
- `/var/lib/xpanel-lifecycle`: installation receipt, lifecycle journal and upgrade snapshots.

When you put `state` back by hand, set `enabled` to `false` in `state/server/backups/schedule.json` before you start `xpanel-agent`, and turn the schedule on in the panel after the files of the accounts are restored.

Never copy a live `control.db` alone. Stop `xpanel-api` and `xpanel-agent`, or use the panel snapshot. `server.secret` seals stored authentication material: a database restored without its matching secret cannot unseal it. Keep the set off the host and protected; it holds credentials.

### Panel snapshot

xWHM → Panel data makes one, and so does every scheduled run that includes the panel. It is one private archive in `/var/lib/xpanel/backups/_control` (`0700`) that holds:

- the state files, read while no change is being written;
- `control.db`, a whole copy (`VACUUM INTO`, then `PRAGMA quick_check`) taken right after them;
- `snapshot.json`: the release that made it, and when;
- `server.tar.age`, once the recovery sheet is saved: `/etc/xpanel` and the pinned host keys, encrypted to the recovery key.

It leaves out the configuration generations, which belong to this server, the archives that imports and transfers read (the folders under `state/server/transfers/`; their records are in) and, without a saved recovery sheet, `/etc/xpanel`: keep a copy of that folder yourself. An archive gets its name only when it is whole; a failed or interrupted one is never listed. The schedule's keep counts hold for the snapshots on this server too.

A restore puts the state files back as one journalled change: all of them, or none after an error, and it names a file it cannot read. The archives of imports on the server stay where they are. It refuses a snapshot of a newer release, or one that would touch an account in the Trash. The database copy is for the recovery of a lost server, which `xwhmapi server restore` does. By hand: stop `xpanel-api` and `xpanel-agent`, put `/etc/xpanel` back first, then extract `control.db` to `/var/lib/xpanel/control.db` (owner `xpanel`, `0600`) without its old `-wal` and `-shm` files.

### Bring a lost server back

You need the recovery sheet and a destination that held the lost server's scheduled backups with the panel's data. Work as root on a new, empty server with the same release or a newer one, under xWHM → Backups → **Recovery** or with `xwhmapi`:

1. `xwhmapi backup-key import recoveryKey=@-` and paste the key.
2. Add the destination with its credential, then test and activate it.
3. `xwhmapi server restore-check <destination>`: reads the newest panel snapshot and lists the accounts, their archives, the PHP versions to install, the address that changes, the room it needs and whatever stops the restore. It names the accounts whose archive is stored without encryption at a destination elsewhere, since nothing proves that such an archive was not changed there. It changes nothing here and gives the digest of its plan.
4. `xwhmapi server restore <digest>`: keeps a snapshot of this server's panel, then brings back the settings, the sign-ins and `/etc/xpanel`, then the files, databases, zones and mail of each account, and compares each one with its archive. A run that stopped goes on when it is started again.
5. `xwhmapi server restore-report`: every account as whole, incomplete (with what is missing), settings only, or failed, and the counts of domains, databases, users and zones here against the lost server.

The settings are taken from the encrypted part of the snapshot alone, which holds the digest of every file it was made with: a snapshot that was changed at the destination is refused. An account gets its encrypted archives before plain ones, and never an archive made before it was created, as those belong to an earlier account of the same name.

The restore refuses a server that has accounts. The way back is the panel snapshot taken in step 4. The server keeps its own management certificate. The backup schedule stays off, because an archive of an incomplete home would push the good ones out of its keep counts: turn it on when the report is good. DNS records held outside this server still name the old address.

#### Without a recovery sheet

You need the off-host copy of `/etc/xpanel` and the archives at a backup destination. Work as root on the new server, in the panel or with `xwhmapi`, in this order:

1. Install the release the lost server ran, on the same operating system.
2. Stop `xpanel-api` and `xpanel-agent`, copy `/etc/xpanel` back over the new one with its owners and modes (with SELinux, then `restorecon -RF /etc/xpanel`), and start both. Do not delete the new one first: it holds the certificate of the server itself, `ssl/default`. Files of the lost server under `accounts` that the configuration no longer has are removed by the next change. The agent gives nginx the restored `ingress.secret` when it starts; the panel refuses sign-ins that arrive with another one.
3. Run `xpanel-ctl tls apply` with the panel's name and the address of this server ([First start](INSTALL.md#6-first-start)). It opens ports `2083`, `2087` and `2096`. A certificate of the lost server that is still valid is used again. Until then the panel is reached with `xwhmapi` on the server.
4. Add the destination that holds the archives, test and activate it, fetch the newest `_control` snapshot and restore the panel settings. The accounts come back without files, the backup schedule is off, and the scheduled tasks of each account wait until its home is restored or one of them is saved again. Go on only when the answer says `reconcile: applied`; otherwise repair what `message` names and run `xwhmapi server reconcile_create` first.
5. Stop both services again, put `control.db` back as above, and start them. The sign-ins, second factors and tokens of the lost server work from here.
6. For each account fetch its newest archive, then restore its files, its databases and zones, and its mail. A suspended account is unsuspended for the restore and suspended again after it. An account whose archive holds no file that the new home lacks answers that there is nothing to restore: go on with it.
7. When this server has another address than the lost one, add it under **IP addresses** and move the accounts to it with the IP migration (`xwhmapi ips migrate 'mappings:=[{"from":"<lost address>","to":"<new address>"}]'`), which changes their DNS records and sender policies too. Do this after the zones are restored: an archive of an earlier release brings the lost address back. For a zone that is restored later from such an archive run the same migration again: it moves the records alone. When no zone names the lost addresses any more, delete them under **IP addresses**.
8. Run AutoSSL, test each destination, and turn the backup schedule on.

### Standby server

A linked xPanel server can keep a closed copy of another one, its primary, and serve the accounts after a switch: xWHM → Transfers → **Standby server**, or `xwhmapi standby …`. Link the two servers, allow the migration to the standby on the primary, and put both in one DNS cluster with a third name server, or at least with each other.

| Command | Does |
|---|---|
| `standby follow <server> enabled:=true everyHours:=6 accounts:=null` | Follows every account, or the ones in a list, every 1 to 168 hours |
| `standby show`, `standby sync` | Shows how fresh each copy is and what of it did not answer as on the primary; updates them now |
| `standby switch-check`, `standby switch <digest>` | Shows what a switch would do and could lose; does it |
| `standby return-check`, `standby return <digest>` | The same for going back to the primary |
| `standby stop` | Ends it: copies that never served are removed, accounts served here stay |

- **Copies:** the first is whole, later ones hold what changed. When the set-up of an account changes (a domain, a mailbox, a database), the account is copied whole again. A copy stays closed: its sites do not answer, its tasks are off, nobody signs in to it, and mail that reaches this server for it goes to the primary. The second sign-in step of its owner stays on the primary: after a switch the password alone opens the account here, and the check names these accounts. Its Redis and Memcached run in the copy too. What no copy carries, such as Node.js and Python applications, Git repositories and the team of the account, is named by the check for each account: set it up here before you need it.
- **Switch, primary alive:** each account is closed on the primary, its last changes are copied, it opens here, and its zones move with this server's address. Nothing is lost.
- **Switch, primary lost:** the accounts open as they were at the last copy. What the primary took since then is lost; the check shows how much time that is. If only this server cannot reach the primary while visitors can, both serve for a while: turn the primary off if you can. When it answers again, this server has it close the accounts within a minute.
- **DNS:** the members of the cluster take the zones from this server. A domain whose name servers are elsewhere is listed by the check and must be changed at its provider. A zone signed with DNSSEC is not moved by the cluster: change its DS record at the registrar. Visitors follow within the TTL of the old records, which the check shows.
- **Return:** the primary serves the accounts as they were at the switch. Changes made on the standby in between do not go with them; they stay in the closed copy, which is not overwritten until its account is removed here. To take them along, move the accounts with **Server migration** instead.
- One server follows one primary, and one transfer runs at a time.

## TLS

### Management certificate

The installer issues one Let's Encrypt certificate for the management name, and for `whm.` and `mail.` before it when they point to this server, through HTTP-01 on port `80`, and writes the nginx ingress for ports `2083`, `2087` and `2096` serving static `apps/ui/dist/` behind `auth_request /_xpanel_gate`.

| Path | Contents |
|---|---|
| `/etc/xpanel/management-tls.json` | Host name, addresses and the accepted terms of the certificate authority |
| `/etc/xpanel/acme/panel` | ACME account, and `certificate.pem`: the panel's key and the certificate it was last given (`0600`, root only) |
| `/var/lib/xpanel-management-tls` | Lifecycle state, challenge webroot and logs |
| `/etc/nginx/conf.d/xpanel-management.conf` | The managed ingress |

```sh
xpanel-ctl tls verify
xpanel-ctl tls renew
xpanel-ctl tls access reset
```

`xpanel-management-tls.timer` triggers `xpanel-ctl tls renew` twice a day; `tls apply` starts it, and so does every restart and update. `status` shows the saved settings, the certificate and whether nginx listens on the panel's ports (`listeners`; `ok` is false when a port is missing). `verify` observes the ingress without changes. `reset-access` returns the default ports and host names after a panel-access change locked you out; it restarts the panel and rolls back on failure. `active-command.json` and `active-transition.json` in the state directory mark an unresolved transition: inspect them, do not delete them. The [ingress guide](../deploy/nginx/README.md) has the full contract.

A lost or damaged file of a certificate stops neither nginx nor the mail services: the agent looks at the files each
minute and before every apply. The panel's pair is written again from `/etc/xpanel/acme/panel/certificate.pem`.
Where that copy is damaged too, the panel answers with the server's self-signed certificate, which browsers refuse, and
the renewal starts at once and orders a new certificate.
**Server health** names the panel and every site in that state.

A server without a domain has its panel on its public IPv4 address: `--management-hostname=203.0.113.10`, one of the
`--management-address` values. Let's Encrypt gives an address a short-lived certificate (profile `shortlived`, about six
days), which the same timer renews in the last half of its life; every other certificate is renewed in the last third.
Port `80` must stay open for it. *Service certificates* in xWHM, or `xwhmapi ssl panel name=panel.example.com
acceptTerms:=true`, moves the panel to a name later. The panel leaves its old name or address only when the new
certificate is in place: a refused order changes nothing. Mail gets no certificate from an address.

### The ACME client

One client of xPanel's own, the crate `xpanel-acme`, orders every certificate: those of the sites (the agent) and the one of
the panel (`xpanel-ctl tls`). No service runs for it. The accounts at the certificate authority are in `/etc/xpanel/acme/`
(`sites/` and `panel/`, `0700`). A server that came from release 0.1.284 or earlier keeps its account at Let's Encrypt: the
first order passes it to a new key, and the folder certbot used (`/etc/xpanel/certbot/accounts`,
`/etc/xpanel/management-acme/accounts`) becomes `accounts-taken-over`. The certificates in place serve until their renewal,
and the package `certbot` stays installed; xPanel no longer uses it. [Why, and how a rollback behaves](decisions/2026-12-31-acme-engine.md).

`XPANEL_ACME_DIRECTORY` in the environment of `xpanel-agent.service` and of `xpanel-ctl tls` names another ACME directory,
for a trial with the staging environment of Let's Encrypt.

### Site and service certificates

Certificates for hosted sites and Web Disk are separate from the management certificate; mail can use either. They are managed through the xWHM **Domains, DNS & SSL** tools and the AutoSSL policy.

| Path | Contents |
|---|---|
| `/etc/xpanel/ssl/<certificate id>/fullchain.pem`, `privkey.pem` | An installed certificate (AutoSSL or manual). Folder `0700`, files `0600`, root only |
| `/etc/xpanel/ssl/accounts/<account id>/store.json` | An account's SSL storage: private keys, signing requests and certificates (`0600`) |
| `/etc/xpanel/ssl/host/store.json` | The server's SSL storage in xWHM (`0600`) |
| `/var/lib/xpanel/state/accounts/<username>/certificates/<id>.json`, `/var/lib/xpanel/state/server/certificates/<id>.json` | The certificate record the web and mail configuration read (an account's, or one no account owns) |

- **SSL storage.** The agent generates RSA 2048/4096 and ECDSA P-256/P-384 keys, signing requests and self-signed certificates with `/usr/bin/openssl`, and imports pasted keys and certificates. Key material reaches openssl on stdin only. Lists never carry PEM text; viewing one item returns its PEM to its own account, its reseller and root.
- **Manual install.** A pasted certificate chain and key, or a stored certificate with its stored key and an optional CA bundle, is checked before anything is written: strict PEM, the site certificate first and each issuer after it (signatures verified), valid now, DNS names only, the key matching the certificate (RSA from 2048 bits, EC P-256 or P-384), and every name belonging to the account. The pair is written under a new certificate id, recorded as an upload bound to the domain, and applied to the web server in the same request; a failed apply is reported as an error.
- **AutoSSL** checks every domain each 12 hours and requests the certificates that are missing or near their end, one after another. One order may take 5 minutes. The web server gets the new certificates every 25 orders, after two minutes when the orders are slow, and at the end of the run. The run stops where every further request would fail too: when the certificate authority takes no more requests from the server, or when the server's own DNS resolver does not answer. It goes on at the time the authority names, an hour later at least. A limit of one name, and a domain whose name servers are silent, leave the rest of the run as it is. The result of the run (`counts`), the page and the renewal log tell how many certificates were issued, how many were refused and the next step for each. A name that points to another server, such as a proxy (CDN) in front of this one, gets its certificate too when its requests arrive here: the agent puts a random word into the challenge folder and asks for it once over the name, at a public address only, for 5 seconds at most and without following a redirect to another name. Without the same word back the domain is left out, with that reason. The certificate leaves out a `www` name that leads to another server; the page and the log name it. A domain with mailboxes gets `mail.<domain>` in its certificate too, where that name points to this server; when the authority refuses the order because of that name, the domain gets its certificate without it. A certificate that is still good and lacks the name is ordered again at the end of the run, after every domain that needs one; an uploaded certificate, and one with names of other sites, stays as it is.
- **Wildcard certificates.** A request for `*.example.com` (the switch *Cover every subdomain*, `xuapi ssl request '*.example.com'`, or `xwhmapi ssl request <account> domain='*.example.com'`) orders one certificate for `example.com` and `*.example.com`. The certificate authority checks it with a TXT record, `_acme-challenge.example.com`. The server writes that record into the zone when it hosts it, or into the zone at a connected Cloudflare account, asks every name server of the domain until each one answers with it, 2 minutes at most, and removes it after the order, also after a refused one. A record that an interrupted order left behind is removed within the hour. A domain whose DNS is anywhere else is refused, and the refusal names its name servers. AutoSSL orders a wildcard by itself for a domain with the wildcard site option, and renews a wildcard as one. When the DNS moved away meanwhile, the wildcard certificate stays until ten days before its end; then the domain gets a certificate for its own names, and the log says what was left out.
- **Removal** unbinds the certificate from its domains, deletes the record and applies the change. The files stay on disk and nothing is revoked at the issuer.
- **DKIM.** Every reconcile gives each hosted domain and mailbox domain a 2048-bit RSA key, `/etc/opendkim/keys/<domain>/<selector>.private` (`0600`, owner `opendkim`), generated with `/usr/bin/openssl`; a domain keeps its selector (`xpYYYYMM` when first signed). `/etc/opendkim/signing.json` holds only the public keys and a SHA-256 of each private key (so an unchanged key is not re-read with openssl), and `KeyTable`, `SigningTable`, `TrustedHosts` and the managed block of `/etc/opendkim.conf` name them. Postfix passes SMTP and local submissions, webmail and the mail of sites included, to the OpenDKIM milter, which signs them, also on a server without a mailbox. The zone of each domain publishes the key, and email authentication repair publishes a key only when the private key on disk still matches it. A host without `/usr/sbin/opendkim` gets no keys.
- **Mail.** A mail program gets the certificate of the name it connects to. For each domain with mailboxes these are `<domain>`, `mail.`, `smtp.`, `imap.` and `pop.<domain>`, each with the certificate of the same account (or the management one) that covers it and lasts longest: one `local_name` block of Dovecot each, and one line each in `/etc/postfix/xpanel/tls_names` (`0600`, root only), which Postfix reads through `tls_server_sni_maps`. Every other name gets the certificate that covers the server hostname and lasts longest, out of the management certificate, the AutoSSL ones and the uploaded ones. Self-signed and expired ones do not count, and the management certificate counts only when `openssl verify` finds it trusted by this server. Dovecot gets `ssl = required`, and the Postfix fragments get the smtpd certificate with client submission on public `587` (STARTTLS) and `465` (implicit TLS). When only names of customers have a certificate, the ports are open too, and the server hostname shows the management certificate, or the server's self-signed one where there is none. Both services read the management pair where it lies, in `/etc/xpanel/management-certificates/<generation>/` (`0700`, root only); its key has no second copy. The agent looks for a new management certificate each minute, so an order or a renewal by `xpanel-ctl tls` reaches both services without a person, and an AutoSSL renewal reloads them with the web server.
- **Mail programs find their servers.** A program that is given an address and a password only asks the domain for the rest. nginx answers Thunderbird at `/.well-known/autoconfig/mail/config-v1.1.xml` of the site and at `autoconfig.<domain>`, and Outlook at `/autodiscover/autodiscover.xml` of the site and, with a certificate for it, at `autodiscover.<domain>`. It does so for a domain with mailboxes whose email routing is local and whose mail server has a name that a trusted certificate covers, `mail.<domain>` or the server hostname; any other domain answers as its site does. Zones on this server publish the two names by themselves. A domain with DNS elsewhere needs no record: the site answers. A site that holds `.well-known/autoconfig` or `autodiscover` itself keeps its own files, from the next applied change on.
- **Server hostname without a certificate.** While no name of a customer has a certificate either, mail programs outside can read mail and not send: submission stays on loopback `587` for webmail, and `993` shows the system's self-signed certificate. Once one has, they work with that name and refuse the server hostname. *Connect devices* in xMail and *Devices* in *Email accounts* tell the customer whether sending works now, from the ports Postfix listens on, and name the `mail.<domain>` that still needs a certificate. *Service certificates* in xWHM and the report of a move say which of the two it is, and the checks of a conversion (`submission`) say why the ports are closed, each with the step that ends it: `xpanel-ctl tls apply` for the panel's own name (`--management-hostname` of the installer), which has to be the server hostname: where it is another, make it the server hostname on *Set up this server*. The command refuses the server hostname as the panel's name when the panel was installed with another one, since the server's default page answers for it. Installing a stored server certificate for `mail` does it too. The panel listener keeps the management certificate, and FTP serves the host's self-signed default certificate.

### Mail configuration backups

`/api/server/mailx-config/backups` keeps up to 20 copies of the saved mail policy in `server/mailx/backups/` (`0600`, since a relay section carries its password); a download never includes the password. Restore (a stored id, or an uploaded copy that keeps the saved password of the same relay user) and reset (`advanced` drops the raw Postfix settings, `full` rewrites every saved section with its defaults) check the composite revision, save a safety backup first and apply the result like any mail policy change.

## Host security

These tools change how the server can be reached. Test them on a lab guest with console access before Stage.

- **Firewall.** Rules, prefix lists, imports and staged drafts are saved in `/var/lib/xpanel/state/server/firewall.json` and rendered into one `table inet xpanel` generation, checked with `nft -c -f` and loaded with `nft -f`. A stop or restart of `nftables.service` takes away this table alone, so the tables of other programs (ufw, Docker, an administrator's own) stay. SSH, `80`, `443`, `2083`, `2087`, `2096` and the panel port are always accepted before any operator rule, so a rule cannot close them; ban sets still drop listed addresses first. Backend ports `12083`, `12087`, `12096` accept loopback sources only. On loopback, only root and the nginx user reach the port of the web server behind nginx, so the visitor address it logs and checks comes from nginx. Every change is applied at once and kept pending in `server/firewall/pending.json`; unless it is confirmed within 120 seconds the API restores the last confirmed rules and applies them again, also after an API restart. Port forwards enable IP forwarding through `/etc/sysctl.d/90-xpanel-forward.conf`. A save of a prefix list sends the whole list: the page opens a saved list with its entries, refuses a new list under a saved name, and asks before a save removes saved entries. The action of a list that has a rule is the rule's; delete the rule to choose another. An empty list renders no rule line, so its rule neither accepts nor drops anything.
- **Adaptive traffic protection.** Open Flood Protection in xWHM to review per-source network, transport and web limits. Check a proxy or a shared address before enabling enforcement. The host sees its immediate peer at the packet layer. Use a provider's upstream filtering for link saturation. The [traffic protection guide](decisions/traffic-protection.md) explains scope, delayed requests and temporary limits.
- For firewall and traffic protection changes, check pending.canConfirm in either view. Only the initiating browser login, the same authorized token or the same kernel-authenticated CLI principal can confirm a change. Another login cannot replace the trial, even for the same user. Do not copy a session or token to another browser. The agent checks the original principal again before applying a rollback. A failed rollback is retried after 15, 30 and 60 seconds. If verification still fails, the pending file remains for recovery on the next firewall request or API startup. Verify access, identity and the applied rules before proceeding. Resolve outstanding trials before upgrading because an older record lacks the authority required for unattended recovery.
- **Root SSH keys.** xWHM adds and removes keys in `/root/.ssh/authorized_keys`. Each change first copies the file to `authorized_keys.bak.<timestamp>`, writes the new file root-owned with mode `0600` and reads it back, restoring the old file on a mismatch. Only keys the panel added (`/var/lib/xpanel/state/security/root-managed-keys.json`) can be removed, and never the last key.
- **Root password.** The agent sends `root:<password>` to `/usr/sbin/chpasswd` on stdin and reports success only when the root hash in `/etc/shadow` changed.
- **Fail2ban.** The Software Center lists this optional package. The intrusion page shows **Fail2ban not installed** when `GET /api/server/security-tools/intrusion` reports `not_installed` for a missing client. A failed or unrecognized status read reports `unavailable`. Only a successful read can show zero jails. Direct unban in the address lookup requires an observed `sshd` jail. The panel manages SSH auto-ban independently.
- **SSH auto-ban.** When enabled, the agent reads the refused sign-ins that sshd itself, running as root, wrote to the journal in the policy window, every minute, counts each to the address of its connection and adds each address over the threshold to `xpanel_banned`/`xpanel_banned6` (SSH, the panel ports and the ports mail programs sign in at) with an nftables timeout of the ban length. **Count refused mail sign-ins too** adds the refusals that Dovecot and Postfix logged; it is off until an administrator turns it on, because an office behind one address can hold a phone with an old password. Each pass begins at the newest lines and reads for at most 5 seconds: on a server where more is logged inside the window, the refusals at its beginning do not count. The list holds at most 1000 bans: the addresses refused last come first, and in a full list an address that was refused after the oldest ban began takes the place of that ban. An unban on the intrusion page, on the Firewall page or with `xwhmapi firewall unban` is remembered: the refusals before it no longer count. Panel bans are listed in `server/security-tools/ssh-autoban-bans.json`; every firewall apply runs `nft add element` with each running ban's remaining time right after `nft -f`, so a rule change never lifts a ban. A boot loads `/etc/nftables.conf` with empty ban sets and the next pass restores them within a minute. Loopback, the trusted addresses of the Firewall page and the xWHM panel-access allowlist (`server/sec-panel-access.json`, `listeners.xwhm`) are never banned; an operator outside that allowlist who fails too often is locked out of SSH and the panel until the ban ends or is lifted from another address. Firewall accept rules do not exempt an address from auto-ban.
- **Firewall page.** *Overview* shows each gate a connection passes with what it refused, who reaches each service (everybody, chosen addresses, nobody), the test of one address, the addresses blocked now, and the refusals by time, address, country, port and website; **Arrange** puts its cards in your order. *Rules* holds the rules in their order (drag a row, or use the arrow keys; the new order is sent as one change), *Blocked addresses* those refused for a time with their reason, *Countries and lists* the refused countries, the trusted addresses, the address lists and the switch of the whole firewall, and *Flood limits* the limits. A connection is decided in this order: trusted address, blocked address, flood limit, country, door of the service, rule. **Test an address** (`xwhmapi firewall test 203.0.113.9`) says which of them decides and why.
- **Known attackers.** *Firewall → Known attackers* refuses addresses that others already know: the public lists of Spamhaus (DROP), blocklist.de and CINS, the running bans of linked servers, and the decisions of a CrowdSec on this server or beside it. Every source is off until you choose it. The first 24 hours with the firewall loaded it only counts what it would have refused; after that it can block. Another CrowdSec, or another key, counts for 24 hours again. Your own trusted addresses and the addresses admitted to xWHM are never refused, and SSH and the panel ports stay open to a listed address unless you close them too, which asks for the address you work from first. This server fetches each list from its maker, not more often than the maker allows, and a list that arrives broken or much shorter than before leaves the last one in place. The lists belong to their makers, whose terms the page links. A ban ends in its time even when the server it came from does not answer. The addresses are in `/etc/xpanel/firewall/`, one file for each source, read in right after the firewall itself, at a restart too; a damaged file costs its own source only and is fetched again.
- **Bans of linked servers.** With *Linked servers* on, this server asks each linked one every minute for the bans it made itself. What came from another server is not passed on. A ban ends here when it ends there, and an unban there reaches here with the next minute.
- **CrowdSec.** Run `cscli bouncers add xpanel` where CrowdSec runs and give the key to *Link CrowdSec*. The key is kept in a file only root reads. The panel asks CrowdSec for changes every minute and changes nothing in it.
- **Outgoing connections.** *Firewall → Outgoing connections* shows where the programs of the accounts connect to, beside the web, mail and name servers. Watch first: after 24 hours with the firewall loaded the page shows what blocking would have refused, and only then can it be turned on, for the server or for one account. An account that was off is watched for its own 24 hours, also when it follows the server. Name the destinations a website needs, such as a payment service on a port of its own, under *Always allowed*. A refused program gets an answer at once and does not wait. Mail ports belong to *Outbound SMTP restrictions*. Programs that run as another user than the account's, such as a container with users of its own, are not covered.
- **Domain ownership.** *Account isolation → Domain ownership* decides what happens when an account adds a domain, or a name of a proxy project, that is not provably its own: nothing, a line in the list, or a refusal that shows the TXT record to add (`_xpanel-proof.<domain>`). A name is proven when it is below a domain of the account, when it leads to this server already, or by that record. A name another account has or had within the last year, or one above or below it, is proven by the record alone, because its old address still leads here. The names are followed while the setting is on. A reseller who creates an account names its main domain, and the audit log keeps who did. The server administrator adds any name.
- **Country lists.** The networks of each country come from the registries' delegation files that ship with the release, so nothing is downloaded and no visitor address leaves the server. An address can be used in another country than the one it is registered in.
- **What was refused.** The agent writes one file an hour to `/var/lib/xpanel/protection` and keeps 30 days. A file holds counters and the most frequent refusals, not every packet. The files are readable by root alone and are not part of a backup.
- **Attack mode.** The button on both pages holds the strictest limits for 15 minutes to 24 hours and then puts the usual ones back by itself, also after a restart. **Check browsers** also answers each new visitor of a website with a short page that a browser solves in about a second; programs that run no script get `503` and `Retry-After: 30`. Ubuntu 22.04 builds nginx without the module this check needs, so the switch is off there. Choose the websites that payment services or mobile programs call as open, so the check leaves them out.
- **Firewall rule order.** `POST /api/firewall/rules/{id}/move` with `position` (0-based) and `expectedRevision` reorders a rule through the same pending-confirm window. Rules read back with the page's actions: `allow` (accept), `deny` (drop) and `reject`; export keeps the stored `accept`/`drop`/`reject`.
- **Disabled PHP functions.** The list in *Account isolation* is saved in `server/security-tools/php-functions.json` and rendered into the `disable_functions` line of every PHP pool and OpenLiteSpeed virtual host, less the account exceptions of the server settings. The save applies it before it answers, and the page counts the site files that carry exactly this list. An administrator can free `exec`, `shell_exec`, `system`, `passthru`, `proc_open`, `popen`, `putenv`, `symlink` and `link`, for the server here or for one account under *PHP*, *Function exceptions*; every one is off until then. `proc_open` brings `proc_close`, `proc_get_status`, `proc_nice` and `proc_terminate` with it. `putenv` alone is enough to run commands, because its values reach the program behind `mail()`. A list saved before `putenv`, `symlink` and `link` could be freed keeps them off; a `PUT /api/server/sec/php-functions` frees every function that its `disabled` leaves out. The other functions that defeat isolation (`pcntl_fork`, `dl` and others) stay disabled whatever the list says. A site that came from another server also keeps off the functions that server forbade it; an exception for its account frees those too.
- **Shell fork bomb protection.** Off until root turns it on. `server/security-tools/fork-bomb.json` then renders `/etc/security/limits.d/` entries for the accounts with a shell, and the browser terminal carries the same limits as unit properties. `nproc` counts every process of the account, its PHP workers included. The page reports `pam_missing` while SSH sessions do not load `pam_limits`, and how many account slices have a `TasksMax` of their own.
- **Cron jobs.** A job runs as its account in `xpanel-<uid>.slice`, inside the same unit isolation as the other account processes, and cannot open a TCP port. Its command is in `/etc/xpanel/accounts/<username>/cron/<job id>.command` (`0640`, readable by that account), never in the unit, so `%` and `$` reach the shell unchanged and no other account can read it. When the account saved an address (`server/cron/mailto/<account id>.json`), a finished run starts `xpanel-cron-notify@<username>:<job id>.service`, which mails up to 200 lines of that run from the journal through the local `sendmail`, submitted as the account so its sending limits apply: after failures only, or after every run that printed something. The page offers the address only on a server with `sendmail`.
- **Web Disk TLS.** The protocols and ciphers of ports 2078 and 2080 are saved in `server/security-tools/webdisk-tls.json` and rendered into every Web Disk and calendar listener. A save runs `nginx -t` and reload before it answers, and a refused cipher list leaves the previous policy in place. The panel ports keep their own policy in Web Services Configuration.
- **Web Disk and calendar sign-in.** nginx asks the panel API for each request (`auth_request`). A login works only on its own account's host names: on Web Disk the account itself (its panel password, while two-factor sign-in is off) or a user with Web Disk on, sent to the Web Disk server of its folder; on calendars a mailbox. Every refusal answers 401 or 403, and failures count toward the sign-in lockout.
- **Panel settings.** Offline maintenance mode closes xPanel, xWHM and xMail, their API and their live channels for everyone but root, with the saved message; root signs in on xWHM to end it. Sites and mail keep running. Developer mode adds a `Server-Timing` header to every API answer. The allowed remote hosts are the only addresses outside this server a site may proxy to; an empty list keeps every proxy on loopback. A host name also needs saved DNS resolvers, and nginx asks those. Private and reserved addresses are refused even when listed, and so is a local port another account already proxies to. Live updates have no switch: every page uses them.
- **IP Blocker.** Each account's blocks are saved in `accounts/<username>/web/extras.json` (`ipBlocker`) and rendered as `deny` lines in every nginx site of the account; ranges and IPv4 prefixes become the exact covering CIDR blocks, a host name blocks the addresses it resolves to when added, and loopback is refused at save and again at render. The traffic monitor's block action adds one address or CIDR block to the same list.
- **Service passwords.** Mailbox, FTP and Web Disk passwords are stored as `{SHA512-CRYPT}` hashes, the one scheme every supported Dovecot and Pure-FTPd reads (EL 9 Dovecot has no `ARGON2ID`). Panel sign-ins stay Argon2id. Hashes saved as `{ARGON2ID}` before this still verify in the panel and on Dovecot builds with libsodium; a new password replaces them.
- **Directory Privacy.** The folder's `.htaccess` gets a `# BEGIN xPanel directory-privacy` block and the users go to `~/.htpasswds/<folder>/passwd` as SHA-512-crypt hashes. Both files are written by the confined account file helper, as the account and beneath its home, never by root. The block is an `<If>` section, which Apache reads after every other one, so no `Require` in the folder's own `.htaccess` or in one below it lets a visitor in without the password, and what those lines refuse stays refused. A block of an earlier release holds the four lines alone and gets the section with its next save. A hand-edited block, an unknown password file line, or an access rule that would still count more (one beside a block without the section or in an `<If>` section of the account, or a `Satisfy`) stops the save until reviewed. The `Require all granted` of an imported site that lies in another site's folder (`# BEGIN xPanel site-rules`) is a comment while its folder is protected, because Apache lets in whom any `Require` of one file lets in. Under Apache the protection covers everything below the folder, also another site of the account whose document root lies in it. OpenLiteSpeed takes only rewrite rules from an `.htaccess` and asks for no password: the page saves nothing there, and an import names the folders. The Web server page asks before it switches from Apache to OpenLiteSpeed, because protected folders open with it.

### Names of other accounts and of the server

An account may not take a name that equals another account's domain, or that stands above or below one, nor the `www`
name of one. The same holds for the names of the server: its hostname, the panel origins, the domain forwards and the
zones that belong to no account. One rule (`xpanel-core/src/domain_names.rs`) serves account creation, new domains and
subdomains, renames, wildcards, proxy projects, imports, transfers and restores. Below a name of its own, an account may
take any name nobody else holds.

- The administrator may add such a name; only a shared `www` name is refused to everyone. An import and a transfer name it
  in their review (`domain-overlap`).
- Names that already overlap keep loading and serving. **Server health** lists each one with its account and the holder of
  the other name, under *Separation between accounts*.

### What one account may hold of a shared limit

| Limit | Server | One account | Kept for the administrator |
|---|---|---|---|
| Browser terminals open at once | 8 | 2 | 2 |
| Live panel connections | 256 | 64 | 16 |
| Active file share links | none | 50 | none |

### Suspensions and team members

- A suspension that the administrator locked is lifted or changed by the administrator only. A reseller gets the refusal
  with that reason, and keeps every other suspension of its accounts.
- A team member's end date counts at every sign-in and at every request of a running session, on API tokens and on live
  channels. After it, the member is refused like a suspended one.
- A team member opens the pages of its roles, and every member opens the home page, the language and its own sign-in
  security. Backups are the Administrator role's. The home page shows a member only the counts its roles read, and never the
  owner's recent activity.
- The Web role reaches the databases of the account's sites too: a site copy reads and replaces them, and an application
  works with its own. Only the pages of the databases themselves need the Database role.

### Billing systems

xWHM → *Billing systems* holds the token, the switch, the allowed addresses and the package map of the billing connection,
and the billing system it is for. Its *Installation* tab gives the module of that system as a download, with the steps.
All modules use the same connection, client and texts, in English and Arabic. Each makes, suspends, unsuspends and ends
accounts, changes their package and password, tests the connection and signs the customer in to xPanel.

| System | Needs | Also | Tried so far |
|---|---|---|---|
| WHMCS | 8.13 or later, on a server of your own: WHMCS Cloud takes no modules of others | Usage of each account, *Sync Accounts*, handing over moved services | Against a stand-in for WHMCS and a real panel; not inside a licensed WHMCS |
| FOSSBilling | 0.8.6 or later, PHP 8.3 or later | Reading the state and address of an account (*Sync*) | On an installation of FOSSBilling 0.8.9 and a real panel: an order that makes an account, its suspension and return, a new password, *Sync* and the end of the order |
| Blesta | 6 or later, PHP 8.2 or later | A page of the service with sign-in and a new password | Against a stand-in written from the public documentation; **untried on a real installation, which needs a licence** |
| WiseCP | 5 or later | Plans of the server in the product | Against a stand-in written from the public documentation; **untried on a real installation, which needs a licence** |

Try each on a test installation, with a test order, before you give it customers.

**Install.**

1. Choose the billing system on the page and save, then download its module. From the command line, and in
   `GET /api/server/panel/whmcs/module?system=…`, `system` names it: `whmcs`, `fossbilling`, `blesta` or `wisecp`; without
   it, the one saved on the page is given.

   ```bash
   xwhmapi billing module system=fossbilling > xpanel-fossbilling-module.tar.gz
   ```

2. Copy the file to the server of the billing system and unpack it in the folder of that system:

   ```bash
   tar -xzf xpanel-fossbilling-module.tar.gz -C /path/to/fossbilling
   ```

3. In xWHM → *Billing systems*, issue a token, allow the address of the billing server, switch the connection on and save.
   Where *Panel access* limits who reaches xWHM, add that address there too.
4. Add the server in the billing system: module *xPanel*, the hostname of the panel, port 2087, and the token. The hostname
   must be the name on the panel's certificate: the module checks it, whatever the settings of the billing system say, and
   sends nothing to a server whose certificate is not trusted. Then test the connection.
   - WHMCS: *System Settings → Servers*; the token goes in *Access Hash*.
   - FOSSBilling: *System → Hosting Plans and Servers → New Server*; server manager *xPanel*.
   - Blesta: install *xPanel* among the modules of the company, then add a server to it. It is saved once it answered.
   - WiseCP: *Servers*; the token goes in the access hash.
5. Choose the package in each hosting product. FOSSBilling has hosting plans of its own instead: name each as a plan of the
   server, or map the name on the page of the panel.

A later version is unpacked over the first; the settings stay in the billing system.

**FOSSBilling.** It keeps the username of a service once the account is made. When the answer of the first order was
lost, activating it again asks for another username and is refused, because the domain is taken: give the order the
username of the account and set *Import existing* to *Yes*, then activate it. A new username, domain or address is
refused there; change it in xPanel. A cancelled service has no account any more, so activate a new order instead of
taking the cancellation back.

**Blesta.** Only staff name the username of an account; for the order of a customer the module makes one. A service reaches
an account once the module made it. For an account that is on the server already, staff add the service as active, without
the module, with its username and domain.

**What the panel answers.** `POST /api/integrations/whmcs/provision` takes the token in `X-xPanel-WHMCS-Token`, the
`system` that calls (`whmcs` when it is left out) and an `action`: `TestConnection`, `CreateAccount`, `SuspendAccount`,
`UnsuspendAccount`, `TerminateAccount`, `ChangePackage`, `ChangePassword`, `SignIn`, `ListAccounts` or `ListPackages`; any
other is refused. Each runs the panel's own account operation and answers `ok` only after it did. A call is refused while
the switch is off, and from an address outside a list that is not empty. The token reaches every account of the server, so
allow the address of the billing server and no other. Every call is in the audit log, with the billing system that sent
it. The address and the header keep the name of the first of these systems.

- **The same call again.** When the answer of a call is lost, run it again. `CreateAccount` answers `ok` for an account that
  exists with the same name, domain, plan and password, and refuses any other order for the name; `TerminateAccount`
  answers `ok` when this connection ended the account before.
- **Package.** One without a mapped plan uses the plan of the same name. `ChangePackage` also clears the limits an account
  has of its own, as a moved account may have, so those of the new package apply.
- **Domain.** One on, above or below a name of another holder is refused, because the customer chose it.
- **Sign-in.** `SignIn` answers with a link that opens the account once, within a minute, in a session of one hour. The
  token stands after the `#`, so no server and no log sees it. A suspended account, and one whose owner must set a password
  first, does not open. The link never opens xWHM: staff sign in there themselves.
- **Usage.** What nobody measured is `null`. The module of WHMCS then leaves the number WHMCS has.

WHMCS's *Sync Accounts* marks a service as terminated when the server's list misses its account. The module therefore
answers with a failure when it has no whole list.

**Hand the services of a moved server over in WHMCS.** WHMCS fixes the module in the product, so moved services go to a
product of the xPanel module, one by one, as their accounts move. Back up the database of WHMCS first.

1. Add the xPanel server as above, in a server group of its own. For each cPanel product, make a hidden product of the
   *xPanel* module with its package, the same prices, custom fields of the same names and the same configurable option
   groups. New orders keep going to the cPanel product until you change that.
2. In *Utilities → Module Queue*, settle what is left for these services: an old failed action retried later would reach
   the new server.
3. After an account has moved and is switched, look at what would change. The numbers are the ids in the addresses of the
   servers, products and services in WHMCS:

   ```bash
   php modules/servers/xpanel/move-services.php --from=2 --to=7 --map=3:8,4:9 --service=31
   ```

   A service is held, with the reason, when its account is not on the xPanel server, has another domain or another state
   there, or when the new product lacks one of its custom fields or options.
4. Do it, with a file for the way back:

   ```bash
   php modules/servers/xpanel/move-services.php --from=2 --to=7 --map=3:8,4:9 --service=31 --apply --record=/root/moved-services.jsonl
   ```

   It changes the product and the server of the service in one call and reads back that the username, password, domain,
   price, dates and state stayed. It stops at the first surprise. No account is made, suspended or ended.
5. Bring services back with the same file; without `--apply` it only says which:

   ```bash
   php modules/servers/xpanel/move-services.php --undo=/root/moved-services.jsonl --service=31 --apply
   ```

Until its service is handed over, WHMCS still suspends and ends the account on the **old** server: hand it over on the day
its account is switched, and do not end the old accounts before all of them are.

### Shared cache service

Accounts have a Redis and a Memcached of their own (xPanel → *Redis & Memcached*), on a socket in their home. No part of
the panel uses the Redis of the server, so a new install leaves `redis-server.service` disabled and stopped; **Database
services → Redis** in xWHM starts it. An update never stops one that runs. **Server health** says when it answers every
account without a password, and links to the page that sets a password or stops it.

### Web servers and databases after a failure

`90-xpanel-restart.conf` in the drop-in folder of `nginx.service` and of Apache's unit makes systemd start each again 2
seconds after it ended by itself or could not start, without a limit of tries. The same file does so for MariaDB and
PostgreSQL after 30 seconds, so they come back once a full disk has room. A service stopped by hand stays stopped.
The panel does not go down with its agent: while `xpanel-agent.service` is stopped, the pages say the agent cannot be
reached.

`90-xpanel-order.conf` in the drop-in folder of Postfix's unit starts Postfix after Dovecot, which tells it who may
send. A mail program that connects before Dovecot answers makes Postfix hold the port back for a minute.

### What a website may take from MariaDB

*Database services → Database use* sets how many connections a database user may hold at once and how long one of its
queries may run, for every account or for one. MariaDB enforces both itself: a website that asks for more waits or shows
a database error, and the others keep working. Without a limit set there, no user is touched. The limits hold for each
database user, are set again within five minutes when something changed them, and do not cover PostgreSQL. A long
import by a customer counts as a query too.

- **Measure** turns `userstat` on in MariaDB, without a restart. The counts begin anew every night.
- **Slow queries** come from MariaDB's slow query log, whose switch is also in the tweak settings. Turning it on restarts
  MariaDB once, and makes the folder of the log where the package does not bring it. The values of a query are left out
  before it is shown. *An index is missing* stands beside a query that read at least 10,000 rows and more than a hundred
  times what it returned. A customer sees those of the own account under *Database insights*.

```bash
xwhmapi database use
xwhmapi database limits connections:=50 seconds:=300
xwhmapi database limit cedar connections:=120 seconds:=null
xwhmapi database slow-queries
```

### OpenLiteSpeed as the web engine

Its workers run as `nobody` for every site, so each account gives that user read access to its document roots through access lists (package `acl`), which new files inherit: only passage through the home and the folders above a root. Owner, group and mode stay, other accounts still have no access, and a file only its owner can read is not served. The mode for others does not matter, so a file with mode `640` is served. The first time, the agent walks the whole tree of each root. After a switch back to Apache the entries stay and have no use; `setfacl -RP -x u:nobody,d:u:nobody -- <folder>` as the account removes them.

`lshttpd.service` is the engine's own unit with `lshttpd.service.d/90-xpanel.conf`, which ends every process at a stop: Apache takes the same port. It also removes `/tmp/lshttpd` before a start and after a stop: the engine's own script signals the process whose number it finds there, and after a restart of the server another program may have it. An update of the package enables and starts the engine again; the same file refuses that start while Apache serves the sites. On Debian, whose package brings no unit, xPanel puts it in `/usr/local/lib/systemd/system`, which the package leaves alone. Ports `7080` (console) and `8088` (sample site) are always closed from outside.

### Largest upload to a site

xWHM → Service configuration → Web server, tab *Engine & workers*, holds the one limit for every site: `clientMaxBodyMb`
of the web server settings, 1 to 10240 MiB, 128 when it was never saved.

- nginx has it once, as `client_max_body_size` of its `http` block; no site block repeats it. Apache (`LimitRequestBody`)
  and OpenLiteSpeed (`maxReqBodySize`) get the same value, because each refuses large requests on its own (1 GiB and
  2047 MiB).
- Every PHP pool gets it as `post_max_size` and `upload_max_filesize`, phpMyAdmin's included. A site may set lower values
  on its PHP page. A higher one is refused with the limit in the message; one saved before the limit was lowered stays
  saved, runs as the limit, and the page says so. The server's php.ini holds neither value.
- A `.user.ini` can lower them for its folder. PHP also takes a higher value there, but nginx still answers a larger
  request with 413; the review of an import names such files (`php-uploads-limited`).
- The firewall pages show the value and do not set it. The panel's own ports (2083, 2087, 2096), Web Disk and CalDAV keep
  limits of their own.

The first start of a release with this setting moves the firewall's former `maxBodyMb` into it (no limit becomes 10240)
and drops the two values from the server's php.ini; what it replaced is in `server/upload-limit-backups/`. A server that
is not set up yet keeps the value in the firewall's file until a start finds its settings.

### Open files of nginx

xPanel works out the open-file limit of nginx from its worker connections and the number of sites, in steps that double (`4096`, `8192`, `16384`). A change inside a step reloads nginx and no site is away. A change that enters another step restarts it once, since systemd gives a service its limit at the start: with 728 sites every site was away for about 6 seconds. With the default settings one step comes near 450 sites and the next near 1,470; save a higher open-file limit of nginx before a large import to choose the moment.

### Hidden files of a site

nginx answers `404` for every address with a part whose name begins with a dot (`/.env`, `/.git/config`,
`/files/.tmb/a.png`), on each site whose files Apache or OpenLiteSpeed serves. `/.well-known/` stays open. A site that
is handed whole to an application or another server gets its answers from there. A program that shows visitors files
from such a folder, as some file managers do with their thumbnails, needs a folder without the dot in its settings.

### Apache modules of a `.htaccess`

Debian and Ubuntu load few of Apache's modules by themselves. xPanel turns on those the common panels load for a site
(`DEBIAN_APACHE_MODULES` in `rust/crates/xpanel-os`): rewrite, expires, headers, deflate, brotli, filter, substitute,
include, env, setenvif, mime, autoindex, negotiation, actions, access_compat and the `auth_*`, `authn_*` and `authz_*`
modules of files and groups. A server set up by an earlier release gets the missing ones with its next change of a web
setting, and Apache restarts once for them. Enterprise Linux loads all of them already. These stay off: `status`, `info`
and `dav` (they show or change more than one site), `lua` (it runs code inside Apache), `proxy_http` (a `[P]` rule would
reach services of the server), `userdir`, `speling` and `ext_filter` (its filters exist in server files only).

### Run directory of a site

xPanel → Site settings → *Run directory* (`site.runDirectory` on `PUT /api/domains/{id}/site-settings`) names a folder
inside the document root, such as `public` of a Laravel project. Apache and OpenLiteSpeed serve that folder only, so
`.env` and the program's source beside it have no address. PHP still reads them: its limit is the account's home.

- Aliases, `www` and a wildcard without a folder of its own follow it. A wildcard with its own folder serves that folder
  as it is. Folder protection, the `.htaccess` tools, Site Publisher and the applications of the catalog work in the served
  folder. Composer, staging, website backups and the disk limit keep the whole document root.
- A folder that does not exist is refused when it is set. When it is deleted later the site answers without its files,
  never with the folder around it; the next applied change makes the folder again, empty.
- An early release saved the setting without serving the folder. The update of such a server applies it: a site that has
  it serves the folder from the first applied configuration. Before that update, look for sites that set it and check
  that the folder holds the site's start page.

### Folder of a wildcard

A domain with its wildcard on answers every name below it that has no site of its own. It serves the domain's document
root, or a folder of its own: xPanel → Site settings → *Wildcard document root*, or `wildcardDocRoot` on
`PUT /api/domains/{id}/site-settings` (`null` returns it to the document root). The folder is inside the account's home,
and it goes when the wildcard is turned off; its files stay.

- The exact names of the domain and of every declared subdomain keep their own folders. Apache and OpenLiteSpeed serve the
  wildcard as a second site named `_wildcard_.<domain>`, read after every exact name; nginx stays one site.
- PHP version and pool, certificate, redirect, suspension, limits, logs and statistics are the domain's.
- A website backup holds both folders, and a clean restore empties both before it writes them.
- A website restore checks first that the backup reads whole and that the plan and the disks have room, and copies what it will replace: each database, and for a clean restore the site's files. When it fails, that copy is put back. What could not be put back, or a restore that was cut by a stopped agent, leaves the copy: the job names it, `xuapi website_backups list` shows it under `recoveries`, and the *Website backups* card of the account's Backup page offers it. Put it back with `xuapi website_backups run op=recover id=<copy>`, or delete it with `op=discard`. A restore whose databases did not all come back ends as failed and names them. The restore of chosen databases from an account archive copies them first in the same way.
- The document roots of other domains inside the site's folder are left as they are, and the result names them (`leftAsTheyWere`). Restore those sites from their own backups.
- A website restore with `mode=merge` keeps the site's newer files. It is refused before it changes anything when
  what it adds has no room in the plan or on the disk. A link that stands where the backup has a
  folder is removed and the folder comes back in its place; what the link leads to is not touched, and `linksReplaced`
  names the links. A folder that is closed even to its owner takes its files and is as closed as before. When files of
  the backup could not come back, such as those of a folder the site has as a file now, the job ends as failed, counts
  them in `missing` and names the first in `firstMissing` and `message`.

### Snapshots of one database

A MariaDB or PostgreSQL database has snapshots of its own: xPanel → MariaDB or PostgreSQL → *Snapshots*, or
`xuapi database-snapshot`. Each is a dump with a manifest in
`/var/lib/xpanel/backups/<username>/database/<database id>/<snapshot id>/`, readable by root only. The folder is named
after the database's id, so a rename keeps them.

- **What is kept.** At most 10 snapshots taken by hand; the next one is refused until one is deleted, and none is ever
  removed to make room. The schedule keeps its newest 1 to 10. Of the snapshots taken before an import the newest 3
  stay, and, while imports break off one after another, the one before the first of them too: it is the database as it
  was before any of them. A snapshot goes when it is deleted, when its database is deleted for good, and with the
  account as its website backups do. A database in the trash keeps its snapshots and takes no new ones.
- **Room.** The rules of a website backup: a snapshot is refused when it would pass the plan's disk quota or leave less
  than the reserve free in the backup store, and when the database's size could not be measured. A dump can be larger
  than its database, so it is stopped when only the reserve is left. An account runs one backup or restore at a time,
  website backups included; a second one answers `409`, and so does deleting or renaming a database meanwhile. An
  account archive waits for its turn before it dumps the databases.
- **Schedule.** `daily` or `weekly`, saved in the database's own record (`snapshotSchedule`). The agent looks every hour
  and takes what is due, one database after another; an account that is suspended or busy waits for a later pass. A
  scheduled snapshot that fails is a failed job, raises the `job-failed` alert, and shows its reason beside the
  schedule (`lastFailure`); it is tried again after six hours, or at the next pass once the schedule is saved again.
- **Restore.** The database becomes what it was in the snapshot: tables made since then go too. What it holds is copied
  first and put back when the snapshot does not load. When it could not be put back, the job ends as failed and names
  the recovery copy, which is put back or deleted as the one of a website restore.
- **Import.** An import of a `.sql` or `.sql.gz` file (MariaDB) runs as a job too, so its length does not depend on the
  request. It takes a snapshot first unless `snapshot` is `false`; when that fails, nothing is loaded. An empty database
  needs none. A dump that breaks off half way leaves what it loaded: restore the snapshot *Before an import*.

### Web application firewall

ModSecurity runs in nginx, in front of every hosted website. Requests to the panels, the Web Disk and
the status pages never pass the rules.

1. Install **ModSecurity** in xWHM → Software → Packages. The panel writes its settings and reloads
   nginx when the package job ends. Ubuntu 22.04 and Enterprise Linux 8 and 10 list it as unavailable:
   their package sources build no nginx connector. There the levels of the websites are saved and stop
   nothing, and no website has a sensor.
2. Open xWHM → Security → Web application firewall → *Rules*. Start with **Watch**, read the events,
   then choose **Stop attacks**.
3. The OWASP Core Rule Set comes with the panel in its long-term edition, 4.25.3, the same on every
   system; an update of the panel brings the next one. Add the rules of another publisher by their
   address. Two sets that use the same rule numbers cannot run together: nginx would refuse the
   configuration, so the panel refuses the second set and names both. While another edition of the
   OWASP rules is on, the one of the panel stays switched off.

The engine judges requests, not answers: nginx has sent the head of an answer before its body can be
judged, so a rule could only cut the page off. The site cleaner looks for what an intruder left behind.

The engine reads the first part of a large request body and lets the rest pass, so an upload is not
refused for its size. The rules take about 21 MB of memory in the nginx master process and as much in each worker, up to
twice that after a reload, and 2 to 3 ms of work for each request. To remove the package, switch the firewall off first.

**Events.** Each event names the rule, the part of the request it matched, the page, the visitor and what was done.
*Allow this rule* in an event turns the rule off in that field of that page first; on the page or on the whole website
only when that is not enough. The events and the sensors keep the name of the field, never its content.

**Levels.** Each website follows the server or has its own level: off, watch, adaptive, normal or strict (more doubtful
requests are stopped). *Websites* sets them, for one or for many at once, and opens a website with everything about it.

```bash
xwhmapi waf level shop.example level=adaptive
xwhmapi waf default level=adaptive
xwhmapi waf except shop.example rule:=942100 path=/checkout field=ARGS:note
xwhmapi waf sensors site=shop.example
xwhmapi firewall history
```

#### The sensor of a website

A website on the **adaptive** level has a sensor of its own. What one website finds usual says nothing about another.

- **Learning.** The rules only write down what they match, for at least 3 days and 1000 requests, 7 days at most.
  *Stop attacks from now on* ends it earlier. Visitors whose requests are plainly attacks are held off already.
- **Judging a rule.** The sensor counts who met a rule in which field and on which page. Ordinary visitors, those who
  met nothing else that is suspicious, or an address you trust, speak for a harmless request. What looks harmless when
  the learning ends stays open until you decide. After that nothing opens by itself: *Allow* adds the exception, and
  *It is an attack* closes the question.
- **Holding a visitor off.** Attacks on several pages within 10 minutes close this website to the visitor for
  10 minutes, then an hour, then a day. Trusted addresses are never held off. *Let in* ends it at once.
- **Raising the protection.** At 50 attacks in 10 minutes from 5 visitors or more, and 5 times the usual, the sensor holds visitors
  off sooner and longer. It goes back after half an hour of calm.

*Learn again* forgets the measurements and keeps the exceptions; use it after a new version of the website.

#### Cookies

**Protect the cookies** hides the sign-in cookies of a website from scripts (`HttpOnly`) and, where every
request is sent to HTTPS, keeps all its cookies off plain HTTP (`Secure`). The names are those that PHP, WordPress, Laravel and other
common programs use for a sign-in; a cookie a script needs keeps its access. `SameSite` stays as the website set it,
because payment pages send the customer back with a form. nginx does this from 1.19.3 on; on
Ubuntu 22.04 the switch says that the web server is too old.

#### Together with Cloudflare

A website whose zone is in a Cloudflare account saved under *DNS providers* has the button **Connect with Cloudflare**. The token
needs *Zone WAF Edit*, *Zone Settings Edit*, *DNS Edit* and *Zone Read*; *Account Analytics Read* also shows what Cloudflare stopped.
Connecting

- adds one custom rule to the zone, for the names of this server alone, with the addresses and countries refused here.
  It is sent again when they change. Addresses that find no room are refused here only, and the page says how many;
- raises the security level while attack mode runs, and puts it back after;
- reads the visitor's own address from Cloudflare's header, from Cloudflare's published networks only;
- strengthens the weak settings of the zone (encryption to this server, HTTPS, TLS 1.2, browser check, security level).
  A zone that also serves names on other servers keeps its settings, and each has its own button.

**Answer only through Cloudflare** refuses whoever asks this server directly. It can be switched on once every
record of the website goes through Cloudflare. *Disconnect* removes the rule and puts back the settings that were
changed from here.

### Websites with harmful code

*Security center → Site cleaner* looks every night at the files that changed and once a week at all of them. It reads the
first 2 MB of PHP files, `.htaccess` and `.user.ini` and the first 64 KB of a picture, and compares WordPress and the plugins
of its directory with the sums their publisher gives. JavaScript and HTML files are not read. It works as the account, never
as root, and reads and changes the database of a WordPress as a user of that database alone. A website it cannot read
keeps its earlier findings, and the others are checked all the same. A file over 256 MB is shown and left to a person.

*When files are checked* also turns on the check of files as they arrive: the kernel tells the panel of each file that was
written on the disk of the websites, and new programs are read some seconds later with the same rules. No program waits
for it, and it needs a kernel that can watch a whole disk; where that is missing the page says so and the nightly check
stays. A file renamed into place long after it was written, and more
files at once than can be read, are left to the nightly check.

*Your rules* takes YARA rules of your own, up to 512 KB. They are read by a program of its own, without network and as the
account, at the nightly, weekly and manual check. New rules read every file, for 15 minutes an account and night, and go on the next
night where they stopped. The panel brings no rules. A file that only your rules name is shown
with the name of the rule and never cleaned by itself.

**Clean** brings the publisher's original back, takes the added lines out, or moves the file out of the website. Whatever
it changed stays for 30 days in `.xpanel-quarantine/` of the home and can be put back. Before and after, it asks for a few
pages of the website; if one of them fails afterwards, the change is taken back. *How they got in* reads the visitor log of
the website and names what closes the way: the update of WordPress or of the plugin, and new secret keys, which sign
everybody out. The password of the website's database is not changed.

```bash
xwhmapi cleaner sites
xwhmapi cleaner check
xwhmapi cleaner clean shop.example
xwhmapi cleaner set-rules rules=@- < my-rules.yar
```

## Alerting

Alerts cover security (SSH and panel sign-ins, lockouts, SSH bans, malware, two-factor changes) and monitoring
(load, memory, swap, disks, inodes, services, configuration drift, certificates, reboots, bandwidth, backups, failed
jobs and upgrades, mail waiting to go out, a sending address on a block list, account disk and bandwidth, domain
registrations that end soon). The design is in [the alerting note](planning/ALERTING.md).

- **Where.** xWHM → Monitoring → Alerts for root (every alert) and resellers (their accounts' alerts); xPanel →
  General → Alerts for account owners (their own account). Each page has Inbox, Rules, Channels, Delivery log and
  Quiet hours, and updates live through the `alert.changed` event.
- **Pipeline.** The agent runs one pass every 60 seconds: event sources and services every pass, the other condition
  checks every 5 minutes (Evaluate now runs them at once). A repeat of an open alert raises its count instead of a new notice; a condition
  must pass twice in a row before its alert resolves, so a flapping check does not page twice. Acknowledge stops the
  escalation of an alert; Resolve closes it, and the next failure opens it again as *Firing again*.
- **Rules.** Root saves which rules run, their limits and severities in `server/alerting/rules.json`. Resellers and
  owners read the rules and mute the ones they do not want on the Quiet hours tab. The SSH sign-in rule follows the
  switch on the SSH page. Turning off a security rule asks for confirmation; nothing else does.
- **Services.** A service that failed, one the server starts at boot that has been down for 2 minutes, also while
  systemd tries it again and again, and one that runs but gives the watchdog no answer raise the *services* alert, named
  one by one. The watchdog asks the web, mail, DNS,
  database and FTP services for their greeting every 2 minutes and restarts none, until root saves other settings. A service that is stopped and disabled,
  not installed, or started on demand by an active socket or timer raises none.
- **Applications.** An account's application or container that is switched on and does not run raises the *application or
  container stopped* alert under its own name: it ended with an error, an application ended by itself, or it stopped soon
  after three or more starts since the last check. The owner of the account starts it again from the alert; it closes once two checks
  find it running.
- **Backups.** The *backup* alert of an account fires when a scheduled run failed for it, when the schedule should have
  made an archive since its last good one and did not, and when an agent restart cut its run; it clears with the next
  good archive. A clock that ran ahead does not hide a missing backup: an archive or a run dated in the future counts
  as made when its file was written. An alert last seen more than ten minutes in the future counts as old, so it closes
  like any other.
- **Channels.** Each owner keeps up to 10 in `<scope>/alerting/channels.json`: email (through the panel's own mail
  server), Telegram (bot token and chat id), SMS (Twilio account SID, sender and auth token, or an HTTPS gateway that
  takes `{ "to", "text" }` with a bearer token), Slack and Discord (the channel's incoming-webhook address), webhooks,
  ntfy (server and topic, with an access token when the topic is protected) and browser notifications. A channel without
  its token, or a browser channel without a browser, is saved and shows **Not configured**; nothing is sent to it and
  the log says so. Every channel has **Send test**, which reports what the receiver answered.
- **Browser notifications.** Open the channel in the browser that should receive the alerts and press *Add this
  browser*: the browser asks for permission, and the list shows its name, who added it and when. Up to 10 browsers share
  a channel. The panel must be open on its HTTPS name with a trusted certificate; on an iPhone or iPad, first add it to
  the home screen and open it from there. The message is encrypted for that browser, so the push service of the
  browser's maker (Google, Mozilla, Apple or Microsoft) carries it unread; the server needs outbound HTTPS to it. A
  browser whose subscription ended is removed by itself, and the delivery log says so. The server's key pair is
  `server/alerting/push-key.json` (root, `0600`), made on the first use. Keep it in a server backup: with another key,
  every browser has to be added again.
- **ntfy.** Messages go to `https://ntfy.sh` unless another server is given (HTTPS, public host, no path), with the
  severity as priority. Anyone who knows the name of a topic on a public server can read it: choose a name that is hard
  to guess, or a protected topic with an access token.
- **Secrets.** Tokens are written once, stored by the agent in `<scope>/alerting/secrets.json` (root, `0600`) and never
  returned by the API, written to the audit log or put on a command line: the agent passes them to `curl` on standard
  input. The page shows only whether a token is set; a Slack or Discord address is a token too, and so is the push
  address of a browser. A webhook's signing key is made by the server and shown once, on create, on **New signing key**
  and when its address moves to another host; the page then shows its fingerprint. Changing the SMS provider, the Twilio
  account or the host of a gateway or an ntfy server removes the saved token unless a new one is given, so a token never
  reaches another receiver.
- **Webhook verification.** Each request is `POST`ed as JSON with `X-Xpanel-Event: alert.<kind>` and
  `X-Xpanel-Signature: t=<unix>,v1=<hex>`, where the hex is the HMAC-SHA256 of `<unix>.<body>` under the signing
  key. Reject a request whose time is more than 5 minutes off. Only HTTPS addresses on public hosts are accepted, for
  webhooks, SMS gateways, ntfy servers and push services alike.
- **Quiet hours, escalation and limits.** Quiet hours (UTC) hold notices below critical, or all of them, and send one
  summary when the window ends. Escalation sends an alert nobody acknowledged within 5 to 1440 minutes to the
  owner's escalation channels. A channel sends at most 20 messages an hour (5 for SMS), one for each recipient; the rest
  wait for the next summary.
- **Delivery log.** `<scope>/alerting/deliveries.json` keeps the last 500 sends. A send is `sent` only when the
  provider answered 2xx or the local mail server accepted it. A timeout is logged as failed with an unknown outcome
  and retried with backoff; after the last attempt it is `gave_up`. An answer of 400, 401, 403, 404, 410 or 422 is
  `gave_up` at once, as a retry cannot change it. A refusal shows the provider's own words (such as Telegram's *chat
  not found*), at most 200 characters, never the token. `sent` does not prove that a person read it.
- **Files.** `server/alerting/alerts.json` holds open alerts and recent resolved ones; `cursors.json` the source
  positions. All of them are plain files the agent writes; deleting `alerts.json` and `cursors.json` starts the
  inbox empty and reads new events only.
- **CLI.** Every command prints one JSON document. A token is read from standard input only:

  ```sh
  xwhmapi alert list
  xwhmapi alert acknowledge <id>
  xwhmapi alert-channel create type=telegram name=Ops enabled:=true minSeverity=warning \
    'categories:=["security","monitoring"]' escalation:=false accounts:=false \
    'settings:={"chatId":"-1001234567890"}' secret:=@- <<< '{"botToken":"<token>"}'
  xwhmapi alert-channel test <id>
  xwhmapi alert-channel update <id> type=telegram name=Ops enabled:=true minSeverity=critical \
    'categories:=["security"]' 'settings:={"chatId":"-1001234567890"}'
  xwhmapi alert-channel create type=ntfy name=Phone enabled:=true minSeverity=warning \
    'categories:=["security","monitoring"]' escalation:=false accounts:=false \
    'settings:={"server":"https://ntfy.sh","topic":"<topic>"}'
  xwhmapi alert-browser remove <browser>
  xwhmapi alert-policy save 'quiet:={"start":"22:00","end":"06:00","allowCritical":true}' \
    escalateAfterMinutes:=30 'muted:=[]'
  xwhmapi alert-delivery list
  xuapi alert list
  ```

  `alert-channel update` takes every field again and keeps the saved token when `secret` is left out and the receiver
  stays the same. `alert-rule save rules:=<json>` saves the rules for root; `alert-policy show` reads the quiet hours. A
  browser is added on the page only, as the browser itself has to agree; `alert-channel list` shows the ids of the
  browsers.

  `xwhmapi alerting <function>` and `xuapi alerting <function>` reach the same routes (`policy_update`,
  `channel_update`, `channel_signing_key`, `rules_update` for root).

### Webhooks, error reports and notices

The agent's `server-events` pass, once a minute, tells what happened to those who asked for it. It starts at the
present: nothing that happened before the first pass is told.

- **Webhooks** (xWHM → Integrations). Each address gets the events it was saved with: `account.created`,
  `account.suspended`, `account.unsuspended`, `account.deleted` (after the host applied the change; a moved account
  counts as created),
  `backup.completed` (with the `state` of the run and each account's outcome), `ssl.renewed` (one per domain of an
  AutoSSL run) and `job.failed`. The body is `{ "event", "at", "data" }`, signed as the alert webhooks are, with the
  delivery id in `X-Xpanel-Delivery`; a test also carries `"test": true`. A refused delivery is sent again with the same
  id after 30 seconds, then 2, 5, 15 and 30 minutes, and is then failed. The page shows the last delivery of each
  address; `server/integrations-deliveries.json` keeps the last 100 and all that still wait.
- **Error reports** go to the saved Sentry address: each failed job, and each configuration change or panel upgrade
  that failed, at the saved sample rate. One that does not arrive is not sent again.
- **Notices** (xWHM → Notifications) go to the contact address of an account, in the panel's default language: account
  created, suspended, active again, deleted, and outgoing mail held. Each is off until root turns it on. An account that comes
  from another server gets none for the steps of the move.
- **Weekly report.** Every Monday from 08:00 UTC, once root turns it on under Notifications: first what the account has to
  act on (harmful files, registrations and certificates that end soon, WordPress and plugins with a newer version), then
  the attacks stopped, the files taken out, the last good backup and the disk space. The first
  one comes on the Monday after it is turned on. A server that was off on Monday sends it when it is back.
- **Certificate report.** The AutoSSL settings say who gets it: the administrator (failures, unless changed) and the
  contact address of each account for its own domains (nobody, unless changed). *Failures* are orders that failed;
  *problems* adds domains that cannot get one yet, such as a domain that points elsewhere; *all events* adds the new
  certificates. The same trouble of a domain is mailed once, until it changes. With **Replace expiring uploaded
  certificates** off, AutoSSL leaves an uploaded certificate alone, also after its end.

The cursors of the pass and what it told are in `server/server-events.json`.

## Server tools

Each tool saves one file under `/var/lib/xpanel/state/server/` and shows what the host reports after the change. A change that would leave root code on the server (tasks, scripts, triggers, webhooks, daemons, saved commands) or make an account an administrator needs a signed-in root session; API tokens are refused.

- **Raw log files.** Logs, then Log files, lists the nginx and Apache logs of the server itself; site logs are on each account. Only plain files of those folders can be downloaded; any other name answers 404.
- **Log cleanup.** Rotated web, mail and system logs are removed, current site error logs are emptied in place (access logs stay for the bandwidth count), and the journal is reduced to 64 MB. Download what you still need first.
- **Lifecycle hooks.** Put the program in `/usr/local/libexec/xpanel/hooks` (root-owned, not writable by others), then register it under Developer Tools. It runs as `nobody`, reads the event as JSON from standard input and is stopped at its time limit. A hook that runs before a change can stop it. Editing the file turns the hook off until you register it again. Runs are in the audit log and in `/var/lib/xpanel/svc/hook-runs.json`.
- **Scheduled tasks, scripts, triggers and webhooks** share `host-scheduler.json`. Each task is the unit `xpanel-task-<id>.service`, with a timer in UTC when it has a schedule. A webhook starts one script: `POST https://<panel>:2083/hook/<id>` with its key in `X-Hook-Key`. The key is shown once.
- **Daemons** are systemd units from `daemons.json`. A daemon that keeps failing does not stop other server changes; its state and log are in Services.
- **Direct SMTP.** The restriction is one nftables rule set over the account UIDs for ports 25, 465 and 587. Local delivery stays open.
- **Cloud metadata address.** One nftables rule for IPv4 and one for IPv6 refuse accounts, their containers and the web servers the addresses where cloud providers hand out the server's own keys (`169.254.169.254` and its forms at the large providers). It is on from the start, under Security, then Account isolation, then Cloud metadata (`server/security-tools/cloud-metadata.json`, `xwhmapi cloud-metadata block enabled:=false` turns it off). Root and the services of the server still reach them, and port 53 stays open, because some providers answer DNS there. A website that uses the role of its cloud server for storage needs keys of its own, or the rule off.
- **System files.** Each night, last of the nightly work, the server compares the files of its packages with the records of the package manager (`dpkg --verify`, `rpm -Va --nodeps --noscripts`), at the lowest priority for processor and disk. Upgrade, then Installed files, and `xwhmapi system-file list` show the program files that differ, since when, and which are new since the run before; settings and data files are only counted. The first run is where the comparison starts and reports nothing; later ones mail root about new differences. Nothing on the server is changed. It finds damage and changes nobody told of; it does not stop an intruder with root, who can change the records of the package manager too. The last result is in `/var/lib/xpanel/svc/system-files.json`.
- **Process killer and nightly work.** One pass each night stops the listed programs of hosting accounts, updates rule vendors with automatic updates, applies the traceroute choice again after package updates and compares the installed release with its manifest. `/var/lib/xpanel/svc/nightly.json` holds the last day.
- **Swap** is `/var/swapfile` with the unit `var-swapfile.swap`, made by a host job. **RAM disks** are mounted at `/mnt/ram-<name>` and stay empty and unmounted after a reboot until you choose Mount.
- **Hosts file.** The panel owns one marked block of `/etc/hosts` and the server's own line; every other line stays as you wrote it. On Debian and Ubuntu it adds `0.0.0.0 telemetry.sury.org`: the PHP packages of `packages.sury.org` look that name up at every start of a PHP server and every test of its settings, which would wait 20 seconds each time the name servers do not answer. A change to the list is applied with the server's configuration, like every other managed file, so it never shows as changed configuration. Where cloud-init manages the file (`manage_etc_hosts`, usual on cloud servers), it writes the file again from a template at every boot: the panel puts both into that template too (`/etc/cloud/templates/hosts.<system>.tmpl`, named in the file's first lines), so a reboot keeps them.
- **frp** is one pinned release, checked against its digest. The token is in `frp.json` (root only) and reaches the service as a systemd credential.
- **Secondary DNS.** Compare zones, beside each peer in DNS clustering, asks the peer for the version of every zone and shows which ones are behind, missing or refused.
- **Cloudflare accounts** need a user API token (`cfut_…`, or an older token of 40 characters). An account API token (`cfat_…`) is refused.

## AI crawlers

A switch turns away the crawlers that collect pages to train or feed AI services: for all websites and for each one in
*Security → WAF* (`xwhmapi waf default aiCrawlers=block`, `xwhmapi waf crawlers site=example.com aiCrawlers=allow`), and
for each domain in the account's *Web application firewall* (`xuapi waf crawlers example.com blockAiCrawlers:=true`). The
choice of a website goes before that of the server. It starts off.

nginx answers them with an error on every page and gives `robots.txt` with `Disallow: /`; everybody else gets the
website's own `robots.txt`. The list is one table in `rust/crates/xpanel-os/src/ai_crawlers.rs`, with the page of each
operator. A crawler is known by the name it gives itself, so one that hides its name gets through. Google and Apple use
their search crawler for this and only follow a wish in `robots.txt`; the page shows the lines for it, and the panel does
not change the file of a website. Search engines are not touched. Refused requests count in the protection history as
`crawler`.

## Monitoring

`GET /api/metrics` answers in the OpenMetrics 1.0 text format: load, processor time, memory, swap, file systems, disks,
network, services, accounts, websites, and whether a restart is needed. *Panel → Integrations → Metrics export* turns it
on, limits it to addresses, makes an API token with the one scope `metrics:read`, and shows the settings for Prometheus
and a template for Zabbix 7.0. `xwhmapi metrics export enabled:=true 'allow:=["203.0.113.7"]'` turns it on from a shell,
and `xwhmapi metrics show` prints the same text. If the agent omits the metrics or the final OpenMetrics
end marker, the endpoint responds with HTTP 503. Treat the sample as unavailable.

A token works once root has a password of its own, and lives at most 365 days: make a new one before that. A read of
the metrics is written to the audit log when its token comes from another address than the time before; the last use
stays on the token.

## Repair center

*System health → Repair center* looks at eight areas: databases, system packages, files of the accounts, DNS, disk space,
the panel, websites and mail. Each finding is one step with its own switch. A step keeps what it changes, looks again
afterwards and is written down; those that can be taken back have **Undo** for 30 days.

- **At night** it looks at every area. Wrong owners and disk space are repaired by night only where their switch is on.
  The switch for security updates is that of *System updates*, which installs them at an hour of its own. The server is never restarted by it. Sign-in, mail and system logs, the trash of an account and
  archives inside websites are never removed at night.
- **Tables.** The night asks only for tables that a crash left open. **Check** reads every table, the small ones first.
  Some versions of MariaDB stop when they read a damaged InnoDB page, and systemd starts them again after 30 seconds:
  ask for that check when a short pause is fine. A dump or the files of a table are kept before its repair.
- **DNS.** A record is offered for removal only when public name servers say twice that its target does not exist. An
  address outside this server that does not answer is not a finding.
- **Space.** An archive found inside a website goes to the trash of its account. Everything else listed there is gone
  afterwards, so the page asks first.

```bash
xwhmapi repair show
xwhmapi repair check
xwhmapi repair run databases
xwhmapi repair undo <id>
```

## Diagnostics

- Disk full: check `df -h` and `df -i` for `/`, `/var/lib/xpanel` and `/home` before cleaning anything; keep the database with its WAL, backups and audit. Do not remove generations by hand: the agent keeps only the newest ones (see [Rollback and recovery](#rollback-and-recovery)).
- **Room for a full disk.** The agent holds 32 MiB in `/var/lib/xpanel/disk-room` and 8 MiB of free pages and write log inside `control.db`. When less than 16 MiB are left it deletes the file within a minute, checks the disk at once and opens the alert, so the panel still takes a sign-in, saves a change and deletes old logs and backups. It holds the file again once 256 MiB are free. A program that goes on writing uses the 32 MiB too: a sign-in still works, and a change is refused with the reason until space is freed. After a restart on a full disk PostgreSQL stays failed until root starts it on the *Services* page.
- Agent unreachable: compare `systemctl status xpanel-agent.service`, `journalctl -u xpanel-agent.service`, and `stat -c '%a %U:%G %n' /run/xpanel /run/xpanel/agent.sock`. Never widen the socket permissions.
- The journal of `xpanel-api.service` and `xpanel-agent.service` holds warnings and errors. `RUST_LOG` in the service's environment changes the level.
- `systemctl status` may say that a unit "changed on disk" after a change in the panel. The agent has systemd read its new units once per change and enables them after that, so the note is harmless and goes with the next `systemctl daemon-reload`.
- Every step-by-step procedure is in the [operational runbooks](operations/runbooks.md).

## Another user name for an account

xWHM → *Accounts* → the account's menu → **Change the user name**. Root may do it, and a reseller with the *edit accounts*
privilege for the accounts it owns. In a shell:

```bash
xwhmapi account rename-plan alice username=alicia     # what would change; nothing is written
xwhmapi account rename alice username=alicia          # the change, as a job
xwhmapi account rename-status alicia                  # the last change and whether the old name can come back
xwhmapi account rename-undo alicia                    # the old name again
```

**The plan.** The new name follows the rule for new accounts. The plan names every database and database user that gets
another name, every settings file of the sites that is rewritten, and every file that holds the old name and is left,
with the reason: `unreadable`, `not_writable`, `serialized` (stored data whose lengths would no longer fit) or `new_name`
(it already uses a new name). It says how long the sites are closed, what stays, and what the customer has to change.
`keepDatabases:=true` leaves the names of the MariaDB databases and users. PostgreSQL names always follow. A MariaDB user
that defined views, routines, triggers or events keeps its name, because they would stop working without it.

**What moves.** The system user and its group (the numeric ids stay, so no file changes its owner), the home and the links
in it that point into it, the account's folders of state, configuration and logs, its services and timers, the databases
and their users, the mail folders, the statistics and traffic records, the local backups, the limits the server keeps by user
name (mail, databases, trusted processes) and the sign-in. Sessions, API tokens, second factors, team members and the
owner belong to the account's id and stay.

**What stays.** The audit log and past jobs keep the old name. So do the folders at remote backup destinations; the panel
finds and restores a set made under an earlier name. A home path saved inside a database is not changed. An FTP login that
is exactly the old user name stays as it is. The customer signs in with the new name to the panel, SFTP and SSH.

**Billing.** Write the new name in the service of the billing system right after the change, before its next account sync:
WHMCS's *Sync Accounts* marks a service as terminated when the server's list misses its account.

**The change.** The search runs while the sites serve; then the account is closed for the steps *system user, home, other
folders, databases, settings files, saved state, sign-in*, and opened again. A check compares the user, the home, each
unit, the answer of each site with the one before, the databases on their servers, the mail paths and the tasks. A step
or a check that fails returns every step before it, in the opposite order, and the account has its old name again.

**A server that stopped in the middle.** `/var/lib/xpanel/account-renames.json` says which step may have begun. When the
agent starts, it finishes a change whose steps were all done and takes back any other, before it accepts a new one. An
account whose way back also failed stays closed with the phase `attention`; remove the reason the dialog shows and press
**Finish the way back**, or run `xwhmapi account rename-undo`.

**When it is refused.** The reason is in the answer: `username_taken`, `name_unchanged`, `folder_exists` (a folder of the
new name exists where the home or the backups would go), `database_name` (a database of the new name exists, or the name
would be too long), `reseller` (the account signs in as a reseller), `containers` (rootless containers keep the path of the
home), `too_many_files` (more than 2000 files hold the name; empty the caches first), `server_not_ready` (the server
cannot apply a change now; the message names what fails, and nothing was changed), `account_busy` and `no_earlier_name`.

The old name is free after the change, so another account can take it, and then there is no way back. Its folder at a remote
destination still holds the backups of the first account.

## Account trash

Use the [account retention and restoration procedure](operations/account-trash.md)
to suspend a hosted account and retain its data and import history. Termination
and discarding archives are separate, destructive actions.

## xPanel Ops Assistant

Open **Server health → xPanel Ops Assistant** in xWHM at
`/whm/monitoring/health/ops-assistant`. Use the existing xWHM installation and release procedure.
The assistant is built into the SPA and Rust API. For reviews by an AI provider,
see [Hermes](operations/hermes.md).

### Enable, delegate and revoke

1. In an isolated Stage configuration, set `XPANEL_OPS_ASSISTANT=1` for the API at startup.
   The default is off. Sign in directly as root with the usual MFA policy satisfied.
   Verify the link, the current measurements and the disabled actions.
2. Grant only the actions needed, for example
   `XPANEL_OPS_ACTIONS=audit-changes,analyze-logs,rebuild-index`. Restart the API through
   the managed release path and refresh xWHM. The comma-separated list accepts at most
   96 exact names. A wildcard, empty element or unknown action disables the whole list.
3. In **Modules and policies**, use **Autonomy** for all granted actions or open
   **Individual policies** to adjust one action. A wider change shows its effect once, with
   one button. The previous policy stays in **History** and can be restored.
   A policy change invalidates related reviews. A stale policy revision cannot overwrite a
   later choice. A denied action cannot run or be used as an inverse.
4. To suspend all activity, choose **Deny** under **Autonomy**. Removing grants at startup blocks those actions
   even if the journal still has an automatic policy. Remove the Ops settings and reload
   through the managed procedure to hide the page, reject its requests and stop scheduling.
   Recorded policies survive restart and may resume when grants return. Set them to denied
   before a temporary shutdown if this would be unsafe. Revocation cannot recall a dispatched job.

The product ships with the assistant off and no grants. **Running the Hermes
installer's `enable` command without options grants all currently supported
actions and defaults to automatic operation.** The installer saves a fixed
list, including supported service actions. An upgrade cannot expand this list
to include new actions. Use `--actions` to limit the scope before activation.

The installer selects `--default-mode automatic` and writes
`XPANEL_OPS_DEFAULT_MODE=automatic` unless you choose `--default-mode approval`.
The approval option omits this setting for a request-first rollout. Existing
integrations and direct API configurations without `XPANEL_OPS_DEFAULT_MODE`
also use `approval` for newly granted actions.

With the automatic default, the API initializes new grants under the lifecycle
writer fence before opening its listeners. It uses the active local root operator
and records a policy snapshot and audit event for each initialized action.
The timer retries deferred grants after temporary blocks such as pending reviews
clear. Only actions without a saved policy can receive this default.
Check the mode and revision in **Individual policies** and verify **History**.
Eligible scheduled checks and conditional actions can run without another
prompt, so review the exact grant list before activation.

The API checks the xWHM listener and interactive root session on every request. It excludes
resellers, customers, mailboxes, teams, impersonation, CLI peers and tokens. Mutations require
the usual CSRF and Origin checks. A policy limits the assistant only. Root's independent
access to native administration pages remains subject to their own controls.

### Choose the level of autonomy

**Apply to all** replaces individual overrides across the entire grant list,
including previously denied actions. Search, pagination and module filters do
not limit its scope. The server cannot grant additional operations through this
control. Review the scope before confirming, especially on a server with
`hermes-review` enabled.

| Autonomy | API profile | Scheduled checks, including `hermes-review` | On-request and conditional actions |
|---|---|---|---|
| Full autonomy | `automatic` | Automatic | Automatic when the trigger and safeguards allow |
| Require my approval | `approval` | Automatic | Approval required. Conditional actions can queue scheduled proposals. |
| Suggest only | `suggestion` | Automatic | Recommendations only. No queue or execution. |
| Deny | `denied` | Denied | Denied |

The report computes `profile` from current grants and saved rules. **Mixed**
(`custom`) covers grants without saved rules or a combination outside these
profiles. With no grants the API returns `custom` and xWHM shows **No grants**.
When every grant is a scheduled check, only **Full autonomy** and **Deny**
produce distinct global choices. Open **Individual policies** to adjust just
one rule. To stop automatic model reviews while retaining other checks, set
`hermes-review` itself to **Denied**.

The installer's `--default-mode approval` starts new grants with manual reviews
and no scheduled proposals. Choosing **Require my approval** in xWHM explicitly
enables scheduled checks and conditional proposals across the grant list.

### When actions run

| Policy | API mode | What the assistant can do |
|---|---|---|
| Automatic | `automatic` | Run an eligible action without another approval, subject to its trigger, cooldown and host checks. |
| Approval | `approval` | The action runs only when you run it or approve a proposal. Running it yourself shows its effect once, with one button. The plan is checked again before it runs. |
| Suggest only | `suggestion` | Let a separately authorized Hermes review recommend the action in History. The action cannot be queued, approved, executed or used as a rollback. |
| Denied | `denied` | Exclude the action from the model's choices and block all assistant requests to run it. |

The individual **Suggest only** and **Denied** policies skip scheduled checks and one-time rule evaluations
for that action. **Suggest only** does not turn on the model. If the recommendation
is worth following, review the policy and choose **Approval** before requesting a
fresh preview. A suggestion carries no approval ID.

- **On request** requires an interactive root request, including after automatic
  activation. Automatic mode skips the approval queue for that request. It never
  schedules a recurring change. Repeated automatic runs under the same policy
  within 60 seconds are refused.
- **Scheduled** checks run unattended in automatic mode. In approval mode, request a check
  when needed. The API evaluates eligible rules every minute while online. The usual minimum
  interval is 15 minutes, 4 minutes for Linux health, traffic and the panel certificate, and one day for archive checks.
- **Conditional** actions require current evidence for unattended execution. In approval
  mode, enable scheduled proposals for the individual action to let the timer queue a review.
  Each proposal still requires approval. New approval grants and changes into approval mode leave
  scheduling off unless explicitly enabled. A root operator can request one evaluation from
  the page without enabling the timer. A cycle may dispatch at most one conditional change.
  The minimum interval is an hour for mail and service recovery and a day for the other
  conditional changes. A direct operator review is separate from the timed trigger.

The worker rechecks that the granting principal is an enabled root without a required
password change. It never stores a session credential. No user-supplied command, shell,
script, network target, file path or model response becomes an operation.

### Action catalogue

| Module | Operations and boundaries |
|---|---|
| Infrastructure | Scheduled `linux-health` reads up to 19 numeric Linux observations covering CPU count and load, memory, swap, disk and inode consumption, pressure stalls, uptime and failed system services. Missing counters are counted separately. |
| Infrastructure | Scheduled `drift-check` observes managed configuration. Conditional `restore-missing-config` recreates one missing linked target without overwriting an existing file. Conditional `quarantine-temp` requires disk usage of at least 90% and moves one private, root-owned backup staging file at least 7 days old to same-directory trash. This frees **no** disk space. |
| Infrastructure services | Grant `restart:<unit>.service`, `enable:<unit>.service` and `disable:<unit>.service` separately. Service Manager must permit the exact unit and verb. A timed restart requires an enabled, loaded, failed unit. Manual restarts can interrupt clients. Boot activation changes are on request only. |
| Infrastructure packages | On request, `repair:dpkg-configure`, `repair:apt-fix-broken` and `repair:dnf-cache-refresh` require a current Repair Center diagnosis and ready preview. Package removal is refused. Installation and service interruptions remain possible. Check the job. |
| Performance | Scheduled `assess-performance` summarizes CPU samples. On request, `performance-check` reads current monitoring and `cache-purge` advances the cache epoch for the reviewed enabled proxies. Expect cold caches. |
| Security | Scheduled `review-security` summarizes login outcomes. Scheduled [traffic analysis](operations/traffic-observations.md) uses `flood-check`. Each of `adapt-echo`, `adapt-transport` and `adapt-web` needs a fresh proposal and interactive confirmation. On request, `flood-protect` sets the nginx per-address connection ceiling to 100 without weakening a tighter limit, and `network-protect` or `network-disable` changes the network limits in the same flood policy. |
| Logs | Scheduled [log analysis](operations/log-analysis.md) compares hourly audit failures, sign-in failures and journal errors when coverage allows. Scheduled `log-rotation-check` inspects rotation. On request, `archive-logs` enables future default site log archiving and disables automatic expiry. Monitor disk use. Restoring the previous defaults may resume expiry. |
| Backups | On request, `backup-check` reviews workspace and runs. `backup` uses the saved plan including eligible destinations, retention and optional control backup. Transfers can leave the host and retention may remove archives. Conditional `local-backup` and scheduled `verify-archive` have narrower limits below. |
| Mail | Scheduled `mail-check` reads queue counts. Conditional `mail-retry` attempts delivery of one deferred message from a complete queue snapshot. An attempt does not establish delivery. |
| TLS and DNS | Scheduled `panel-certificate` reads configured listeners. Conditional `renew-panel-tls` submits the existing management renewal unit for a matching certificate expiring within 14 days on all three listeners. Verify issuance independently. On request, `tls-check` and `dns-check` review the native workspaces. `autossl` starts a run only under an enabled policy and active scheduler. |
| Accounts | Scheduled `review-accounts` aggregates the latest resource sweep. On request, `accounts-check` reads account health counts. Neither grants authority to suspend tenants. |
| Predictive | Scheduled `hermes-review` asks the connected AI provider. A selection can record a suggestion, request approval or execute one eligible action under that action's own policy. |
| Predictive | Scheduled `forecast-capacity` projects disk usage one hour ahead by linear regression. It requires six or more observations spanning at least five minutes and rejects gaps over five minutes. Treat the result as an estimate. |
| Changes | Scheduled `audit-changes` counts recognized changes, failures and approvals. On request, `rebuild-index` rebuilds local search from saved state. |

`review-security` and `audit-changes` examine at most the latest 256 records within 24 hours.
The dashboard retains aggregate numbers, never raw log text. The assistant does not
install Fail2ban or infer an attack from a count.

For host recovery, Service Manager recognizes `crond.service`, `chrony.service`,
`chronyd.service`, `systemd-timesyncd.service`, `rsyslog.service`, `syslog-ng.service`,
`prometheus-node-exporter.service` and `node_exporter.service` as additional restart
targets only when loaded, enabled and failed. A grant such as `restart:chronyd.service`
authorizes exactly that service. The root agent carries out privileged host work and
validates the live revision. A submitted restart still requires verification.

### Further addresses of a converted server

DirectAdmin and cPanel add the server's further addresses themselves, at each start. On a server converted from one of
them `xpanel-addresses.service` does it instead: it runs `/etc/xpanel/addresses`, one `ip` command a line, at each
start and after each restart of the network service. To give an address up, delete its line and remove it from the
interface (`ip address del <address>/<prefix> dev <interface>`); to add one, write a line like the others and run
`systemctl restart xpanel-addresses.service`.

### Network and recovery safeguards

The network actions require an active firewall. `network-protect` limits IPv4 and
IPv6 echo requests to 25 per second per source when ping is allowed. It limits new
TCP SYNs on eligible hosting ports to 60 per second with a burst of 120 per source.
SSH and panel ports are excluded. Shared addresses can be affected. `network-disable`
removes these fixed limits and preserves the web settings. Use **Flood Protection**
to review custom network limits, adaptive policies and inactive saved values.

All three changes and a reversal of `flood-protect` share the flood policy and the
firewall confirmation window, including in automatic mode. Check access to xWHM and hosted sites. Open
**Flood Protection** in the initiating xWHM session and select **Confirm connectivity**
within 120 seconds of the change. Without confirmation the server attempts to restore
the previous policy. The assistant cannot confirm it. After confirmation or expiry,
check the effective limits and pending state before choosing **Allow another attempt**
in **History**. That button runs nothing and does not confirm a change; the audit log
keeps the click. A failed host apply or a
revoked original principal can prevent recovery. Resolve outstanding firewall
trials before upgrading.

A timed local copy requires an enabled hourly or daily plan without a custom cron,
a successful regular run over 24 hours old, a fresh disk
reading below 90%, a saved account selection and prior local archives for estimating
capacity. A successful extra copy suppresses repeats for that same missed run.
The local job admits up to 32 accounts, requires a free margin of at least 10% and
1 GiB on each checked filesystem, and budgets 120 seconds. It uses `timeout` and
`prlimit` to cap each archive at twice its previous size, with a 64 MiB minimum
allowance and 2 GiB maximum. DNS and database staging share 2 GiB per account.
It uses the plan's database, mail and DNS choices, excludes control data and external
destinations, and runs no retention. It cannot satisfy the normal schedule.
Archive verification reads the newest standalone local archive within its limits (plain,
gzip or Zstandard) without extraction: 512 MiB stored, 2 GiB expanded, 200,000 members and
60 seconds. Perform a separate restore drill to establish recoverability.

### Approvals, history and rollback

`GET /api/server/ops-assistant` returns the measurements, assessment, action policies,
pending reviews and history. Check `policies` for the grant and mode of each action.
The `actions` list contains only granted operations in `approval` or `automatic` mode.
The following POST operations are relative to that path.

| Operation | Operator contract |
|---|---|
| `policy` | For one action, send the action, mode and current revision. Only conditional actions entering or remaining in `approval` accept the optional boolean `scheduleProposals`. Keeping a saved mode requires an explicit change to that flag. |
| `preview`, `reject` | Queue by action or reject a preview ID. A new review replaces that session's earlier review of the same action. At most 64 reviews can wait. |
| `execute` | Submit the preview ID; the reviewed request names its action. Interactive reviews expire after 60 seconds and require the same session. Conditional worker proposals expire after an hour and recheck the trigger. A changed plan requires fresh review. |
| `run`, `cycle` | Run an automatic action at its current policy revision or evaluate eligible policies once with an empty object. |
| `rollback` | Request a reviewed inverse using the history ID. Both the original and inverse actions must permit execution. Run the inverse through `execute` even in automatic mode. |
| `acknowledge` | Submit the history ID of an unconfirmed outcome to allow another attempt. It runs nothing, asserts no success and confirms no firewall change; the audit log records it. |

For a global `POST /policy` change, send `mode` and a
`revisions` object mapping **every granted action ID** to its revision in the
latest report. Use a selectable profile from the [autonomy table](#choose-the-level-of-autonomy).
The response's `updated` count covers changed policies. Refresh the report and
check `profile` plus the individual policies. If the grant list or revisions
changed, review the new scope before resubmitting.

The report and single-action policy response show `proposalsScheduled`. Changing the mode or schedule
increments the policy revision and revokes related pending reviews, including a Hermes
review whose choice set has changed. Switching back does not revive revoked IDs.
Restoring a previous policy is a new `policy` request, separate from an operational
`rollback`. A suggestion-only policy can still be changed by an authorized root operator.
For conditional approvals, policy history and audit events record `previousProposals`
and `scheduledProposals`. To restore an earlier policy, submit its previous mode
against the current revision. For a conditional approval, review and send the
previous scheduling choice explicitly. Enabling the schedule binds it to the
operator confirming that change. A background Hermes review can queue a
conditional proposal only with the same operator's scheduled approval grant.

The journal binds policy changes and single-use approvals to a server-authenticated
record under the state writer lease. An unreadable or invalid record blocks processing.
Plan recovery before rotating the server secret. The latest 200 entries retain unresolved
changes and active rollback reviews. Check the separate `ops.*` audit events for attribution.
The API records a claim before dispatch. **Running**, **unconfirmed** and **verification
required** block another attempt until a root operator checks the actual outcome.
**Accepted** only indicates submission. Inspect the native job or service for completion.

Rollback is available for a current policy change, log defaults, a quarantined file, a
web connection ceiling and eligible service boot changes with the inverse grant. A
changed target or newer action can invalidate it. Other operations have no general
inverse. Reverting policy never restores a deleted archive or undoes a sent message.

### Measurement and interpretation

Timestamps use UTC epoch seconds. The current request proves API responsiveness.
The host asks xPanel, xWHM and xMail for `/api/health` over HTTPS, one request each, on their
saved names and ports and the panel's own address, so the requests stay on this server. The
answer proves the listener; the certificate it presents gives the expiry and whether it verifies
for that name. An answer of 5xx or none is an outage, a self-signed or wrong-name certificate
calls for attention. The requests run only when the page or a Hermes review reads the summary,
at most once a minute while all three answer, and no timer runs them. They do not prove that the
names resolve or that the ports are reachable from outside.
Missing, future or stale readings cannot pass. Host samples expire after five minutes.
Disk or memory at 90% calls for attention. Disk at 98%, a confirmed outage or an expired
certificate is critical. Agent readiness uses the listening Unix socket independently
of an on-demand process. Only successful regular backup audit events count for backup age.

### Hermes

Hermes needs the `hermes-review` grant and an AI provider in **Server assistant → Settings**.
See [Hermes](operations/hermes.md) for both steps. One possible test grant set is
`XPANEL_OPS_ACTIONS=linux-health,hermes-review,analyze-logs,restart:chronyd.service`.
An automatic policy on `hermes-review` permits periodic reviews within the provider's daily
budget. Setting it to **Suggest only** or **Denied** stops them. Permission to run an operation
always comes from that operation's own policy.

A review sends the health summary, recent authorized numeric observations, the language
and permitted action names with their effects. It sends no raw logs, credentials,
customer records, addresses or command parameters. The
[decision record](decisions/ai-server-assistant.md#hermes) lists what leaves the server.
A policy change after preview invalidates the original scope. The model may choose no action. The API
accepts only a name from the supplied list. Text is inert. Each chosen operation still checks
its own revision, cooldown, outstanding approvals, authorization and applicable trigger.
For a suggestion-only choice, History records `advice.decision` as `suggested`.
No child action or request for approval follows.

A background review cannot borrow an interactive session for a request-only action.
Use xWHM to review such a choice. An operator-initiated Hermes review can delegate
one session-bound action. Consider the effects of every automatic grant before enabling
it. Model advice may be incorrect. The history distinguishes the review from the
separate child outcome. The action may still need independent verification.

Without a provider the timer records no review and a requested one is refused. When the
provider does not answer, the review is recorded as unavailable with its reason. The local
health results and the other rules continue in both cases. Disabling an action separately blocks it
for both the model and manual assistant requests.

### Local verification

Build with `pnpm --filter @xpanel/ui build`. Run `node tests/ui/ops-assistant.mjs` for
a labelled offline fixture, or add `--preview` on a graphical test machine. Use
`cargo test --locked -p xpanel-api ops_assistant` for rules and authorization and
`cargo test --locked -p xpanel-agent --lib -- backup_verification ops_maintenance`
for archive and maintenance tests. With matching local binaries as described in
[Testing](TESTING.md), `node tests/ui/ops-assistant.mjs --rust` uses temporary state
to exercise approvals, rejection, index rebuild, individual policy changes, global
profiles and rollback of log defaults. Run `node tests/ui/ops-assistant.mjs --stage-fixture`
to check Stage access, foreign Origin refusal and concurrent approval consumption.
Two isolated loopback fixtures run their first timer interval in parallel.
One checks an explicit
automatic grant. The other checks startup grants, a first-tick audit and preservation
of **Denied**, **Suggest only** and **Approval** overrides. Neither requires an AI provider or
contacts an installed Stage server. Host-specific operations still need a
separately authorized isolated host test.
