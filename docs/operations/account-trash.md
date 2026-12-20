# Retain a hosting account

In xWHM, open **Accounts**, choose **Move to trash** in the account menu
and confirm with one click. Use **Account trash** in the same toolbar for
restoration, which starts at once. A direct root session or the local root CLI is required.
Resellers, impersonated sessions, API tokens and tenants cannot use this
workflow. Existing termination operations are destructive and separate.
Never use termination or discard an import as a substitute for retention.

The trash is a reversible change to the stored account. It reserves the
username, UID, domain, plan allocation and home. Data stays in place. There
is no expiry, purge or recovered space. Keep independent backups. Retention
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

## Server requests

Read the current list and numeric revision from GET `/api/accounts` or
GET `/api/server/account-trash`. POST to `/api/server/account-trash`
with `action` (`trash` or `restore`), `accountId`, `confirmUsername`
and `expectedRevision`. Both identity checks and revision checking happen
under the state writer lease. The API checks account jobs, moves, live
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
