# xPanel architecture

xPanel has three user surfaces: xPanel for account owners, xWHM for root and resellers, and xMail for mailbox access. Mailbox credential authentication and sealed mailbox sessions are implemented; installed mail services still require independent qualification. This document distinguishes current structure from the behavior required for launch. See [status](STATUS.md) for qualification limits and [standards](STANDARDS.md) for engineering requirements.

## Workspace and process boundaries

The architecture is a single Pure-Rust workspace (`Cargo.toml`, 18 crates under `rust/crates/`) paired with a prebuilt static React/TypeScript SPA (`apps/ui/` compiled to `apps/ui/dist/`). Production servers run compiled Rust binaries with **zero** Node.js or TypeScript runtime.

| Crate / Module | Responsibility |
|---|---|
| `xpanel-core` | Pure domain types, validation rules, limits, errors, authorization policy, bilingual backend i18n, audit labels, telemetry types, and embedded `catalog_manifest.json` |
| `xpanel-os` | Distribution profiles (`ubuntu-22.04`, `ubuntu-24.04`, `ubuntu-26.04`, `debian-12`, `debian-13`, version 8, 9 and 10 of `almalinux` and `rocky`, and version 9 and 10 of `centos-stream`), pure service configuration renderers, and validators |
| `xpanel-state` | Desired-state JSON files (`/var/lib/xpanel/state`), atomic file operations, `flock(2)` writer fencing, write-intent journals, generation snapshots, and lifecycle admission; checks what a change saves by the rules of `xpanel-os`, the ones the configuration is rendered with |
| `xpanel-db` | Bundled SQLite (`rusqlite`) identity, security, operational repositories, hash-chained audit log, reviewed migrations (`0001..0013`, expand-only but for one `_contract` table rebuild), a closed list: the release that runs carries out an update and refuses one with another list, so a later table (`passkeys`) is made where the database is opened, and derived indexes |
| `xpanel-peer-identity` | Linux `SO_PEERCRED` kernel peer-credential verification over `AF_UNIX` sockets |
| `xpanel-account-files` | Confined tenant account file operations binary (`rust/bin/xpanel-account-files`) |
| `xpanel-terminal-pty` | Confined terminal PTY helper binary (`rust/bin/xpanel-terminal-pty`) |
| `xpanel-apache-https` | Apache module (`rust/bin/mod_xpanel_https.so`): a request nginx received over HTTPS is HTTPS to Apache too, so `%{HTTPS}` in a site's `.htaccess` is right; Apache looks for a file, and reads each `.htaccess` on the way, with the file rights of the site's account |
| `xpanel-host-programs` | Confined host execution binaries (`rust/bin/xpanel-boxtrapper`, `xpanel-list-gate`, `xpanel-host-task`, `xpanel-bind-guard`, `xpanel-sendmail`) |
| `xpanel-file-rules` | The administrator's YARA rules over website files (`rust/bin/xpanel-file-rules`), started for one check, as the account. It is a workspace of its own (`rust/file-rules/`), because the YARA library switches on features of crates the other programs share |
| `xpanel-api` | Unprivileged HTTP/WS/CLI-socket daemon (`rust/bin/xpanel-api`): validation, authentication, authorization, orchestration, ingress gate, and WebSocket transport |
| `xpanel-agent` | Privileged root daemon (`rust/bin/xpanel-agent`): reconciliation, executors, service adapters, and confined helper dispatch |
| `xpanel-cli` | Local socket API client (`rust/bin/xpanel-cli`, installed as `xuapi` and `xwhmapi`) over `/run/xpanel-api/{xuapi,xwhmapi}.sock` |
| `xpanel-contract` | The API contract: the route catalog joined with the route policy (scope, roles, reseller ACL, effect), and the OpenAPI 3.1 documents of both surfaces; see [API platform](API-PLATFORM.md) |
| `xpanel-assistant` | Provider adapters, approval policy, cost accounting and the server investigation loop. See [server assistant](decisions/ai-server-assistant.md). |
| `xpanel-mcp` | Model Context Protocol server over the contract: `/api/mcp` (streamable HTTP, API tokens) and the `xpanel-mcp` stdio binary (local socket) |
| `xpanel-setup` | The [setup page](INSTALL.md#the-setup-page) of a new server: serves it over its own TLS on port 2085, measures the server and runs `scripts/install.sh`. It ships in every release and is not part of a running installation |
| `xpanel-acme` | Automatic Certificate Management Environment (ACME / Let's Encrypt) client for panel and site TLS certificate issuance and renewal |
| `xpanel-lifecycle` | Socket-activated lifecycle coordinator (`rust/bin/xpanel-lifecycle` on `xpanel-lifecycle.socket`, `0 MB` idle RSS) and `xpanel-ctl` CLI (`rust/bin/xpanel-ctl`): release packaging/verification, unit rendering, management TLS, kernel quotas and upgrades |
| `apps/ui/` | React + TypeScript + Tailwind CSS v4 frontend compiled at build time into static `apps/ui/dist/` and served directly by nginx |

```mermaid
flowchart LR
  browser[Browser: xPanel / xWHM / xMail]
  ingress[nginx TLS ingress 2083 / 2087 / 2096 + static apps/ui/dist]
  api[xpanel-api: unprivileged Rust daemon]
  state[(Desired configuration files)]
  db[(SQLite control database)]
  agent[xpanel-agent: privileged Rust daemon]
  lifecycle[xpanel-lifecycle: socket-activated coordinator]
  host[Host identities, files, services, Rust helpers]
  browser <-->|HTTPS + WebSocket| ingress
  ingress -->|auth_request /_xpanel_gate + /api/ + WS| api
  api --> state
  api --> db
  api <-->|Protected AF_UNIX socket + SO_PEERCRED| agent
  agent --> state
  agent --> db
  agent <-->|upgrade.sock| lifecycle
  agent --> host
```

Rules and renderers in `xpanel-core` and `xpanel-os` remain pure. `xpanel-api` owns request authority and application orchestration; it must not construct a privileged executor or run host commands. `xpanel-agent` revalidates requests and uses explicit host capabilities. Shared crate imports are not permission to bypass that process boundary.

The frontend is a static SPA (`apps/ui/dist/`) served directly by nginx behind `auth_request /_xpanel_gate`, with `/api/` and WebSocket channels proxied to `xpanel-api` (`127.0.0.1:12083/12087/12096`). There is no server-side HTML renderer or Node.js process in production.

The shared UI contract in [DESIGN-SYSTEM.md](DESIGN-SYSTEM.md) uses self-hosted `IBM Plex Sans` for English interface text, `IBM Plex Sans Arabic` for Arabic interface text, and `IBM Plex Mono` for technical content and dedicated wordmarks. Caption, label, body, card-heading and page-heading roles use a consistent hierarchy with shared spacing and independent `>= 44px` mobile interaction targets; see [STANDARDS.md](STANDARDS.md). Rendered layouts require automated browser verification at supported widths and directions.

### Immutable application profiles

The `xpanel-api` executable creates three immutable application profiles in one unprivileged Rust process, sharing one SQLite handle (`xpanel-db`), state store (`xpanel-state`) and privileged-agent client. Each application owns a separate loopback HTTP listener and a fixed server-selected surface:

| Profile | Public HTTPS port | Private HTTP port | Interactive role | Home |
|---|---|---|---|---|
| xPanel | `2083` | `12083` | Account user | `/panel` |
| xWHM | `2087` | `12087` | Root or reseller | `/whm` |
| xMail | `2096` | `12096` | Mailbox principal (mailbox-bound user session) | `/mail` |

xMail admits mailbox identities only. A verified `user@domain` login creates a mailbox-bound user principal and a sealed mailbox session; authorization treats that binding as a mailbox principal. Owner, reseller and root credentials and sessions are refused on xMail, and a mailbox identity is refused on xPanel and xWHM.

A reseller signs in to xWHM with a login of its own, or root gives an existing hosting account reseller access
(`POST /api/resellers` with `accountId`): the reseller record then carries the id of the account's login. That account
keeps one login, password and second factor. On xPanel it is the account, on xWHM the reseller, with only its accounts and
the privileges root granted. Each route names the privilege it needs (`policy_for_request`), and a session is held to
it as a token is; reading plans, feature lists and the reseller's own jobs needs none. Every xWHM request reads the
record again, so suspending or removing the access ends it at once, and all of the login's open sessions end with it.
A suspended or trashed account does not open xWHM, and neither does one that another reseller owns, because that owner
could set its password. An API token acts only in the role that issued it. The agent applies the same rule to the
`x-xpanel-entry-point` the API names.

A reseller works within the totals root set. Its accounts' allocations (plan and own limits) stay within its disk and
bandwidth totals. A total it may oversell, both with `allow-oversell` or one through its `oversell` switch, holds what
the accounts really use instead, read from the host at each change that takes more of it. If the host does not answer,
that change is refused. Without `allow-unlimited-plans` a reseller leaves no limit off: not on a plan, not through a
plan it assigns, not as an account's own limit. I/O speed does not count, because it has no limit by default, nor does
the default mailbox size, because the account's disk limit holds it. Both rules refuse only a new change: what is past
them already stays and may shrink.

Each listener serves its own HTML shell (`index.html`, `xwhm.html`, `xmail.html`, one page with that panel's title and
colours). A path with a dot names a file, so a missing file answers 404; `/robots.txt` refuses indexing.

The three products are separate. Each listener renders only its own public origin: sign-in, status, menu and navigation pages contain no link, redirect, switcher or address of another panel, and the xMail document carries only mailbox data. Two plain links are the exceptions, both shown only after sign-in and neither carrying a session: the way back in a handed-off session, and the xMail sign-in page in the menu of xPanel's Email accounts. The panels share one management name, each on its own port, unless one is given a name of its own. Browsers share cookies across the ports of one host, so each panel has its own cookie names and a stored session belongs to one panel ([ingress guide](../deploy/nginx/README.md#required-configuration)).

Sign-in and a team member's password link answer only the panel's own Origin, like every change made with a session. A password or two-factor code that a page asks for again inside a session is counted for that session, up to the limit the sign-in policy sets for a user name; a stranger's failed sign-ins do not close these prompts.

### One-time panel handoff

The only crossings are two server-issued, single-use handoffs: xWHM "Log in to xPanel" (root for any active account, a reseller only for its own accounts with `edit-account`) and xPanel "Open webmail" (the account owner, or a team member whose roles grant email, only for an existing email mailbox of the same active account). Issuance (`POST /api/handoff/xpanel` on xWHM, `POST /api/handoff/xmail` on xPanel) requires a first-hand interactive session, CSRF and the exact Origin, re-reads authority before the write and is audited. It stores only the SHA-256 of a 256-bit secret in `panel_handoffs` (migration `0006_panel_handoffs.sql`) with a 60 second expiry, and answers with the configured target action (`<target origin>/login/handoff`), never an origin taken from page data.

The browser posts the secret once in a hidden `application/x-www-form-urlencoded` form to a new tab, never in the part of a URL a server sees. The billing connection issues the same handoff to an account owner as `<xPanel origin>/login/open#<secret>`: that page takes the secret out of the address and posts it. The target listener's `POST /login/handoff` requires the exact Origin of the configured issuing panel, or on xPanel its own, consumes the row atomically for its own audience before expiry, re-reads the issuer's and the target's authority, and creates an ordinary session for that listener only (its own cookie and audience-bound hash) that records the issuing principal. Every failure returns to that panel's sign-in page with one generic message; the reason is audited.

A handed-off session shows "Signed in as <target> by <issuer>" with End session and a link back to the page of the issuing panel it came from (`impersonation.returnUrl` of `GET /api/auth/me`; a temporary support link has none), lasts at most one hour, re-reads the issuer's authority over the target on every authenticated request (database and state indexes only; a reseller that loses the account or `edit-account`, a team member that loses the email role or becomes inactive, a suspended account or a removed or mail-disabled mailbox revokes that session row and returns the browser to this panel's sign-in), adds the issuer to every audit entry it writes, and cannot change the target's password, two-factor authentication, API tokens, team or contact identity, nor issue another handoff. A handed-off xMail session carries no mailbox password: state-backed mailbox tools work, while IMAP-backed message reads report that the mailbox's own sign-in is required.

These are three profiles/listeners, not three isolated operating-system processes. Explicit loopback binds and all exact HTTPS origins are validated before database opening; production listeners must use their reserved private ports. A partial startup failure closes already opened listeners, upgraded sockets, subscriptions and shared resources. There is no fallback to a shared login listener.

The public TLS boundary is an independently configured ingress. It must preserve the exact public Host including port, overwrite forwarded protocol/client headers, and provide a protected ingress credential before the API trusts HTTPS or client identity. See the [ingress guide](../deploy/nginx/README.md) for required configuration and deployment limitations.

### Page navigation and mail rendering

The page palette is generated from all navigation pages currently available to the authorized surface. Localized text filtering, selected-result announcements, Arrow Up/Down wrapping and Enter use those existing links; Escape restores usable focus. It is page navigation only. It cannot create commands, grant an unavailable capability or replace authorization at the destination. Native input and textarea editing must retain ordinary slash and shortcut text.

The wide mail workspace has three total columns: folders in the shell, then a message list and one reading pane. The composition route uses a bounded editor and optional sender/quota observations. Supplied message data are escaped observations, not evidence of production mailbox authority or delivery. Its explicit Send button calls the authenticated mail handler without a native sending form. The client preserves the draft on refusal or uncertain acknowledgement and blocks an immediate retry when the outcome requires review. A rendering change or server acceptance does not close mail delivery acceptance.

Reduced-motion CSS disables transitions and animations instead of merely shortening them. This prevents a visibility transition from leaving a modal hidden when its focus-entry handler runs. Both motion preferences must satisfy the same dialog, focus trap, Escape and focus-return contract.

## Authority and storage

- **Desired hosting configuration:** entity files under `/var/lib/xpanel/state/` (tree in [STATE-LAYOUT.md](STATE-LAYOUT.md)), including accounts, domains, plans, resellers and server settings. `xpanel-state` supplies schemas, atomic file operations, `flock(2)` writer fencing, and generation storage.
- **Identity and security authority:** SQLite at `/var/lib/xpanel/control.db` holds principals, password hashes, MFA/enrollment state, sessions, API-token hashes and revocations. These cannot be reconstructed by reindexing desired-state files.
- **Operational records and derived indexes:** jobs, metrics, audit records and searchable views share the control database but have distinct retention and recovery needs.
- **Generated service configuration:** the reconciler derives host configuration from desired state. Live files and service observations can drift independently and must be checked.

Atomic replacement of one file does not make a multi-file change, a database transaction and host effects crash-atomic together. Cross-store journals, compensating actions, stale-resource removal and interrupted recovery require their own failure tests.

For an unqualified workspace, the renderer first reads a bounded account/plan/feature-policy projection and avoids scanning unrelated service state. The projection reads fresh authoritative files under a real cross-process lease, checks fencing before and after, and retains the associated lease metadata writes. It is not an authorization cache or a zero-write read path. Identity-only administration avoids an account projection when no account is selected. Qualified service screens still read and re-authorize their full snapshot.

The existing full-snapshot fallback has separate consistency/recovery acceptance outstanding; this scoped optimization does not close R01. Verify bounded paths and their lock costs against representative data and concurrency on each supported Linux profile. Preserve account visibility, deletion/revocation, freshness and state-consistency semantics; local fixture measurements or Windows RSS cannot establish Linux memory budgets, production INP or capacity.

The API and agent share protected control-database access. The API identity is `xpanel`; the privileged agent uses the IPC group `xpanel-agent` and supplementary data group `xpanel`. Private directory and SQLite WAL/SHM permissions must remain correct across restart. Tenant identities must never join either service group.

Customer databases are separate from the panel's SQLite database. The PowerDNS configuration model uses rendered zone files through its BIND backend. An adapter or renderer alone does not establish service availability.

## Authentication and authorization

Authentication uses Argon2id password verification, persistent sessions, MFA state, recovery controls and hashed scoped API tokens. The policy layer checks principal kind, explicit scope, reseller ACL, account ownership and feature availability. HTML must enforce authority before hydrating hosting state.

For explicit interactive profiles, the listener selects the audience; URL parameters, request headers and requested landing pages cannot select it. Secure session cookie names are distinct, but cookie names/paths alone cannot isolate browser ports. Stored session credential hashes and derived CSRF values also bind the audience. Exact HTTPS origins, required mutation Origin checks, role admission and per-profile HTTP/WebSocket route confinement supplement ordinary ownership/ACL checks. Bearer API tokens do not authenticate these interactive profiles or UI gates. The local command-line API (`xuapi`, `xwhmapi`, implemented by `xpanel-cli`) reaches the xPanel and xWHM application instances through Unix sockets under `/run/xpanel-api/{xuapi,xwhmapi}.sock`; the caller is the kernel `SO_PEERCRED` UID of the connection, the sockets accept no cookies or tokens, and every call then takes the normal authorization path. On xMail, only a mailbox-address login is accepted; it verifies mailbox credentials through the mail transport and stores a sealed mailbox session. Inbox reads, moves, removal and sending open that session and recheck current account/service policy; a control-plane login alone cannot supply mailbox authority. These source contracts do not qualify installed SMTP/IMAP services or delivery.

WebSocket connections require authenticated, scoped authority, origin/IP policy and continued validity. Session revocation or account changes must affect existing connections as well as future HTTP requests. A trusted socket connection does not itself authorize an arbitrary account operation.

The agent combines protected service credentials, persisted principal authority and native peer identity. Native account-file execution uses a separate confined helper; missing execution prerequisites fail explicitly rather than falling back to unrestricted root I/O.

### xWHM operations

The [xPanel Ops Assistant](OPERATIONS.md#xpanel-ops-assistant) lives in the existing xWHM SPA and Rust router. The health collector feeds a closed summary type to local rules and a text explainer. The API intersects startup grants with versioned operator policies and binds approval to the plan digest. An authenticated journal in server settings holds decisions without browser credentials or executable payloads. A worker evaluates eligible policies inside the lifecycle writer fence. Interactive actions retain the caller's authority. Background work revalidates the granting principal and uses fixed agent routes or bounded local database queries.

[Hermes](operations/hermes.md) reviews the same measurements through the AI provider connected in Server assistant. The API sends a summary, recent authorized numeric Linux observations, a language and the offered action names. The answer is inert text and at most one offered name. Rust checks that name against the original list, then the current authorization and conditions, and sends at most one action through the ordinary execution or approval path. No model runs on the server and the provider never holds a credential, an xPanel session or an agent handle. The [add-on](../addons/hermes/README.md) only writes the startup grants.

### Account mutation contracts

The HTTP boundary reads the persisted account and current authority before account mutations. Host-affecting changes capture the current target under a writer lease and use expected-revision checks; bounded host replies are validated before acknowledging global configuration. Credential and file-state updates are not claimed to be one crash-atomic transaction.

Creation requires a password and an explicit usable IPv4 or an actually configured primary address; no address is invented. Suspension revokes sessions/tokens for all linked account principals through a database transaction. Unsuspension completes access cleanup before making the account active, preserving independent manual disables. Failure or uncertainty requires verification rather than a hosting-success event.

A validated agent response can acknowledge `configuration_applied` with `scope: global_configuration`, `targetVerified: false` and `verificationRequired: true`. It is not a target-bound completion receipt. The client keeps the result pending and prevents duplicate submission when state or host outcome is uncertain.

`POST /api/accounts` answers its refusals directly and leaves no job for them. Once the account is saved, a durable `account.provision` job records its creation on the server and the copy of the skeleton, with each step's outcome; the creation runs to that recorded end whether or not the client stays connected, and the reply names the job in `operationId`. `GET /api/accounts/operations/:id` answers root, or the reseller that started it. A creation still running when the API starts is recorded as failed with an unknown outcome. In the agent, an admitted host operation is checked in full before its first host primitive and again when it acknowledges; once a primitive has started, a lapsed credential, a dropped request or a terminated account no longer stops it half way, so a client that leaves never holds the host for an operator.

DELETE authorizes the current target and re-reads it. It returns HTTP 412 with `target_bound_purge_unavailable` before changes unless the agent advertises the `target-bound-userdel` contract. With that contract it marks the account terminating and requests purge; only a positive purge reply permits linked identity and account/index removal. A failed purge returns a verification-required failure and retains the terminating account. Deleting the user is the point of no return: the terminate generation stops the account units and removes its configuration, runs every config test, health probe and DNS observation, and commits; only then are the quota, user, home and databases removed. A failure after the commit is not rolled back: the account stays terminating, the API answers HTTP 503 `account_retirement_incomplete` with `userRemoved` and the named `failedStep`, and a later reconciliation resumes at that step without deleting a confirmed-removed user again ([decision](decisions/2026-11-06-account-termination.md)). A PATCH containing only `contactEmail` writes account metadata and its contact index, with compensating metadata rollback if the index write fails; the failure reports whether state may have changed. Both paths remain administrative operations. These contracts and fixtures do not establish native purge, crash recovery or production account completion.

## Reconciliation and workload isolation

The required reconciliation sequence is to capture desired state, compile a candidate generation, validate it, apply authorized effects, reload only valid configuration, verify actual services and record the outcome. Failed verification must preserve or restore a known working configuration. Durable intent/result and recovery semantics remain acceptance requirements wherever they are not demonstrated end to end.

The workload model uses per-account UID/GID, private home and temporary directories, systemd cgroup v2 slices, kernel disk quotas and per-account PHP execution. Apache `mpm-itk` and PHP-FPM configuration must be qualified with actual HTTP workloads. Text containing `AssignUserId`, `setpriv` or a slice name is not proof of effective identity or resource enforcement.

Nginx is intended to terminate public HTTP/TLS and proxy to backend services without reading tenant homes. Backend exposure and cross-tenant access must be measured from an external observer as well as from inside the host. Missing controllers, quota support or an unavailable web engine must be reported explicitly.

## Lifecycle and recovery

Lifecycle libraries use injected filesystem, host, clock, audit and operation-specific ports. Production callers must supply real implementations; successful state-machine fixtures are not proof of production wiring.

Backups must consistently bind desired state, control-database identity/security records, sealing keys and the intended customer data. Restore acceptance checks files, ownership, database contents, service behavior and retained authority, not only a reconstructed state object. Untrusted archives require path/link validation, bounded streaming and safe extraction under the correct identity.

Transfers require durable leases, checkpoints, idempotent retries and a recoverable cutover. Startup recovery can alter state; replacing application files is not a complete rollback procedure.

Installed releases live side by side under `/opt/xpanel/releases/<version>`, and `/opt/xpanel/current` names the active one. Releases ship compiled `rust/bin/*` executables, static `apps/ui/dist/` assets, and `deploy/systemd/` units—zero runtime dependencies are installed on target hosts. The installer and every later acquisition authenticate the archive inventory (HMAC-SHA256) and the publisher's Ed25519 signature before extraction. Native upgrade and recovery run inside the socket-activated root lifecycle coordinator (`xpanel-lifecycle.socket` / `xpanel-lifecycle.service`, `0 MB` idle RSS). The transition engine (`xpanel-lifecycle::transition`) runs the preflight, drains writers under lifecycle admission, snapshots state, applies expand-only migrations, switches the link, reconciles, and passes a health gate. A failure after the switch rewinds the release link, state files, index and units from the receipt-verified snapshot and re-runs the health checks. See [operations](OPERATIONS.md).

## Delivery and release boundaries

The catalog assessor (`xpanel-core::catalog`) uses `researched`, `implemented`, `integrated`, `verified` and `out-of-scope` states. Production tool navigation admits only qualifying verified capabilities. Source/artifact identity, environment, acceptance criteria and outcomes must match; a test name or fixture page cannot promote delivery.

The read-only workspace fallback can display the signed-in identity and a bounded whitelist of authorized account/plan fields without qualifying hosting tools. It does not render unfiltered provider payloads or imply service health. Navigation definitions and synthetic fixture pages are not production feature delivery. The catalog metadata and baseline qualification data live in `rust/crates/xpanel-core/src/catalog_manifest.json`, while live host admission stays bound per release artifact.

Release packaging (`xpanel-ctl release package`) selects runtime inputs explicitly (`rust/bin/*`, `apps/ui/dist/`, `deploy/systemd/`, `scripts/install.sh`), rejects credentials and unsafe archive entries, verifies the runtime manifest, and records provenance. The archive inventory carries an HMAC-SHA256 manifest, and a publisher build adds an Ed25519-signed sidecar manifest beside the archive. `xpanel-ctl release index` writes the signed list of published releases; the agent reads it once a night and can fetch a release it names ([how a server learns of one](OPERATIONS.md#learning-of-a-new-release)). Reference material and development dependencies (`node_modules`, `target/`) never enter the production artifact. Archive verification, native build provenance, installation and live service acceptance are separate steps.

See [testing](TESTING.md) and the [acceptance matrix](planning/ACCEPTANCE-MATRIX.md) for the evidence required before these architectural contracts become production claims.
