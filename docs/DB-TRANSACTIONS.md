# Database transactions and operational authority

Use the registered `Db` handle (`Db::open` / `DbConfig` in `rust/crates/xpanel-db`) backed by bundled SQLite (`rusqlite`). A raw `rusqlite::Connection` is not an operational repository or authority interface. Before accepting work, explicitly run `migrate_conn` (or `xpanel-ctl db migrate`) with the reviewed embedded migrations (`0001_init.sql`..`0008_identity_factors.sql`) and `initialize_operational_metadata_tx`. Initialization is a startup write; reads must not create tables, initialize metadata, or allocate references.

## Ordinary transactions

`Db` enforces WAL mode, `PRAGMA foreign_keys = ON`, and serializes write transactions (`BEGIN IMMEDIATE`) through its internal mutex and transaction runner (`Db::transaction` / `Db::with_tx`). Pass the active transaction handle to every repository operation belonging to that transaction:

```rust
db.transaction(|tx| {
    repository_operation(tx)?;
    Ok(())
})?;
```

Here `repository_operation` represents an application repository accepting `&Transaction<'_>`. Nested transactions and reentrant `Db` acquisition from inside the same transaction callback are rejected rather than queued behind themselves. Exceptions/errors roll back the transaction; callers must not report success after a rejected operation.

Independent ordinary database work remains allowed on another database handle. This does not make two independent databases one atomic transaction. Ordinary test databases may use `:memory:`; generic jobs and permanent reference allocation do not require `DurabilityMode::Strict`.

## Strict operational transactions

Privileged operation acknowledgments and audited reference repair require a genuine, active transaction from a registered strict handle (`DurabilityMode::Strict`). Strict mode requires a real regular file (`nlink() == 1`), WAL, `PRAGMA synchronous = FULL`, and foreign keys. `xpanel-db` verifies physical file identity (`StrictDatabaseIdentity`: canonical path, device, and inode), rejects hardlink aliases, and verifies the initialized issuer and reviewed migration checksums (`matches_reviewed_operational_migrations`). A raw connection, copied receipt, or transaction from another connection is not authority.

Keep unrelated work outside a strict transaction scope. Operation-specific binding must match the persisted intent, actor, and purpose; strict durability alone does not authorize a host operation.

## References and recovery

Public job references such as `XP-JOB-2026-000001` come from the persisted server-side reference ledger (`official_reference_counters` / `official_reference_ledger`). Read paths reuse that value without allocating. Pruning a job must not make its reference reusable. Preserve existing official references; prior reference repairs (`legacy_reference_reviews` / `legacy_reference_repairs`) are explicit, audited, and idempotent.

Keep the identity database, its consistent WAL/snapshot, desired state and operation evidence together during recovery. A successful SQL transaction or unit test does not establish host-side completion, filesystem durability after power loss, or native service qualification. Preserve uncertain operation and recovery records until the corresponding authority checks resolve them.

The executable contracts are in `rust/crates/xpanel-db/src/client.rs`, `migrate.rs`, `schema.rs`, and the operational repositories under `rust/crates/xpanel-db/src/repos/`.
