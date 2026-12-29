# Retain a hosting account

In xWHM, open **Accounts**, choose **Move to trash** in the account menu
and confirm with one click. Use **Account trash** in the same toolbar for
restoration, which starts at once, and for permanent deletion. A direct root
session is required. Resellers, impersonated sessions, API tokens and tenants
cannot use this workflow. Never use termination or discard an import as a
substitute for retention.

The trash is a reversible change to the stored account. It reserves the
username, UID, domain, plan allocation and home. Data stays in place. There
is no expiry and no recovered space until the account is deleted
permanently. Keep independent backups. Retention
does not protect a host from disk loss or freeze files against system
administrators. It does not roll back DNS changes or terminate every
pre-existing connection to a database.

Moving an account suspends panel and hosted access, ends panel sessions
and skips active cron entries. The host compiles empty managed MariaDB
grants while preserving the saved grants. PostgreSQL uses its suspension
rules. Credentials and second-factor enrolments stay intact. Linked import
records and their archives are retained outside the active transfer list.
A linked import cannot be synced or discarded until restoration.
Scheduled backups skip retained accounts. Existing snapshots are kept.
Restoring backup contents requires restoring the account first. Check for
unmanaged database access and open external connections before moving
accounts that require full isolation.

## What lists show

No list, picker, count or total shows an account in the Trash or what it
owns: domains, zones, certificates, databases and their users, mailboxes,
quotas, limits, archives. Code reads this view with `StateStore::live()` in
the API and `FileDesiredStateStore::live()` in the agent; API reads
(`dispatch_store_read`) use it for every operation. A live view is
read-only. What the account still holds is said where it matters: a refused
username or domain, the plan row and the refusal to delete the plan or the
reseller, the address in the IP pool, the totals of the database pages.

The whole state is read where leaving the account out would break its
restoration or give its names away: the compiler and reconciler, PostgreSQL
convergence, every change to the state, DNS cluster pushes and the
comparison of published zones, traffic collection and log rotation, the PHP
version a pool still runs, transfer and import conflicts.

## Delete permanently

**Delete permanently** on a row, or **Empty trash** for all of them, asks
once and names the accounts. Websites, files, mail, databases, DNS zones and
the system user are removed, and the usernames, domains and plans become
free. Backup archives stay on the server, set aside for an administrator, so
a new account of the same name does not see them. It cannot be undone. An account
whose restoration is not confirmed is refused until that restoration ends.

Each account goes through the account termination under its own checks, with
the `account.terminate` hooks. One `account.delete` job then removes what the
accounts left on the host: first their units with the run times systemd kept of
their scheduled tasks, databases, system users, logs, web statistics and the
DKIM keys of domains no other account sends mail for, then their files. A home
is renamed to `.xpanel-removed-<id>` beside the other homes before its files are
deleted, so a new account can take the name while the job still runs; the next
deletion removes one that a stopped agent left. A failed job names what stayed
on the server.

Configuration generations that still hold the account are removed too, once
one without it is live, and are no longer there to roll back to.

## Server requests

Read the current list and numeric revision from GET `/api/accounts` or
GET `/api/server/account-trash`. POST to `/api/server/account-trash`
with `action` (`trash` or `restore`), `accountId` and `expectedRevision`.
The account check and revision checking happen under the state writer
lease. DELETE `/api/server/account-trash` with `accounts`, 1 to 25
`{ "id" }` objects, deletes them permanently: `results` has the outcome of
each account and `job` the job to follow at `/api/jobs/{id}` (HTTP 202).
The API checks account jobs, moves, live
transfers and imports before the change. A successful response includes
`reconcile: applied`. Audit entries record the state transition. Always
verify service effects separately. Avoid concurrent transfer or restore work.

A restore returns the account to its former active or suspended status.
A prior suspension retains its reason, time and lock. A restore pending
host confirmation keeps panel access closed. Only the matching root
application may project the restored state. A routine host reconciliation
keeps an interrupted restore suspended. If confirmation fails, the API
tries to reapply the retained state. On an error or interrupted connection,
reread both lists and inspect host access, drift and failed generations.
Confirm isolation before retrying with a fresh revision. A panel backup
or generation rollback cannot replace the retained account in order to
bypass restoration.

Run `cargo test -p xpanel-api --test phase4b_contract_rbac account_trash`
and `node tests/ui/account-trash.mjs` after building the UI. The browser
uses a synthetic account. The HTTP fixture exercises real state and
permissions with an agent stub.
