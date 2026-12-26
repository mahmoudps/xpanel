# Desired-state concurrency

Hosting configuration remains authoritative in JSON entity files under `/var/lib/xpanel/state/` managed by `rust/crates/xpanel-state`. The SQLite control database (`rust/crates/xpanel-db`) has separate identity, security and operational authority. A successful state revision does not prove that a host service has applied that revision.

## Writer exclusion

All desired-state writers and orphan recovery use a cross-process `flock(2)` guard under the state root (`.writer-mutex.flock`, plus `.reconcile-mutex.flock` for reconciliation; `rust/crates/xpanel-state/src/lock.rs`). Contention uses non-blocking `flock` attempts with bounded retries. The lock files contain no hosting entities and are not the control database.

Exclude lock and mutex operational files before walking entity files:

```text
.writer-mutex.flock
.reconcile-mutex.flock
.lock/owner.json
.lock/intent.json
```

Use a trusted local state directory and a filesystem with working POSIX `flock(2)` locks. Network filesystems are not qualified by the workspace test suite. `xpanel-api` and `xpanel-agent` need the configured shared writer permissions (`UMask=0007`, group `xpanel`); unrelated users must not be able to replace the guard or its parent directory.

`.lock/owner.json` records provenance (`pid`, `fencingToken`, `acquiredAt`, `leaseId`, `protocol`) for the guarded scope. Neither ordinary acquisition nor explicit recovery can displace a process that still holds the kernel guard. Native root-to-API recovery, restrictive CLI umasks and ownership of restored directories still require qualification, including a subsequent API mutation after a root-run restore.

## Authority and recovery

An acquired writer persists a strictly greater fencing token in `authority.json` before canonical effects. Aborting does not rewind that token. A `WriterLease` is explicit in canonical write helpers and becomes unusable when release begins. Public operations cannot borrow another request's lease.

Write-intent journals (`.lock/intent.json`) identify their `leaseId`, `fencingToken`, `baseRevision`, `createdRelPaths`, and preimage `backups` with the mode of each file, so a rollback puts back both. It names at most 1,000,000 paths, and the API and the agent can each recover what the other left. Recovery validates the complete journal, confined paths and preimages before performing rollback. A failed validation or rollback preserves the evidence and fails closed. Allocated UIDs remain burned across abort and recovery. Exclusion alone does not make an interrupted multi-file write a committed revision without its intent journal.

Authority records include `committedLeaseId`. Every commit writes that identity, including operations that do not increment the business revision. Recovery uses this persisted identity to distinguish a completed commit from an interrupted operation; an unchanged revision alone is insufficient.

Generation restore records its stage, backup and planned canonical entries before the first swap. It retains recovery evidence until commitment and cleanup are proved. Interrupted recovery must preserve the union of burned UID allocations, including when the live allocator has already moved to the backup tree.

## Coherent reads

Full snapshots read `authority.json` at a guarded barrier before and after scanning the entity tree. A snapshot is returned only if both revision and fencing token remain unchanged. Unstable reads, including transient validation errors, are retried. A stable validation or I/O error remains an error.

After bounded optimistic attempts, the reader holds a real writer lease while scanning. There is no unchecked fallback. Account workspace reads remain bounded to the requested account and its dependencies. Reentrant public reads or mutations fail explicitly rather than inheriting write authority.

## Deployment and qualification limits

Stop all old API, agent and other state writers before changing writer protocols. Keep permanent lock files outside generation swaps and backup restoration.

Cross-store lifecycle recovery, derived-index coordination, native Linux interruption tests and power-loss durability remain separate acceptance work. In-process unit and crash-simulation tests in `cargo test -p xpanel-state` do not establish Linux service qualification or production readiness. See [TESTING.md](TESTING.md) for environment boundaries.
