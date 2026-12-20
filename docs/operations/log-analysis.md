# Operations log analysis

Open **Server health → xPanel Ops Assistant → Modules and policies** in xWHM.
Follow the [Ops Assistant access and grant procedure](../OPERATIONS.md#xpanel-ops-assistant).
Grant `analyze-logs` only to enable this read. With **Approval**, request a review
and confirm the action in **Approvals**. With **Automatic**, the scheduler checks
eligibility every minute and spaces runs at least 15 minutes apart. **Denied**
blocks execution. A preview reads no logs.

Open **History** and use the time of the entry to interpret the result. A review
compares the hour immediately before collection with the hour before that.
Adjacent runs overlap. Avoid adding counts across runs or across sources, as a
failed sign-in may also be an audit event. The separate `review-security` and
`audit-changes` actions retain their daily scope.

## What to check

| Source | Evidence in the current hour | When to investigate | Suggested check |
|---|---|---|---|
| Audit log | Event count, failures, denials, number of failed action types and largest repeated failure count | Three failures of one action type, five failures overall, five denials or a sharp increase in failures or denials | Inspect the relevant period in the audit log. Check affected operations and permissions before retrying. |
| Sign-ins | Attempts and failures | Five failures or a sharp increase | Review failed sign-ins, lockouts and recent access policy changes. |
| System journal | Errors by broad service group and count at critical priority or higher | Any critical event, five errors or a sharp increase | Start with critical entries and check service health on the host. |

A sharp increase requires at least three additional events and at least twice
the preceding count. With a zero baseline, three new events qualify. The alerts
are prompts to investigate. They neither diagnose an attack nor trigger a
restart, block or configuration change. Each source contributes at most one
alert per run. A partial source can still show observed incidents.

## Coverage and limits

- **Full coverage** means the bounded reader could cover both hours. Only these
  sources include prior counts and trend indicators. This describes the retained
  records available to the reader. A service may log elsewhere.
- **Partial coverage** means the visible counts are observations from an
  incomplete sample. Check retention, event volume and clock consistency.
  Avoid inferring a quiet period from a zero in a partial sample.
- **Unavailable** means there was no usable evidence for that source. Its counts
  are omitted. If every source is unavailable, History records the action as
  unavailable. Check access to the operational database, agent connectivity,
  journal availability and retention before another authorized review.

The database reader examines the latest 256 audit records and 256 sign-in
attempts separately. Each sample needs a retained record earlier than the two
hours and valid timestamp order for comparison. Records written after the
observation boundary are excluded. Data entirely outside the two hours cannot
establish a current result. The API limits the blocking read to two seconds
and keeps its reader permit until the task exits.

The internal root-only agent read `GET /host/ops/logs` uses the same fixed
journal filters as the local server review. A separate retention probe reads
one timestamp in reverse from the start of the two-hour window. A forward
tail with an upper time bound can miss that entry on systemd 252. The reader
reads up to 2,048 matching errors plus a truncation check, and applies a 2 MiB
output limit and a 3.5 second command timeout. The API allows five seconds for
the agent response and accepts only snapshots observed during that request.
When the journal is available, both database reads use its whole-second cutoff.
The first instant of each hour is included and the next boundary is excluded.
A retained, successfully read journal with no matching errors can report zero.
An inaccessible journal cannot.

The journal groups are kernel, panel, web, database, mail, DNS and SSH. Only
priority 0 through 3 records matching the agent's unit list or kernel transport
are counted. Priorities 0 through 2 also contribute to the critical count.
The reader requests timestamp, priority, unit and transport metadata only.
It accepts no operator-supplied path, query, unit or command.

## Privacy and verification

Analysis runs locally without a provider key. The agent response carries a
timestamp, a completeness flag and fixed categories of counts. The action
records numeric aggregates only. It never includes message bodies, audit
action names, addresses, account names or raw journal output. The action itself
makes no model call. Any separately granted model review has its own allowlist.

Numeric coverage is `0` for unavailable, `1` for partial and `2` for full.
`sourcesAvailable` includes partial sources. `sourcesComplete` counts full
sources. `alerts` counts affected sources. `risingSources` is omitted unless a
comparison is possible. The status of a completed read describes execution.
History highlights alerts and partial results separately.

Focused checks cover the time boundaries and alert thresholds in
`ops_assistant::insights`, the journal filters in `assistant_review`, root
authorization and single execution in `phase4b_contract_rbac`, and bilingual
presentation in `ops-log-review.test.tsx` and `tests/ui/ops-assistant.mjs`.
