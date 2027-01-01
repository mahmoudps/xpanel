# Server and site migration — design

Owner decision 2026-12-19: migrate one site, several sites or a whole server, with site and server settings, from
every control panel type; linked xPanel servers first, then cPanel, then other panels. The move must be real (no
success on an unknown outcome), professional, fast, and easy for a non-technical operator.

This document is the design of batch 1 (linked xPanel source) and the order of the later batches. It builds on what
exists; nothing here is a second transfer path.

## 1. What exists

- **Transfer sessions** (`xpanel-api/src/transfer_sessions.rs`, `transfer_runs.rs`): states `created → connected →
  inventoried → selected → reviewed → applying → completed | failed | cancelled`; up to 5000 accounts per session;
  conflicts (`username`, `uid`, `domain`, `plan-missing`, `plan`) with per-conflict resolutions; a review digest that the
  run must present; per-account phases `exporting → copying → importing → reconciling` (+ `freezing → syncing →
  cutting-over` for live sessions); per-account rollback of what the destination created; signed manifests (HMAC under
  the caller's token) with size and sha256 of the archive.
- **What a session carries:** the home, databases with users and grants, mailboxes with their hashes, zones, cron jobs,
  served certificates, sites with their PHP settings, the account's own limits (they stand over the plan it lands on),
  and its mail rules: forwarders, domain forwarders, default addresses, filters, vacation messages, autoresponders,
  mailing lists (without their owner password) and spam settings. A rule of a dropped domain stays behind. An account suspended
  on the source is suspended here after its copy. The other kinds of settings an account has (`leftBehind` of the inventory: IP blocks and redirects, Git, team, staging, proxy
  rules, NGINX cache, BoxTrapper, shell access, remote database hosts, response headers and cache paths, running applications and the
  source server's own PHP settings) are named per account in the review, before anything moves.
- **Source routes** on the source server: `GET /api/transfers/source/inventory`, `POST|GET|DELETE
  /api/transfers/source/accounts/{u}/package[/{id}]`, archive download. They need a root API token with
  `lifecycle:read`.
- **Server nodes** (`server_nodes.rs`): pinned TLS and a 365-day link token per direction, scopes `nodes:read`,
  `nodes:write`. The module comment says link tokens carry `lifecycle:read`; the code does not grant it.
- **Configuration cluster** (`config_cluster.rs`): portable configuration sections (`tweak-settings`,
  `update-preferences`, `maintenance-schedule`, `sign-in-policy`) pushed master → member through each section's own
  validator, with the previous content kept for an exact rollback.
- **cPanel import** (`cpanel_imports.rs`, agent `cpanel_fetch.rs`, `cpanel_import.rs`): one archive per import, by
  upload or by SSH (`pkgacct` for one named user, pinned host key, key `/root/.ssh/xpanel_transfer_ed25519`).

## 2. Gaps closed by batch 1

| Gap | Today | Batch 1 |
|---|---|---|
| Source trust | A root API token from the source, pasted by hand | A migration grant on the linked node (section 3) |
| Scope | Client lists every username | `scope: all \| accounts[]`; whole server, several sites or one site in one session |
| Conflicts | One PATCH per conflict | Apply-to-all policies plus per-row overrides, one PATCH |
| Pre-flight | Inventory checks only | Disk per destination filesystem, PHP versions, IP pool, versions; blocking vs warning; re-run at start |
| Throughput | One account at a time, host tasks serial | Pipeline: the source packages account N+1 while the destination restores N; bounded parallelism |
| Progress | No event; page sees phases on the next refetch | Phase and byte progress published on the `state` topic |
| Restart | An API restart fails the run | The run resumes: done accounts stay done, the interrupted one is cleaned up and retried |
| Audit | Session log only | `transfer.run.started / stopped / finished`, `transfer.account.done / failed / retried` |
| Verify | None after import | Per-account checks (section 6), stored as results |
| Retry | A finished session cannot run again | Retry failed accounts; re-sync one account (final delta) |
| Server settings | Only cluster push master → member | Pull the source's portable sections into this server, with diff, validation and rollback |

## 3. Source trust

A linked node does not gain access to the accounts of the other by being linked. Root on the **source** grants it:
*Server nodes → node → Allow migration to this node*, either for a window (24 h by default, at most 7 days) or
always, until revoked (owner decision 2026-12-19: all three ways are offered — window, standing grant, pasted token).
Every grant is revocable and audited on both sides. It mints a token with `lifecycle:read` for the source routes only,
delivered over the existing pinned peer channel and sealed on the destination like a transfer credential. When the
window ends or root revokes it, the source refuses the token. The module comment in `server_nodes.rs` is corrected to
state the real scopes.

The pasted root API token stays for sources that are not linked.

## 4. Session flow (the page `/whm/transfers/server`; the Transfer tool opens the same session for one site)

1. **Source**: pick a linked node; the page shows whether it has granted migration and, if not, what root does there.
2. **Scope**: whole server, or a searchable, sortable account table with select-all; each row shows the primary
   domain, plan, disk, databases, mailboxes and PHP versions. A second panel lists the server settings modules
   (section 7) with a diff count each.
3. **Plan**: conflicts in one table. Policies apply to every row (rename with a suffix, skip, map plan to …, new uid),
   and a row can override. Plans and packages missing here are copied or mapped.
4. **Pre-flight**: blocking problems first, then warnings, each with the fix. Blocking: free space on the
   filesystem that holds `/home` and the database data directory below the selected disk total plus 10 %; an
   incompatible major version; no free IP for an account that needs a dedicated one; an account with PostgreSQL
   databases while PostgreSQL does not run here. Warnings: rights one PostgreSQL user gave another, which do not move,
   DNS of a domain not served by either server, TTL above 1 h,
   mail held at the source, a PHP version an account uses that is not installed here (section 16 says what the
   transfer does about it), a source whose version does not say whether an account has PostgreSQL databases.
5. **Run**: per-account table with phase, bytes copied, elapsed time and ETA; a log per account; stop after the
   current accounts. Defaults are the cPanel ones: live transfer on (the source keeps serving and proxies until DNS
   follows), DNS zones rewritten to this server's addresses.
6. **Verify and cut over**: the checks of section 6 per account; a failed check keeps the account from cutting over
   and says why; the operator can preview a site before DNS moves (hosts line shown).
7. **Finish**: the session closes; the source is never deleted. Its accounts stay suspended (live) or untouched.

## 5. Execution model

- One run per server as today; inside it a pipeline of two stages with a bounded queue: source packaging and copy
  (network bound) and destination import and restore (disk bound). Parallelism defaults by host: 1 account per stage
  under 2 CPUs or 2 GB of memory, 2 up to 8 GB, 4 above; root can lower it. Host tasks keep their lowest CPU and IO
  priority.
- Progress is written through the state store so every change publishes a `state.changed` event; the page subscribes
  as every live view does.
- The session file is the run's checkpoint. After an API restart the panel goes on with the interrupted run by itself:
  moved accounts stay, what the interrupted account left here is removed, and it moves again. It does so at most three
  times per run, and never when someone asked the run to stop or an account reached the freeze of a live move; then the
  run is recorded as failed and waits for a review.
- An interrupted package download goes on from the bytes already here (`Range: bytes=N-`), with growing pauses that
  outlast a panel restart on the source. The signed size and digest are checked on the whole file.
- Every account keeps its own log: each phase with its time, and each failure, earlier attempts included.
- The freeze suspends the account on the source, ends what still runs as it there (a task, a shell, an open mail
  connection) and sends its queued mail on, and only then is the home read for the last time. Its sites answer 503 with
  "This site is being moved", in English and Arabic, and `Retry-After: 60` until the switch. A process that does not
  end, or mail that does not leave the queue, stops the move and the source is asked to revert.
- The scheduled tasks of the copy stay off until the source has confirmed the switch, so no task runs on both servers.
  Those that were on at the source are then switched on. If that fails, the log of the account names it and the
  operator switches them on. A copy that is kept for a review has its tasks off.
- A mailbox gets a new id on the destination; its reply and its spam preferences follow it to that id.
- Before asking the source to freeze, the destination saves the copy's account ID with `recoveryRequired`.
  The guard survives an interruption during the freeze, final sync, verification or switch. A live switch
  requires the host to confirm the final configuration (`applied` or `noop`) and the source to confirm cutover.
- A failed live move asks the source to revert. Only an acknowledged reversal from the frozen stage before
  any cutover request allows automatic removal of the partial copy. After a cutover request, traffic may
  have reached the destination even if a reversal was confirmed. A missing or ambiguous reply also protects
  the copy. The result records `sourceRevertConfirmed` when the worker observed a reversal outcome.
- A manual revert requires a direct root session and a reviewed impact preview. The confirmation stays good while mail
  and files go on arriving on the copy; a changed zone, edge setting or database asks for a new preview. The destination records the pending revert before
  sending it and requires `reverted: true` with `stage: "cutover"` before moving the destination to [Account trash](../operations/account-trash.md). The retained copy keeps changes that were never copied back to the source. An interrupted or
  unconfirmed reversal retains the recovery guard and blocks repeated confirmation.

While recovery is required, the session cannot retry. Check the source's suspension, authoritative DNS,
cached addresses, mail delivery and the destination's account ID. Preserve both sides, compare files,
databases and new mail, and reconcile any writes before starting a new transfer. An absent reply cannot
establish which server received traffic.

## 6. Verification per account

All read-only, run on the destination before cutover:
- **Web**: for each domain, request `/` from this server with the site's Host and SNI, and the same from the source;
  pass when the status codes match, the destination is not 4xx/5xx (401 allowed) and the `<title>` is equal.
- **Databases**: every database exists, its users authenticate, and the table lists match the source manifest.
- **Mail**: every mailbox exists and its message count is within 5 of the source's.
- **DNS**: the zone on this server holds the A, AAAA and MX records pointing at this server's mapped addresses.
- **Files**: file count and total bytes of the home match the manifest.

A check that cannot run is `unverified` with its reason, never `passed`.

### What the destination can verify today

The inventory includes the source IPv4 role only when the saved address pool identifies it.
For accounts using dedicated IPv4, pre-flight checks the mapped plan and counts available root addresses
with the same allocator used at creation. A shortage or unreadable destination pool blocks those moves.
Creation selects a dedicated address again from current state. An unknown source role is a warning.
A maximum TTL above one hour on the saved primary zone's A, AAAA or MX records also warns, as does a
missing TTL. These are stored configuration checks. They do not prove external DNS authority or a host binding.

Both copies are checked before a live switch. The initial web responses from the source stay in memory while it
is suspended. After the final sync and host apply, the destination is probed again against those responses.
A mismatch or incomplete check blocks cutover. A successful live transfer retains
the first verification and reports the final one separately. Archive comparison covers restored members,
including changed members in the final archive. The database check compares the reported loaded names with
the saved, non-trashed destination databases, MariaDB and PostgreSQL. The mail check compares expected logins with email-enabled
service users. The right names alone do not pass: right after a load the host counts the tables of each database and the
rows of each table against its dump, and the messages of each mailbox against what Dovecot opens, with the counts of an
import (`cpanel_import/proof.rs`; `databaseChecks` and `mailboxChecks` of the restore). The DNS check compares imported zones and their A, AAAA and MX records after address mapping.
Missing reads are unverified even for empty lists. These checks do not test database sign-in, compare
the contents of rows or query public DNS.

Web probes run sequentially, primary domain first, for every imported domain (up to 5,000 per account).
Each pass has a 300-second budget per account. A timeout leaves the remaining domains unverified. A source
redirect URL longer than 4,096 bytes is also unverified. Each report includes `webCoverage.total`,
`webCoverage.probed` and `webCoverage.passed`. It saves at most ten individual site details with problems
first. Both passes require complete coverage and matching results before cutover.

### What an archive import proves

An import counts what it restored against the source and keeps one line for each in `result.checks`:

| Kind | Compared | `failed` means |
|---|---|---|
| `files` | The files of the home that were sent and are here; after a sync, every file name of the source | A file is missing |
| `database` | The tables of each database and the rows of each table, its dump against the server | A table or a row is missing |
| `mailbox` | The messages of each mailbox, the source's folders against what Dovecot reads here | Messages are missing |
| `site` | The page of each domain here and at the source, by address and without DNS | The site does not answer here, or answers 4xx or 5xx |

A line that could not be compared is `unverified` with its reason, never `passed`. A site that answers differently is
`differs`. An uploaded archive has no source to ask, so its sites are `unverified` when they answer here. A sync
repeats every check. Files, databases and mail are proven or named: an import with a failed line shows it in the list
of archives, and the report puts it first.

### 6.1 The contacts of the old webmail

One reader serves the move and the conversion (`cpanel_import/webmail.sh` and `webmail.rs` of the agent). It only reads.

| Source | Where its contacts are read |
|---|---|
| DirectAdmin, HestiaCP, VestaCP, Plesk | Roundcube's MySQL database, which its own configuration names; for a DirectAdmin backup that is uploaded, its `email/data/roundcube.xml` |
| cPanel | `~/etc/<domain>/<name>.rcube.db` of each mailbox, and `~/etc/<account>.rcube.db` of the main inbox, from the home that arrived |
| CyberPanel | The `wm_` tables of its own database |
| SnappyMail and RainLoop, on any of these servers | What `application.ini` below its `_data_/_default_` names: a MySQL database, or the SQLite files `AddressBook.sqlite` there (one for all, or one for each user below `storage`) |
| Horde on Plesk | The `turba_` tables of the database that `/etc/psa-webmail/horde/horde/conf.php` names |
| Horde on cPanel | `~/.cphorde/horde.sqlite`, from the home that arrived |

A mailbox with contacts in more than one webmail gets them all.

**Trust.** A webmail's configuration is parsed as text and never run. Only root, `webapps` (DirectAdmin), `hestiamail`
(HestiaCP) or `lscpd` (CyberPanel) may own it and the folders above it, and nobody else may write there; a customer's
file, or one that two users can change, is named and not read. The file is read and the database is asked as that owner,
never with more rights. Only a database of the same server is asked, with fixed `SELECT` statements, a time limit and a
limit on the bytes. Its password goes to the client in the environment, not in an argument, a log or a message. A cPanel
file belongs to the customer: it is opened once, must be a plain file of the account of at most 256 MB, and a private
copy of what was opened is read, for ten seconds at most (`account_database.rs`; the conversion's count uses it too).
One that is damaged, planted, too large or has a journal with changes beside it is named with its mailbox and not read.
The file is opened with `openat2`; a kernel of Enterprise Linux 8 that lacks it needs the system's kernel update first,
and the message says so.

**Whose contact it is.** Roundcube knows a user by name and mail server together. One of another mail server is counted
and stays. The account's own login is its main inbox. Deleted contacts stay out.

**Between reading and writing.** A move keeps the answer in `<import>.webmail.json` beside the import, for root alone;
it goes with the archive when the import is finished or deleted. A conversion keeps nothing: it reads each mailbox where
it lies when the mailbox gets it, 100 contacts at a time; CyberPanel is asked where the conversion moved it. The plan,
the report, the messages and the log hold counts and mailbox names only, never a contact.

**What arrives.** From Roundcube and CyberPanel the whole vCard with every address, number, note and picture, the
groups, and the sender names and signatures of the mailbox itself. From SnappyMail, RainLoop and Horde, which keep a
contact in columns or rows, a vCard made of its names, addresses, numbers, company, postal addresses, web pages,
birthday and notes. Horde's groups come too, and each further address book of a Horde user becomes a group with its
name. The contacts page shows the first address and number of a contact; the others stay in its card. A repeat or a sync
adds nothing twice: the mailbox remembers the number that each contact, group and identity had there
(`webmail-carried.json` in its state, without any text of them). What its user changed or deleted here stays so, and so
a change made on the old server after a contact came does not arrive.

**What does not, each named with its number:** the address books over 24 MiB of an account in a move (the smallest come
first; a conversion has no such limit); a vCard over 256 KiB or one the store refuses, whose name, addresses and groups
come; groups over 256 in a mailbox or 32 of a contact; identities of another address, their Bcc and organization, and a
signature over 20,000 bytes; the settings of the old webmail; the addresses Roundcube gathers by itself (not named for
cPanel); the users with calendars, tasks or notes in Horde; a SnappyMail that keeps its contacts in PostgreSQL or on
another server; the contacts of a cPanel server whose Roundcube uses MySQL, and those of a backup file of HestiaCP,
Plesk or CyberPanel, which does not hold them. Not carried and not named: the picture, logo, keys, tags and phonetic
names of a contact in Horde.

**cPanel's calendar server** keeps a webmail user's calendars, task lists and address books in
`~/.caldav/<user>/<collection>/`, one `.ics` or `.vcf` file for each entry as the device sent it, and their names and
colours in `.metadata`. The user is the mailbox, or the account's login for its own inbox. After the contacts of the
webmail file the same loop brings these files into the mailbox:

- The default calendar comes into the default one here, each other calendar or task list into one of its own with its
  name and colour. The contacts of all address books come into the one address book that xMail shows; those of a further
  address book get its name as their group. A vCard that is a group of others becomes a group.
- A file with several entries is split, and an entry without a UID gets one, because the store here takes neither. An
  entry it refuses for its form (a repeat rule that is none, say) comes with its title, time, place and text.
- The mailbox remembers each entry by its file name there. A repeat adds nothing twice, and what its user deleted or
  changed here stays so.
- An empty file is no entry: cPanel leaves one behind when it refuses what a device sent.

It does not bring the files attached to entries (`<name>.cpd/`), the shares between users (`.sharing`), and the entries
of a user who has no mailbox. The review and the report name each with its number (`webmail-calendars-not-imported`). A
file that is damaged, over 4 MiB or no plain file of the account is named with the mailbox; so are those over 50,000
files or 256 MiB of one mailbox. All files stay in the home.

**In a conversion** a mailbox that lacks a contact which was counted before the cutover fails the verification, and so
does a count that this server cannot make (no room for the copy). The parts above do not, and neither does a webmail
file or database whose contacts cannot be counted through a fault of its own: it is a check `not probed` with its
mailbox. The count reads every row and every calendar file that the reader will ask for, with the same code, so what is
counted can also be read. A calendar entry that was counted and is missing here fails the verification as well. The
files of SnappyMail, RainLoop and cPanel's Horde are read but not counted, so a contact missing from them does not fail
it.

**Tried.** The statements ran against MariaDB 10.6 and 11.8 with Roundcube's own tables. The form of `~/.caldav` is the
one that cPanel 11.138 gave the entries, tasks and contacts that its own service took; what the store here answers to
such entries was tried with Radicale 3.1.8, 3.3.3 and 3.9.4. The reader's script ran on a server with Plesk 18.0.83 and
took the contacts and groups that its Horde 5.2 had made, and those that the address book of SnappyMail 3.3 had put into
MySQL, into one file and into a file for each user. **Not tried:** a contact that a panel's Roundcube made, a further
calendar, a share or an attachment that cPanel made itself, a `~/.cphorde` from a cPanel server, a RainLoop, and a
CyberPanel that is asked after its folder moved. The place where a panel puts SnappyMail's data is not confirmed on a
server.

### 6.2 Mailing lists

A list moves with a move and with a conversion, not with a sync, which brings files, mail, databases and contacts only.

| Source | Where its lists are read |
|---|---|
| cPanel | Mailman 2.1's `config.pck` of each list: below `mm/` and `mms/` (suspended) in a backup, or `/usr/local/cpanel/3rdparty/mailman` on the server |
| Plesk | The members and owners in the backup's description, and on the server itself also Mailman's `config.pck` of each list |
| DirectAdmin | Majordomo's files of the domain |
| HestiaCP, CyberPanel | They have none |

`config.pck` is a Python pickle, a small program that can start others. It is never loaded as one: `mailing_lists.rs`
knows only the operations that build numbers, texts, lists and dictionaries, runs no function and makes no object, and
stops at fixed limits. A list whose file it does not take is named (`mailing-list-skipped`) and made again by hand.

**What arrives:** the address; the members who got messages; who may write (all, members, or each message waits);
whether people may join by themselves; the owners and moderators as moderators; the members whose messages wait; the
senders that are let through, held, refused or dropped; what happens to the message of a stranger; the size limit and
the two notices.

**What does not, each named with its list:** digests, the subject prefix, the text above or below a message, the address
replies go to, a hidden sender, the wait for each new member, sender rules that are patterns, members who had switched
delivery off, the old messages, and the administrator password. A list that was off holds every message here. Without
the file of rules a Plesk list takes messages of its members and holds the others. A list over 1,000 members is not
imported.

**Tried.** Three lists made with cPanel's own programs came whole from the backup that cPanel's `pkgacct` wrote. Plesk
18.0.83 on Ubuntu 24.04 offers no Mailman component: there the export took a list whose record and file had been put in
place by hand. **Not tried:** a Plesk server that runs Mailman, and a list read from a cPanel server that is converted.

### The report of what is left by hand

**Download the report** on an import, or **Report of all accounts** above the list, saves one HTML file from
`GET /api/transfers/cpanel-imports/report` (`?id=` for one import). It names for each
account, first, any file, database or mailbox that did not arrive, then the result of the checks, then the work a
person has to do: permissions, settings and services that have no equal here, each group with the page where it is
done and a box to tick. The applications of an account stand there by name, each with what runs it here (14.12). A
notice the report has no group for is listed under its own words, so nothing is
left out. When an account in it has mailboxes, it says before the accounts that mail programs outside cannot send to
this server yet, as long as they cannot, and the step that ends it (`mailClosed`). The file opens without the panel and
prints.

### Mail that is not in Maildir

cPanel can keep a mailbox in mdbox. The archive reader moves such a store to `~/.mail-stores/<domain>/<mailbox>`, and
Dovecot reads it into the mailbox (`doveadm sync -1 -R`), which a repeated run does without duplicates. The messages
are then counted in both, because `doveadm` also ends well on a damaged store. The store stays for a later sync, which
sends only what changed; the report names it for removal after the last one. Messages cPanel compressed are read
through Dovecot's compression plugin, which every mail server the panel sets up loads.

## 7. Server settings

The source exposes its portable sections read-only to a granted node (`GET /api/server/nodes/peer/config/export`).
This server shows a per-module diff, applies the chosen modules through the same validators as the configuration
cluster, keeps the previous content and offers an exact rollback. The sections are one table,
`xpanel-api/src/portable_settings.rs`: tweak settings, update preferences, maintenance schedule, sign-in policy,
feature lists, plans, PHP defaults (version, `php.ini` values per version, pool values), web server defaults, mail and
spam settings, backup schedule and retention, branding with its images and default theme.

- Feature lists and plans join by name: the source's row replaces the row of the same name and the rest stay. A plan is
  refused when its feature list is neither here nor chosen with it.
- Sections the host renders are applied before the answer. When the host refuses them, every chosen section goes back to
  what it held and the host is applied again.
- Not portable: the mail relay and its password, mail certificates, per-domain routing, greylisting and sender limits,
  backup destinations and account selections. The schedule keeps this server's own destinations and accounts.
- Firewall rules and address lists travel with the firewall page's export and import, because every change there waits
  for a confirmation and reverts without one.

## 8. Later batches

- **Batch 2, cPanel over SSH**: enumerate accounts (`whmapi1 listaccts`) through the existing SSH fetch; one session
  per source with many accounts; packages and feature lists; WHM settings read from the source's own files and
  mapped setting by setting (section 12), unmapped settings listed as not transferred.
- **Batch 3, other panels** (DirectAdmin, Plesk, HestiaCP, CyberPanel): one archive reader each, the same import
  record, review, build and restore (section 13), from an uploaded backup or over SSH (section 11).

## 9. Tests

- Unit: scope selection, policy resolution, pre-flight rules, pipeline scheduling, resume decisions, verification
  comparisons, grant window.
- Feature (API with a fake agent and a fake source): whole-server session from a granted node; a revoked grant
  refuses; resume after a simulated restart; a failed verification blocks cutover; settings diff, apply and rollback.
- Journey (`slow`): one per flow on the lab pair of servers.

## 10. Delivered in batch 1 (2026-12-19)

Built and covered by feature tests in `rust/crates/xpanel-api/tests/phase4b_contract_rbac.rs`:
- Source trust: a grant per linked node for 1 to 168 hours or until withdrawn, from the page `/whm/transfers/server`
  on the source; withdrawing revokes the token and tells the peer. A node with no live grant is refused as a source.
- Session from a node: discovery, selection of one, several or all accounts ("Select the whole server"), conflicts
  answered one by one or together (`resolve-many`, applied atomically), the review digest.
- Pre-flight, run again at start: free space for `/home` and the staging folder (added together on one mount), PHP
  versions (a notice, section 16), the xPanel major version. An unreadable fact is a warning, never a pass.
- Run: per-account phases published live, a `verifying` phase after the restore, per-run and per-account audit
  entries, retry of the accounts not moved after a failure or stop. A live move does not cut over a failed check.
- Verification: files, databases, mailboxes and DNS zones against what was copied, and the primary domain requested
  from this server and through public DNS; a check that cannot run is `unverified`.
- Server settings: the portable sections (section 5) compared one by one, taken only when the source is unchanged
  since the preview, through the configuration cluster validators, with an exact rollback of the last take.

Each account of a run shows its package size once it is exported and when its current phase began. While it copies,
the agent's fetch task reports the bytes written so far (`received`), the run records them as `copied`, and the page
shows the copied share and the time left at the speed so far.

The next batch added overlapping downloads and restores. Automatic resume, the log per account and the settings
sections of section 7 came on 2026-12-20.

## 11. Delivered in batch 2, first part (2026-12-19)

- During a browser upload, the Transfer tool displays the bytes acknowledged by each chunk response and the
  corresponding percentage of the selected file. The last response starts inspection. An unexpected archive ID,
  byte offset or phase stops the upload. Refresh the archive list before retrying an unconfirmed request.
- SSH fetches can be queued. A fetch, an inspection, an import and a sync each run as a job of the host
  (`restore.cpanel-import.fetch`, `.inspect`, `restore.cpanel-import`, `.sync`): HTTP `202` names it, and the page and
  `xwhmapi` follow its meter. A group fetch answers its records, and each archive has its own job in the jobs list. The
  record keeps its states beside the job. A job shows bytes of a total only where the total is known: the copy of a
  finished archive, its digest and the read of its contents; an export, a streamed home or a cPanel download has none.
  Batch counts cover accepted requests. Check for `imported` to confirm restoration and use the last sync time or sync
  error to check a later sync.
- Root enters the source host and SSH port in the Transfer tool. Compare a scanned fingerprint with the source
  before trusting it. The transfer key must already be authorized there. `POST /api/transfers/cpanel-imports/ssh`
  without a fingerprint only asks for the host key. A scan is a connection that never signs in, and OpenSSH 9.8 and
  later shut an address out for up to ten minutes after a few of them: the key types are asked for one after the
  other up to the first that fits, and the key is kept with its host and port
  (`/var/lib/xpanel/transfer-known-hosts`), so later calls scan nothing. The file alone makes no key trusted: each
  call names the confirmed fingerprint. Another key on the source, and a source that closes the connection, are
  errors of their own. `POST .../ssh/accounts` with `host`, `port` and `hostKeyFingerprint` reads
  the operating system, panel, tools, free space and account inventory over pinned SSH. A cPanel source supplies
  domain, plan, disk and suspension through `whmapi1 listaccts`. An xPanel source uses the server transfer tab.
- A DirectAdmin, Plesk, HestiaCP, CyberPanel or aaPanel source lists its own accounts (a subscription on Plesk, a
  website on CyberPanel and aaPanel). An account whose name cannot be passed on safely is named (`source.unlisted`), and
  so is a panel this server does not read (`source.otherPanel`). Each is sent as a stream in the layout of that panel's
  own backup, which is not run, because it leaves much of an account behind (14.5), and is read by the same archive
  reader as an uploaded backup (section 13). The accounts of Virtualmin and CloudPanel come from the settings of their
  services with the panel's records beside them (14.11). `user` is the name the account gets here, made from its login or
  its domain. `sourceAccount` is its name on the source.
  HestiaCP and DirectAdmin count an account's disk in a nightly job; until it has run the home is measured.
- Changing the host or SSH port clears the trusted key, discovered accounts, packages and settings. A new scan
  requires fresh key confirmation. Changing the fingerprint or inspecting the source again clears the previous
  selection and review, even if the usernames match. The source controls stay locked during a request. A missing
  port or a value outside the integer range 1 to 65535 prevents inspection. After building the UI, run
  `node tests/ui/transfer-source-selection.mjs` to exercise two synthetic sources offline.
- Select 1 to 50 accounts. Send the pinned endpoint and `cpanelUsers` (or `cpanelUser` with optional
  `targetUsername`) to `POST .../ssh`. The response previews the accounts in fetch order with a method for each,
  a worker count, warnings, blocking checks and a digest. Review it, then repeat the same request with that digest
  as `reviewDigest`. The server rechecks the inventory. Changed selections, domains, databases, methods or checks
  require another review; a size that changed alone does not, as a site in use writes all the time, and every check
  measures it again. Only an approved plan without blockers creates queued records. Each archive still needs inspection
  and separate approval before an account is created here.
- The queue takes the smallest known accounts first. It uses two slots only when both servers have at least four
  CPUs and 8 GiB RAM, sizes are known and the source has space for two exports. Each server needs a 256 MiB reserve. The destination also needs the estimated total plus 10 percent, because an archive goes when its account is in place, and room for the largest account of known size twice more: the copy its home is unpacked from, and that home beside its archive. Where `/home` is a disk of its own, the homes are checked there (`homeSpace`). This counts one restore at a time; each restore checks its own room again when it starts.
  Missing tools, unknown free space, insufficient storage and accounts over the import limit block approval, and the
  refusal names each check with the space it needs and finds, and what to do.
- A move, a fetch that also imports, needs free memory here (`memory`): 18 MiB for each chosen account, because its PHP
  service keeps running while nobody visits its sites, and a reserve of 128 MiB. Swap does not count: an account with a
  memory limit may not use it. A fetch alone is not checked: it starts no service.
- A source that refuses the sign-in names the missing transfer key and the file it belongs in. A read of the source that
  fails for another reason tells what SSH or the command said.
  The review shows the required free space here (`stagingRequiredBytes`), including the reserve. It checks free space again at approval. A queued account can be removed before
  its turn. A panel restart records unfinished fetches as failed.
- WHM reports rounded usage. A missing, zero or unreadable account size stays unknown (`diskBytes: null`).
  For each unknown size the destination check counts 50 GiB before adding the margin. A batch with unknown sizes runs one account at a time if it fits. Select fewer
  accounts or refresh the source measurements if it does not. This checks capacity without reserving blocks.
- On a server without a panel, the plan uses the apparent size of each site and the reported data and index
  sizes of its databases. A measured empty database contributes zero. If a selected database has no
  usable size, review blocks with `databaseSize` because its uncompressed dump uses space on the source.
  Check its statistics or leave it out and review again. Unselected databases do not affect the calculation.
- A cPanel account is `pkgacct --skiphomedir` for its settings and databases and a separate stream of its home, read
  by root: `pkgacct` leaves out the files the account itself cannot read. The source sends the home with tar, so the reader
  sees every link, mode and special file as it is and names the ones it cannot keep; no second copy is made on either
  server. A failed stream is reported with the last words of its command. The source must have space for settings and
  database dumps. The archive part is checked against the source's SHA-256. The whole archive goes
  through the upload reader and the restored files are compared individually.
- With no detected panel, the accounts are the ones the settings of the server's own services make (14.11): the review
  comes at once, with nothing to enter. Beside them the source lists owners with UID 1000 to 65533 who own both
  `/home/<user>` and a `public_html` that no web server there is seen to serve; every other user with such a folder is
  named (`source.unlisted`). Enter a domain for each of these sites and explicitly choose MySQL or MariaDB databases from
  that owner's prefix. The request adds `sites` keyed by username, each entry holding `domain` and `databases`.
  An empty list copies files alone. An unavailable database inventory is shown as a warning. The source rechecks
  ownership, exports only the selected databases through its local socket, and reads only `public_html` as its
  owner. Create database users here and update the application configuration after import. No shell, mail, grant
  or other home data is included in this method.
- Use **Sync changes** on an account fetched over SSH before cut-over. It copies fresh dumps of the databases
  in the original transfer and every home file whose name is missing here, or whose size, time or link target
  differs, whatever its date (`cpanel_import/home_list.rs`). A file whose content changed while its size and
  its time to the second stayed the same looks unchanged, as it does to rsync; save it again at the source to
  send it. A date alone does not show a file unpacked from an
  archive, copied with its date or renamed with its folder. tar lists both homes with the options that pack
  them (`--file=/dev/null`, which reads no content), this server compares the lists, and a second tar on the
  source packs the names it is given. The source needs GNU tar 1.24 or newer (EL 7 has 1.26) and is not
  written to outside the private export folder. The sync stops before the restore when a home file that it would
  replace (by its change time, which an unpacked file with an old date has too) or a table of an imported database (by the
  time of its file after `FLUSH TABLES ... FOR EXPORT`; `UPDATE_TIME` is lost at a restart) was written here since the
  last copy, and names them. It also stops when the end of the last copy is not known.
  With `replaceChanges` it goes on: such a file gets the source's version, the `files` line names it, and this
  server's version is not kept. An `.htaccess` or a `.user.ini`
  that only comes with the other one of its folder is named too, unless what differs is a block of this panel. A
  file is compared by its name, size and time in whole seconds, as an archive holds them, so
  one replaced within the same second by another of the same size is not seen as changed.
- A message keeps its name in a Maildir until its flags: one that was read, flagged or taken out of `new` is
  the same message and is not sent again. Flags that changed at the source are set here by a rename.
  Dovecot's own files in a mailbox are not compared; one that is newer than the last copy comes along.
- The old panel's leftovers that the import put into the account's trash are not compared either. One that is
  newer than the last copy comes along, into the same trash item, so that a single copy lies there however many
  syncs run. An item that was purged or restored since gets a new one; no other item is written to.
- After the restore the names at both ends are compared again. A file of the source that is not here makes
  the `files` line `failed`, with the first names. A file that was here at the last copy and that the source no
  longer has is counted and named on a line of its own (`differs`). Nothing is deleted: remove what should not
  stay. Logs, caches and the files this server writes are left out of that count. A table deleted on the
  source stays here too. A folder here where the source now has a file or a link stops the sync before the
  restore, with its name.
- Files are extracted as the account and compared. Certificates stay as the import placed them. Uploaded
  archives have no source to sync from.
- Every restore and sync uses the account ID recorded by the import. The agent checks that ID against
  the destination username before staging and again immediately before extraction. A replacement account
  using the same username cannot receive the archive even after approval to retry a partial sync.
- The archive size, SHA-256 and `archiveSourceStartedAt` identify the last received archive. The source clock
  is read at the start of the export, in whole seconds. A second export in the same second is valid.
  A missing or earlier clock stops the sync before extraction. Only a verified restore advances
  `sourceFetchedAt`, the cutoff for the next export, in the same write as `lastSync`. A failed fetch or
  a confirmed refusal before extraction (for example, mailbox quota) can be retried from that cutoff after
  correcting the cause.
- If the agent may have started extraction, the import record shows an unconfirmed sync outcome and
  `syncReviewRequired: true`. This includes losing the reply, or restarting the panel or the agent during a sync.
  Keep the source authoritative. Verify the previous job has stopped, preserve any new destination mail,
  and compare the home, mailbox and databases with a verified pre-sync copy. Reverse any partial changes
  before retrying. Replaying a partial copy can duplicate imported messages or overwrite newer data.
  If recovery cannot be verified, do not retry or cut over. **Review before retry** states this risk, and
  **Retry sync** starts the retry. Root can also submit `PATCH /api/transfers/cpanel-imports/{id}` with
  `action: "sync"`, the current `expectedRevision` and `reviewedPartial: true` only for that reviewed record.
  This retries from the last successful cutoff. It does not mark the interrupted attempt successful.
- A PHP version keeps working: each domain runs the PHP version it ran on the source when this server has PHP-FPM
  for it. A version this server does not run is named in the review with its domains; an import that goes ahead
  runs those domains on the nearest installed version and lists them under `phpFallback` in the result
  (section 16).
- Every archive that is ready and has no conflict can be imported with one plan in one action; each import is its own
  request, and a refusal is reported without stopping the others.
- The plan can be "the plan the archive names": the plan of that name here, or a new plan made from the archive's
  disk, bandwidth and counts over this server's defaults (a value the archive does not state keeps the default). A plan
  made for an import that does not happen is removed again.
- Before anything is saved, the chosen plan is checked against what the import makes: addon domains, alias domains,
  subdomains, mailboxes, FTP logins (a mailbox with an FTP folder counts) and databases. A plan too small is refused
  with every count it lacks (`plan default cannot hold this account: addonDomains 8 > 5; …`, `LIMIT_EXCEEDED`,
  `planShortfall` in the detail). With "the plan the archive names" nothing is refused: an account that holds more
  than its plan allows, because the limit was lowered later, keeps what it holds and gets that count as its own
  limit. Without this check the store refused only the record that crossed the cap, after the
  records before it were saved, and named only its own count: a cPanel account with 8 addon domains, sent to a plan
  here of the same name with 5, failed with `addonDomains limit exceeded (used 5, adding 1)`.
- A disk quota counts blocks, not the sizes of files: 400,000 small files take about 1 GB more than their sizes add up
  to. The reader counts the 4 KiB blocks of every file and folder (`home.usedMb`). A limit below that rises to what is
  used and a tenth more, at least 1 GiB (`home.roomMb`), and the review names both values (`disk-limit-raised`): an
  account at its limit still shows its pages, and takes no file, no session and no letter. xPanel has no limit on the
  number of files.
- A source that sets no limits, as aaPanel and a server without a panel, states each one as `unlimited`: disk, traffic,
  memory, CPU time, processes and the counts of a plan. The account has none here either, and the review says so in one
  line (`no-limits`). They are the account's own: a plan `default` that is made for it has the limits of this server.
- A cPanel source's packages are listed over the same pinned SSH connection (`POST /api/transfers/cpanel-imports/ssh/packages`,
  `whmapi1 listpkgs`), each with its disk, monthly bandwidth and counts and whether a global plan here already has its
  name. Root picks packages and makes plans from them (`POST .../ssh/packages/import` with `names`, 1 to 200): the
  limits are read again from the source, so a plan carries the package's own values; a name a plan here has stays that
  plan. Values the source does not state, forwarders and PHP workers keep this server's defaults.
- A database user keeps its password: the `mysql_native_password` hash in `mysql.sql-auth.json` moves as it is
  (the `localhost` entry first), so the site's own configuration still connects. A user with another plugin or no hash
  gets a new password and the review says so. The hash stays in the import record for the build and is removed from
  every answer a page reads. Database names keep their capitals, as on cPanel (PostgreSQL names stay lowercase); a name with `-` or `.` stays as it is too. A name outside the account's prefix stays as the source wrote it (section 17).
  cPanel grants each user the source server's own name (`meta/hostname`) and address (`IP` in the `cp` file) beside
  `localhost`; the database is local here, so those grants become `localhost` and the review does not list them.
- Mailboxes and FTP accounts keep their passwords too: a SHA-512-crypt hash from `etc/<domain>/shadow` or
  `proftpdpasswd` is what Dovecot and Pure-FTPd read here, so it moves as it is; another scheme gets a new password and
  the review says so. FTP logins on the account's domains are created with their folder relative to the home; the
  account's own login and its log login are the account itself, and a login with a folder outside the home is left out
  with a line in the review. An FTP login that is also a mailbox becomes FTP access on that mailbox when both have the
  same password; with another password the mailbox stays mail only and the review says to grant FTP after the import.
  Hashes never reach a page.
- The account keeps its panel password: the SHA-512-crypt hash in the archive's `shadow` is kept in
  `moved_password_hashes` beside an argon2id password nobody knows. Sign-in checks it only when argon2id does not
  match; the first sign-in that matches stores the password as argon2id and removes the moved hash, and any password
  set here removes it too. Another scheme means a new password, and the review says so.
- A domain's DKIM key moves too (`domainkeys/private/<domain>`, an RSA key of at least 2048 bits), so mail keeps
  signing under cPanel's `default` selector, which the imported zone already publishes: no DNS change before or after
  the cut-over. The key never enters the plan or the import record; the restore leaves it in
  `/etc/opendkim/keys/<domain>/moved.json` (root, 0600), and OpenDKIM's reconcile, the only writer of the signing
  tables, takes it in place of a key it made meanwhile. A domain without a usable key gets a new one, and the review
  names it when the domain has mail at the source (a mailbox, a forward or a list) or a DKIM key in its DNS.
- cPanel internals (the `access-logs` link, bandwidth and SSL storage files, `cache.json`, the empty `psql` folder,
  `addons`) are skipped. The archive review lists the source panel directories that can be moved to Trash.
- A move between xPanel servers cut off by a panel restart is read back as failed. A retry of an ordinary partial
  copy removes it only when the account still has the ID the run recorded. A live copy requiring recovery blocks
  the retry as described in section 5.
- The verifier requests `http://<site>/` for each imported domain, following redirects on this server and on the source
  server itself (by its panel host, whatever the names point at now). Each is `passed` only with the same status,
  the same final address after redirects, the same title and a size within half to twice the source's; otherwise it
  `differs`, and an error here `fails`.
- A run keeps two accounts in flight: the next account is packaged on the source and copied while the one before it
  is built, restored, checked and cut over here. Building here stays one account at a time, so plans made for a run
  are made once and the server restores one account at a time. The host keeps two queues for this: one download at
  a time, and one write at a time (restore, package, home changes), so a large next account never holds up the
  restore of the one before it.

## 12. WHM server settings from a cPanel source (2026-12-19)

Root reviews a cPanel server's own settings before anything changes here ("Review the source server settings" on the
Transfer tool, `POST /api/transfers/cpanel-imports/ssh/settings`), over the same pinned SSH connection and transfer
key as the account fetch. The agent (`cpanel_fetch::server_settings`) only reads: `/var/cpanel/cpanel.config` (Tweak
Settings), `/etc/wwwacct.conf` (basic setup), every file in `/var/cpanel/features` (feature lists),
`whmapi1 php_get_system_default_version` and the defaults its database server names. The API (`cpanel_settings.rs`) maps each setting; every item carries this
server's current value, the value from the source and one state: `change`, `same`, `blocked` (mapped, but this server
cannot take it now, with the reason) or `not-mapped` (with the reason). Reasons are served in the reader's language.

| cPanel | Here |
|---|---|
| `NS`, `NS2`, `NS3`, `NS4` | Server settings, nameservers |
| `CONTACTEMAIL` | Server settings, contact email |
| `TTL` | Server settings, default DNS TTL |
| System PHP version (`ea-php81`) | Default PHP version (`8.1`); blocked until this server runs PHP-FPM for it |
| `mycnf_auto_adjust_maxallowedpacket` + `mycnf_auto_adjust_openfiles_limit` | Tweak `sql.autotuneLimits` (both must agree: one switch sets both here) |
| `mycnf_auto_adjust_innodb_buffer_pool` | Tweak `sql.innodbBufferPoolByRam` |
| Default collation and SQL mode of its database server | Tweaks `sql.defaultCollation` and `sql.defaultMode`; blocked once a site here has a database, and when the database server here does not know the value |
| Feature list `<name>` | Global feature list of that name, made or updated |

- A feature list maps by feature: each cPanel feature with an equivalent names the tools it turns on here (the table
  `FEATURES` in `cpanel_settings.rs`, checked against the tool catalog by a unit test). A tool is off here only when
  every feature it is mapped from is off on the source. Tools no cPanel feature maps to keep their state in a list
  that already exists here; features with no equivalent are named on the item as `notMapped`.
- Not mapped, with the reason shown: cPanel's `disabled` list (it turns features off for every account; here each
  plan's feature list does that), `HOST`, `ADDR`, `ADDR6`, `ETHDEV` and `NSTTL` (they name the source server itself),
  `api_shell` (the API explorer switch here covers root too), `maxemailsperhour` (the hourly limit here only flags
  domains in the sent-mail report), and every other key of both files ("this server has no equivalent").
- Root takes chosen items (`POST .../ssh/settings/apply` with `digest` and `items`): the source is read again and the
  whole review, this server's values included, must have the digest root reviewed, or nothing changes (409). Only an
  item in state `change` can be taken. Feature lists are written first, then Tweak Settings through their own save,
  then the server settings in one save through the server settings validators, and the change is applied to the host;
  when the host refuses, the server settings are put back.
- Packages stay with the package list (section 11). A plan made from a package uses the global feature list the
  package names when one of that name is here, so taking the feature lists first keeps each plan's features.
- No rollback is kept: each item shows the value it replaces, and every setting stays editable on its own page.

## 13. Delivered in batch 3: other panels (2026-12-19)

An uploaded account backup from DirectAdmin, HestiaCP, Plesk or CyberPanel goes through the same import record,
review, build and restore as a cPanel archive. Nobody picks the panel: the agent reads the archive's first bytes
(plain tar, gzip or zstd; zip and `openssl`-encrypted files are refused with their reason) and the names of its
entries, and hands the archive to one reader per panel (`xpanel-agent/src/cpanel_import/{directadmin,hestia,plesk,
cyberpanel}.rs`). Each reader writes the plan cPanel's reader writes, with `format` naming the panel; the review
names it ("Source panel: HestiaCP"). The upload accepts `.tar`, `.tar.gz`, `.tgz`, `.tar.zst` and `.tzst`. Archives
inside the backup (a site, a mail folder, a dump) are read in the same pass with the same limits on size, entry count
and paths as the outer archive: no path leaves the home, no write goes through a link, a link that points outside the
home is not created (`symlink-escape`). A link written as an absolute path into the account's home at the source
(`/home/<user>/…`, `/home2/<user>/…`, a Plesk `/var/www/vhosts/<domain>/…`) is written relative to its own folder,
so it reaches the same file in the home here; it is checked like any relative link after that.

A site that sent every visitor from HTTP to HTTPS does so here too (`forceHttps`), once it has a certificate:
cPanel's `ssl_redirect` in the domain's userdata, HestiaCP's `SSL_FORCE`, Plesk's `sslRedirect` and DirectAdmin's
`force_ssl` are read where the source holds them; CyberPanel keeps its redirect in `.htaccess`, which moves with the site.

Passwords move only where this server reads the hash as it is: SHA-512-crypt, bcrypt and yescrypt for the account,
mailboxes and FTP (14.8), MD5-crypt for mailboxes alone, and `mysql_native_password` for database users. A plain
password is hashed as it is read. Any other scheme (scrypt, a Plesk symmetric password, MD5-crypt for the account and
FTP) gets a new password and the review names it. Every source address in a database grant becomes `localhost`;
another host is carried when every database user of the account had it (14.7), and otherwise the review names it with its
users (`remote-mysql-hosts`). Cron jobs arrive paused, as from cPanel.

| Panel | Moves | Does not move |
|---|---|---|
| DirectAdmin (`user.<reseller>.<user>.tar.gz`, `.tar.zst` or `.tar`) | account, package name, limits, contact and suspension from `backup/user.conf`; its `$6$` password (`backup/.shadow`); domains, pointers (an alias, or a redirect for one that redirects), and subdomains with the folder and PHP slot of their own (`domain.subdomains.docroot.override`), each served from the folder the web server or the domain's own text (`domain.cust_*`) names (14.11); the home (`backup/home.tar.gz` and `domains/`); databases (`<db>.sql`, also compressed), their users, hashes and grants (`backup/<db>.conf`); mailboxes with their mail (`imap/`), `$6$` passwords and quotas (`email/quota` in bytes, or Dovecot's `userdb_quota_rule` in `email/passwd`); FTP accounts with their folders and `$6$` passwords (`ftp.passwd`, `<login>@<domain>=passwd=…&path=…`); the PHP version of each site's slot (`php1_select` with the releases of the server's `options.conf`, else the first slot's from the `PATH` DirectAdmin writes into `crontab.conf`) and the PHP settings of its domain (`domain.php.ini`); forwarders and the catch-all (`email/email.conf`); the account's own inbox `~/Maildir` as the mailbox `<account>@<main domain>` when it holds a message; autoresponders and vacation messages (`email/reply/`); Majordomo lists; mail filters (`email/email.conf`, a filter of each mailbox of the domain) and Dovecot's Sieve scripts; DKIM keys under the selector whose record holds them; mail routing of a domain whose mail is elsewhere (`local_domain=0`), and the mail of a pointer, which its domain takes; zones, those of the pointers included; certificates; cron | the version of another PHP slot when the archive comes without the server's own records (those domains run on the default version and the review names them); the files HTTPS showed from a real `private_html` folder (they stay in their folder and the review names them); `open_basedir=OFF`; the spam rules of the domain; the copy of each automatic reply |
| HestiaCP (`<user>.<date>.tar`) | account, package, contact and limits from `hestia/user.conf`; web domains with aliases, custom document roots and PHP version; each site's files; databases (MySQL) with users and hashes; mailboxes with mail, quotas and `$6$` passwords; aliases, forwarders and catch-all; DKIM keys under their selector; zones; certificates; FTP accounts of a site (renamed `<name>@<domain>`); the account's and the FTP accounts' passwords (yescrypt or `$6$`); cron; the time to live of a zone (`dns.conf`); mail routing of a domain that has no mail here and an MX record elsewhere; the rest of the home (`user_dir/`) | PostgreSQL databases; a database whose name no dump file can hold (named); the forwarders of a mail domain that was switched off (named); `RATE_LIMIT` and `REJECT` of a mail domain; a forwarder without a copy keeps one here (`FWD_ONLY`, named); suspended state; the main domain, which HestiaCP does not mark (the first web domain is taken and the review says which) |
| Plesk (one subscription's backup, `.tar` with `.tzst` or `.tgz` parts) | the subscription's domain, its sites and domain aliases; the web space (logs left out); databases with users and `crypt` hashes; mailboxes with mail, quotas, filters and autoresponder (14.5); forwarders; mailing lists (6.2); FTP accounts (renamed `<name>@<domain>`); scheduled tasks, which arrive paused; zones with the DKIM key of a domain; password-protected directories; certificates; hashes and plain passwords, which are hashed as they are read | a backup of a whole server or of several subscriptions (each is imported from its own backup); zip exports and split backups; web users; the quota of an FTP account (named); the service plan's name, which only a stream has (its limits come along); symmetric passwords |
| CyberPanel 2.4 or later (`backup-<domain>-<date>.tar.gz`) | the website and child domains with PHP versions (`meta.xml`); the owner's panel password when it is a bcrypt hash this server checks (a password set since CyberPanel 2.4.8; an older one stays salted SHA-256 at the source until it is set again, and needs a new password here) (`userPassword`, kept as `{BLF-CRYPT}`); the whole site folder; databases with users and hashes; the main domain's mailboxes with mail, filters and autoresponder (14.5); domain aliases; DNS records; certificates | backups from versions before 2.4 (refused with how to make a new one); forwarders, FTP accounts, cron jobs, the site's suspension, the mailboxes of child domains and DKIM keys, which the backup does not hold; what each database user is granted (every user it names gets all privileges on its databases, and the review names them: `grants-not-in-backup`); routines and events, which its dumps leave out (`database-objects-not-dumped` names each dump); mailbox quotas (`mail-quota-unknown`); the owner's key to the old panel's API (`token`), which is never read. One notice (`not-in-backup`) names what this backup could have held and does not; a transfer over SSH carries all of it but the DKIM keys and quotas (14.5). An FTP password arrives when the source keeps it as SHA-512, which CyberPanel does on Ubuntu 22.04 and later and on Enterprise Linux 9; elsewhere it is plain MD5, which this server does not check, and `ftp-password-not-kept` asks for a new one |

Each reader also lists the old panel's leftovers in the plan's `cleanup` (`kind` `file` or `dns-record`, `target`
a home path or `<name> <type>`, an English `reason`, `selected: true`), for the review to offer removing after the
restore: DirectAdmin's `domains/<d>/stats` and its `private_html` link to `public_html`, its `localhost` record and its
`x._domainkey` record (the server's own selector when its settings name another); HestiaCP's `web/<d>/document_errors`, `web/<d>/stats` and `webmail` record; Plesk's
`error_docs`, `webmail` and `lists` records and `default._domainkey`; CyberPanel's `logs` and `default._domainkey`. A
DKIM record is listed only where the key does not move (HestiaCP's and DirectAdmin's keys move, so their records stay). Records for
`ftp`, `mail`, `pop` and `smtp` are not listed: an address that was the source's becomes this server's, and this
server answers those services. These panels choose PHP in their own web server configuration, not in `.htaccess`, so
their readers list no `htaccess-block` item.


### Import the cPanel account inbox

Regular messages in the account's own `mail/{cur,new,tmp}` or Maildir++ folders such as `mail/.Sent/cur`
get a served mailbox. The review shows the address and message count. The first
choice is the source username at the primary domain, even if the destination account has a different name.
An existing domain mailbox, mail directory or FTP login keeps its address. In that case the reader tries
`<user>-inbox`, then numbered alternatives. A group import requires reviewing this choice for each affected
archive. An empty inbox uses no mailbox slot.

The new login is email-only and gets the hosting plan's default mailbox quota, or a quota of what it holds when that
is more. It opens with the account's own password, as at the source; when this server cannot read that password's
hash, the review says that the mailbox needs a new one. The account mailbox cap must cover the import.
The agent checks the mailbox identity and ownership again before every restore or sync. Deleted or replaced
mailboxes, linked destination directories and insufficient space stop the operation. Messages have private
permissions and unique Maildir names that preserve the flags and timestamps. The inbox's `subscriptions` and each
folder's `dovecot-keywords` (the names behind the keyword letters a message name carries) move with the messages.
Server indexes are kept out of the new store. A later sync adds changed messages under new names, so a changed copy can appear alongside
the first one.

### Review and apply cleanup

The archive review lists source-only data with every candidate initially checked. Clear any item to keep it.
For group imports, review the choices on each affected archive first. On `PATCH /api/transfers/cpanel-imports/{id}`
with action `import`, send `cleanup` as the zero-based indices of the checked rows in `plan.cleanup` for the
supplied `expectedRevision`, or `"all"` for every row. An empty list keeps everything. The server requires a choice when rows exist and
rejects stale revisions, duplicate indices and unknown rows. It takes all paths and record identities from the
inspected archive.

The cPanel reader offers old service DNS records, domain validation TXT records and name servers tied to the old
address. Website and ordinary mail addresses still move to the destination IP. It also offers `.cpanel`,
`.softaculous`, `.cagefs`, `.trash`, an empty `public_html/cgi-bin`, a `php.ini` with the MultiPHP generated
marker and complete cPanel PHP handler blocks in `.htaccess`. The `.user.ini` MultiPHP writes beside that file holds
the same settings (`memory_limit`, upload sizes) and stays, because PHP-FPM reads it here. Ambiguous markers, custom PHP files and CGI folders
with content stay in place. As with other managed files, PHP configuration and handlers above 64 KiB stay unread.
A source `.trash` kept by the operator receives a unique `.source-trash-*` directory so it cannot change the
destination's own Trash metadata.

Selected records stay out of the new zones. The agent checks the archive digest and selected rows again, stages
the original files and `dns.json` in a private folder, then compares the extracted home and moves the folder to
the account's Trash using its confined file helper. Restore that folder from File Manager to recover the originals.
A missing Trash receipt fails the import. Sync reuses the approved file choices for changed content and leaves DNS
alone.

Each panel has a synthetic archive test of its plan beside its reader; `a_hestia_backup_is_read_by_its_layout_and_
imported_through_the_same_review` in `xpanel-api/tests/phase4b_contract_rbac.rs` imports a HestiaCP backup end to end
through the API and the fake agent.

### Mail forwarding in reviewed archives

Each actionable domain in the archive's `plan.mail` lists its source addresses, destinations and default
action for unknown recipients. Root must choose whether to enable those rules for this revision, also when
importing a group. The import action takes `importMailRouting` as a boolean. Omitting the choice when there are
rules is refused. No addresses are taken from the request. Skipping keeps the new domain's normal rejection
of unknown recipients. Pipes, file deliveries and Exim filters stay out of the routing plan.

The same account-scoped validators and Postfix routing planner used by the mail screens check imported
forwarders and default addresses after mailbox creation. A domain outside the new account, a duplicate,
a forwarding loop or exceeding the account's limit stops the build. Routing is written as one mutation.
The result reports the counts in `forwarders` and `defaultAddresses`. A default rejection needs no stored
record. A new main inbox also avoids the source addresses of imported aliases. Syncing files later does
not replace mail routing.

## 14. Batch 4: every method from every panel (2026-12-21)

Goal (2026-12-21): site migration by every method (an uploaded archive, incremental, a source short of disk
space), from every panel; server-to-server moves from every panel; a move from a plain cPanel account with its
username and password, without root or reseller access; and the conversion of a server that already runs a panel
into an xPanel server in place (section 18).

### 14.1 The methods

| Source | Uploaded backup | Over pinned SSH (root) | Short of space on the source | Sync changes before cut-over | Without root |
|---|---|---|---|---|---|
| xPanel (linked node) | its own package | not needed: HTTPS with a grant | live transfer streams, nothing is staged on the source | live transfer | a grant is the access |
| cPanel | `cpmove-<user>` or `backup-<date>_<user>` | `pkgacct` | `pkgacct --skiphomedir`, home by tar stream | home delta and fresh dumps | account sign-in (14.3) |
| HestiaCP, Plesk, DirectAdmin | the panel's own account backup | the stream, always (14.5) | stream: settings and dumps by the panel's own records and tools, content straight from the disk (14.5) | content delta and fresh dumps by the same stream (14.5) | upload of a backup the user made |
| CyberPanel | its own website backup | the stream, always: its own backup leaves much of a site behind (14.5) | the same stream | content delta and fresh dumps by the same stream (14.5) | upload of a backup the user made |
| aaPanel | none: its backup of a site holds the files alone | the stream, always (14.11) | the same stream | content delta and fresh dumps by the same stream | none |
| Virtualmin, CloudPanel | none | the stream, always: the settings of the server's services with the panel's records (14.11) | the same stream | content delta and fresh dumps by the same stream | none |
| No panel | none | the stream, always: the settings of its web servers, PHP, databases and cron (14.11); for a folder no web server serves, its files and chosen databases | the same stream | content delta and fresh dumps by the same stream | none |

One import record, one review, one build and one restore serve every row: a method only decides how the archive
reaches this server.

### 14.2 No agent on the source

Nothing is installed on a source server, and nothing keeps running there.

- A root source is reached over pinned SSH with a key the destination made for transfers. A step that needs logic on
  the source (a streamed home, a delta, a panel's backup tool) runs as a script sent on that connection, in a scratch
  folder the same connection removes. That is what an agent would do, without a daemon, a listening port, an update
  path or a second set of credentials to guard, and without leaving software on a server the operator is about to
  retire.
- A source reached without root has no place to install anything: the panel's own HTTPS API is the access the account
  has, and it is enough (14.3).
- A source this server cannot reach at all is served by uploading the backup.

An installed agent would only add value for a long live replication between two panels of different kinds. No request
asks for that, and Sync changes covers the cut-over.

### 14.3 cPanel account sign-in

A hosting customer has a cPanel username and password and nothing else. Root signs the account in from this server:

1. **Trust.** `POST /api/transfers/cpanel-imports/account/certificate` with `host` and `port` (2083 by default) answers
   the SHA-256 fingerprint, names and dates of the certificate the source presents, and whether a public authority
   signed it for that name. The operator confirms it; every later request pins that certificate's key, so a
   self-signed cPanel certificate is as safe as a signed one and a changed certificate stops the transfer.
2. **Sign-in.** The username and the password (or an API token of the account) travel in the request that needs them
   and reach curl in its configuration on standard input. They are never written to the import record, the audit
   log, a job log or a command line. A sync or a retry asks for them again.
3. **Inventory.** `POST .../account/inventory` reads what the account holds through cPanel's UAPI as that account:
   domains with their document roots, databases with their sizes, mailboxes, disk used, quota left and whether the
   Backup feature is on. It answers the method this account can use and why.
4. **Method `backup`** (the account has room for its own backup): cPanel makes a full backup in the account's home
   (`Backup::fullbackup_to_homedir`), this server waits until the source lists it as complete, downloads it and
   removes it from the source. The archive is cPanel's own `backup-<date>_<user>.tar.gz`, with the password hashes
   of the account, its database users and its FTP accounts, zones, cron and certificates, read by the reader of 14.4.
5. **Method `stream`** (no room for a second copy of the home): cPanel makes the same backup without the home
   (`homedir=skip`: settings and database dumps, a small file), this server downloads and removes it, then streams
   the home (`/getbackup/`) and writes it here as the archive's second part, the form the SSH low-space method
   produces. Nothing of the home is written on the source, and nothing is lost against the full backup. An account
   with no room even for its database dumps is told so; space is freed there first.
6. **Sync changes** always streams: a fresh backup without the home (settings and dumps), and of the home the
   files this server lacks or holds with another size or time. cPanel's home stream has no way to name files, so it
   is read whole and each entry is compared here as it arrives.
7. **Start.** `POST .../account` with the confirmed fingerprint, the sign-in, `mode` (`backup` or `stream`) and an
   optional `targetUsername` makes the import record (`origin: "account"`) and starts the fetch. The record keeps
   the host, port, username, fingerprint and mode for a later sync, never the sign-in. If the source would not
   remove the backup after its download, the record names the file left there (`sourceLeftover`).

A source that refuses API sign-in with a password (two-factor sign-in on the account, API access switched off by the
host) is named as such; the account then makes a full backup in cPanel itself and it is uploaded.

### 14.4 A packed home

`pkgacct` and cPanel's own full backup pack the home as `homedir.tar` inside the archive; an archive made with
`--incremental`, or fetched here with the home as a second part, carries `homedir/` inline. The reader walks the packed
home in the same pass and under the same rules as an inline one: its entries are read as `homedir/<path>`, a name
that leaves it refuses the archive, a link that leaves it is skipped and listed, and the limits count the files of the
home once, not the tar that carries them. A file of that name inside the home is the account's own file.

### 14.5 Low space and Sync changes for the other panels

The panels' own tools write a whole backup beside the account, which needs as much free space as the account uses, has
no "changed since", and leaves parts of the account behind. The accounts of HestiaCP, Plesk, DirectAdmin, CyberPanel
and aaPanel therefore come over SSH as a stream (`panelStream`), the first time and in every sync.

A Plesk subscription is always streamed, with any amount of room on the source. `pleskbackup` leaves out a database that
has a view whose definer is gone (seen on 18.0.83: the database and its users were missing from the archive), a database
user made beside the panel, and a file the subscription's system user cannot read itself (mode 0000). The agent runs it
for the settings only (`-c`), and a job that still names the backup method for a Plesk subscription is read as the
stream. The review names what the stream leaves. A Plesk backup the operator uploads does not say what it left out.

A HestiaCP account is always streamed (`panelStream`), with any amount of room on the source. `v-backup-user` leaves
out the database users made beside the panel, in older releases the events, a site's pool settings, the source's own copy of the error pages, and
what the customer excluded from backups; it refuses a suspended user and one at the package's backup limit, and drops
the oldest backup there (read on 1.9.9 and 1.10.11). The agent does not run it, and a job that still names the backup
method for a HestiaCP account is read as the stream.

A DirectAdmin account is always streamed (`panelStream`), with any amount of room on the source. `directadmin
admin-backup` packs the whole account a second time on the source's disk, leaves out what the account's
`.backup_exclude_paths` names, what its web servers really serve and the PHP versions behind the numbers of its records,
writes nothing for an account with a hard link among its files (`backup_hard_link_check`), and ends with 0 then too
(read on 1.718). The agent does not run it. An account that an earlier release brought from that backup has no time to
sync from: it is transferred again to a new import.

A CyberPanel website is always streamed (`panelStream`), with any amount of room on the source. Its own backup has
no place for the site's forwarders and catch-all, FTP accounts, cron jobs and suspension, for the mailboxes and mail
of its child domains or for what each database user is granted, and its dumps leave routines and events out
(`mysqlUtilities.buildMysqldumpCommand` passes neither `--routines` nor `--events`, read on 3.0 build 22; given the
two options, the dump of a database with a function, a procedure and an event holds all three). The agent therefore
does not run CyberPanel's backup tool, and a job that still names the backup method for a CyberPanel site is read as
the stream. A backup the operator made in CyberPanel is read when it is uploaded (section 13 and 14.6), and its
review names what it lacks.

One bash script (`PANEL_STREAM` in `cpanel_fetch/export.rs`) runs on the pinned connection. It writes the account's
settings into `settings/` of the private export folder in the layout of that panel's own backup, stages a gzip dump
of each MariaDB or MySQL database there, and writes one gzip tar to the connection: the settings at their backup
places, then the content folders read straight from the source disk. The export folder is removed afterwards, as
after every fetch. A sync runs it twice: `list` writes the settings and the names of the content, `named` packs
fresh settings and dumps with the names this server asks for.
tar's exit 1 (a file changed while it was read) is accepted, as for cPanel. The stream has no digest to compare
on the source: the script's exit tells that the tar is whole, and its last words are the error when it is not.
Every dump this product runs takes one list of options (`xpanel_os::db::DUMP_OPTIONS`), so the dumps of a stream
and of a plain server hold the database's routines, triggers and events. A login of a plain server or HestiaCP that
may not read all of them does not end the dump: the script asks for them alone first, sends the routines the login
may read, and leaves out the rest. mysqldump names each routine it could not read, and the review repeats the
names (`database-objects-not-dumped`); events that may not be read have no names, so the review says that they
are missing.

| Panel | Settings | Dumps | Content in the stream |
|---|---|---|---|
| HestiaCP | the account's records below `data/users/<user>/` of the folder its profile names (`$HESTIA`; VestaCP's too), copied the way `v-backup-user` copies them: `hestia/user.conf`, `pam/`, `web`, `mail` and `dns/<domain>/hestia/`, `db/<db>/hestia/db.conf`, `cron/cron.conf`; beside them `hestia/grants.sql` and `hestia/grants-auth.json` (below), each site's PHP-FPM pool as `web/<domain>/conf/php-<version>.conf`, and `hestia/error-pages`, the hash of every error page | `mariadb-dump` with the login HestiaCP keeps in `conf/mysql.conf`, in a private options file of the export folder: `db/<db>/<db>.mysql.sql.gz` | the home of `/etc/passwd` as `home/` without `conf`, `tmp` and `web/*/logs/*` |
| DirectAdmin | the account's records below its `usersdir`, laid out as its own backup does: `backup/user.conf`, `crontab.conf`, `.shadow` and, for each domain, `backup/<domain>/` with the domain's own files, `subdomain.list`, `domain.pointers`, its zone and those of its pointers, `ftp.passwd` (its lines of `/etc/proftpd.passwd`) and `email/` (the files of its folder below `emailvirtual`, which DirectAdmin renames to `<domain>_off` for a suspended one); `backup/server/` with what only the server knows (below). Each folder is the one `directadmin c` names | `mariadb-dump` or `mysqldump` of the server (`/usr/local/mysql/bin` first, where DirectAdmin builds one) with the login of `conf/my.cnf` or `conf/mysql.conf`: `backup/<db>.sql.gz` of each database named `<account>_…` | the home of `/etc/passwd`: `domains/` and `imap/` at the top, the rest as `home/`, without the archives DirectAdmin's own backups left in `backups`, `user_backups` and `admin_backups`; where `mail_partition` keeps the mail on another disk, its folders from there |
| Plesk | `pleskbackup --domains-name <subscription> -c`, unpacked: the description, the keys, the directory passwords; `plan`, the name of the service plan; `vhost`, the subscription's folder as the records name it and where it is; `addresses`, the public addresses behind NAT; `quotas` of the FTP users; `directives/<site>/`, the site's own `vhost.conf`, `vhost_ssl.conf` and `vhost_nginx.conf`; `left`, what was not taken; `grants.sql` and `grants-auth.json` (below) | `plesk db dump` with those options of each MySQL database of the subscription (without `--routines --events` the dump of a database with a function, a procedure and an event held none of them, measured on 18.0.83), without one on another database server: `databases/<db>.sql.gz` | what the subscription's system user owns in its folder below the virtual hosts root, and each folder a site is served from whoever owns it, except `logs`, as `home/`; the mail folder of each of its domains as `mail/<domain>/` (both roots are read from `psa.conf`) |
| CyberPanel | `meta.xml` in the form of its own backup, written from the panel's records (`cpanel_fetch/cyberpanel.py`) and not by its backup functions, which differ from release to release, so 2.0.3 and 3.0 are read alike; it never holds the `token`, the owner's key to the old panel's API; the vhost files and certificates; `stream.json` (below) | `mariadb-dump` or `mysqldump` with those options and the login the panel keeps for the server, then gzip: `<db>.sql.gz` | `/home/<domain>` as `public_html/` without the top folders the panel's backup leaves out (logs, backups, caches), the domain's mail folder as `vmail/`, and that of each child domain that has mail as `child-vmail/<child domain>/`. A home that is a link to another disk is read where it lies, and a mail folder is the one the mailbox records (`e_users.mail`) name |

What a panel's own tool writes outside the export folder: `pleskbackup` keeps its working files in Plesk's dump
folders while it runs. Nothing else is written on the source.

The readers stay the single place that knows each panel's layout. The HestiaCP reader puts `home/` where it puts
the entries of its nested archives, and reads each database user's grants and stored password from
`hestia/grants.sql` and `hestia/grants-auth.json`, as the cPanel reader reads `mysql.sql`. Plesk's reader does the same
with `grants.sql` and `grants-auth.json`; a user that is in the description alone keeps what the description says.
DirectAdmin's reads them in `backup/server/`, and `backup/<db>.conf` of an uploaded backup. Plesk's takes `home/`,
`mail/<domain>/<mailbox>/Maildir` and `databases/<db>.sql.gz` with the code of its content archives, and a sync leaves
the `.htaccess` of a protected folder alone when the source did not change it. The CyberPanel stream is the folder layout of its backup with the
two additions below. HestiaCP's own backup exclusions (`backup-excludes.conf`) do not apply: a transfer takes the
whole account.

**What a stream adds to the panel's backup.** A stream reads the server, so it carries what the panel's backup has
no place for.

| Kind | HestiaCP backup | HestiaCP stream | Plesk backup | Plesk stream | CyberPanel backup | CyberPanel stream |
|---|---|---|---|---|---|---|
| Routines and events in the dumps | routines; events only in later releases (`--events` in `func/db.sh`: not in 1.9.9, in 1.10.11) | yes | routines only (18.0.83) | yes | no | yes |
| What each database user is granted, and from where | one user per database, with its hosts (`db/<db>/conf/<db>.mysql.<user>`) | yes (`hestia/grants.sql`, `hestia/grants-auth.json`) | yes, in the description (`role`, `privilege`, `allowed-host`) | yes (`grants.sql`, `grants-auth.json`) | the accounts and their hosts, without privileges | yes (`grants` of `stream.json`) |
| A database user made beside the panel | no | yes | no | yes | yes, without its privileges | yes |
| Forwarders | yes | yes | yes | yes | no | yes, with the catch-all |
| FTP accounts | yes | yes | yes (`ftpuser`) | the same | no | yes |
| Cron jobs | yes | yes | yes (`scheduled-task`) | the same | no | yes |
| Mail of every domain of the account | yes | yes | yes | yes | the main domain only | yes (`child-vmail/`) |
| The plan's name and limits | yes | yes | the limits only | yes (`plan`) | no | yes (`package` of `stream.json`) |
| Suspension | a suspended user is not packed | yes | yes | the same | no (`state` is the panel user's, not the website's) | yes; each site arrives suspended (`site-suspended`) |
| Sieve scripts | in the mailbox's folder, as rules and autoresponder | the same | as rules and autoresponder | as rules and autoresponder | as rules and autoresponder | as rules and autoresponder |

`stream.json` of a CyberPanel stream holds, from the panel's own records and the servers behind it: `suspended`
(the website's own state), `owner` (the reseller above the site, if there is one), `customer` (its panel user, when he has
other sites too), `signs_in` (false for a panel user who is suspended), `addresses` (the one the panel writes into its
zones and the server's own), `cron` (the crontab of the site's system user), `ftp` (user, folder, stored password and
whether the FTP server lets it in: it does not ask for the panel's `Status` unless its own query names it),
`mail_domains` (the site's names the mail server takes mail for), `forwardings` (one row per destination;
`@<domain>` is the catch-all, which the panel keeps in the same table), `pipes` and `patterns` (named in the
review, never run), `emails` (the mailboxes with their stored passwords), `mail_elsewhere`
(mailboxes in folders of their own), `containers` (the site's container applications), `left_out` (each folder of the
home with files the panel wrote there for itself, and their bytes), `records` (each DNS record below
the site's names, from any zone, with its time and whether it is switched off) and `grants`. The reader maps them as follows:

- The DNS records of a stream are these: `meta.xml` holds no times, and a zone only where it has the site's own name, so
  not the one of a child domain or of a site below a registered domain. A record keeps its time, the shortest one where
  the records of a name and type differ; one that is switched off is named (`dns-record-skipped`).
- The SOA record of a zone is not read: a zone here has its own.
- The mail of a name that is not in `mail_domains` and whose MX is another server goes there (`mailRoutes`).
- A panel user who is suspended keeps no password here (`password-not-kept`).
- A site runs the PHP version its live `vhost.conf` names; where the panel's record says another, the review says both
  (`php-version-differs`).
- A mailbox in a folder of its own (`mail-not-carried`) and an application in containers (`app-not-carried`) are named.
- What CyberPanel, its web server and wp-cli write into the home for themselves stays out and is named with its size
  (`panel-files-skipped`): the web logs in `logs`, the site's archives and their state files in `backup`, a store of
  incremental backups in `incbackup` or `incrementalbackups`, `lscache` and `.wp-cli/cache`. Any other file in one of
  these folders is the customer's and moves with the site.
- OpenLiteSpeed reads no `.htaccess` above a site's folder and Apache does, so a site inside another one starts its rules
  anew in a block of its own (`# BEGIN xPanel site-rules`). A sync that brings only one of the two files reads the other
  in the home here. While Directory Privacy protects that site's folder, the block's `Require all granted` is a comment.
- An `accessControl` of OpenLiteSpeed with only an `allow` list refuses nobody (checked on 1.9.6), so it needs no rule.

- An FTP account `<owner>_<name>` is `<name>@<main domain>` here and keeps signing in under its old name too, with its
  folder below the new home and its SHA-512 password; one with a folder outside the site, or switched off, is named
  and left out.
- A forwarding from a mailbox to itself is the copy that mailbox keeps, which every forwarded mailbox keeps here; a
  mailbox that forwarded without a copy is named (`forwarder-keeps-copy`). The first valid catch-all destination
  becomes the domain's default address; that there were more is named (`default-address-truncated`).
- A cron job's paths below `/home/<domain>` name the new home; jobs arrive paused, as from every source.
- The grants go through the reader of cPanel's `mysql.sql`: a user keeps exactly the privileges and hosts the
  server grants it on the account's databases; global, wildcard and table grants are dropped with a notice.
- A suspended website arrives with its site and each child domain suspended, and so does a child domain switched off
  alone (`state` 0 in `meta.xml`, which a backup of a CyberPanel that has this state holds too). The account stays
  active: CyberPanel's suspension leaves the mail and the logins as they are. The site's `vhost.conf` is read as it was
  before: the panel puts the rule of its suspension page in front and the site's own rules behind a `#`.
- An `accessControl` of OpenLiteSpeed becomes rules that refuse the same visitors, for the site or below the path of its
  `context`, and the `extraHeaders` of the whole site become its headers.
- Sieve scripts lie beside each Maildir (`<mailbox>/sieve/`), and `.dovecot.sieve` names the one that runs. This
  server writes its own scripts from the filters and autoresponders saved here, so each rule of a script is read
  (`xpanel-os/src/mail_sieve_read.rs`) and saved as an Email Filters rule, in the same order; an unconditional
  `vacation` becomes the mailbox's autoresponder. The rules of a script that does not run are saved switched off.
  A rule with no exact counterpart (`not`, `elsif` without `stop`, a regular expression, a program) is never
  approximated: the report names it with the reason (`filter-not-imported`) and the import keeps its text. The
  same reader serves Plesk, and cPanel's `etc/<domain>/<mailbox>/filter.yaml` and `.cpanel/filter.yaml` arrive the
  same way.

A suspended account is streamed with its state as the panel keeps it: HestiaCP's `SUSPENDED='yes'` in
`hestia/user.conf` and in each object's record, CyberPanel's vhost file from its `-suspended` folder and
`suspended` in `stream.json`, Plesk's status in the description. The import suspends the new account too (14.8), and
the plan warns that the selection holds suspended accounts.

`backup/server/` of a DirectAdmin stream holds what the server knows and DirectAdmin's own backup leaves out: the
account's `passwd` line; `httpd.conf`, `nginx.conf` or `openlitespeed.conf` as DirectAdmin wrote them for the account,
and its PHP-FPM pools; every address of the server (`ip.list` and those of its interfaces); the errors whose page
Apache takes from the folder of each site (`ErrorDocument 404 /404.shtml` in DirectAdmin's own configuration); the PHP
releases of `options.conf`; the DKIM selector; the administrators (`admin.list`): an
account one of them made belongs to root here, a reseller's to the reseller; `grants.sql` and `grants-auth.json`, every
account granted one of the databases, whatever its name; `other-databases`, the databases of another name that the
account's users may use (`databases-unassigned`); `undumped`, the databases whose names no dump can carry; and
`left-out`, the size of the archives that stay in the home there (`panel-files-skipped`).

### 14.6 A backup that is already on this server

An upload through the browser stops at 1 GiB. A larger backup is copied by root into the inbox folder
(`<state>/server/transfers/inbox`, mode 0700, shown on the import page) with scp, rsync or a mounted disk, and
chosen from the list the page shows (`GET /api/transfers/cpanel-imports/inbox`). `POST /api/transfers/cpanel-imports`
with `filename` and `inbox: true` makes the import record; the agent opens the file without following a link, takes
only a regular file of root's with one name, and moves it into the import store with a rename on the same
filesystem, so the archive is never stored twice. From there it is read, reviewed and restored like an upload.

The same from the command line, by file or account name:

```bash
xwhmapi import files
xwhmapi import add cpmove-alice.tar.gz
xwhmapi import list
xwhmapi import start alice planFromSource:=true
xwhmapi import report
```

`import start` takes every row of the cleanup review unless `cleanup:=[...]` names some.
Once an import has finished and its files, databases and mail were read back whole, its archive is removed from this
server, one taken from the import folder too, so keep your own copy of a backup you still need. The record stays with
its result and its report. An import that failed, left something out or could not be read back keeps its archive, and
`import start` runs a failed one again from it; `import discard` removes the archive with the record.
`import sync alice` brings an account that came over SSH up to its source: fresh databases and every file it lacks.
`import server <host> --all` moves the accounts of a source over SSH, and `--account`, `--webserver` and `--settings` a part
of it (`docs/OPERATIONS.md`). The page **Transfers > Move a server** makes the same move.

The panel holds the queue, so the move does not depend on the command or the page that started it.
`POST /api/transfers/cpanel-imports/ssh` with `importWith` creates one import record for each account, all with the same
`queue`, and works through them: fetch, read, import, remove the archive. `importWith` names the plan (`planId` or
`planFromSource`), `cleanup` (`all`, which is the default, or `none`) and `importMailRouting` (on by default). Without
`importWith` a fetched account waits for its review as before. The review of a move lists under `skipped` the accounts it
leaves out, each with its state and reason, and `blocking` names only what stops the whole move. A user of HestiaCP or
DirectAdmin whose records name no domain is one of them: an account here needs a domain. A conversion leaves such a user
out for the same reason (`account-without-domain`, 18.4).
`POST /api/transfers/cpanel-imports/ssh/stop` ends the queue of a source after the account at work.

Before an account is imported, the PHP versions its sites need and this system builds are installed (16.3).

A record keeps `jobIds`, every job of the account in order, the installs of PHP among them, its `domain`, and the
`seconds` from its start to its end. A job's log gives the time each step ended. The log of the moves is these records,
so it stays until a record is discarded.

A suspended cPanel account keeps folders closed to everyone, its owner too (`public_ftp`, mode 0000). They are
restored with that mode. The comparison runs as the account, so it cannot read inside them: those entries are not
compared, and they do not fail the import.

### 14.7 What real backups of each panel taught (2026-12-21)

One source machine per panel was installed in the lab (HestiaCP 1.10, Plesk Obsidian 18.0.83, CyberPanel 3.0,
cPanel 11.138), seeded with a site, a subdomain or second site, a database with a view, mailboxes, a forwarder, an
autoresponder, an FTP account, a cron job, custom DNS records, a certificate and a password-protected directory,
then backed up with the panel's own tool and imported. What the readers and the restore do since then:

- **Packing.** A part written by `pzstd` starts with a skippable frame; it is read as zstd (HestiaCP, Plesk). The
  walk of an outer tar ends at its end marker, so the signature Plesk appends after it is not read as an entry. The
  cPanel reader also takes `pkgacct --nocompress` (a plain tar) and WHM's own backups, whose top folder is the
  account name alone and is told by its `cp/<user>` file. An archive made with `--skiphomedir` is reviewed with the
  warning `home-missing`.
- **Dumps of another server.** A dump is loaded as a MariaDB user of its own database, `<database>.definer`, never
  as the user the source names: `DEFINER=` clauses are taken out of every statement outside the data rows on the
  way in, so views, routines, triggers and events belong to that user. It keeps all privileges on its database and
  nothing else, is locked with a random password once the load ends, is dropped with the database, and is removed
  at once when the dump created no such object. A collation this server lacks (`utf8mb4_uca1400_*` of MariaDB 11,
  `utf8mb4_0900_*` of MySQL 8) is mapped to the nearest one it has, only when it lacks it; the review says so
  (`database-collations`, `database-definers`). Data rows are never edited.
  A database may get another name here. The statements that drop, make and open it by its old name are left out, and
  an `ALTER DATABASE` that switches its character set around a trigger, routine or event loses the name. Any other
  database that a dump names is refused by the server.
- **The character set of a dump.** Every dump this product runs names `utf8mb4`. The mysqldump of
  MySQL 5.7 and older takes `utf8` when none is named (its manual says so; no such client was tried), and an option
  file may name it to a newer one, which was: it then writes `?` for each emoji and other 4-byte character. An archive whose dump says `SET NAMES utf8` over `utf8mb4` tables is named in the
  review (`database-characters`): the characters are lost in that file, so the database is dumped again.
- **What a dump was made without.** mysqldump writes `-- Dumping routines for database` with `--routines` and
  `-- Dumping events for database` with `--events`, even for a database that has none. A dump that opens with
  mysqldump's header and lacks one of them was made without it, and the review names the database and what it
  lacks (`database-objects-not-dumped`). CyberPanel's backup lacks both and Plesk's lacks events (18.0.83);
  cPanel's and HestiaCP's hold both. A dump without comments says nothing.
- **Plesk database privileges.** The description marks each privilege of a database user `granted="true"` or
  not, and a user now gets only those: a read-only user stays read-only. A user described without `<privileges>`
  still gets all of them. A privilege this server grants on no database (`File`) is named (`grant-dropped`).
- **Where a database user signs in from.** Every reader reads each user's hosts: Plesk's `allowed-host`, the
  host of each HestiaCP grant (a backup's `db/<db>/conf/`, a stream's `hestia/grants.sql`), cPanel's and
  CyberPanel's and DirectAdmin's grants, and the `accesshosts` of an uploaded DirectAdmin backup. A HestiaCP backup
  without that file gets the hosts HestiaCP grants: any host and localhost. Here a user is granted from `localhost`, and the remote hosts of
  an account are one list for all its users (Remote database access). So only an address that the source gave to
  every database user of the account goes on that list, and the review says that all of them may sign in from it
  (`remote-mysql-hosts-imported`). An address that only some users had would open the others too: it stays out and is
  named with its users, as is any host (`%`), which this server never grants (`remote-mysql-hosts`). `%`
  includes this server, so a user granted only that keeps `localhost`. A host that is not an address,
  such as a DNS name, is named as not allowed (`grant-dropped`).
- **Scheduled events.** An event fires only while MariaDB's event scheduler is on, and it is off unless the
  server's configuration turns it on. The review reads the scheduler. When a dump creates an event and the
  scheduler is off, it names those databases and where to turn it on: `event_scheduler = ON` under `[mysqld]`
  on the Configuration file tab of Database servers (`database-events-off`). The import never changes it.
- **The source address.** `account.sourceIps` lists every address of the source: the one its account file names
  and, for cPanel, the public ones in `ips/related_ips` (a server behind an address mapping keeps the private
  address in the account file and the public one in its zones); of a DirectAdmin server, all that it has. An A record that equals any of them names the
  account's address here, and so does an `ip4:` term of the sender policy (SPF).
- **Certificates.** A certificate is installed when the certificate store itself accepts the pair
  (`ssl_store::check_carried_material`) and it names a domain of the account; the plan carries that domain. That is
  the check of an install by hand but for the end date: an expired certificate the source served a site with (never
  one that only lies in cPanel's `ssl/certs` store) is carried when no newer one of the account names its domain (`ssl-cert-expired` in the review), so a site behind a proxy that accepts it keeps
  answering HTTPS until AutoSSL renews it. Its other names
  may be any name under a domain of the account (`www.`, `mail.`, the panel's service names): the store's owner
  rule is the most specific saved domain a name sits under. A pair the store refuses (a certificate authority
  certificate as CyberPanel makes for itself, a chain out of order, no DNS names) is named in the review as
  `ssl-cert-unusable` and left out; it no longer fails the import. cPanel's installed pairs are read from
  `apache_tls/<domain>`, where current versions keep them.
- **Old home paths.** Every reader names the account and its home at the source before it walks the files (the
  survey reads `pam/passwd` of HestiaCP and `backup/user.conf` of DirectAdmin first). An `.htaccess` of up to
  64 KiB that names that home by its full path names the new home instead (`htaccess-home-path`), so a password
  file or include it points at is found again; a longer folder name is never touched. A move does the same in every
  other text file below 1 MiB outside `mail/`, whatever its character set, and names the files
  (`home-path-in-files`). A string that PHP's `serialize` wrote gets its new length with the path; a file with such
  a string whose length cannot be told (a database dump escapes the quotes) stays as it was and is named
  (`home-path-left`; `text-rewrite-skipped` in a conversion). So a site whose settings hold the full path of a
  `/home2` or a panel's own web folder opens here. A site's own configuration still names a database the review
  renamed by its old name.
- **Autoresponders** of cPanel, HestiaCP, Plesk and DirectAdmin are imported (14.8). DirectAdmin's own backup holds a
  vacation's text and dates without its subject, format and pause; the review names the subject it gets here.
- **HestiaCP.** An alias other than `www.` becomes an alias domain of its site, also when it has a zone or mail of its
  own; a wildcard alias makes its site answer every name below it, and one below another site's domain keeps the
  folder and the PHP version of the site that had it (14.8).
- **What HestiaCP switches off with an account.** Suspending a user marks each of its zones, mailboxes and databases as
  suspended and takes the grants of its database users away. The records, the mailbox passwords and the database users
  arrive as they were, for the day the account is back. A zone, mailbox or database switched off on its own is named:
  the zone stays behind (`zone-skipped`), and the mailbox and the database's user need new passwords. The page HestiaCP
  shows for a site that is off is no rule of the site.
- **PHP settings of a HestiaCP site.** A value the site's pool sets with `php_admin_value` or `php_admin_flag` becomes
  the site's own setting here; the ones every pool template writes (mail program, temporary and session folders, the
  template's `open_basedir`) do not.
- **HestiaCP error pages.** The page of a site in `document_errors/` that is not one HestiaCP writes there is the site's
  own. It moves to `error/` in the document root, its address at the source, and is set as Plesk's are (below): `403`,
  `404`, and `50x` for 500, 502 and 503.
  A conversion moves it out of that folder before the folder goes to the trash.
- **FTP names.** An FTP login is an address here, and a moved one also signs in with the name it had at the source
  (`ftpLogin`), so the name saved in an FTP program keeps working. The account's own name does the same for the whole
  home, on the account's main address, or as `<name>-ftp@<main domain>` when that address is a mailbox with another
  password. A name another login here has, a reserved one, and the name of an account that is given another name here
  are not kept: `ftp-account-renamed` lists the old name and the new one. Such an account keeps a name no account here
  can take (one with a dot, `-` or `_`, or longer than 16 characters), as Plesk's system users often have.
- **What a program has to sign in with here.** FTP takes a sign-in with encryption only, unless the server's FTP settings
  say otherwise, so a plan with an FTP account says it (`ftp-needs-encryption`). A mailbox signs in with its whole
  address: where cPanel and DirectAdmin took the account's name alone for its own inbox, the plan names the address
  (`mail-sign-in-address`).
- **Plesk.** One `backup_domainmail` archive holds every mailbox of a domain and each mailbox names its folder
  there (`offset`); an address with `mailbox enabled="false"` and forwarding is a forwarder, not a mailbox, and its
  aliases forward where it does. An SRV record's priority, weight and port come from `opt`. A domain alias gets the
  zone its own `dns-zone` holds. A database user's plain password is kept as the hash MariaDB reads. A
  password-protected directory (`pdir`) becomes Directory Privacy: the block in the folder's `.htaccess` and its
  users in `~/.htpasswds/<folder>/passwd` from `backup_pd`, hashes only; a user without a usable hash, or a folder
  that cannot be protected under its name, is named in the review (`protected-directory-users`,
  `protected-directory-open`), and Plesk's own `plesk-stat` is left out.
- **A password beside access rules.** Where nginx or OpenLiteSpeed asked for the password at the source, an
  `.htaccess` in that folder may hold `Require all granted` or `Satisfy Any`, which never counted there. The block is
  an `<If>` section with `AuthMerging And`, which Apache reads after the rules of the folder and of those below it, so
  the password is asked for all the same and a refusal of the account still counts. Where a file at, above or below
  the folder holds a `Satisfy`, and in every sync, which does not show the files that stayed the same, the block says
  `Satisfy All`: `Order`, `Allow` and `Deny` lines then no longer count in the folder. An access rule in an `<If>`
  section of the account, and an `.htaccess` that is a link or larger than 64 KiB, are named
  (`protected-directory-open`). On a server whose web server is OpenLiteSpeed, which takes only rewrite rules from an
  `.htaccess`, the same notice names every folder that asks for a password (`plan.passwordFolders`).

- **The source inventory.** HestiaCP counts an account's disk in its nightly job, so a new account reports 0: the
  probe then measures the home itself. A cPanel server whose licence lapsed refuses `whmapi1` while `pkgacct` goes on
  working: its accounts are then listed from `/var/cpanel/users/*` (domain, plan, suspended) with the home measured.
- **A site in another site's folder.** On EL the stock `conf.d/userdir.conf` limits `.htaccess` under every
  `/home/*/public_html`, and a nested site answered 500 on the outer file's `Options` line. The file is a managed
  stub, written by the agent with the rest of the Apache base: an install-only file never reached a server installed
  before the stub existed, which is how the lab server still answered 500 after its upgrade. Each site's file also
  lets every folder of the account's home take `.htaccess` (`<Directory "<home>">` with `AllowOverride All`), as
  Apache does on cPanel and DirectAdmin: a site nested in another site's folder keeps the password, the refused
  addresses and the headers the outer folder's file set for it on the source. `Require all granted` stands in that
  section of the home alone. In the section of the site's own folder it would replace what a file above that folder
  asks for, because Apache takes the `Require` of the closest folder. It opens nothing by itself: a visitor reaches
  only what a `DocumentRoot` or an `Alias` names, and a document root is never the home. OpenLiteSpeed reads
  `.htaccess` from a site's own folder down, on the source and here. So a nested site of a CyberPanel whose outer
  folder has rewrite rules starts its own with `RewriteEngine On`: Apache then leaves the outer ones out. Where that
  folder's file asks for a password, the nested site has `Require all granted`, unless it has a `Require` of its own.
- **A home of many files.** The restore extracts the home as the account and has GNU tar compare it with the
  archive. tar names every file whose owner is not the archive's, two lines a file, and here that is every file: a
  home of 20,000 files printed 2.8 MB, past the 2 MiB of output a command's result keeps. The pipe closed there, tar
  ended by a signal, and the import failed with "could not be compared" (HestiaCP and Plesk, 1.2 GB each). The
  comparison's lines are now read as they are printed and only those that tell of another file are kept, so the
  number of files no longer matters; the failure names what tar said first, or how it ended.
- **A folder its owner may not write in.** tar replaces no file and adds none in such a folder (0555, or the 0551 HestiaCP
  gives each `web/<site>`). A sync finds them in the home, so it opens them while tar runs and gives each its mode back
  after it, also when tar fails (`with_open_folders`).
- **A file its owner may not read.** tar cannot open such a file as the account, says so and ends with status 2,
  and the comparison excuses that line. The rule looked for lines that begin `tar: `, but tar begins each line with
  the name it was started by, and the restore starts `/usr/bin/tar`: on the lab server the excused line failed
  the import of a 1.2 GB HestiaCP home. Both forms are read now. The agent runs tar in the C locale, where tar writes
  each byte of a name outside ASCII as three octal digits (`\330\243` for `أ`): a name tar printed is read back as
  its bytes before the file system is asked about it (`tar_unquote`), so an Arabic file name is excused the same way.
- **The mode of a folder this server made.** A domain's document root and the folder of an FTP login are made at
  0750 before the restore, and tar's `--no-overwrite-dir` leaves an existing folder as it is: a Plesk `media/` folder
  at 0755 arrived at 0750. The comparison's `Mode differs` lines name such folders; each one that is a folder here,
  except the home and the folders this server keeps at its own mode (`public_html`, `tmp`, `logs`, `mail`), is
  extracted again alone (`--no-recursion --overwrite-dir`, the names on tar's input), so it takes the archive's mode
  and nothing below it changes. An import and a server transfer do this the same way.
- **A large home.** Each command of a restore ran under the 30 seconds meant for commands that answer at once. The
  lab server extracts 1.2 GB in 8 to 14 seconds, so a home of a few gigabytes would have failed. An import and a
  server transfer now give each command two hours, the bound a source's own step already had, and a database load
  inside them keeps that bound instead of the 280 seconds of a request the management proxy waits on.
- **When an import says imported.** The last step bound the restored certificates and set the record to
  `imported` in one change, and the host applied it after the record was saved: for a few seconds an imported site
  still answered without its certificate. The binding is now its own step that the host applies before it answers
  (`transfers.cpanel_imports.certificates`), and the record of the result, which the host never reads, comes after
  it (`transfers.cpanel_imports.complete`).
- **What the API says.** A record fetched with another panel's own backup is named `<panel>-<user>.tar`; Sync changes
  refuses it with its real reason (that backup has no "changed since"; 14.5 removes the limit); `importMailRouting`
  sent as true for an archive without mail routing is refused in those words.

Not verified against a real source yet: a cPanel server with a valid licence (the account sign-in of 14.3, the SSH
methods, AutoSSL certificates, subdomains and addon domains).

### 14.8 What the first matrix round changed in the readers and the apply step (2026-12-21)

The same plan fields carry these for every panel; a reader fills them from what its panel writes.

- **The account's name.** A source name this server gives no account (capitals, punctuation, more than 16
  characters, a reserved word) no longer stops the read. Without a name asked for, the account gets the nearest
  name this server gives: lowercase letters and digits of the source name, the first 16, with a leading `u` when
  that is still refused. The same source name gives the same name on every read; the review names both
  (`account-renamed`). Whether the name is free is checked where the account is made.
- **Password hashes.** One rule, `xpanel_os::service_password`, says which stored hash is kept, for the reader that
  writes the plan and the API that saves it: SHA-512-crypt (`$6$`, 1000 to 100000 rounds), bcrypt (`$2a$`,
  `$2b$`, `$2y$`, cost 4 to 13) and yescrypt (`$y$`, kept as `{CRYPT}$y$…`), with or without a `{SCHEME}` prefix.
  Dovecot, Pure-FTPd and the panel sign-in check all three. A hash of another scheme (scrypt, Argon2, MD5-crypt but
  for a mailbox),
  or one whose cost a sign-in does not spend, is not kept. The review, the report after the move and the plan of a
  conversion name the scheme once per kind of login, and every login that needs a new password by its own name
  (`password-not-kept` for the account, `mailbox-password-not-kept`, `ftp-password-not-kept` and
  `database-password-not-kept` for the others); a line that names logins ends with the command that sets a new password
  (`xwhmapi mailbox set-password`, `ftp-login set-password`, `database-user set-password`). A password Plesk wrote plain
  (the system user, a mailbox, an FTP account, as it already was for a database user) is hashed while it is read;
  only the hash is in the plan. The account then signs in with the Plesk system user's password
  (`account-password-kept`). A mailbox suspended at the source arrives without its password: no mailbox is
  suspended on its own here, so nobody signs in until a password is set (`mailbox-suspended`).
- **A kept bcrypt panel password.** `moved_password_hashes` took only SHA-512-crypt. So a CyberPanel owner's bcrypt
  hash (`userPassword`) was refused after the account was made, and the review still said the password was kept.
  Migration `0013_moved_password_schemes_contract.sql` lets the table hold `{BLF-CRYPT}` and `{CRYPT}$y$` too. The
  first sign-in that matches stores the password as argon2id, as for SHA-512-crypt.
- **MD5-crypt mailboxes.** HestiaCP 1.4 and 1.5, and old servers of other panels, store mail passwords as MD5-crypt
  (`$1$`). A mailbox keeps such a hash, as `{MD5-CRYPT}$1$…`, in a move and a conversion, so its owner goes on signing
  in to IMAP, POP3, sending and xMail with the old password; a sync changes no password. The review, the report and
  the plan of a conversion name these mailboxes, one line per account (`mailbox-password-weak`): the scheme is weak,
  and a new password is stored as SHA-512-crypt. The hash opens mail only: the account and FTP logins with one get a
  new password as before, and FTP or Web Disk is refused for such a mailbox until it has a new password
  (`validate_service_user_file`). Dovecot 2.3 checks the scheme as it is. Dovecot 2.4 (Debian 13, Ubuntu 26.04)
  refuses it unless `auth_allow_weak_schemes` is on, so `10-auth.conf` holds that line there while a mailbox of the
  server has such a hash, and leaves it out with the change that replaces the last one. The setting concerns stored
  hashes only, all of which this server writes; it opens no other way of signing in.
- **yescrypt.** HestiaCP keeps the system user's hash for the account and its FTP logins (`hestia/user.conf` `MD5`,
  `FTP_MD5`), yescrypt on a current Debian or Ubuntu. These logins now keep their passwords. Every supported system
  has libxcrypt, so Dovecot's `{CRYPT}` and Pure-FTPd's crypt(3) check `$y$`. The Pure-FTPd passwd file gets the
  hash without its `{CRYPT}` prefix. The panel sign-in, xMail and Web Disk check it with the `yescrypt` crate.
  They check it only in yescrypt's own mode with one lane and no added time, using at most 64 MiB, as much as the
  panel's own argon2id. A hash with a higher cost is not kept, and the review names it.
- **A login whose kept password is not saved.** The account's login and its kept password are saved in one write. If
  that write fails, the import fails, and the partial account is removed. The import record says why. No account is
  left with a password nobody knows and no reset asked for.
- **PHP version of a HestiaCP site.** `BACKEND` names a pool template, often `default`. The version is then read
  from the PHP-FPM socket the site's own `conf/apache2.conf` or `conf/nginx.conf` names (`php8.3-fpm-…sock`).
- **yescrypt on Enterprise Linux 8.** Dovecot and Pure-FTPd check a password with the system's `crypt(3)`, and that
  release's knows no yescrypt. There the mailboxes and FTP logins with such a hash arrive without a password, and the
  review names them (`mailbox-password-not-kept`, `ftp-password-not-kept`); the account's own sign-in is not affected.
- **Wildcards.** A HestiaCP alias `*.<domain>` and a Plesk site `*.<domain>` set `wildcard` on that domain. A Plesk
  or cPanel wildcard with a folder of its own keeps it as `wildcardDocRoot`. A site may also hold `*.<domain>` among its
  names while `<domain>` is another site (`ServerName any.<domain>` with `ServerAlias *.<domain>`): the names nobody
  defined then show the folder of the site that holds them (`add_wildcard_name`, one rule for HestiaCP, aaPanel,
  DirectAdmin, Plesk's additional directives and a server without a panel). CyberPanel's `vhAliases` is not read for
  this: OpenLiteSpeed answers only the names its listener maps. The review names a folder that cannot be
  kept, such as one outside the home (`wildcard-docroot`), and a PHP version that was not the domain's
  (`wildcard-php-version`). A `*` record of the zone comes along like any other.
- **Redirects.** `domains[].redirect` is `{ to, code, keepPath }` for a HestiaCP `REDIRECT` with its
  `REDIRECT_CODE`, a Plesk forwarding site (`shosting`) and a Plesk alias with its search-engine redirect
  (`seo-redirect="true"`); the apply step saves it as the domain's redirect, which the state checks. `keepPath`
  adds the path and query asked for to the target, as the source did: HestiaCP writes `return <code>
  <target>$request_uri`, without `$request_uri` for a target that has a path (each site's `nginx.conf_redirect` says
  which), a DirectAdmin pointer that redirects has a rule for each port, and where they differ in `http` and `https`
  alone the target is `//<host>`, which keeps the one the visitor came with; Plesk's alias rule is `RewriteRule ^(.*)$ "https://<main domain>$1" [L,R=301]` (over
  HTTPS when the main domain has a certificate). Plesk's forwarding is `RedirectPermanent / "<url>"`, which adds the
  path to the address as written, so only an address without a path of its own keeps it; one with a path, or one
  with a query, fragment, `%` or `$` the path could not follow, sends every request to the address
  (`redirect-path-not-kept`). A target or status the state refuses is named and left (`redirect-not-imported`). A
  HestiaCP redirect between a site's name and its `www.` name is the site itself here.
- **Autoresponders.** `autoresponders[]` holds `address, enabled, subject, body, htmlBody, startDate, endDate,
  replyIntervalHours`, checked by the rules a saved one passes. cPanel: the message in `.autorespond/<address>`
  with its `Subject:` and `Content-type:` headers and the interval, start and stop of `<address>.json`; the files
  stay in the home. HestiaCP: the text of `mail/<domain>/conf/autoreply.<mailbox>.msg` (a stream has it as
  `hestia/<mailbox>@<domain>.msg`), under the subject "Autoreply" its Exim used, answering a sender again after one
  hour. Plesk: subject, text, replies per day (as
  hours between two replies) and end day of each `autoresponder`. The apply step saves a mailbox's as its vacation
  and any other address's as an address autoresponder, whether or not the mail routing is imported; one the
  routing plan refuses is listed in the result (`autorespondersNotImported`) and does not stop the import.
- **Plesk scheduled tasks** of type `exec` become cron jobs, paused like every imported one. A full path below
  `/var/www/vhosts/<domain>` names the new home, by the rule that rewrites `.htaccess` paths; the same rule now
  serves every panel's cron lines. A task that was off at the source, an address Plesk mailed output to, a task of
  another type and a command that runs a program of the source panel (`/opt/plesk/php/…`, `/opt/cpanel/…`) are
  each named in the review.
- **Plesk FTP accounts** become FTP accounts named `<name>@<domain>`, the domain whose folder holds theirs, in
  their folder under the new home, with the hash of their password and their old name beside the address.
- **Suspension.** `account.suspended` and `domains[].suspended` carry a suspended account (cPanel `SUSPENDED=1`,
  HestiaCP `SUSPENDED='yes'` of the user, a Plesk subscription that is not `enabled`) and a site switched off on
  its own. The apply step creates such a site suspended and suspends the account through the account suspension
  itself, after the restore, which runs as the account.
- **Plesk parts with nothing to import.** The backup's own lists (`.discovered/`, `dump-header`, `dump-index`,
  `archive-index`), the old server's logs and statistics, and an empty `conf` or `apache-files` part are no longer
  listed as unsupported. A `conf` part that holds files is named with its site (`web-config-not-imported`). The
  `key` part is the domain's DKIM private key: the domain keeps signing under its selector and its published
  record stays.
- **Plesk error pages.** Plesk keeps a subscription's error pages in `error_docs/`, beside the document root, and
  serves them as `/error_docs/<page>.html`. A page there that does not link Plesk's `styles.css` is the site's own.
  It moves to `error_docs/` in the document root of each site that shows it (`errdocs` of its hosting, which is off
  unless the customer turned it on; a description without it is an older one, whose sites all show them), so its
  address stays the same. Pages no site shows stay where they are. Plesk names each page
  after its status (`not_found.html` is 404, `maintenance.html` is 503). For a status Error Pages sets here (400,
  401, 403, 404, 500, 502, 503), the `.htaccess` of those sites gets the Error Pages block with
  `ErrorDocument <status> /error_docs/<page>.html`. A status the file's own lines already answer keeps those lines.
  A page for another status keeps its address and is named in the review (`error-page-not-set`). The pages that
  link `styles.css` are Plesk's own; they stay in `error_docs`, which the review offers to remove. The `.htaccess`
  is written after the walk, so the order of the archive does not matter. A sync that brings a changed `.htaccess`
  without the pages writes it without the block.
- **Mail folder names.** Dovecot here keeps a Maildir++ folder name in IMAP modified UTF-7 (`.&BiMGMQY0BkoGQQ-`
  for `أرشيف`), as cPanel's, HestiaCP's and CyberPanel's Dovecot do. Plesk's keeps names in UTF-8
  (`mailbox_list_utf8`), so an Arabic folder arrived as `.أرشيف`: Dovecot listed it but could not open it, and its
  messages were out of reach. The restore now writes a folder name that is not valid modified UTF-7 in that form,
  for every panel; a name already in it stays as it is. A plain `&` becomes `&-` by the same rule. The mailbox's
  `subscriptions` file names its folders the same way, level by level, with its version line, mode and time kept,
  so a mail client that shows only subscribed folders still shows the folder. A cPanel main inbox takes its
  `subscriptions` file with it into its new mailbox.
- **PHP settings in `.htaccess`.** Apache has no PHP module here, so an unguarded `php_value`, `php_flag`,
  `php_admin_value` or `php_admin_flag` line answers 500. Every `.htaccess` of the home (up to 64 KiB, outside the
  mail store) is read: such lines outside an `<IfModule>` that tests a PHP or LiteSpeed module are wrapped, run by
  run, in `<IfModule mod_php.c>`, every other byte kept. `php_value` and `php_flag` settings that apply to the
  whole folder are written to the `.user.ini` beside the file, which PHP-FPM reads (`user_ini.filename` is at its
  default in the pools; Apache denies serving the file). A key the folder's own `.user.ini` already sets keeps its
  value. `.user.ini` was chosen over the domain's PHP settings because it keeps the folder scope, takes any setting
  the account could set itself, and needs no map from folder to domain while the home streams. The review names
  the files (`htaccess-php-settings`), the settings a `.user.ini` cannot hold (`php_admin_*`, a setting inside
  `<Files>` or another section; `php-settings-not-carried`), a file above every site's folder, where PHP-FPM reads
  no `.user.ini` (`php-settings-above-site`), and a file whose sections do not pair up, which is left as it is
  (`htaccess-php-unread`). A sync writes no new `.user.ini`. A `.user.ini` that asks for a larger upload than this
  server lets in stays as it is and is named (`php-uploads-limited`); a domain's own size above the limit is kept and
  reported as the limit it runs with (`php-setting-limited`), and so is a `memory_limit` above the memory of the account.
- **PHP settings that not every site has.** The sites of an account on one PHP version share a PHP-FPM pool, which has
  the values of one of them. A restore therefore writes each value that differs between those sites to the `.user.ini`
  in the document root of the site that set it, below what the folder's own file and `.htaccess` set. A setting that
  PHP reads only as it starts (`allow_url_fopen`, `file_uploads`) cannot differ. An in-place conversion of Plesk or
  HestiaCP writes these files too, as edits its rollback undoes; one of cPanel does not write them. An alias takes the
  PHP settings of its parent.
- **FTP folders behind a link.** An FTP login here opens no folder behind a link, so one whose folder is a link in the
  home, or lies below one, gets the folder the link leads to.
- **Mailboxes that are switched off.** One of Plesk with messages arrives with them and without its password
  (`mailbox-suspended`). One that only forwarded stays a forwarder, and its old mail is named (`maildir-orphan`).
- **Hard links in the first walk.** The walk that surveys an archive before it is read (`Walk::tar`) took a hard
  link's size for data, as the `tar` crate does: the lab's cPanel account (1.4 GB, two linked mails) stopped there
  with "numeric field was not a number". It reads a hard link as the entry without data that
  `cpanel_import/tar_links.rs` already gave the other passes; the same archive now reads into a plan.
- **A mixed-case HestiaCP account's FTP logins** lose the account's prefix whatever its capitals: HestiaCP writes
  the prefix as the account is spelled, and the address is lowercase. The old name stays as it was spelled.

Open after this round: the server adds no `*` record of its own for a wildcard domain; cron
jobs have one notification address per account, not one per job. A redirect keeps the path since round 3 (14.8,
Redirects; `keepPath` in the domain redirect).

### 14.9 What the third matrix round taught (2026-12-21)

Each lesson is fixed where the defect began, with a test that fails without the fix.

- **Names come from tar in C-locale quoting.** The executor clears the environment, so GNU tar prints a member's
  name with octal escapes (`\330\243`) for every byte outside ASCII. A check that took that text for a path missed
  every Arabic name. `tar_unquote` turns the text back into the name's bytes before any path test.
- **A folder this server made keeps the archive's mode.** The compiler makes the home, `public_html`, `tmp`, `logs`,
  `mail`, each document root and each FTP folder before the restore, and `--no-overwrite-dir` then kept the mode
  this server gave them (a Plesk `media/` at 0755 came out 0750). After the extraction, the folders the comparison
  names as `Mode differs` are extracted once more with `--no-recursion --overwrite-dir`, except the five the home
  needs at its own modes.
- **A plan that cannot hold the account is refused before anything is made** (`LIMIT_EXCEEDED`,
  `planShortfall`) when root chose the plan: an import stopped halfway at the fifth addon domain of a plan that allowed five.
- **A redirect keeps the path the source kept** (`keepPath`), on Apache, nginx and OpenLiteSpeed alike.
- **An absolute link into the source home** is written relative to its folder instead of being skipped.
- **The matrix counts a gap the review names apart from a failure** (`namedInReview`): what a panel's own backup
  does not hold (CyberPanel's forwarders, FTP logins and cron, Plesk's events) cannot be imported from it, and the
  review says so.

### 14.10 What sites from a working cPanel server taught (2026-12-24)

Accounts of a CloudLinux cPanel server in daily use were pulled over SSH into a clean Ubuntu 24.04 guest and compared
file by file, row by row and page by page. What an archive alone does not say decided whether a site answered:

- **HTTPS in `.htaccess`.** nginx ends TLS, so `RewriteCond %{HTTPS} off` was always true and such a site redirected
  to itself without end. The Apache module `mod_xpanel_https` answers for the connection nginx had.
- **Short tags.** A server that has `short_open_tag` on for every site runs code that opens with `<?`. With PHP's own
  default the visitor received that code as text, passwords in it included. The reader finds such code and turns the
  setting on in the `.user.ini` of that site alone (`php-short-tags`). Dependency folders are not looked at.
- **PHP settings of the server.** The review of server settings also reads each version's `php.ini` and offers what
  this server can keep per version. Upload sizes stay with this server's own upload limit.
- **PHP settings every site shared.** What the administrator of the source set for a whole PHP version (`memory_limit`,
  the upload and post sizes, execution and input time, `max_input_vars`, the time zone, the session lifetime) is asked of
  each PHP program there and compared with what PHP ships with. A site of that version takes the values that differ, unless
  it has its own; an upload size is taken only above this server's limit. A task reads neither a site's settings nor its
  `.user.ini`, so the ones that decide how PHP reads a program and what its texts and times mean (`short_open_tag`,
  `default_charset`, `date.timezone`) stand in its command: `/usr/bin/php5.6 -d short_open_tag=On …`. A conversion asks
  the same programs before they stop, on a server of every panel, and names the extensions and the encoded files as an
  import does.
- **What PHP forbade a site.** `allow_url_fopen` and `file_uploads` turned off, and the functions of `disable_functions`
  (the server's list with the site's own, as PHP-FPM joins them), stay so for the site. This server's own list is not
  touched: the site keeps the other names beside it (`php.disabledFunctions` of the site), and an owner cannot change
  them. The administrator frees one with an exception for the account. `disable_classes` has no counterpart here and is
  named in the report.
- **PHP of a scheduled task.** A task that names a version (`/opt/cpanel/ea-php82/…`, `/usr/bin/php8.2`) gets this
  server's program of that version, or of the nearest one it can have. For one that says only `php`, `/usr/bin/php` or `/usr/local/bin/php`, the source is
  asked which version that is; without an answer, or where this server lacks the version, a full path becomes
  `/usr/local/bin/php`, this server's default PHP.
- **PHP extensions.** The source's PHP programs name their extensions (`php -m`). Those that not every PHP has, such as
  `mcrypt` or `imagick`, are kept for each version the account's sites ran on (`plan.phpExtensions`). After the versions, a
  server transfer and a conversion install the packages of the ones missing here for the version the sites run on
  (`install_php_versions`, `install-extensions` of the host), test PHP-FPM and reload the pools. One that is installed and
  switched off here stays off; debuggers and profilers are left out. What no package source of this server offers is named
  (`php-extensions-lacking`), and the account comes over without it.
- **Programs that are asked for their settings.** PHP and the database server's program start only when root alone can
  change the file, every folder above it and every link on the way, and they run as the site's user, `nobody` or the
  database server's own user. A database server counts only when it runs as `mysql`, `mariadb` or root. The review names
  any other program, and nothing is read from it (`source-programs-not-started`). A server without a panel names such an
  nginx, Apache or PHP-FPM among what is not offered.
- **A whole answer.** A fetch asks the source about the account before it copies anything. Where the command fails or its
  answer lacks the last line, the fetch ends with the reason, and it can run again as it is.
- **SQL mode.** It belongs to the whole database server, so an account does not bring its own. A mode of this server that
  refuses a statement the old one took, or that reads one differently, is named with the old value (`database-sql-mode`).
- **Database users of a damaged MariaDB.** `mysql.user` is a view there, and no view can be read once its owner
  `mariadb.sys` is deleted. A move of a HestiaCP or Plesk account then reads the users and their passwords from
  `mysql.global_priv`, and the review names the damage of the old server (`source-database-users-unreadable`). A conversion
  keeps that server, which xPanel must read itself, so its plan refuses until it is repaired (`database-users-unreadable`).
- **Character set of a database connection.** Old code that signs in to MySQL without `SET NAMES` gets the character set
  of the server. The source's database server is asked for its own (`mysqld --help --verbose`, no sign-in); where it
  differs from the one here, the review names the sites with such code (`database-connection-charset`).
- **Encoded files.** Folders with files made by Zend Guard, ionCube or SourceGuardian are named before the move, with
  their number. The source's own PHP programs say which loaders they have, and for Zend Guard
  whether they still accept the files (`php -l`, as the site's user): files that the old server runs are
  `php-encoded-unrunnable`, those it refuses itself are `php-encoded`. ionCube's Loader comes with the account like any
  other extension of the old PHP (`ioncube_loader` in `phpExtensions`) unless the old server does not run the files
  either; they are named only where the sites run on a PHP version that ionCube makes no Loader for (5.4, 8.0). An
  in-place conversion on Enterprise Linux fetches it before the stop, on Debian and Ubuntu when the account is taken over.
- **Apache files of the administrator.** Files below `conf.d/userdata` belong to the server, not to the account's
  archive. A fetch over SSH reads the ones of the account, up to 1 MiB each and 24 MiB together, and the review names the
  others (`source-settings-left`); the restore puts what an `.htaccess` can hold before the
  lines of the site's own (`siteLines` of the plan), and the review names every other line
  (`web-config-not-imported`). The nginx files of an account are named (`web-config-not-carried`), and so are all of
  them in an in-place conversion.
- **PHP handlers in `.htaccess`.** `SetHandler` and `ForceType` with a PHP of the old server go behind
  `<IfModule mod_php.c>` for every source: Apache here would send the files as text. On cPanel these lines also decide:
  the package a site's folder names wins over `userdata` for a site that is not on PHP-FPM, another version in a folder
  below is named (`php-version-differs`), a folder where PHP was switched off refuses its PHP files here
  (`htaccess-php-off`), and other endings that ran as PHP are named (`php-other-endings`). This server runs `.php` and
  `.phtml`. Many panels run `.php` alone and send a `.phtml` file as text. Where the settings of the old web server show
  that, the review and the plan of a conversion name the folders with such files and their number (`phtml-runs-here`): one
  that a visitor uploaded years ago would run here.
- **CloudLinux's own PHP packages** (`alt-php74`) have settings apart from cPanel's `ea-php74`. A site on one takes the
  settings of that package and the account's own from PHP Selector.
- **Database users beside cPanel.** A user made by SQL is in no record of the account, and `pkgacct` leaves it out. A
  fetch over SSH asks the source's MariaDB for every user with rights on the account's databases, and such a user moves
  with its rights and its stored password. The name and the addresses of the source mean `localhost`. A login with rights
  outside the account, such as the one of a backup or a monitoring program, is no user of the account: it stays there and
  is named (`database-login-of-server`). An archive uploaded by hand has no such answer.
- **What the source server says of an account** (programs, cron lines, PHP values, the administrator's web server files,
  those database users) holds passwords and secrets of sites. The agent keeps it beside the archive as
  `server/transfers/cpanel/<id>.facts.json` (root, mode 0600), reads it with the archive, and the panel removes both
  together. What the last restore or sync did waits the same way in `<id>.done.json`: the row of a job is cut where it
  is long, so the panel judges an import and a sync by this file, and the job says only how much was restored. A job's
  result and the audit log have none of the source's words. The import's record has only what its plan needs, the
  lines for a site and the stored passwords of the users it makes, and no page shows those.
- **Passenger applications.** Apache here has no Passenger, and one unknown line in `.htaccess` failed every page of
  the site. The lines are guarded, and what they say of an application is read (14.12).
- **Limits.** A mailbox may have had more quota than its whole account; here it gets the account's disk at most.
- **The source stays as it was.** The export folder on the source goes with the connection that made it, so a stopped
  agent or a lost network leaves nothing there. All commands on the source ran at the lowest CPU and disk priority.
- **Stopping a fetch.** A fetch over SSH can be stopped (`xwhmapi job stop`). The stop is taken once the source's own
  export tool has ended, because that tool would go on working there; the copy made here and the export folder on the
  source are removed.

Moving the same accounts on to a second xPanel server taught:

- **Certificates.** A transfer left each site's certificate behind. A site whose own `.htaccess` sends every visitor to
  HTTPS then answered with the default page until AutoSSL issued one after the DNS change. The package now carries the
  certificate and key of each site beside the archive (`certificates.json`, mode 0600, signed and removed like the
  archive), and the site serves it here before the check. One the certificate store refuses is named in the run.
  Both servers need a version that knows the file: an older destination refuses the package.
- **Accounts with many files.** The list of an archive was cut at 2 MiB, about 15 000 files, and the account was
  refused as "the backup archive could not be read". That stopped its transfer and the restore of its own backups. A
  list of files may be 256 MiB, about two million files, or a sixteenth of the server's memory when that is more.
- **Large accounts.** Each command of an account backup had 30 seconds, an archive 2 GiB and a restore review 10 000
  files, so an account of a few gigabytes could not be backed up, restored or transferred. A step now has 12 hours, an
  archive 1 TiB within the free space of its disk, and the review covers every file while its page lists the first
  10 000.
- **File names that are not ASCII.** tar prints them with escapes, and the reader took the backslash for an attempt to
  leave the home: one Arabic file name kept the whole account from being restored or transferred. The names are now
  decoded before they are judged. A name that is not valid UTF-8 is moved with its account, but cannot be chosen alone
  in a restore of single files.
- **The check of a site after an import.** Both forms of its name are asked at the source's own address, then at the
  address the import used over SSH, never through public DNS. A site that only sends visitors on to another site is
  compared by that answer.
- **A name that refuses visitors at the source too.** A live transfer stopped when a domain used only for mail answered
  403 here, as it does there. The same 403 or 404 with the same page in both places now passes; a server error (5xx)
  never does.
- **Memory, quota and closed folders.** A restore staged its archive under `/run`, which is memory: an archive larger
  than that file system could not be restored or received. The archive was also built inside the home, so an account near
  its quota could not be backed up or moved, and a folder the account had closed even to itself (`public_ftp` of mode 0)
  stopped both. Root now writes the archive straight into the backup store, a restore reads it there, and a received
  account is staged on the disk.
- **A second hop.** Moving the imported accounts on to another xPanel showed what one import cannot: the account's own
  limits and mail rules were not carried and nothing said so.
- **A linked server needs a changed first password.** A link code of a root user who still has the installer's password
  was accepted and then never worked; making one is now refused with the reason.
- **A shared IPv4 address.** A destination without one is refused at the review, not after the copy.

The progress of a fetch shows bytes and speed for the home folder but no percentage: the source streams it, and its
size is not known before the end.

### 14.11 The settings of the source decide (2026-12-27)

A panel's folders are where its settings say, and an operator moves them. No reader takes a path, a name or a PHP
version from the layout a panel usually has: it asks the panel's own record, and the configuration the service on the
source runs with. Where the two differ, the running configuration wins and the review names the difference.

**The services of an account.** The plan answers for each service of the account in a fixed list (`services`): websites,
PHP, databases, mail, DNS, FTP, scheduled tasks, certificates, limits and programs. Each answer is `read` (with how many
were found), `never` (the panel has no such thing) or `unsaid` (this source did not say). A reader cannot leave one out:
the list is a struct whose every field it must fill. The review shows the list before the import starts, with what is
left to do by hand under its service, and the report after the import repeats it.

**The web server's own configuration.** One reader (`cpanel_import/web_config.rs`) understands nginx, Apache and
OpenLiteSpeed site configurations with their includes. It takes the names, document root, PHP version, certificate,
forced HTTPS, redirects, rewrite rules, password-protected folders with their users, headers and PHP values of a site.
What has a counterpart in xPanel is set there or written into the site's `.htaccess`; every other line is named in the
review with the site (`web-config-not-imported`), and a protected folder that cannot be protected here is named as open
(`protected-directory-open`).

A rule that a site answers only for some of its names, or only over one scheme, keeps that condition in `.htaccess`; one
whose condition has no counterpart is named and not applied. A folder that the source closes stays closed here, also
where `Order allow,deny` closes it to whom no `Allow` names.

- **Another form of the same rule.** A rule of a virtual host or of nginx meets a request once; an `.htaccess` is read
  again after each rule that leads to another file. Such a rule counts for the first reading only
  (`%{ENV:REDIRECT_STATUS}`). The file a virtual host asks about by `%{DOCUMENT_ROOT}%{REQUEST_FILENAME}` is
  `%{REQUEST_FILENAME}` in an `.htaccess`. Rules under `RewriteEngine Off` stay out.
- **The address as the visitor sent it.** nginx's `$request_uri` holds the query, so a condition with one reads
  `%{THE_REQUEST}`. A redirect that takes a part of the address encodes it again (no `NE`); one with escapes of its own
  beside such a part cannot be written and is named.
- **Settings above the sites.** `<Directory>`, `<Location>` and `<Files>` sections outside the virtual hosts, and the
  access lines of nginx's `http` block, count for each site they cover (a server without a panel). The closest section
  decides who may come in, and the site's own comes after the server's for the same folder.
- **A site in the folder of another.** Every `.htaccess` above a folder counts for it here. The outer site's rewrite
  rules pass over the names of the inner one; the other lines, and its password, cannot be limited and are named with
  the inner site (`web-config-not-imported`).
- **A rule that let in only some visitors** and that no `.htaccess` holds, such as a required client certificate, is
  named as open (`protected-directory-open`).
- **Values.** A notice names a variable or a request header without its value, which can be a secret.
- **Commands and settings.** What the reader has to copy (a command, lines for a configuration file, scheduled tasks,
  an SQL statement) is the notice's `snippet`, ready to run or paste as it stands; `message` says what it is for and
  ends with a colon. A command that needs a password reads it from the terminal, so the password is in no history.
  The page and the report set each snippet in a frame of its own.

**The notices and the table of services.** Each code of a notice belongs to one service, so the table never says
"included" for a service with work left: a password that is not kept, and a file of settings over its limit, have a code
for each service. A test compares the codes of the readers with the lists of the panel.

A password file, certificate or key that a configuration names is read on the source only where every link on its way
belongs to root (`cpanel_fetch/named_file.py`), and a password file only where the web server itself may read it. One
that is not read is treated as missing, which the review names.

**Facts of the server** (`cpanel_fetch/facts.rs`), read once per account over the same connection for every panel: PHP
values of the version each site runs, which domains the mail server delivers itself and which it hands to another server,
Redis or Memcached used by the account's own settings files, and containers that mount a folder of the home.

**What every reader also does**

- A domain whose mail is delivered elsewhere arrives with the matching mail routing, so this server does not keep its
  mail.
- A task that names the source panel's own PHP program names this server's program of the same version.
- A folder with a Git repository, and the account's SpamAssassin settings, are carried; a SpamAssassin rule without a
  counterpart is named (`spam-not-carried`).
- A domain signed with DNSSEC is named (`dnssec-keys-not-imported`): its DS record must go before the name servers
  change.
- A site whose folder the source did not send (`files-not-in-backup`) and a mailbox that arrives empty although the
  source holds mail for it (`mail-not-carried`) are named.
- A database whose name cannot be kept gets a new one and is named; none is left out for its name, except one of
  HestiaCP whose name no file and no query can hold: that database alone is left out and named (`database-skipped`).
- A database that sites of two accounts of a server without a panel use, or two sites of aaPanel, comes once: the first
  of these accounts that is moved brings it with the database users of all of them, and the sites of the others go on
  using it there, as at the source (`database-shared`). aaPanel records one site for a database, so another site counts
  as using it when its own `wp-config.php`, `.env` or `configuration.php` holds the recorded user and password. The
  notice of a later account names the account that has the database. See 17.2.
- The home is the one of `/etc/passwd`. A file a site's configuration names is read as root only when no link on its way
  was made by somebody else.

**DirectAdmin** (the stream of 14.5; `cpanel_import/directadmin.rs`, `directadmin/sites.rs`). The configuration its web
server runs decides where a site lies, who may enter a folder and which rules it has; the rules DirectAdmin's templates give every site are
left out. A suspended account is served from DirectAdmin's own page, so its folder then comes from the records. An
archive without the server's records has the text an administrator added to a domain (`domain.cust_httpd`,
`cust_nginx`, `cust_openlitespeed`): its tokens (`|DOCROOT|`, `|?NAME=value|`) are filled in, and a line only
DirectAdmin can decide (`|*if …|`, a token of its own) is named (`web-config-not-imported`). The PHP settings of a site
are those of its domain (`domain.php.ini`), then those of the account's pool, which holds the text an administrator
added; what DirectAdmin's template writes into every pool is left out. A page `404.shtml` in a site's folder, which
DirectAdmin's Apache shows for that error, is set in the site's Error Pages; on a server converted in place its line goes
into the site's `.htaccess`, which a return takes out again. A DirectAdmin mail filter
throws a message away; it becomes a filter of each mailbox of its domain.

**Plesk.** The subscription's description (`pleskbackup -c`) holds the settings of every site, so an uploaded backup is
read by the same rules; only the `vhost`, `addresses`, `quotas`, `directives` and `left` files of 14.5 need the server.

- The virtual hosts root and the mail root come from `psa.conf`. A subscription's folder that is a link is followed when
  it leads to a folder the subscription's own user owns. Document roots, FTP folders, links and task commands are read
  against both paths.
- The PHP version is the one Plesk gives for the handler, whatever the handler's id says. A site's own PHP values become
  its PHP settings here; those of its FPM pool are named (`php-settings-not-carried`).
- The site's "Apache & nginx Settings" go through `web_config.rs`: index files, refused addresses, headers, MIME types,
  expiry and the additional directives reach the `.htaccess` of the document root. The directives come from the files
  the web server reads, which Plesk's own migrator prefers too, and from the description when there is no file.
  Handlers, body size, the nginx cache, the rules switched off in the web application firewall and any directive
  without a counterpart are named (`web-config-not-imported`).
- A DNS zone that is switched off, or a copy of another server's, is not served here (`zone-skipped`). Records keep
  their own TTL, or the zone's.
- A domain whose mail service is off arrives with remote mail routing. A domain alias with mail forwards every address to
  the main domain. Limits on outgoing mail are named with the account's limits, spam settings with `spam-not-carried`.
- A database user of "any database" gets each database of its server. A database on another server is named
  (`database-skipped`).
- FTP accounts have no quota here: a quota of the source is named (`limit-not-carried`).
- Entries of the folder that belong to another user, and no site is served from, are named (`files-not-in-backup`).

**aaPanel** (`cpanel_fetch/aapanel.py`, `cpanel_import/aapanel.rs`). Each website is one account. The script runs with
the Python of the panel, reads the panel's own databases (sites, domains, databases, FTP, tasks, mail), then the site's
configuration as the running web server includes it, and writes `aapanel.json`, the dumps, the certificate, the site's
folder as `home/` and its mail as `mail/<domain>/` into one stream.

- The site's folder and its running folder come from the web server's configuration. Data that a site keeps on another
  disk behind a link travels with it.
- Rules can stand outside the site's own file. The script sends the main file of nginx or Apache with every file it
  includes, but for the files of the other sites and the panel's own. A section there that covers the site counts for it,
  as on a server without a panel. One that refuses paths by an expression (`LocationMatch`, `location ~`) becomes a
  refusal in the `.htaccess` of the document root, as such a section of the site itself does. A line without a
  counterpart is named with the path of its file (`web-config-not-imported`).
- Apache passes by the rewrite rules of a folder above in a folder whose `.htaccess` has its own. The folders of a site
  where the rules that came from the server's configuration do not count are named with them
  (`web-config-not-everywhere`), whatever panel the site comes from.
- A site whose rules came from the server's own configuration is named with the folder that keeps them
  (`web-config-kept`), whatever panel it comes from.
- **The size of a site's PHP pool** (`pm.max_children`) comes along as `domains[].phpWorkers`, up to 1024 and up to the
  account's limit: on aaPanel from the pool of the PHP version, on a server without a panel from the pool behind the
  site's socket, on cPanel, Plesk and HestiaCP from the site's own pool, on DirectAdmin from the account's pool of the
  site's PHP version, and on CyberPanel from the connections its PHP
  program takes. The sites of an account on one PHP version share a pool here, so the largest of their numbers counts,
  and the account may run as many when the source sets no limit on them. A pool
  here ends a page after 300 seconds; a source whose pool gives it more time (`request_terminate_timeout`) is named with
  both (`php-time-limit`).
- A limit the source says nothing of is that of the account's plan, and a plan that is made for it gets this server's
  defaults. The review and the report name these limits once per account with their values (`limits-not-stated`), such
  as memory, CPU time and processes on every panel that has no such limits or none the reader knows. DirectAdmin's
  (`CPUQuota`, `MemoryHigh`, `TasksMax`) come along, and CyberPanel's where the package enforces its limits. HestiaCP's
  are named only: they hold the user's own sessions there, and none of the PHP of its sites.
- A child site and a domain bound to a folder become domains of the account.
- The panel stores a mailbox password in a form this server refuses and, beside it, a reversible one. The script checks
  the word against the stored hash on the source and sends only a SHA-512-crypt hash of it; a word that does not fit
  leaves the mailbox for a new password.
- Forwards, catch-all, copies, automatic replies, filters and DKIM keys come from the mail plugin; the zones from the
  files its DNS server answers from.
- Tasks that name the site's folder arrive paused. A backup task, a script of several lines and a task that names no site
  are named.
- A database the panel gives to no site is named (`databases-unassigned`), as are databases of another kind, limits of
  the web server and remote addresses of database users. A Node.js or Python project becomes an application here (14.12).
- The rules an administrator gave the panel's firewall (`free_waf`, or `btwaf` for nginx and Apache) are named with their
  folder (`web-config-not-imported`): the refused addresses, the rules for web addresses, file types, browsers and
  countries, and the limits of requests. What the firewall is installed with, and its exceptions, are not.
- A folder where nginx keeps pages for a while (`proxy_cache_path`) is left out of the site's files.

**Virtualmin and CloudPanel** (`cpanel_import/{virtualmin,cloudpanel}.{sh,rs}`, `cpanel_import/recorded.rs`). Both set up
the web server, PHP and the database server of the system, so their sites, PHP versions, databases and grants are read as
those of a server without a panel, below. A second script goes before that one and prints the panel's records, which
decide what an account is and add what the services do not say. Every command of both only reads; no command of
Virtualmin is run, since one that lists can write its records again. A plain password in a record is never printed. Both
readers were written against the published format of the records and tried on fixtures, then on a real installation:
Virtualmin 8.3.0 with Apache and CloudPanel 2.5.4, both on Debian 12, with sites that each hold a hard case.

- Where root needs a password for the database server, the one the panel holds is used: `pass` of Webmin's
  `mysql/config`, or what `clpctl db:show:master-credentials` prints. It stays on the source and reaches the client
  through its environment alone.
- A site a record names and the system has no user for is named beside the list (`source.unlisted`), with every site of
  the web server that no record has. A database a record lists and the server lacks is named (`database-skipped`).
- **Virtualmin**: an account is a top-level virtual server with its sub-servers and aliases. Its records
  (`/etc/webmin/virtual-server/domains/<id>`) name the user, the home, the web folder, the PHP version, the databases,
  the plan and the limits. Mailboxes are the logins of the server's group: the folder of their mail comes from Postfix
  and Dovecot, their addresses, forwarders, catch-all and automatic replies from the tables Postfix names, their quota
  from `repquota`. Zones come from the files BIND names. What Virtualmin writes into a site for itself (the names and
  redirects of webmail and of the panel, the page of a disabled server) is left out.
- A Virtualmin server that is switched off arrives switched off, with the passwords and tasks it had before; one
  sub-server that is off arrives off alone.
- Named and not moved from Virtualmin: a forwarder to a program, tables of addresses in LDAP or a database, mail outside
  the account's home, rules for procmail, tasks of a mailbox's own login, a zone on another name server.
- **CloudPanel** (version 2): each site has a Linux user of its own, so each is an account. The records are the panel's
  SQLite file, opened for reading. Node.js and Python sites become applications (14.12); tasks come from the records and
  the user's crontab; FTP users keep their password.
- Named and not moved from CloudPanel: SSH users, a database on another server, a Varnish cache in front of a site, the
  target of a reverse-proxy site. It has no mail server and no name server, and the report says so (`mail-not-carried`).
- Neither panel can be converted in place.

**A server without a panel** (`cpanel_import/generic.sh`, `cpanel_import/generic.rs`). One script asks the services what
they run with, and the transfer, the list of accounts and the in-place read all take its answer. It writes nothing.

- Sites come from `nginx -T` and from the files Apache names as the ones it reads (`-D DUMP_INCLUDES`), asked of the
  running program with its own options; a file that is not included is no site. nginx in front of Apache on the same
  server is one site. PHP versions and values come from the PHP-FPM pool behind the site's socket.
- A `www.` name that leads where its domain leads needs no word: the redirect of a domain is the one of its `www` here.
  One that leads elsewhere, or alone, is named (`redirect-not-imported`).
- The main domain of an account is the site served from its `public_html`, else the one whose folder holds all its other
  sites, else the shortest name, the first of the alphabet. A name below another site's name is never chosen by its folder.
- An account is a Linux user whose home, as `getent passwd` says it, holds sites. A folder in no user's home, such as one
  of `www-data`, is an account of its own named after its domain; in a transfer it becomes `public_html`. A login with
  `-`, `_` or more than 16 characters gets a name of this server's form (`user`), and `sourceAccount` keeps its own.
- A database belongs to a site when the site's settings file (`wp-config.php`, `.env`, `configuration.php`) names it with
  a user who is granted it and with that user's password. The script proves the password there and prints none: it
  compares the hash the server stores, and where only the server can compare it (`caching_sha2_password`,
  `sha256_password`, `ed25519`) it signs in with that user and password, over the socket and then on 127.0.0.1. A
  password that was not proven gives nobody a database. One that no site proved to be its own goes to the login whose
  name and `_` begin its name, the longest that fits. The users of a database travel with their stored hash and grants.
  The rest are named (`databases-unassigned`), and so are databases on another server and PostgreSQL. When the database
  server refuses its list, the review stops (`databaseList`): no database is taken for none.
- The certificate, key and password files a site names are read as root, but never through a link that root did not make.
- The user's crontab arrives paused. FTP logins that ProFTPD (`AuthUserFile`) or Pure-FTPd (`pureftpd.passwd`) keeps with
  a password come along. Lines of `/etc/cron.d` that run as the user, other FTP logins into the folder and mail the
  server delivers for its domains are named, with every line of the configuration that has no counterpart.
- Names served by an application or from a folder that is not there are named beside the list (`source.unlisted`).

### 14.12 Applications (2026-12-29)

An application that ran at the source is registered here with the service of the account's own **Applications** page, so
its site answers after the move. The readers, the move, the sync and the in-place conversion share one path: the readers
note what they meet, `cpanel_import/applications.rs` makes the plan's `applications` of it, and
`cpanel_imports/applications.rs` of the API registers them once the files and databases are in place.

**What is read, and where the format is told.**

| Source | What says it | Format |
|---|---|---|
| cPanel, Application Manager | `userdata/<user>/applications.json` and the web server's Passenger lines | [Application Manager](https://docs.cpanel.net/cpanel/software/application-manager/), [`list_applications`](https://api.docs.cpanel.net/openapi/cpanel/operation/list_applications/), [the files of an application](https://docs.cpanel.net/knowledge-base/web-services/how-to-install-a-node.js-application/) |
| CloudLinux selectors, on cPanel and DirectAdmin | the Passenger lines and the `SetEnv` lines they write into the site's `.htaccess`, and the `passenger_wsgi.py` that loads the customer's file | [CloudLinux OS components](https://docs.cloudlinux.com/cloudlinuxos/cloudlinux_os_components/); the start file as public projects keep it, such as [this one](https://github.com/irzaip/trampill_py/blob/main/passenger_wsgi.py) |
| Plesk, Node.js, Python and Ruby | the Passenger lines of the site's `nginx.conf` and `httpd.conf` | [Node.js support](https://docs.plesk.com/en-US/obsidian/administrator-guide/website-management/nodejs-support.76652/), Passenger's own references for [Apache](https://www.phusionpassenger.com/docs/references/config_reference/apache/) and [nginx](https://www.phusionpassenger.com/docs/references/config_reference/nginx/) |
| aaPanel, Node.js and Python projects | the project's record in `sites.project_config` | [`nodejsModel.py` and `pythonModel.py`](https://github.com/aaPanel/aaPanel/tree/master/class_v2/projectModelV2) |
| DirectAdmin, HestiaCP, CyberPanel, a server without a panel | no list of applications: the web server hands a path to a port or a socket of the server, and a program waits there | the web server's configuration, `ss -lntxp` and `/proc/<pid>` |

- A program that waits on a port or a socket is asked for its folder, its command, its environment and the systemd
  service that starts it, on the source and only by reading (`facts.listens`). A program that pm2 or supervisor starts
  has no service of its own. An archive alone says nothing of running programs, so a site it hands to a port is named.
- The command must come down to one startup file in the account: `node [options] file`, `python file.py`, and
  `gunicorn` or `waitress` with a module. Options of Node.js go to `NODE_OPTIONS`. Anything with more words is named, and
  no command of the source is ever run here.
- The plan has for each application the site, the path, the folder, the startup file, the runtime with its version, the
  mode, the port, whether it ran, and the names of its variables. The values are in the plan's private part, which no
  page, notice or log shows; what a login, systemd or pm2 put into the environment is left out.

**What the import does.** It takes the runtime this server has. The move of a server and the conversion install a missing
one first (Node.js, npm, `venv`, the Python version the application had); an archive import alone names it. Python runs on
the version it had when this server has it, else on the nearest, from an environment of its own; Node.js and Ruby run on
the server's one version, and another major version is named (`application-version`). The packages are installed by the
account's own package step, never as root, with at most 30 minutes for one account. It starts what ran at the source and
watches it for some seconds. No failed step fails the move: the notice names the step and the page that finishes it.

- A Node.js program here answers on a socket and no longer on a port. The panel loads
  `/etc/xpanel/runtime/node-listen.cjs` before the program, which gives the first port the program opens to that socket,
  as Passenger does ([reverse port binding](https://www.phusionpassenger.com/library/indepth/nodejs/reverse_port_binding.html)),
  so a program with a port of its own needs no change.
- A second import, and a sync, leave alone what stands under the same name or at the same address: a sync registers
  nothing, and an application the customer changed here stays changed. A second import repeats only a step that failed.
  A sync brings the source's package folders with the changed files, so the packages are installed here again after it,
  and an application that runs starts anew.
- In a conversion the list of waiting programs is taken before the old services stop (`programs.json` of the snapshot).
  The service of an application is switched off, because the panel starts the program; a service that starts several, such
  as pm2's, goes on and is named (`account-service-application`).
- A conversion leaves an application the packages it ran with: where `node_modules`, `.venv` or `vendor/bundle` lies in its
  folder, nothing is installed, since these are the versions that work and the return needs them as they are. A move
  installs them again, because compiled packages belong to one system. The snapshot of a conversion records which of the
  folders an installation makes were not there, and a return moves those aside.

**What stays a notice.** `application-not-carried`: a program that is no Node.js, Python or Ruby (Java, Go, .NET), an ASGI
server, a command with more in it than a startup file, a startup file outside the account, an application in the home
folder itself, more than 10 applications. `application-static-files`: the old web server sent the site's files before it
asked the application, and an application at `/` answers every address here. `application-path`: Passenger gave an
application on a path its addresses without that path. `application-variables`: a variable this server does not take.

**Tried** in the lab on 2026-12-29, from a server without a panel (Ubuntu 24.04, nginx) to a new one: Node.js started by
systemd and by pm2 on a port of its own, and Flask under gunicorn, once as a file with a secret variable and once as a
package whose files import each other. All answered here. A Perl program, a command with an argument of its own and an
application whose packages no registry has were named, and their accounts moved. Two syncs changed no application. The
other sources rest on tests with the shapes above.

**Not read.** CloudLinux's own records in `~/.cl.selector` for Node.js, Python and Ruby, whose format has no public
description, and the applications of DirectAdmin's [Nginx Unit](https://docs.directadmin.com/webservices/nginx_unit/).

## 15. Converting a server that runs another panel

The first design, a script that packed every account, removed the panel and imported the accounts again, is gone: it kept
each account on the disk three times and had no way back but a snapshot of the machine. Section 18 is what ships.

## 16. PHP versions of a moved server (2026-12-21)

A moved or converted server comes out with every site on the PHP version it ran. Where that version cannot exist on
the new system the work goes on, the site runs on the nearest version, and the review and the log say so.

### 16.1 What each system can install

`XpanelOsProfile::php_versions` lists the versions the system's package source builds (`docs/INSTALL.md`, PHP
versions): 5.6 and 7.0 to 8.6 on the Debian family, 7.4 to 8.6 on Enterprise Linux. `GET /api/server/php/manage`
reports them as `installable` (not installed yet) and `buildable` (all of them, each with its upstream lifecycle),
and in both lists PHP 5.4, which every system builds from source (`fromSource`,
`XpanelOsProfile::installable_php_versions`). A version in neither list and not installed is not built for this system.

### 16.2 The rule for a site

| The source version is | The site runs on | What the operator reads |
|---|---|---|
| installed here | that version | nothing |
| not installed, built for this system | that version, once it is installed (16.3); until then the nearest installed | "PHP 7.2 is not installed here and this system can install it" |
| not built for this system | the nearest version above it that is installed or that this system can install, else the highest below it; one that is not installed yet is installed as the line above says | "PHP 5.3 is not built for this system, so old.example would run on PHP 5.4, the nearest version this system can install" |
| 5.4 or older, going to PHP 5.4 | PHP 5.4, by the lines above | as above, and "PHP 5.4 gets no more fixes from its makers and is meant for old.example; the other choice is PHP 5.6, which you can set for a site after the import" |
| not named by the source, whose default is known (below) | the source's default, by the lines above | as above |
| not named by the source | the server default | "the source names no PHP version for old.example: each would run on PHP 8.3, the default here" |
| named, with the host's PHP unreadable | the server default for an import; the source's own version for a transfer | "the installed PHP versions could not be read, so old.example would run on PHP 8.3, the default here" |

A cPanel source has two places for the version. The PHP Selector of CloudLinux counts only for a domain whose
MultiPHP version is the server's default or inherited, and never for PHP-FPM, `alt-phpXX` or the selector's `native`
choice. An SSH fetch reads the server's default and whether it has PHP Selector: its program `/usr/bin/selectorctl` and a
version in `/etc/cl.selector/selector.conf`. Without them nothing on that server followed `~/.cl.selector` or an
`alt-phpXX` line of an `.htaccess`, which came with the account from another server: each site keeps the version it ran
on and the review names the files (`php-selector-unused`). The settings the account made in the selector for its
version (`alt_phpXX.cfg`) become the PHP settings of the sites the selector decided for; one this server does not take
is named (`php-setting-not-carried`). An uploaded archive that leaves the version unsure names them instead
(`php-selector-options`).

A source that names no version and a version missing here are different lines of the review (`php-version-unknown`
against `php-version-installable` and `php-version-not-built`; `php-versions-unread` for the unread host), so a
reader that passes no version shows as that, never as a clean import. One function decides
(`xpanel_os::validate::nearest_php_version`, which takes PHP 5.4 only for a site that asked for 5.4 or older;
`php_other_choice` beside it names the version to offer instead), for archive imports (`cpanel_imports::php_for`) and for transfers
between xPanel servers (`transfer_runs::moved_php`).

### 16.3 Who installs a missing version

- **A transfer session** (sections 4 to 7) installs each version its selected accounts use, this host lacks and this
  system builds, before the first account is imported (`transfer_runs::install_php_versions`). It applies the same
  reviewed change as **Software, PHP** (`POST /host/php/manage/apply`, `install-version`) and waits for its job. Each
  outcome is a `php` line in the session log, shown on the transfer progress panel: installed, not built for this
  system, or could not be installed with the version the sites run on instead. No outcome fails the transfer, and
  the pre-flight names a missing version as a warning (`php_install` or `php_not_built`), never as a blocking
  problem.
- **The move of a server** (`import server` and the page **Move a server**, `importWith`) installs the versions of the
  plan's `phpInstallable` with the same function, after an account was read and before it is created. Accounts that are
  moved side by side wait for one another there, so a version is installed once. The install job is one of the account's
  `jobIds`, so the command and the page show it as a step of the move. The line `php-version-installable` goes when
  the version is here; after a failed install it says why and which version the sites run on, and the move goes on.
- **An archive import alone** (sections 10 to 14, `import start`) reviews one archive and installs nothing itself: its
  request answers when the account is built, and an install takes minutes. Its plan carries
  `phpInstallable`, the versions the archive needs that this system can install, and its review lines carry the code
  `php-version-installable` or `php-version-not-built`. An operator installs under **Software, PHP** first, or
  imports and accepts the nearest version.
- **Server settings from a cPanel source** (section 12): a default PHP version this system can install stays
  blocked until it is installed under **Software, PHP**; one this system does not build, and PHP 5.4, leave the
  default here as it is, and the row says so.
- **The in-place conversion** (section 18) has the same function to call with the versions its accounts' backups
  name, before it imports the captured accounts. It never builds PHP 5.4 there: the sites are stopped then, and the
  build takes minutes to an hour. A conversion of aaPanel builds it before the stop (18.8); elsewhere the sites run on
  the other version of 16.2. The plan names those sites and that version before anything starts, and how to install PHP
  5.4 and choose it afterwards.

The same two moves install the runtime of an application (14.12) from the software center, one after another.

### 16.4 What is checked for old and new versions

- The FPM pool and master files the product renders use only directives PHP-FPM 5.4 knows; a test renders them for
  5.4, 5.6, 7.0, 7.4, 8.5 and 8.6.
- The account probe script keeps to syntax PHP 5.6 reads.
- opcache is tuned on the PHP-FPM command line, so the same unit serves a version that packages opcache and one that
  builds it in. The Software, PHP page lists a built-in module as loaded, with no package to install.

### 16.5 Not verified yet, and the checks the lab run makes

Package names were read from the repositories; no version outside 7.4 to 8.4 was installed by the product yet. The
lab release checks, on Ubuntu 24.04 with PHP 5.6 and on Enterprise Linux 9 with PHP 8.6:

1. `xwhmapi` or **Software, PHP**: install the version; the job succeeds and `dpkg -l` or `rpm -qa` shows every
   package of `php_packages` for it.
2. Assign a site to it: `systemctl is-active xpanel-php-fpm-<user>-<version>.service` answers `active`, and
   `php-fpm --test` on the rendered files passes.
3. `curl` a page that prints `PHP_VERSION` and `extension_loaded('json')`, `('Zend OPcache')`, `('zip')`,
   `('mysqli')` on that site.
4. The account probe on that pool answers (PHP 5.6 reads the script).
5. On Enterprise Linux 9, ask for PHP 5.6: the answer is the refusal of 16.1, and nothing is installed.
6. A transfer of an account that uses a version missing on the target: the session log holds the `php` line, the
   version is installed and the site answers on it; the same with a version the target cannot build, where the site
   answers on the nearest version.
7. phpMyAdmin still opens with PHP 8.5 or 8.6 installed beside an older version.

## 17. Database names of a moved site (2026-12-21)

A site's own configuration names its MariaDB database and its database user. Plesk, CyberPanel and a cPanel server
with prefixing off name them freely, so an import that moved every name into `<account>_` left the site answering
500: in the lab a Plesk site that names `psrc1_shop` got `psrc1ftp_psrc1_shop`, and CyberPanel's `ydb1_main` became
`ydbcy3008_ydb1_main`.

### 17.1 The rule

- An account owns the MariaDB databases and users its saved state records
  (`accounts/<username>/databases/mariadb/`), whatever they are called. A name is nobody's because of how it starts.
- A name made in the panel (create, rename, the database of an installed application) is `<username>_<suffix>`, as
  before. Renaming a kept name gives a prefixed one.
- A name that comes with an import, a transfer between xPanel servers or the Database Map Tool stays as written when
  all of these hold:
  1. MariaDB can hold it: letters, digits, `_`, `-` and `.`, starting with a letter or digit; 64 characters for a
     database with each `_` counted twice, 32 for a user. Capitals stay. The name is a file name too, so `..` and a dot
     at its end are refused. A name made in the panel has no `-` and no `.`. A longer name of letters, digits and `_`
     gets one in the account's prefix, cut and ended with a digest of the whole name (`database-renamed`).
  2. It is not MariaDB's own: the schemas `mysql`, `information_schema`, `performance_schema`, `sys`; the users
     `root`, `mysql`, `public`, `debian-sys-maint`, those that start with `mariadb.` or `mysql.`, and for a new user
     `event_scheduler` (one saved earlier still reads). Nor is it one of the panel's own: `xpsso-...` signs in to
     phpMyAdmin and `<database>.definer` runs the views of a database.
  3. This server does not reserve it: its part before the first `_` is none of the reserved usernames or reserved
     username prefixes (`RESERVED_USERNAMES`, `RESERVED_USERNAME_PREFIXES`). That covers `test` and `test_...`, which
     a default MariaDB opens to every user, and names such as `xpanel_...`, `root_...` and `mysql_...`.
  4. No account's saved state records it, for either engine, and MariaDB does not hold it.
  5. Its part before the first `_` is not the username of another account.
- Capitals make no other name: conditions 4 and 5 and every uniqueness check compare without regard to ASCII case,
  so `Bob_Shop` is not kept beside the account `bob` or beside `bob_shop`.
- The store asks whether a name is taken inside the locked write that saves it, so two writers cannot both keep it.
- A new account may not take a username that is, or is the part before the first `_` of, a MariaDB name another
  account's state records.
- An import that gives the account another name keeps its database and user names too: `pwp1_wp` of a Plesk system
  user `pwp1` stays `pwp1_wp` in the account `wp1`, since `wp-config.php` names it. Only a name with no room moves,
  and the review says so: `<source>_x` becomes `<target>_x`, or `<target>_<source>_x` when that one is taken as well.
  An account imported before this rule keeps the names it was given: `import sync` reads them from its saved plan.
- A transfer between xPanel servers renames an account only when its name is another account's here or a reserved
  one, so conditions 3 or 5 already refuse `<source>_x`. It becomes `<target>_x`, and the review lists each such
  database with its new name (`renamedDatabases`).
- A transfer between xPanel servers keeps the panel password. The manifest carries the stored hash under
  `bundle.account.login` (argon2id, or a moved SHA-512-crypt hash) over the pinned connection; the import takes only
  a hash this server can check (`auth::is_panel_password_hash`). A live move takes the hash again with its last copy,
  so a password changed at the source meanwhile signs in after the switch; one set here since the import stays
  (`follow_password`). Two-factor sign-in is not carried: its secret is
  sealed with the source's key. The log of the transfer names each account whose password or two-factor sign-in did
  not come.
- The three validators (`xpanel-core`, `xpanel-os`, `xpanel-state`) accept the same names, with no trimming; one
  table of names in each crate's tests holds them together.
- PostgreSQL names are unchanged: every one carries the account prefix.

### 17.2 Where it is decided

| Place | What it does |
|---|---|
| State store (`keep_database`, `keep_database_user`) | Conditions 1, 2, 3 and 5, and under its lock a name no account records. `create_database`, `create_database_user` and `rename_database` keep the prefix. `create_account` refuses a username that heads a recorded name. |
| Import review (`cpanel_import/db_names.rs`) | Reads the saved state and MariaDB. A name with no room moves into the prefix of the account with `database-renamed` or `database-user-renamed`, which names the old name, the new one and says the site's configuration must use the new one; grants follow the database. When the prefixed name has no room either, the name is left out with `database-skipped` or `database-user-skipped`. Every name of the plan is asked, and of two names that differ only in capitals the second one moves. A name the server reserves (condition 3) is given the prefix when the archive is read. With MariaDB unread the review is refused while the archive names a database or a database user. |
| Shared database (`db_names::leave_shared`, `server_move::moved_databases`) | The API sends the review the databases that accounts of the same source brought and still have (`movedDatabases`). One that this account's or that account's plan marks `shared`, and whose database users are all there, leaves the plan: it is not copied, renamed or synced. The queue of a move waits for an account that is bringing such a database and then reads the archive again, so when that account fails, this one brings the database. An import started alone from a review older than the other account is refused, since the name is taken: read the archive again. |
| Import and transfer build (`server_databases::assert_kept_name_free`) | The API reads `GET /host/databases/names` again just before the state write and asks every name of it, prefixed or not. A name MariaDB holds by then, or an unread MariaDB, stops the build with nothing changed. A transfer renames only what its review lists, so any other name with no room fails that account with the name in the message. |
| Import batch (`server_databases::plan_name_conflicts`) | A review lists a database or database user name as a conflict when the saved state records it or an import read earlier and not built yet names it too; the import step refuses it before anything is saved. It lists the recorded name in the same way when the archive's own account name heads it. Reading the archive again after the earlier import is built gives the name its prefix. |
| Database rename (`mariadb_ops::check_rename`, `inplace_adopt::db::rename`) | The host moves the tables to the new name (`RENAME TABLE`; with triggers, `ALTER TABLE ... RENAME` under a write lock that begins before the triggers go), so no row a site writes meanwhile is lost: a query that finds its table gone fails. Views, routines, triggers, events and grants are made again under the new name, and the empty old database goes last. One of the two names is the account's saved database and no account records the other. The record follows; when it cannot be saved the database moves back. A move that fails is put back, and one that was cut off goes on when the same rename is asked again (`/var/lib/xpanel/database-renames`). A query that holds a table longer than 30 seconds stops the rename before anything moved. |
| Transfer restore (`transfer_tasks::restore`) | Checks that the account's state records every target of the database map before the first statement. |
| Host | The SQL builders take any name MariaDB can hold. The drop route, the cleanup of a removed account and the phpMyAdmin sign-on decide by the saved state, not by the prefix. |

### 17.3 Open

- The cPanel account sign-in, and a folder that no web server of a source with no panel serves, still offer only
  `<user>_` databases to choose from.
- The readers' own tests for Plesk and CyberPanel still expect the old names.
- Not run on the lab machines yet: a Plesk and a CyberPanel import whose sites answer with no edit.

## 18. In-place migration engine (2026-12-21)

Goal (2026-12-21): one deterministic, resumable and reversible engine that turns a live server running
cPanel & WHM, DirectAdmin, Plesk, HestiaCP (or VestaCP), CyberPanel, aaPanel or no panel into an xPanel server on the same
machine. It keeps every site's files, mail and databases where they lie (no copy where a rename or the running
database server serves), proves the result, rolls back by itself when a critical check fails, and removes the old
panel only on request (`cleanup`) or with `--cleanup-after-verify`.

The operator's guide is [CONVERT.md](../CONVERT.md). A real run is open for the panels and systems on which a whole one
and its way back have passed (`PASSED` in `inplace/cli.rs`); everywhere else the engine plans.

### 18.1 Commands

`xpanel-ctl inplace <command>` from the extracted release, as root. `scripts/install.sh --migrate-in-place` runs
`apply`, which makes the plan itself, passing `--dry-run`, `--cleanup-after-verify` and `--no-auto-rollback` through,
and its installer options after `--`: the plan reads them (`--engine=openlitespeed` keeps OpenLiteSpeed's
packages, units, user, folders and package source, which a CyberPanel server already runs).

| Command | Changes the server |
|---|---|
| `detect [--json]` | no |
| `plan [--json] [-- <installer options>]` | no: the read-only preflight and the whole plan |
| `apply [--run-id ID] [--dry-run] [--cleanup-after-verify] [--no-auto-rollback] -- <installer options>` | yes |
| `status [ID] [--json]` | no: every run or one, and for a run that is not at its end the whole commands that go on or back |
| `verify ID [--json]` | no: runs the checks again and records them |
| `rollback ID` | yes: puts back what the journal records, newest first |
| `cleanup ID [--dry-run]` | yes: removes the quarantined panel, then the final verification |

The invocation is the authorization: no command asks a question, records an approval or waits for one. A dry run
(`apply --dry-run`, `cleanup --dry-run`) makes every check of the real run and prints each action in order; it
writes nothing outside the journal's own folder.

### 18.2 The journal

`/var/lib/xpanel-inplace/journal.sqlite` (folder 0700, file 0600), SQLite through the workspace's bundled
`rusqlite`, opened with `journal_mode=WAL` and `synchronous=FULL`. It exists before xPanel is installed, so it is
not xPanel's control database; after the cutover xPanel reads it through the agent (root) for xWHM.

- `runs`: id (UUID), created, panel, panel version, system, options, the plan as JSON with its SHA-256, phase, state
  (`RunState`).
- `steps`: run, sequence, phase, name, state (`StepState`), started, ended, detail, error and the step's `Undo`.
  A step that changes the server writes its row with its `Undo` **before** it acts (`started`) and marks it `done`
  after. A resumed run does a `started` step again, so every step is idempotent: it checks what is already true
  before it acts.
- `checks`: run, pass (`before`, `after`, `final`), and each `Check`.
- `snapshot_files`: run, path, SHA-256, mode, size.

One run holds the lock (`flock` on `/run/xpanel-inplace.lock`); a second command that changes the server refuses at
once. `status`, `plan` and `detect` take no lock.

A run writes a line with the time and the step's name to its error output as each step starts, and one with the error
when it fails; the answer is on the output. A run in a systemd unit of its own with a log file can so be followed, left
and followed again. Every `inplace` command ignores the end of its terminal (`SIGHUP`), and so does what it starts, so a
connection that drops ends no run.

A restart of the server while the sites are down for a run or its return is not left to an operator either. Before the
cutover and before a return the engine lays `/etc/systemd/system/server-conversion.service` ready (`restart.rs`), which
the next start of the server runs: `xpanel-ctl inplace after-restart <id>` goes on with the run, or back where it cannot
go on. The command that laid it takes it away when it ends, however it ends, so only a restart or a killed command
leaves it. After three restarts in one run it waits for the operator (`INPLACE_RESTARTS`), as a run does that a restart
cut before the stop, one with `--no-auto-rollback` cut among its packages, and one that was killed without a restart:
`status` names both commands, `apply --run-id=<id>` and `rollback <id>`, and while a run is open root's sign-in on a
terminal says to ask it (`/etc/profile.d/xpanel-conversion.sh`, which goes with the end of the run).

Before the journal calls a step done or undone, the engine has the kernel write everything out (`sync`), so the journal
never knows more than the disk after a power cut. Inside a step that brings packages this is not enough: what their
scripts wrote last can be lost while dpkg already holds the package for installed (in a trial with a hard reset one minute
into `install`, Postfix came back with an empty `master.cf` and took no letter). A run whose server restarted during
`packages-ahead` or `install` therefore only goes back: `apply --run-id` refuses (`INPLACE_RESTARTED_IN_INSTALL`), and
`status` names `rollback` alone; then the conversion starts again. A run that was killed, or whose server restarted in
any other step, goes on. Before each change apt makes, dpkg ends one that was cut off (`dpkg --configure -a`), as the
installer does.

The command that holds the lock has a temporary folder of its own, `/var/lib/xpanel-inplace-tmp`, for every panel:
each program it starts gets it as `TMPDIR`, so a `/tmp` that is small, shared or mounted `noexec` (cPanel's) does not
stop the installer. Its mode is `/tmp`'s (1777), since a program that runs as its own user writes there too: MariaDB's
package makes the first tables as `mysql`, and with a folder only root enters it ends without them and without an
error. The folder goes when the command ends, after a rollback too, and the next command removes what a killed one
left. The preflight counts 1 GiB in `/var` for it and the fetched packages, beside the snapshot, and 2 GiB in `/` for
xPanel's packages, whose files lie in `/usr` and `/opt`; on one filesystem it asks for the sum. A conversion of one site
that also built PHP 5.4 took 1,560 MiB at its peak.

A return writes too: the journal, the old packages, the files it puts back. So the step `snapshot-space` makes
`/var/lib/xpanel-inplace/reserve`, a file of 512 MiB whose blocks are taken from the disk. It goes before the first
write of a return, when a run ends before the cutover, and when a run is verified.

### 18.2.1 Critical or a warning

What a run finds wrong is one of two things. **Critical** stops it: the plan's refusals before anything changes, a
failed step or a failed critical check afterwards, which rolls back. Everything else is a **warning**: the run goes on
and names it in the plan, in `inplace status`, and in xWHM under Warnings and as `not-carried` rows.

| Critical | A warning |
|---|---|
| An unsupported system, a container, two panels, xPanel already there, no way to sign in afterwards | A host name, nameservers, administrator's email or upload limit the panel does not give or xPanel does not take: the default below |
| Too little space; a home, mail root or mount point that cannot be renamed; a folder of the system itself | A backup or log on another filesystem, which stays where it lies |
| MySQL 8, a database that would arrive empty, an account that cannot be read, a mailbox in Dovecot's `mdbox` or `sdbox` format (cPanel's Mailbox Conversion makes it a Maildir) | A PHP version the panel names nowhere, a PostgreSQL database |
| An account's state xPanel refuses, a package step that fails, mpm-itk not built (it keeps the accounts apart) | Webalizer, AWStats or the mail search index not built on Enterprise Linux: the agent builds it again by itself |
| A site or portal with another status, another served certificate, a database without one of its tables, a mailbox or a database that is empty now; a mail domain whose mail the server does not take; a login module that is missing; an account that cannot write a file into its home or its PHP session folder, on the server or as one of its PHP pools sees it | A site with the same status after other redirects, fewer messages in a mailbox or fewer rows in a database than before, and another check that is worse, such as DNS or SMTP |
| An account, domain, mailbox, database, database user, grant, webmail or calendar store, mailing list or backup not carried | A limit, feature, forwarder, autoresponder, FTP login, scheduled job, zone, certificate, remote database host or PHP version not carried |

A server setting's default: the host name is `--management-hostname`; the nameservers are the ones most of the
server's own zones name at their top, since every imported zone is written with them, and `ns1.` and `ns2.` of the host
name only where no zone names any; the email is `root@` the host name; the upload limit is xPanel's
own.

The old MariaDB's default character set, collation and SQL mode become xPanel's own setting (Tweak Settings,
`sql.defaultCollation` and `sql.defaultMode`), saved before xPanel's first apply. A program that names no character set
writes and reads its letters by them: PHP's `mysql_connect`, `mysqli` and PDO take the server's. xPanel writes the
setting to `90-xpanel.cnf` at every apply, so it outlives updates and the clean-up; the return takes it away with xPanel.
One that the MariaDB here does not know is not saved, its own stays, and `database-default-unknown` names it.
An `init_connect` or `skip-character-set-client-handshake` of the old server is not taken over.

An import from an archive or another server sorts its items the same way. A scheduled job, an FTP login, a mail route
or the remote database hosts this server refuses are left out with their reason and the account is imported; of two mail
routes that close a loop the later one is left out. A main inbox larger than the plan's mailbox quota gets a quota of
what it holds.

### 18.3 Phases

0. **Preflight** (read-only). Detects the panel by its marker files (and refuses two), its version, the system and
   whether the installer supports it, a container, the web, PHP, mail, database, DNS and firewall servers, free
   space and what listens on 80, 443, 25, 465, 587, 993, 995, 53, 2083, 2087 and 2096. Lists every account with its
   domains, mailboxes, forwarders, DKIM keys, databases and their users, zones, certificates, scheduled jobs, FTP
   users and package, and the hosting packages and server settings. Each password is classified by scheme
   (`HashScheme`) and never read out. The plan says what is adopted where it lies, what is written again, what is
   retired, each warning and each refusal (18.2.1). A refusal ends `apply` before phase 1.
1. **Snapshot** in `/var/backups/xpanel-inplace/<run>/` (0700, files 0600): an archive of all of `/etc` (without
   `/etc/ld.so.cache`, which the system makes from its libraries), the cron spools, the panel's settings and records
   outside `/etc` and the certificates; the list of enabled and active units, `nftables.service` among them
   (an alias such as `bind9.service` of `named.service` is left out: it follows its unit); the mode of `/home`, of
   each account's home and of the folders xPanel sets a mode on in it, with the folders of its own it will find
   missing there (`folders.tsv`); the kernel's settings (`sysctl.txt`); the accounts' database users with each host, hash and grant, as
   `SHOW CREATE USER` and `SHOW GRANTS` give them (`database-users.json`); the list of the packages the server holds (`installed.tsv`), what each needs (`needs.tsv`) and those held at their version (`holds.txt`),
   which the rollback reads to take away what the run installed; a dump of the panel's own database (`psa`,
   `cyberpanel`, DirectAdmin's and cPanel's records are files); what brings back every package the cutover
   removes and each one their removal takes with it (a mail client that needs Exim) with no network: the
   panel's own as they are installed, that is their files, without those the quarantine moves, and their entries of the
   package database (`rpmdb --exportdb`, dpkg's `status` and `info`), since cPanel and Plesk lay theirs from their
   update servers and no source gives them again; the cutover removes them without their scripts, which call programs of
   the panel, and gives a file they diverted (Postfix's `sendmail` below Plesk's) its own place again; every other
   package of an RPM server the same way, and of Debian and Ubuntu as its package file (`apt-get download`); the owner and group of every adopted tree (`owners.tsv`: its top, and each entry whose owner is
   not its folder's), and of every file a source uid owns on any local
   filesystem outside the homes (cron spools, `/var/mail`, session folders: every source uid changes, since all lie
   below xPanel's range); each customer text file the restructure rewrites; the panel's webmail database (Roundcube,
   CyberPanel's `wm_*` tables). `manifest.sha256` lists each file; the phase ends by
   reading every file back against it.
2. **Stage**, while the old panel keeps serving. The release is extracted and verified, and the installer's own dry
   run accepts it with the options it will get. Each account is read by the panel readers of sections 12 to 14 into the plan an import
   takes: the settings part of the panel stream (records only, no database dumps, no content; Plesk's from
   `pleskbackup -c`) is built in the snapshot folder, the homes are walked where they lie, and database facts are
   read live (`information_schema`, `SHOW GRANTS`, `SHOW CREATE`). A refusal of the reader is the run's refusal. The plan itself has simulated the removal of the old panel's packages: what
   needs one of them goes with them and is held for the return like them, and one the server cannot do without refuses the plan.
   xPanel runs nginx (with Apache mpm-itk or OpenLiteSpeed), Postfix with OpenDKIM, Dovecot, PowerDNS with the BIND
   backend and Pure-FTPd: Exim, BIND `named`, vsftpd, ProFTPD and qmail are replaced, never adopted. A server xPanel
   runs too keeps its package, and its settings go to the quarantine (`/etc/dovecot`, Postfix's `main.cf` and
   `master.cf`, `/etc/powerdns`, `/etc/pure-ftpd`): the installer has each package lay its own back
   (`restore_server_settings`), since the old panel's hand mail to its own programs and open the ports of xPanel's
   services. A panel's own build of a server (Plesk's Dovecot and nginx) goes with the panel. Where the
   program xPanel configures is already installed (nginx and Dovecot on HestiaCP, Postfix, Dovecot and PowerDNS on
   CyberPanel), the rendered settings are checked by it in a staging folder (`nginx -t -c`, `apachectl -t -f`,
   `postfix check`, `doveconf -n -c`, `named-checkzone`) before anything live changes; elsewhere the same checks run
   in phase 3 after the packages are in place and before any service starts, and a failure there is a rollback.
   Every pair a rename will join is checked to be on one filesystem, since a rename across filesystems is a copy. A
   home or a mail root that is not is a refusal in the plan. A backup archive outside its home and a site's web log
   outside the home (cPanel's `domlogs/<domain>`, Plesk's `system/<domain>/logs`, HestiaCP's and DirectAdmin's
   `domains/<domain>.log`) on another filesystem than their target stay where they lie: the plan lists them under
   `adopted` as kept where they are and names each with a notice (`backup-kept-in-place`, `log-kept-in-place`).
   A panel folder that holds a log to rename, and the panel's webmail (`/etc/roundcube`, Plesk's
   `/usr/share/psa-roundcube`, DirectAdmin's `/var/www/html/roundcube`), are not in `retired.paths` but in
   `retired.deferred`, each with the step it waits for: `log` (the account's logs are renamed into it first) or
   `webmail` (the mapping shows the mailboxes' contacts carried). Until then they are listed as kept.
3. **Cutover**, the only phase that stops a site. Every site, the certificate each site of the plan serves (its SHA-256
   fingerprint and end date, asked on each of the server's addresses in turn), every mailbox and database is probed
   (the `before` pass).
   The panel's monitor, its daemons, the sockets and timers that start them, and its web, mail, FTP and scheduler units
   stop and are disabled, and so are the
   mounts it keeps below a folder of its own (cPanel's `/home/virtfs`, HestiaCP's SFTP jails in `/srv/jail`); one that
   no unit made is unmounted. HestiaCP's block in `/etc/ssh/sshd_config` that holds the accounts in those jails goes, up
   to the next `Match`: it forces SFTP on them, so a terminal given later would not open. What cPanel excludes in
   `/etc/dnf/dnf.conf` (`dovecot*`, `php*` and the rest) goes too, or dnf could not install xPanel's servers; what an
   administrator excluded beside it stays. cPHulk's module leaves every file of `/etc/pam.d` before its package does:
   cPanel makes each login need it, and without it every login with a password would be refused. The panel's own
   folders and its package sources (never MariaDB's:
   HestiaCP, CyberPanel and cPanel run a MariaDB newer than the system's, from its own source, and the server keeps
   it), whose packages need the panel that is gone, and on Debian and Ubuntu every settings file below `/etc` that a
   retired package brought (apt would leave it there, and the panel's daily jobs would run on), move into `/var/lib/xpanel-inplace/quarantine/<run>/` (a rename; on another filesystem a folder
   `.xpanel-inplace-quarantine/` at its mount point). The old panel's lines leave root's schedule (step
   `root-schedule`; those holding one of the panel's marks: `/scripts/` only as a whole path, `acme.sh` on
   CyberPanel): what they call lies in the quarantine, and each would send root a mail at every run. A user who gets no
   account here keeps the crontab without those lines too: HestiaCP before 1.9 ran the panel's tasks from its
   administrator's. A return puts the schedules back with the other settings. Where Postfix was installed and did not
   run, the programs of the server
   still left letters in its queue, and xPanel's Postfix would send them all, however old: each folder of the queue with
   something in it moves to `quarantine/<run>.mail/` (step `old-mail <folder>`), which the cleanup leaves. The run's
   warnings name the folder with the command that sends and the one that deletes them (`old-mail-kept`), the plan says
   how many wait (`old-mail-waits`), and a return puts the folders back. The queue of a Postfix that ran goes on as it
   was. On a server without any mail service (`/usr/sbin/sendmail` is not there) a run with `--with-mail` makes the
   sites send what `mail()` lost until then: the plan says so, with the DNS records and the host name the letters need
   (`sites-begin-to-send`). Without `--with-mail` no mail service is installed and `mail()` fails as before.
   Mail programs outside send through ports 587 and 465, which open to them only with a trusted certificate for the
   server's host name or for a mail name of a domain with mailboxes. The plan says when the run brings none for the host
   name, and whether a mail name has one (`mail-programs-cannot-send`): it is not told to ask for the
   panel's certificate, or that one has other names.
   Conflicting packages are removed, xPanel is installed
   (`install.sh --new-install` with the roles the panel served; an existing MariaDB data folder is kept, as the
   installer already does), and every account is adopted (18.4). Services start in order: databases, DNS, mail,
   then xPanel's own units; a forced reconcile through xPanel's API compiles and applies every server's
   configuration (the agent starts each server it configured: Apache has no address to listen on before it, and
   OpenDKIM's settings on Enterprise Linux name a key nothing makes), then
   PHP, DKIM signing, web, FTP and cron start where still stopped. Then each adopted account is put into xPanel's state
   (18.4.2). From the first start of the web server to the last account, a name no site answers yet gets 503 with
   `Retry-After: 120` and not 404, which a search engine takes for a removed page: the server's default site asks for
   the file `/etc/nginx/xpanel-converting`, which outlasts a restart in the middle. Debian's nginx starts as it installs,
   so a site with the same answer lies in the place of the package's own default site before that, on port 80 alone.
   Before nginx starts, nothing listens and a visitor's connection is refused (18.8 has the seconds). Last, where the installer options ask for the panel's certificate, `xpanel-ctl tls apply` gets it: the
   installer, run with `--in-place-run`, neither starts xPanel's units nor asks for it. A refusal, such as a name that
   does not point to the server yet, is shown with the step and takes nothing back. After a certificate one more forced
   reconcile gives it to mail, before the checks ask its ports.
4. **Verify**: the `after` pass, and after it the scheduled tasks. xPanel, xWHM and xMail answer their health routes on the server itself (12083,
   12087, 12096), and on 2083, 2087 and 2096 once the management certificate opened those ports; each
   site answers as before over HTTP and HTTPS (a worse HTTPS answer is critical where a certificate of the site's own
   named it, valid or expired, and only reported where the server's default one answered, which is the one a name no
   server knows gets, even when that certificate names the domain because it is the panel's own host name); each database answers and its
   users' grants are there; each zone resolves on the server's address; SMTP and IMAP answer and Dovecot finds each
   mailbox (`doveadm user`); where a mailbox came over, ports 587 and 465 answer on the server's address (`submission`, a
   warning that names what is missing and the step that ends it); the server takes mail for one address of each mail domain (`mail-accepted`, critical: asked
   with `VRFY`, nothing is sent); each mailbox counts the messages it had, in its own folders (cPanel's default inbox lies
   above those of the other mailboxes); every module a login needs is installed (`login`, critical); each server that
   is enabled runs (`service`, a warning); a new shell that reads `/etc/profile` or `/etc/bashrc` finds the system's
   programs (`shell`, a warning); each site serves the certificate it served
   before (`certificate`, by fingerprint). Another site status, served certificate or portal answer is critical; a
   certificate that had expired before is compared and named, never failed, as it
   served no site; a check that was `not probed` before is reported and never passed.
   Visitors and senders write while the run goes on, so counts are read in one direction: more messages, contacts or
   rows than before pass, fewer are a warning, and a missing table or an empty mailbox, contact store or database is
   critical (the adoption itself counts every moved table strictly while the server is quiet, 18.4). The same status after
   other redirects is a warning: a site that sent its visitors to HTTPS does so again once AutoSSL issued its
   certificate. After a rollback it is critical, because the old panel answers with what it had.
   A database user at `127.0.0.1` is the one at `localhost` here where the server looks names up
   (`@@skip_name_resolve` is 0), and `converted` in the report; elsewhere it is a user of its own.
   Then the **mapping report**: for every account, each item as the source had it and as xPanel
   has it now, read from xPanel's saved state and the servers, never from the plan alone: the owner (reseller),
   shell access, every limit (the panel's name and value and the plan limit it became), every feature or
   permission, each domain with its kind and document root and the PHP version it ran on (`php`: converted, with
   the version it runs on here, when its own is not built for this system), each mailbox with its quota, message count and
   autoresponder, each forwarder, each database with its users, their plugins and their grants, FTP users,
   scheduled jobs, zones and certificates (each certificate the reader left out, replaced by a newer one, foreign,
   unusable or unreadable, is a `not-carried` row with its end date and the reader's reason), and how each links to the
   account. Webmail contacts are counted in every
   store the old panel keeps them in: Roundcube's databases (`<database>.contacts`), CyberPanel's
   `cyberpanel.wm_contacts` (by the one text column whose values are the plan's mailboxes; otherwise `not probed`
   with the reason), a cPanel mailbox's `~/etc/<domain>/<local>.rcube.db` (opened read-only) and its
   address books in cPanel's `~/.caldav`. Each store is one mapping row whose source starts with the store,
   which the cleanup reads. A `dav` check counts each account's events and cards: before, those of its mailboxes in
   `~/.caldav` plus their webmail contacts; after, in Radicale's `~/.caldav/collection-root`. Fewer fail it; more do not,
   because a device may have added one here. Each row is `same`, `converted` (with
   how: a renamed database, a limit in other units) or `not-carried` (with the reason and the review's code), which is
   critical for the kinds 18.2.1 names. A critical failure rolls back (18.5) unless `--no-auto-rollback`, and the report names each failure.
   An import leaves every task paused until the owner has looked at it, since the old server still runs its own. Here
   the old schedule is gone, so once every critical check passed the step `tasks` switches on each task that ran
   before. It leaves paused, and the plan and the report name: a task that was off, one
   that uses `sudo`, calls a program of the old panel or holds a `%` that ends its command in a crontab
   (`cron-off-at-source`, `cron-needs-sudo`, `cron-source-program`, `cron-percent`), and one that a crontab of the
   server itself holds and goes on running (`cron-in-crontab`). The tasks of a suspended account are switched on when
   the import closes the account, in a move too (`cron-with-account`): none runs until it is unsuspended. A return takes xPanel's timers away before the old
   crontabs come back, so no task runs twice.
5. **Cleanup**, on request or with `--cleanup-after-verify` once phase 4 passed. Removes the quarantine folders, the
   cached packages, the panel's units, and its own
   databases (a webmail database only once its contacts are carried, 6.1; each database is
   checked against the accounts' databases first). Last go its system users and the FTP logins that shared an account's
   user id, without their homes, which are account folders; one that dpkg's file settings (`dpkg-statoverride`) name
   stays, since dpkg refuses every package while such a user is missing. A folder with something mounted below it is
   never removed: a bind mount shows a home's own files, and `/proc/mounts` is asked for it. A folder the plan retires only after something else goes once
   that is done: Plesk's `/var/www/vhosts/system` once no site's log is left in it, a panel's webmail folder (such as
   `/etc/roundcube`) once no `webmail` or `dav` row of the last verification is `not-carried`; until then the
   dry run lists it as kept, with the reason. It never removes a backup archive (they are listed) and never a
   source mail root before verification passed. It never touches a
   path below an adopted home, a mail folder, an account's database, an active certificate or xPanel's own files:
   each path it would remove is checked against those lists first, and one that falls inside them stops it. The
   final verification runs right after (`final` pass) and its result is the run's.

### 18.4 Adoption, not copy

- **Files.** An account's home becomes the xPanel account's home by a rename on the same filesystem
  (`/home/<user>` stays where it is; a Plesk `/var/www/vhosts/<domain>` or CyberPanel `/home/<domain>` becomes
  `<home base>/<user>`, with the account's home base set to the folder on the same filesystem, such as
  `/var/www/vhosts`). The readers'
  changes (an `.htaccess` that answers 500 here, a Maildir folder name, a link into the old home, the old panel's
  leftovers to the account's Trash) are applied in place, each one small. The calendars and address books an earlier
  conversion left in `~/.caldav/collection-root` go to the Trash too, named, since the calendar server deletes what belongs to
  no mailbox of now. Owner and group are set to the new
  account's user; the snapshot keeps the old ones. A home is refused only when no target folder on its own filesystem exists, never
  copied. Each account gets a new uid and gid in xPanel's range: the login and group are renamed where xPanel's
  naming rules need it, `/etc/passwd` and `/etc/group` take the new ids (never `usermod -u`, which changes only the
  home), and every file of the old uid on every local filesystem is given to the new one with `chown --from`, so
  other owners inside a tree stay. Where the login's group was shared (Plesk's `psacln`), every file of the old uid gets
  the account's own new group, whatever panel group it had (Plesk's `psaserv` on the document roots). A renamed home's old path is rewritten in the customer's text files that hold it
  (application settings such as `wp-config.php`, `.user.ini`), each kept in the snapshot.
  The full map of what each panel holds and where it goes is [IN-PLACE-RESTRUCTURE.md](IN-PLACE-RESTRUCTURE.md),
  with its gaps and the order of the steps.
- **The adoption program.** In the stage, for each account in the plan's order, the reader runs again into the
  run's work folder (`<work>/accounts/<source user>/read/`, 0700) and the account's job is written beside it
  (`job.json`, 0600): the plan file, the account's name and home here (`/home/<user>`, or below the account's home
  base), its new uid and gid, its snapshot folder and the trees outside the home that hold files of its old uid (from
  the snapshot's owner list). The uid is the lowest number of xPanel's range (`20000` to `60000`) that `/etc/passwd`
  holds as no uid and `/etc/group` as no gid, and that no earlier account of the run was given; the gid is the same
  number, since xPanel's state gives an account's group its own uid. `xpanel-agent inplace-adopt list --job` names
  the changes, which the journal keeps with the program's notices; each cutover step runs `run --job --change`, and
  the rollback `undo --job --change` for a change only the program puts back. The job is found again from the run and
  the account alone, so a resumed stage keeps its numbers and reads nothing again, and it goes with the work folder
  at cleanup.
- **Mail.** Maildirs are renamed into the account's `mail/<domain>/<local>/` (the inner `Maildir` of CyberPanel's
  `/home/vmail`, Plesk's `/var/qmail/mailnames`, DirectAdmin's `imap/` and cPanel's default inbox included); message
  files keep their names. Folders named in UTF-8 are renamed to their modified UTF-7 names and `subscriptions` is
  rewritten. `dovecot-uidlist`, `dovecot-uidvalidity*` and `dovecot-keywords` stay, so mail clients keep their cached
  message ids and labels; the indexes, `maildirsize` and `dovecot-quota` go to the quarantine and Dovecot rebuilds them.
- **No copy of data.** Decision 2026-12-21: the files and the databases are already on the server, so the
  migration takes no backup of them; it restructures them where they lie into xPanel's layout, losing nothing, and
  removes the old panel's leftovers once everything is proven to work. The snapshot holds settings, identity files,
  package files and owner lists, never a home, a mail folder or a database's data.
- **Databases.** The data folder stays and the server keeps running on it when its packages stay (HestiaCP and a
  server with no panel use the system's MariaDB). A database whose name xPanel's rules give another name (section
  17) is restructured in place: the new database is created with the old one's character set and collation, every
  table moves with `RENAME TABLE old.t TO new.t` (a change of the data dictionary, no copy of rows), views,
  routines, triggers and events are created again from their `SHOW CREATE` text under the new name, the grants
  follow, the counts of tables and rows are compared, and only then is the empty old database dropped. A failure
  on the way renames the tables back, and the finished step records what undoes it (the old name, its character
  set and collation, the tables, the `SHOW CREATE` texts with the SQL mode and time zone each was made with, the
  grants and who holds them), so a rollback restores the old database exactly as that failure does: one put-back
  text for both (`inplace/database.rs`), each definition dropped and made again (a view replaced), the grants on
  the new name removed, then the emptied new database and its definer dropped. The users' hosts other than
  localhost become the account's remote database access entries before the grants are reconciled, since the
  reconciler revokes any host the state lacks. When the cutover replaces the packages, the new server must be the
  same major and minor version or newer, and it opens the same data folder; newer runs `mariadb-upgrade` in place.
  No dump is taken: a server may have no backup and no room for a second copy. A rollback
  therefore never downgrades the database server: it keeps the newer server and the old panel connects to it, and
  the plan says so. Another engine (MySQL 8, whose data folder MariaDB cannot open) is a refusal that names the
  server-to-server move, which needs no room on this server. Database users keep their hashes and plugins when
  xPanel can set them again (native and `ed25519`, 18.4.2). xPanel signs in to the kept server as its
  administrator: when root does not sign in through the socket (cPanel, CyberPanel and HestiaCP give root a
  password in `/root/.my.cnf`), the stage checks that root's own client file, or DirectAdmin's, signs in over the
  socket, and the install writes that sign-in to `/etc/xpanel/mariadb-admin.cnf` (0600) before the installer runs;
  nothing on the database server changes. Neither signing in is a refusal (`INPLACE_DATABASE_ADMIN`).
- **Passwords** stay as their hashes where `HashScheme::kept`; every other one is named and set again. Plesk stores
  mailbox passwords only encrypted with the server's key (no hash on disk), so they fall in the second group unless
  the owner decides otherwise (IN-PLACE-RESTRUCTURE.md, G11).

### 18.4.1 Reading an account where it lies

`plan` reads each account with `xpanel-agent inplace-read --panel <cpanel|directadmin|plesk|hestia|cyberpanel|aapanel|generic>
--account <user> [--root DIR] --out FILE`. It writes the import plan the panel's backup would give (the same reader,
the same fields) and an `adopt` object, without changing the server and without copying the home or dumping a
database. The plan file and the new bytes of every rewritten file (below `edits/` beside it) are mode 0600; standard
output names counts only, never a hash.

- **Records.** cPanel's (`/var/cpanel/users`, `userdata`, `/etc/valiases`, `/var/named`, domain keys, cron, ProFTPD,
  `SHOW GRANTS` and `mysql.user`) are laid out as pkgacct lays them out and read by that reader. A server with
  no panel is asked what its services run with, as a transfer asks it (14.11); a site outside its owner's home is that owner's, and one
  that no user owns is named (`site-without-user`). HestiaCP, Plesk, DirectAdmin,
  CyberPanel and aaPanel run the stream script's settings part, which lists the databases instead of dumping them and
  names the folders the stream would take. DirectAdmin's layout is the one of version 1.718 on a lab server.
- **A user without a domain** in the records of DirectAdmin or HestiaCP, as their administrator may be one, gets no
  account here: the plan names it (`account-without-domain`) and leaves its login, files, databases and tasks as they are.
- **Files.** The folders are walked with `openat` and `lstat`, never through a link and never into another
  filesystem; a name that is not UTF-8, a device, socket or FIFO, and a link out of the home stay where they are and
  are named. Each change the copy would make is an edit instead.
- **Databases** come from the running server: character set, collation, tables, estimated rows, bytes, and the
  views, routines, triggers and events with their definers (`databases[].live`). On a server with no panel the settings
  of a site and the grants say whose a database is; the plan names the others (`databases-unassigned`).
- **The account** carries its source `limits` and `features` (each with the panel's name and value and the xPanel
  name it maps to), its login `shell`, its reseller `owner`, `cronMailto`, and each certificate's `issuer` and `acme`.

`adopt` holds: `home` and `homeTarget` (below `/home` when that is the same filesystem, else beside the home);
`owners` (the account's uid and gid, its login's when a login lives in the home since HestiaCP's homes are root's and Plesk's have the web server's group, or else the home's owner, and every other owner with its count; root as the account is a refusal); `maildirs` (`address`, `path` as the Maildir
lies now, `target`, and for cPanel's default inbox the `entries` that move); `utf8Folders` (`path`, `to`, deepest
first); `dovecotFiles` (to the quarantine); `databases` (`name`, `engine`); `certificates` (paths); `edits` in the
order they apply: `rewrite` (`sidecar` with the new bytes, or `link` with a link's new target; `reason` `created`
for a file that is not there yet), `chmod` (setuid, setgid and sticky bits dropped), `rename` (`to`, a folder after
what it holds), `trash` (the old panel's leftovers, and what the backup leaves out), `skip`; `textRewrites` (the paths
of text files under 1 MiB that name the old home, which becomes `homeTarget`); `filesystems` (the device of each home
and Maildir); `backups` and `logs` (the paths of the account's archives and web logs). A test applies the edits to a
fixture home and compares the result with what the copy writes from the same account's backup, and every reader test
reads its plan file with the adoption program's own parser. The adoption program makes a `rewrite` of a file that is
not there yet as a new file of the account with the given `mode`, in folders it makes where they are missing (its undo
removes both while the file holds those bytes), moves the archives out before their folder goes to the Trash,
a `rewrite` with `link` as a relink, and a `chmod` through a descriptor opened without following a link or reading
the entry; each is put back by the adoption's own undo.

### 18.4.2 Into xPanel's state

Once the services run, the cutover saves the adopted accounts in xPanel's state one by one (`state <user>`), then has
the host serve them all with one apply (`serve-accounts <n>`, one step for each hundred accounts, as the agent ends an
apply after ten minutes): an apply costs seconds however many accounts it brings. A `state` step runs
`xwhmapi PUT /api/server/inplace/runs/<run>/accounts/<user> uid:=<uid> home=<home> read:=@-` with the job's user,
uid and home, the reader's plan and unmapped items, and each certificate the old panel served with its key
(`read.certificates`, from the reader's root-only job file, never the plan), on standard input (never in the
arguments). While the API that
`start-units` started is not answering yet, or fails, the call is made again for up to 90 seconds; a refusal ends
the step at once. `serve-accounts` runs `xwhmapi POST .../accounts users:=[...]`, which applies the saved accounts,
and then `xwhmapi POST .../accounts/<user>` for each, which ends its import. These routes answer
only this server's own command line as root (the CLI socket, in person); a session, a token or a team member is
refused, and they are left out of the public API contract.

- **The record.** An import record of origin `inplace` (`transfers/cpanel-imports.json`), named by the run and the
  user, with no upload and no archive. The transfer workspace does not list it. It goes through the same import
  as an uploaded archive (`planFromSource`, cleanup none, mail routing when the plan has any): plan, feature list,
  reseller, account, domains, zones, mailboxes, forwarders, databases, their users and grants, and the rest of the
  plan.
- **PHP.** Before the import, each PHP version the account's sites ran on that this host lacks and this system builds
  is installed, as the Software, PHP page installs one. One that could not be installed, or a host whose versions
  could not be read, refuses the account (`412`), and nothing is saved; one this system does not build is the
  import's notice (`phpFallback`), and its sites run on the nearest installed version.
- **The uid.** The account is saved with the uid and gid the adoption gave it, and its home base is the folder of
  the job's home. The state's uid allocator records the number and moves its next number past it. A number outside
  `20000..=60000`, allocated to another account, or held in `/etc/passwd` by another user is refused (`409`, or
  `400` for the range), and nothing is saved.
- **The plan.** Nobody is asked during a conversion. An account whose source names no usable plan gets one named after
  it, with the limits the source states. Where an account holds more than its limits allow (a limit lowered later, or
  counted per domain as CyberPanel counts mailboxes), its own limit rises to what it holds, its disk use included, and
  the mapping shows both values. CyberPanel's disk limit is carried only where the package enforces it
  (`disk-limit-not-enforced`).
- **No restore.** The files, mail and databases are already where xPanel keeps them, so the import restores nothing:
  no archive is opened and the database names the import keeps are not checked against the server's. Before the
  apply it installs each certificate pair as the SSL page installs one and binds it
  to its domain as a restore does (one the host refuses, such as one whose names are not the account's, is a
  `not-carried` certificate row, and AutoSSL issues one; an expired pair is installed too, and its row says
  `certificate-expired`; one the reader left out is a `not-carried` row from the plan's `certificatesLeft`, with its
  end date and reason). After the apply it applies the leech protection, carries the webmail contacts (6.1), suspends an
  account suspended at the source, and
  completes the record with the import's per-item mapping (`result.mapping`). The suspended accounts end first and
  are applied once more before the others end. The keys go to the host's
  certificate store only: never into the record, the state or the audit.
- **A refusal.** What the host does not take of one account refuses the whole apply, names the account, and leaves the
  host as it was before; a unit that fails after an earlier apply reached it is refused by name too. The step fails as
  every other one: the run rolls back, or waits to be gone on with.
- **The reconcile.** The agent's apply leaves what the adoption made as it is: an existing user with the same uid and
  gid is kept (only its shell and home in `/etc/passwd` change when they differ); the home, `public_html`, `tmp`,
  `logs` and `mail` get xPanel's owner and mode one by one, never their contents; nothing is copied, written or
  removed in the home (a mailbox's folder and `.dovecot.sieve` only when its filters are saved); databases
  and their users are made only when missing (`IF NOT EXISTS`), each user keeps its stored hash, and nothing is
  dropped or emptied. A database user whose hash is not native or `ed25519` gets a new password, which the review
  names (`passwordResetRequired`).
- **Resume.** A step done is not run again. A record already imported answers at once; one whose account exists goes on
  with what is left (the certificates are bound once; the webmail contacts it already brought
  are known); one with no account is imported again from the start. An apply made again changes nothing that is in place.
- **The report.** `serve-accounts` keeps the import's mapping rows, named by the plan's account. At each check they join the
  mapping report: a row for the same account, kind and subject that the servers gave stays as it is (taking the
  import's note when it has none and both agree); every other import row is added.
- **Undo.** `Undo::State` runs before the undo of any adoption change: when the state holds the account,
  `xwhmapi DELETE /api/server/inplace/runs/<run>/accounts/<user>` takes it and its panel login out of the state and
  removes the record, leaving its files, mail and databases where they are. After the last of them one apply
  (`users:=[]`) takes them off the host, when the host had served any. A state that never held it is left as
  it is. The plan, feature list and reseller the import made stay in the state until the installer's own files are
  removed by the rest of the rollback.

### 18.5 Rollback

`rollback` (and the automatic one) reads the run's steps newest first and runs each `Undo`, with one exception:
`packages-ahead` is undone before `settings` and `stop-units`, though it ran before them. rpm takes a settings file away
with the package that owns it, one too that the server had without that package, so the settings come back after the last
package went. A run that ended in `packages-ahead` never stopped the old panel: it gets the settings back that are gone,
and the servers whose packages were raised start again. Each adopted account
leaves xPanel's state (18.4.2), and before the host serves them no more, xPanel's nginx says "later" again as in
18.3: 503 with `Retry-After` for every name no site answers, by HTTPS under the certificates the old panel served. It
does so until it stops, and the copies of the certificates and their keys go then; an nginx the old panel had itself
runs on and says so until it starts again with its own settings. xPanel's units stop and
are disabled, and so is every recorded unit the server lacked before the run, while its unit file is still there (a
server its package's scripts leave running, PowerDNS on Ubuntu 22.04, would otherwise run on without a unit and hold
port 53 against the old panel's BIND); what its installer and its agent added is set aside, every entry named after
xPanel in `/usr/local`, `/usr/share`, `/var/lib`, `/var/cache` and `/var/log` included; the user quotas the quota setup
turned on are turned off (`quotaoff`, then a remount without the option: `/etc/fstab` alone counts from the next
restart, and until then the accounts would be held to xPanel's limits; util-linux 2.39, on Ubuntu 24.04, cannot take
the option off, which then stays without effect until that restart), and quotas the server had stay on; each kernel
setting xPanel's files in `/etc/sysctl.d` name gets the value the snapshot recorded (`sysctl.txt`); its packages go too (while the engine changes packages a
`policy-rc.d` of its own keeps Debian's package scripts from starting or restarting a server whose settings the
quarantine still holds, and lets them stop one; an administrator's own stays as it is): each package `installed.tsv` lacks is purged, and each signing key `rpm` imported since is erased,
one it lists with only its settings files is removed (by `dpkg` itself, since apt refuses every change after an
install that stopped half-way, and without its own scripts where one of them fails); the data dnf keeps of the servers xPanel set up (PostgreSQL,
Redis, Postfix, nginx, PHP) and the programs the installer built itself on EL are set aside where the server lacked
them (three things stay and change nothing the server does: a package of the distribution that the install brought to
its current version, never set back to an older one, with what that version needs (`needs.tsv`: the system's
kernel package and the new kernel); an initramfs built while the kernel's extra modules were there,
larger until its next build; and empty folders some EL packages do not own); the database server's packages stay, so the old panel's
servers install again where xPanel's held their place (Exim after Postfix, vsftpd after Pure-FTPd); the cached
packages are installed again (`dpkg -i --force-confold --force-confmiss`: a settings file the quarantine still holds
comes from the package, and the quarantine's put-back sets it aside for the panel's own), and one the server had that
is missing after that, taken away by the install of a server it conflicts with, fails the rollback by its name; each folder of a home gets
its mode back, and a folder the run made there goes while it is empty; the accounts' database users come back as the
snapshot recorded them, a host xPanel dropped included, and a user it made under a new name goes; the indexes Dovecot
built in a Maildir since are set aside, while a `dovecot-uidlist` made since stays, since mail programs hold the ids it
gave; the calendars and address books xPanel made in a home (`~/.caldav/collection-root`) are set aside whole, with what
came into them since, while cPanel's own beside them stay; `/etc` and the other settings (the schedules, Apache's and PHP's notes of the modules turned on, PowerDNS's
files, the system's alternatives, whose missing links are made again) come back from the snapshot archive only then, after the packages (the database server's packages stay,
18.4): a package's removal needs the system users its install made, and dpkg refuses every package while a stat
override names a user the identity files lack. A Debian package the install only took to a newer version, such as PHP
from the source xPanel adds, gets the version it had back where a source still offers it; one that none offers stays
at the newer version with what that needs, and so does a newer kernel, which the server may run on by then. Each entry is compared with the archive: one that is the same is not
touched, one whose owner or mode alone changed gets them back, one that changed is set aside before the archive's
takes its place, and one the archive lacks is set aside (`/etc/powerdns` on a server that ran BIND, the installer's
`/etc/fstab.bak.<time>`). Renamed trees are renamed back and given back to their owners (a set-user-ID or
set-group-ID bit the change of owner clears is set again; a file made after the snapshot, such as a new mail, gets
its folder's owner);
the old panel's units are enabled and started as the snapshot recorded them, after a mask the run left is lifted
(a package's removal masks its units; an install that stopped may leave the installer's runtime mask). The `before` probes are then taken
again and compared: every site answers over HTTP and HTTPS as before, each certificate, mailbox and database too, and
a worse answer of any of them, one of the server's default certificate included, fails the rollback. The run ends `rolled-back`, or `rollback-failed` naming each step left with its error.
A run that ended `rolled-back`, or `failed` before the cutover, keeps nothing the stage read: its folder below
`/var/lib/xpanel-inplace/work` holds the sites' keys and goes at once.
Rollback is possible until `cleanup` removed the quarantine; after that the snapshot's packages and archive are
gone with it, and `rollback` refuses.

### 18.6 In xWHM

Server > Migration shows the runs under **In-place migrations**, with or without linked servers. The agent (root) runs
`/opt/xpanel/current/rust/bin/xpanel-ctl inplace ... --json` with an argument array, the run id checked as a UUID
first, and answers with the outcome's `details`; a refusal keeps the engine's code (`reason`) and message, and an
answer it cannot read is `503`, never an empty list. Root only, with the audit of the other server routes:

| Route | Does |
|---|---|
| `GET /api/server/inplace/runs` | The runs, newest first; an empty list on a server never migrated. |
| `GET /api/server/inplace/runs/{id}` | One run: warnings in the reader's language, steps, checks, the mapping report, and whether rollback and cleanup are possible. |
| `POST .../{id}/verify` | The checks again, as a host job. |
| `POST .../{id}/rollback` | A host job; refused (`409`) when the run can no longer be rolled back. |
| `POST .../{id}/cleanup` | `{"dryRun": true}` lists what goes and changes nothing; `{"dryRun": false}` is a host job, refused (`409`) when cleanup is not possible. |
| `PUT .../{id}/accounts/{user}` | The engine's own step (18.4.2), as the three below: this server's command line as root only, never the view. Saves the account in xPanel's state. |
| `POST .../{id}/accounts` | `{"users": [...]}`: applies the state to the host once, for the accounts saved since. |
| `POST .../{id}/accounts/{user}` | Ends the import of an account the host serves. |
| `DELETE .../{id}/accounts/{user}` | The undo: the account out of xPanel's state, its data left as it lies. |

A job's command runs as its own transient unit (`systemd-run --wait`, named `inplace-migration-<action>-<id>`, not
`xpanel-*`), so a rollback that stops xPanel and the agent does not stop it; the job then checks the run's state in
the journal (`verified`, `rolled-back`, `cleaned`). The view shows the runs, a run's phases, warnings, steps, checks (before,
after, critical) and the mapping report filtered by account, kind and result. Rollback and cleanup each ask once;
the cleanup's question follows its dry-run list. After a rollback xPanel is stopped, so the view cannot show the end:
the run's state is read with `xpanel-ctl inplace status <id>`.

### 18.7 Verified and open

Built in parallel parts that share `xpanel-lifecycle/src/inplace/model.rs`: the journal, the phases and the CLI; the
six detectors and planners with fixture trees; the adoption import; the checks; the API and the xWHM view; the
installer option. Each part's tests run against fixture trees and a stand-in `Host`. A run on a lab server of each
panel (test servers) is the qualification; until it is recorded here the engine is not offered for a server of
your own without a machine snapshot.

| Panel | On a lab server | Conversion | Rollback by hand after `verify` |
|---|---|---|---|
| HestiaCP 1.10.11 | Ubuntu 22.04, MariaDB 12.3, 2 processors, 2 GB; 10 accounts, 18 hosted names, 7 databases, 12 mailboxes, 5 certificates | passed six times | passed twice |
| CyberPanel | Ubuntu 22.04, 2 processors, 3 GB; 12 accounts, 20 hosted names | passed | passed |
| Plesk | Ubuntu 24.04, 2 processors, 3 GB; 2 accounts, 16 hosted names | passed | passed |
| cPanel 11.138 | AlmaLinux 9.9, 2 processors, 4 GB; 1 account, 12 hosted names | passed | passed |
| DirectAdmin 1.718 | AlmaLinux 9.9, 4 GB, MariaDB 10.11; 4 accounts, then 9 with ten sites (18.9) | passed eleven times | passed six times |
| No panel | not at all | not run | not run |

The first two HestiaCP rounds of 2026-12-23 each started from the same machine snapshot and used one build of this source:

- **Conversion.** Every critical check passed in both. The one check that failed is not critical: a certificate that
  had expired before the run. Every site kept its PHP version. The site asked each second did not answer for about
  seven minutes (427 of 478 seconds in the second round).
- **Rollback.** 194 seconds, 184 of them without an answer. The hosted names answered as before over HTTP and HTTPS
  with the same certificates, also after a restart of the server. Comparing lists taken before the conversion and
  after the rollback gave no difference in the homes, the databases and their users, `/etc`, the packages, the
  schedules, the system's users and the listening ports. The files Dovecot writes when mail is read are left out.
- **Left after the rollback.** The mount option `jqfmt=vfsv1`, without effect once the quotas are off and gone after a
  restart; the start-up images of the installed kernels, which the package steps build again (the older kernel's grew
  by 80 MB); the name server's own journal of its root keys; and two services of the system that the package steps
  start.

Four more rounds of 2026-12-23 started from the same snapshot: one with the rollback by hand and three that went on to
the cleanup and a restart. Every conversion passed its critical checks. The first cleanup stopped with an error at a
unit file it met twice, and after that restart the PHP sites answered 503, because a folder below `/run` was made only
when a site was saved. Both were corrected; the points below are from the later builds.

- **Second rollback.** The site asked each second did not answer for 398 seconds of the conversion and for 177 of the
  rollback's 187 seconds. The hosted names, the comparison and what was left were as in the first one. After a
  restart the names answered as before the conversion, and no unit had failed.
- **Cleanup.** The checks at the end of `inplace cleanup` passed in the last two. The old panel's units, users, files,
  webmail and package sources were gone; the account homes and `/backup` are not among what it removes. The 18 hosted
  names answered as after the conversion.
- **Restart.** After a restart of the server the same names answered the same, `inplace verify` passed every critical
  check, and no unit had failed.
- **Found after one of them, gone in the next.** The PHP pool files HestiaCP wrote stayed in
  `/etc/php/<version>/fpm/pool.d` and named a user the cleanup removed, and `/var/lib/hestiamail` stayed without an
  owner. Both now go with the old panel. xPanel keeps its pools elsewhere and leaves the system's own PHP service off;
  whoever wants to start that service writes a pool for it first. Its package's own steps run without one.
- **Left after the cleanup.** The group `hestia-users`; the TLS section HestiaCP wrote in `/etc/ssl/openssl.cnf`; the
  settings files of the packages the conversion removed; the group number of the moved old site logs, in a folder only
  root and the web server open; and the `roundcube` database, which holds the users' contacts.

The last rounds of 2026-12-23 used one build of this source for all four panels. Each server was converted and rolled
back by hand; CyberPanel, Plesk and cPanel were then converted again and cleaned up. Every conversion passed its critical checks, and after each rollback the
sites answered as before with the same certificates. How long the site asked each second did not answer:

| Panel | Conversion | Rollback |
|---|---|---|
| HestiaCP | 601 s | 186 s |
| CyberPanel | 228 s | 330 s |
| Plesk | 209 s | 100 s |
| cPanel | 131 s | 36 s |

- **Cleanup.** It stopped before it changed anything on three servers, each for a reason that is corrected: a service
  user whose name starts with an underscore, logs cPanel protects with `chattr`, and a mail store the conversion had
  taken over. With the corrections the hosted names answered after the cleanup and after a restart as they did after
  the conversion, and `inplace verify` passed every critical check.
- **Mail filters.** These rounds ran before filters were read: the mail store stayed because it held a mailbox's Sieve
  script. Filters now arrive as Email Filters rules, and the store goes in the cleanup once the last verification
  shows every filter of its mailboxes carried; with one that is not, it stays, with the reason.
- **HTTPS without a certificate.** Twelve of 16 Plesk names had none of their own and answered HTTPS with status 404
  after the conversion; nine of them also lost the redirect to HTTPS. Such a name now answers HTTPS with the server's
  own certificate, and AutoSSL starts once the checks have passed instead of up to twelve hours later. On 2026-12-24 a
  Plesk server was converted again with a lab build: all 16 names gave the HTTPS status they had before, and AutoSSL
  started two seconds after the checks. Each of the nine then got a self-signed certificate: eight redirected again, and
  the suspended one shows its page over HTTP. A lab name gets no public certificate, so no issue by AutoSSL was seen.
- **Kernel.** One the quota step installs stays after a rollback.

The panel's certificate, the last step of the cutover, was tested against a stand-in only: a lab name gets no public
certificate.

Not covered there: the portals from outside (a lab name gets no public certificate, so they were asked on the
loopback address), a server that had disk quotas on before, and a server with real traffic. A hosted name without a
certificate answered HTTPS with HestiaCP's redirect to HTTP; it now reaches its site with the server's own
certificate, which the plan names (`https-without-certificate`).

The `state <user>` step (18.4.2) ran for the ten accounts of these rounds, their certificates included. Open: a
database user with a hash that is neither native nor `ed25519` gets a new password, so its site's settings need the
new one.

### 18.8 aaPanel

aaPanel is no set of packages. Its web server, PHP, database server and FTP server are compiled below `/www/server` and
started by scripts in `/etc/init.d`, every site runs as the one user `www`, a site's folder lies wherever the panel's
record says, and the certificates and the tasks are the panel's own files. The facts below were read on lab servers
(aaPanel 8.0.2 on Ubuntu 24.04 with Apache, 7.65.0 on Ubuntu 22.04 and 8.0.9 on Debian 12, AlmaLinux 8 and Rocky Linux 9
with nginx, MariaDB 10.11, PHP 5.4 to 8.2). The import's own reader (`cpanel_fetch/aapanel.py`) lists the sites from the
panel's SQLite records (`inplace-read --list`) and reads each of them; there is no second reader.

**What is converted**: aaPanel 7.65 and 8 on Ubuntu 22.04 and 24.04, Debian 12 and Rocky Linux 9, with aaPanel's Apache
or nginx, its own MariaDB and its FTP server; any number of PHP sites, databases and FTP logins, with the names and
folders of each site; its mail plugin and the PowerDNS of its DNS manager. Everything else is refused before anything
changes (`panel-shape-unsupported`, one reason each): OpenLiteSpeed, Redis, Memcached, MongoDB or PostgreSQL of its app
store; nginx, BIND, Exim, vsftpd or ProFTPD of the system beside it, and a Dovecot or PowerDNS that aaPanel did not
install, since xPanel puts its own servers there and aaPanel's records do not know what these serve. Also refused:

- a site that is a project of another language than PHP;
- a site whose folder is that of another site, or lies inside it: each folder is renamed into a home of its own;
- a site whose folder is a link, or whose served folder is outside its own;
- a database of another server than aaPanel's own, or of another kind;
- a PHP version that xPanel does not have, and encoded PHP files that the site's PHP runs today and the version here would
  not. Encoded files the source refuses too are named and refuse nothing;
- a database server whose series (`10.11`) neither the system nor MariaDB's own repository offers
  (`database-series-differs`). A newer one would open the data too, but the old server could not take them back, so a
  return would be lost;
- a zone of its name server that no site and no mail domain here has, since nobody would answer for it afterwards;
- homes on a disk that `/home` is not on, as where `/www` is a data disk (`home-disk-unsupported`, on every panel): a
  home is renamed, never copied, and xPanel keeps accounts below `/home`, or `/home1` to `/home99`, only;
- a data folder that is a link or lies on another filesystem than `/var/lib`, or a `/var/lib/mysql` that holds data
  already;
- an installation without `--with-mariadb`;
- `nftables.service` turned on: it loads `/etc/nftables.conf`, which xPanel writes itself;
- SELinux turned on: the installation of aaPanel turns it off, and nothing here was tried with it;
- country rules or port forwards in the panel's firewall, and addresses it blocks while ufw or firewalld is off.

**Taken over where it lies**

- **Each site** becomes an account. A folder that is served as a whole is renamed to `/home/<login>/public_html` in one
  step, so that nothing the account gets beside it is open to visitors; one with a served folder inside is renamed to
  `/home/<login>`, and what lay beside the served folder stays beside it. The account's login is new, since `www` is
  every site's and stays as it is: the entries of `www` are given to it, and their owners and modes are written down
  first. So is what root owns in it, except an entry locked with `chattr +i`: the file manager and the tasks of aaPanel
  work as root, and here both work as the account. The login is the site's name without its dots; where the server has
  such a login, group or home already, it gets a number (`account-renamed`).
- **A database** belongs to the account of the site aaPanel records it with. Another site that signs in to it goes on
  using it (`database-shared`). One that has no site stays in the server with its users, and no account has it
  (`databases-unassigned`).
- **FTP logins** keep their passwords and folders and become `<login>@<domain>` of the site's account.
- **Mail.** The plugin's Postfix, Dovecot and rspamd give way to xPanel's servers. Each mailbox lies in
  `/www/vmail/<domain>/<name>`, or where Dovecot itself says, and is renamed to `~/mail/<domain>/<name>` of the account
  that has the domain, with Dovecot's list of message numbers, so no mail program reads its mail again. A domain with
  mail and without a site is an account of its own: the folder of its mail is renamed into a new home beside an empty
  site, never into one that is served. Passwords, sizes, filters, forwards, automatic replies and DKIM keys come as the
  import reads them, and `mail-not-carried` names the rest. The old server's own `.dovecot.sieve` lies aside from the
  cutover on, since xPanel writes its filters there, and comes back with a return.
- **DNS.** The zones of the PowerDNS that the DNS manager installed go to the accounts of their domains.
- **`.user.ini`** is root's and locked (`chattr +i`). `unlock` takes the flag off and gives the file to the account; its
  undo gives it back and locks it again.
- **A folder that asks for a password** by a file the server does not have lets nobody in, before and after. No file is
  made for it; the plan names it (`password-file-missing`).
- **PHP's settings** are the ones the old server gave the site, read as the import reads them. An empty `default_charset`
  stays empty, or PHP 5.6 would name the pages UTF-8.
- **The old socket.** Code can name the database socket itself (`/tmp/mysql.sock`), and a site here has a `/tmp` of its
  own, so a link there would lead nowhere. The files of the site that name it name the system's socket instead. The same
  step rewrites the old home's path in them, and its undo writes the old bytes back, so after a return the name is the
  old server's again.
- **The database.** `database-data` waits until the old server has ended, renames its data folder to `/var/lib/mysql`
  and writes the settings the data depend on, as the running server named them, to
  `/etc/mysql/mariadb.conf.d/80-previous-server.cnf`. No update writes this file, and the return moves it away. The
  install then starts the system's MariaDB on it. No row is copied or dumped. Root signs in with the password of the
  panel's record, kept in `/var/lib/xpanel-inplace/database.cnf` (0600) while a run is open.
- **The site's archives** in `/www/backup/site` go into its home, and its web logs to the account, as for every panel.

- **The default certificate.** The mail plugin deletes the key of `ssl-cert-snakeoil.pem` and leaves the certificate, also
  once the plugin is gone. Dovecot's package does not start then, so the install has the pair's own package make it again.

**Stopped.** The panel starts its servers through their scripts, so systemd can call a unit inactive whose programs run. The
snapshot records what runs by the programs, and the cutover ends the programs below `/www/server` one folder after the
other, the panel first and the database server last. None is killed: one that goes on after its time stops the run
(`INPLACE_PROGRAM_RUNS`). A restart of the server in the middle starts them again from boot scripts not moved yet, so the
steps that need them gone ask once more. The run itself goes on only when the server has started its services, five
minutes at the longest: a check asked earlier takes a database server that still starts for one without its tables.

**Before the stop.** `packages-ahead` runs `install.sh --packages-ahead --sites-php=` while the old panel serves: it reads
the package sources, installs the kernel's quota modules, the default PHP version and the PHP versions of the sites with
their extensions, and only downloads every other package. PHP 5.4, which no source has, is built there from the release's own
sources, behind all other work of the server and without the libraries of `/usr/local`, which aaPanel fills with its own.
No file, port or socket of these is the old panel's, and a
`policy-rc.d` keeps their services from starting. One name is shared: the packages' alternative would overwrite the
panel's link `/usr/bin/php`, so a file that runs the same program stands in its place meanwhile. The packages with a
server of their own (nginx, Apache, MariaDB, PostgreSQL, Postfix, Dovecot, Pure-FTPd, PowerDNS) wait for the stop: each
would hold a port of the old server after a restart in the middle, or lay a program over one of its links
(`/usr/bin/mysql`, `/usr/bin/pear`). A failure here ends the run with the old site still up, and its reason names the
packages that are missing. The return removes these packages again by the snapshot's list, and sets the package sources
back.

Every panel has the step. DirectAdmin installs packages ahead as well (18.9). The servers of the other panels are packages of
the system in the places of xPanel's, so for them every package is only downloaded (`--packages-download`), the PHP of
the sites as well, and the install lays it down with the rest: no site waits for a network after the stop. The first
conversion of a real server went back because 5 of 38 packages did not arrive; what else can go wrong outside the server
is met here, while its sites still answer:

- **What will be needed is worked out for the server without its old panel.** The engine names the packages that leave
  (`--packages-gone=`, with all that needs them), the package sources that go with the panel (`--sources-gone=`) and the
  settings folders that do (`--paths-gone=`), whose packages come too. The package manager then reads a copy of the package records without those packages, and the sources without those files: a
  package that is there today and leaves is downloaded too, and none is taken in a version that only the old panel's source
  has. A set of packages that cannot be installed together is refused here, not after the stop.
- **A source that does not answer** is asked up to 40 times here, 30 seconds apart, and 6 times after the stop.
  `apt-get` keeps what arrived.
- **A package replaced at its source** since the lists were read (404): the lists are read again, once.
- **A source without a list** (its server is gone, its list is unsigned, expired or not valid yet by the server's clock):
  the others count, since an old panel leaves such entries behind. Where a package is then unknown, the lists are read again
  for some minutes, and the reason of a failure names the source.
- **A spoiled file.** `apt-get` takes a file of the right size as it lies, so every package is compared with its SHA-256
  and downloaded again. dnf compares by itself.
- **MariaDB's own repository**, where the series of the data needs it, is asked here alone and as often as a source. That it
  has no such series is an answer and ends the run at once.
- **A package of the old panel that its source no longer has.** The return needs the files of the packages that leave, in
  the versions installed. One that cannot be downloaded is kept as it lies on this server, and the others are downloaded.
- **The sources xPanel builds from** on Enterprise Linux are downloaded and compared too. Debian drops a source once it
  has a newer one, so its archive by day (`snapshot.debian.org`) is the second address.

dnf does nothing at all while one source is dead. The plan, the install and the return therefore go on without one that gives
no list; for the plan the system's own sources, which its vendor's packages brought, have to answer.

After the stop the install reads no list and needs no network. On Enterprise Linux it asks dnf's cache alone first. Only what
that lacks is downloaded then. The address of the accounts is the one the server sends from; while it has no way out, the
only IPv4 it holds.

**What a visitor gets during the stop.** No page says "later" during the whole stop. In a trial with 54,000 files, a
database of 6.5 million rows and a restart of the server in the middle, a page asked for by HTTPS each second had no right
answer for 322 seconds: about 275 refused connections, 34 while the server restarted, 4 answers with 404 and 5 with 503.
The time goes to the packages. Between the stop of the old web server and the start of the new one, nothing listens on 80
or 443. A later trial measured 104 seconds of it on port 80, so nginx is the first package to come after the stop, before
the settings of the other servers are laid back; the seconds since then are not measured yet with apt. From then on port 80 answers 503 with `Retry-After`, and port 443 does so for the names of the certificates
the old panel served: nginx gets copies of them and their keys in `/etc/nginx/xpanel-converting.d`, which only root reads,
until the accounts are served. A name without a certificate is refused as before, and so is one
whose certificate nginx cannot load; the answer on port 80 does not depend on them. Before that, port 443 refused for
95 seconds longer in that trial, until xPanel had written its own settings; the new way is not measured yet. The return
left the same page without its right answer for 138 seconds, and one that reads the database for 155.

**Memory of the database server.** The settings file of the old server is not read: the running server names its values.
Those the data and the sites depend on come along as they are. The memory ones come along as far as this server has room
beside xPanel: the shared caches (buffer pool, key buffer, query cache) up to a quarter of the memory together, a buffer of
one connection up to a small part of that. The plan names what was taken, what was made smaller and what was left
(`database-settings`).

**Retired by name**: the panel, its web server, each PHP version, the database program, the FTP server, phpMyAdmin and the task scripts
below `/www/server`, `/etc/my.cnf`, the boot scripts, units and library lists that name them, and each link in the
system's program folders that leads into them. Some of those links lie in the place of a package's file (`/usr/bin/mysql`):
`package-files` has the package lay it again.

**On Enterprise Linux.** Where the server has no `chkconfig`, aaPanel makes units in `/usr/lib/systemd/system`
(`mysqld.service`, `php-fpm-<version>.service`); they go aside with it, since MariaDB's package has a file of the first
name. MariaDB's own packages take the place of `mariadb`, `mariadb-common` and `mysql-common`. What needs the last one in
its own version (`mysql-libs`) leaves with the panel, and a return installs them all again. `package-settings` takes
`httpd`, `nginx`, `php` and `mysql` out of what dnf is told to leave alone, as aaPanel wrote it there.

**The firewall.** ufw stays with its rules, on Enterprise Linux firewalld, and `firewall` opens xPanel's ports in it.
The panel keeps the addresses it blocks beside that, in a list its own program makes at each start of the server;
`blocked-addresses` puts those without an end before ufw's other rules (`ufw prepend deny from`), or into firewalld as
rules that drop. The plan names the addresses the panel's list lets in, which end with the next restart
(`panel-allowed-addresses`), and the ports of the panel and of its phpMyAdmin, which the firewall keeps open with
nothing behind them (`panel-ports-left`). xPanel has a table of its own (`inet xpanel`). Its settings replace the stop
of `nftables.service`, which empties the tables of every program and which an update of the package runs too: now it
takes away that one table. Tables and rules of others stay through the conversion, the updates after it and the return.
Where the old database server listened on every address, its port is closed to other machines here: by the address the
new one listens on, or by xPanel's own table (`database-shut-outside`).

**Named and never touched** (`panel-files-left`): every other entry of `/www`, `/www/wwwroot`, `/www/server` and
`/www/server/php`: the Node versions, copies of a PHP version, the recycle bin, the default site, the swap file, old logs.

**The return** runs the undos newest first. The data folder goes back once the system's MariaDB has ended and before its
packages are removed, for their purge removes what they marked. Unlike the other panels, whose server is kept, the
packages of MariaDB go too, and the question of their purge, whether the data goes as well, is answered with no before.
While a database server of this system still runs on the data (one in a container is another), the return stops at that
step: it starts no server, removes no package and names the process, and the same command goes on later.

### 18.9 DirectAdmin

DirectAdmin's program and its records lie in `/usr/local/directadmin`; the servers beside it are built by its
CustomBuild from source, straight into the system's folders and without packages. What it lays down was read on a lab
server (1.718 on AlmaLinux 9.9 with Apache, PHP-FPM, Exim, Dovecot, ProFTPD and MariaDB 10.11) and, for the other
servers it can build, in the vendor's own package and changelogs. DirectAdmin on Debian
or Ubuntu was never read on a server. The accounts are read by the reader of 18.4 (`cpanel_import/live.rs`); there is no
second one. The steps are those of 18.3 with `database-data` of 18.8 and cPanel's `package-settings`.

**Before the stop** on Enterprise Linux, `packages-ahead` (18.8) adds the package sources, MariaDB's own where the series
of the data needs it, and installs what no server comes with: PHP from Remi's folders in `/opt/remi` and the compilers and
libraries of the source builds. The panel's `exclude` entries do not count for it. Every other package is downloaded and
kept in dnf's cache, and Webalizer is built into the engine's folder. After the stop nginx is installed first (18.8) and answers 503
with `Retry-After` (`/etc/nginx/default.d/xpanel-later.conf`, which only the package's own settings read), then the
database server and every other package. Of the source builds only Apache's module `mpm-itk` is made then, since it needs the headers of the
installed Apache; its source is there already. The mail search index of Dovecot is left to the agent on Enterprise Linux, for every panel: it builds it
within 15 minutes of the last step, and mail is found without an index until then. The agent's own package jobs wait for
the end of a conversion as well. When the step fails, the return sets
`/etc/yum.repos.d`, `/etc/dnf/modules.d` and the keys back.

**Taken over where it lies**

- **The accounts.** The home `/home/<user>` keeps its place; the sites stay in `domains/<domain>/public_html`. A
  `private_html` that is a link to `public_html` is that; one that is a folder of its own is named, since HTTP and HTTPS
  show one folder here. `imap/<domain>/<mailbox>/Maildir` is renamed to `mail/<domain>/<mailbox>`.
- **The administrator** that DirectAdmin's own installation makes has no domain and so gets no account here
  (`account-without-domain`, 18.4). What an administrator of `admin.list` made belongs to root here; a reseller's
  accounts belong to the reseller.
- **The databases.** A server that is a package is kept, as for every panel: MariaDB's own on Enterprise Linux 8, except
  10.5 and 10.6, which 1.718 compiles there too. Elsewhere it is a program folder (`/usr/local/mariadb-<version>-<id>`,
  which `/usr/local/mysql` names) with the unit `mysqld`, which gets no update once the panel is gone: a MariaDB package
  of the same series, the system's or else that of MariaDB's own repository, takes over the data. They lie in
  `/var/lib/mysql` already, so not even a rename is needed, and no row is copied; only the link `mysql.sock` there goes,
  which DirectAdmin's unit makes again at each start. The program folder, the data folder and the version are asked of
  the running server. The panel's own administrator (`da_admin`) signs xPanel in.
- **The settings** the panel gave that server (its drop-ins `directadmin-*.cnf`) go with it. The values its data and the
  sites depend on, as the running server gives them, go into `/etc/my.cnf.d/80-previous-server.cnf`
  (`/etc/mysql/mariadb.conf.d/` on Debian and Ubuntu).
- **The upload limit** of the new server is the largest one of the old one, and the pools and PHP settings of the accounts
  in DirectAdmin's own records count for it: a site may have been given more than `php.ini` allows.

**Retired by name**, each moved aside by a rename: the panel, its units (`directadmin`, `directadmin-userd@`,
`startips`), tasks and logs; the servers it built with their units, programs, modules and settings: Apache
(`/etc/httpd`, `/usr/lib/apache`), nginx, OpenLiteSpeed or LiteSpeed (`/usr/local/lsws`), PHP (`/usr/local/php<NN>`, its
units and the instances of its isolated pools), Exim, Dovecot, ProFTPD, Pure-FTPd, Rspamd, SpamAssassin's and ClamAV's
units, Redis (`redis@<uid>`) and NGINX Unit. A program in a system folder is moved only when no package owns it: the
package manager is asked for every file it owns, once. `package-settings` lifts what the panel keeps `dnf` from
installing (`exclude` in `/etc/dnf/dnf.conf`; an administrator's own entries stay) and takes Exim out of the system's
alternatives, where it would stay the program `sendmail` stands for.

**Kept by a service of the server's own**: the addresses only the panel adds, at each start. DirectAdmin's `startips`
reads them from `data/admin/ip.list` (without those marked `add_to_device=no`, and without the server's own where the
system's network settings name it), cPanel's `ipaliases` from `/etc/ips`; the system's network settings know neither, so
the sites on them would be gone at the next restart. Those the server holds when the plan is made go, with their interface and prefix, into `/etc/xpanel/addresses`,
one `ip` command a line, and `xpanel-addresses.service` runs that file at each start and after each restart of the
network service. `install` writes both and its undo takes them away; the old panel then adds its addresses itself again.

**Named and never touched**: every other file in the system's program folders that no package owns, and everything below
`/usr/local` the list does not know (a second control program such as Installatron, an administrator's own builds).

**Refused before anything changes**

- MySQL 8 or later, as for every panel; a database server that does not answer here, or is on another machine;
- a compiled MariaDB whose data are not in `/var/lib/mysql` itself (another folder, or a link to one), since the package
  that takes them over reads them there, and a run without the installer's option `--with-mariadb`;
- a MariaDB series that no source offers for this system: the system's own packages are asked first, then MariaDB's own
  repository. CustomBuild itself changes to a newer one while the panel still runs. A newer series is never taken
  silently, because the old server could not open the data again after a return. Enterprise Linux 8 with MariaDB 10.5 is
  such a server;
- on Ubuntu 26.04, data that do not name their version (`mysql_upgrade_info`): its package would start with empty ones;
- a system xPanel does not run on, CloudLinux among them, as for every panel.

**Said in the plan before the start**: how many messages wait in Exim's queue, which goes with it; that mail
programs outside cannot send when the run brings no certificate for the server's name (18.3); the PHP version each
site gets where its own is not built here; LiteSpeed's and OpenLiteSpeed's cache rules; a site's own Redis or NGINX Unit
program, which xPanel does not run; CSF, which stays with its rules and gets xPanel's ports opened, since it knows
DirectAdmin's port 2222 only.

**The return** is that of 18.5: every folder and program is renamed back, the package manager's own files are not
touched, and the old database server starts on its data again. The folder `~/public_html` leads to, the main site's own,
gets its mode back like the folders of the home itself.

**Tried** on that server on 2026-12-28. The first conversion stopped at
the package install, and the first return after a complete one left eight pages answering 403; both were corrected. The
runs since then:

| Run | Whole run | A site had no right answer for |
|---|---|---|
| Conversion | 288 s | 137 s |
| Its return | 97 s | 80 s |
| Conversion with a restart of the server a minute into `install`, continued with `apply --run-id` | 353 s | 203 s |
| Its return | 79 s | 61 s |

After the last return no package differed, and of 364 pages compared 332 were the same; the other 32 hold a session's
token of the webmail or the time of a site's own scheduled task. Of 20 database tables one differed, the webmail's
sessions. The third row is of an earlier engine: a run whose server restarts among the packages now only goes back (18.2).

On 2026-12-29 the same server held nine accounts with ten sites of different kinds (WordPress, an account of many
domains, 20,000 files with links and odd names, eight mailboxes, FTP logins into single folders, a program of its own, a
suspended account), and files, pages, mail, sign-ins, databases, zones and tasks were compared before and after each
step. Nothing differed that is not expected and named:

| Run | Whole run | A site had no right answer for |
|---|---|---|
| Conversion | 246 s | 104 s |
| Its return | 69 s | 52 s |
| Conversion with the clean-up, then a restart | 246 s | 105 s |

After the return one file differed, which a site's own scheduled task writes. After a conversion Dovecot is reloaded once more
when its search plugin has been built; a sign-in in that second is cut and the mail program connects again.
Not tried: a server with more accounts, Enterprise Linux 8, Debian and Ubuntu, a restart in a later step, and the other
web, mail and FTP servers DirectAdmin can build.
