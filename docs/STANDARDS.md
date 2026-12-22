# xPanel engineering standards

These standards define the quality bar for changes. [Architecture](ARCHITECTURE.md) explains the system structure; [status](STATUS.md) distinguishes implemented code from qualified product behavior. Requirements below are not claims that every existing path already meets them.

## Prelaunch changes

xPanel has not launched. Replace superseded code and update its callers in one coherent change. Do not retain dormant compatibility shims, competing implementations or versioned API branches without a demonstrated need. Unreleased schema changes must account for existing installations and recovery; prelaunch status does not authorize silent data loss.

The product's upgrade and rollback functions require their own acceptance. Repository cleanup is not a substitute for safe customer migration behavior.

## Architecture and authority

- Domain rules in `xpanel-core` and pure configuration renderers/profiles in `xpanel-os` remain pure.
- `xpanel-api` validates requests, enforces authority and orchestrates desired state. Privileged host execution belongs to `xpanel-agent` through explicit contracts over `/run/xpanel/agent.sock`; no local executor fallback in the API.
- Use `xpanel-state` for desired hosting configuration (`/var/lib/xpanel/state`) and `xpanel-db` for authoritative identity/security, durable operational data and derived indexes (`/var/lib/xpanel/control.db`). Reindexing must never pretend to restore credentials, MFA or revocations.
- Lifecycle orchestration (`xpanel-lifecycle`) uses explicit ports and socket activation (`xpanel-lifecycle.socket`). Production entry points must supply real implementations and report unavailable execution explicitly.
- Import the authoritative schema, type, constant or rule from its defining crate (`xpanel-core`) or design-system token source (`apps/ui/src/tokens/tokens.json`). Do not copy validation logic or derive trust from client-supplied ownership, role, path or identifier fields.
- Make cross-process claims, `flock(2)` leases, UID allocation and state/identity changes durable and crash-safe. A process-local mutex or single-file rename does not prove a complete transaction.

The [authorization matrix](planning/authorization-route-matrix.json) and [acceptance matrix](planning/ACCEPTANCE-MATRIX.md) must remain consistent with actual callers and tests.

## Resource targets

The control plane targets a 1 vCPU / 1 GB server. These are acceptance budgets, not current measured guarantees:

| Component | Target |
|---|---|
| `xpanel-api` | At most 60 MB idle RSS and less than 0.5% idle CPU |
| `xpanel-agent` | At most 50 MB idle RSS and less than 0.5% idle CPU |
| `xpanel-lifecycle` | `0 MB` idle RSS (socket-activated via `xpanel-lifecycle.socket`, exits cleanly after `15s` idle grace) |
| Browser (`apps/ui/dist/`) | At most 200 KB gzip initial JavaScript, 60 KB gzip per lazy route chunk (excluding isolated `terminal-vendor`), and 40 KB gzip CSS |
| Panel installation | At most 200 MB, excluding distribution hosting services |

SQLite memory (`rusqlite` bundled SQLite) belongs to the processes that use it and must be included in their measurements. Static `apps/ui/dist/` assets are served directly by nginx and validated at build time with `pnpm --filter @xpanel/ui check:bundle`.

- Bound concurrency, queues, list sizes, cache entries, command runtime and WebSocket buffering.
- Stream archives, logs, uploads and downloads; prove peak memory and cancellation for large inputs.
- Use indexed filters and cursor pagination with representative data. Avoid full snapshots or directory walks on authenticated hot paths unless bounded and measured.
- Specify retention and archive behavior for metrics, sessions, jobs, audit and event history.
- Record hardware, OS, dataset, warm-up, duration, throughput, p50/p95/p99, failures, RSS, CPU and source/artifact identity. Test 10/100/500 load levels on declared profiles; do not imply 500 active users fit the minimum profile.
- Keep optional services opt-in and idle workers bounded. Measure before changing the architecture or adding a dependency.

## Code and dependencies

- Use the exact Rust toolchain in [rust-toolchain.toml](../rust-toolchain.toml) (`1.100.1`, Edition `2024`, [Cargo.toml](../Cargo.toml), [Cargo.lock](../Cargo.lock)) for backend/lifecycle/helper binaries, and Node/pnpm ([.node-version](../.node-version), [package.json](../package.json), [pnpm-lock.yaml](../pnpm-lock.yaml)) for `apps/ui/` builds and browser/QA gates. Follow the [runtime policy](decisions/runtime.md) and keep production servers completely free of Node.js/TypeScript runtime dependencies.
- Use English identifiers, comments, technical documentation and source strings. Translate user-facing text through shared catalogs (`apps/ui/src/lib/locales/{en,ar}.json` and `xpanel-core/src/i18n.rs`).
- UI code names a message by its key and never holds the words: no English/Arabic pair, `locale === 'ar' ? … : …` text branch or inline dictionary. The shell catalog `apps/ui/src/lib/locales/{en,ar}.json` holds only what the shell and shared components show. A page's text lives in its namespace, `apps/ui/src/lib/locales/<namespace>/{en,ar}.json` (`xwhmServer`, `xpanelFiles`, `stateLabels`), under keys `<namespace>.<group>.<name>` named after the domain. A module that shows a namespace's text imports its folder's `messages.ts` (or awaits `loadNamespace('<namespace>')` itself), so its route chunk brings only its own text. A key lives once: text shared by every page goes to `common.*`, text shared inside a surface to `<namespace>.common.*`. Placeholders (`{count}`) replace concatenation. A counted noun is an ICU plural, `{count, plural, one {# plan} other {# plans}}` in English and all six forms in Arabic; a message that reads well with any number (`Results: {count}`) needs none. API codes map to key groups (`stateLabels.<code>`). A key shown as text means its message never reached the page: the interface audit fails the route as `raw-key`.
- Name files, modules, exports, classes, functions and attributes after their domain role using standard engineering terms. Never introduce versioned identifiers (`v0`-`v9`), retired theme layer names, or subjective marketing adjectives (`smart`, `hero`, `legacy`, `super`, `magic`) during prelaunch. Avoid patch-on-patch shims; fix root causes cleanly inside the canonical layer.
- Keep errors stable and typed. Preserve denial and failure distinctions without exposing internal paths, commands, secrets or raw backend errors.
- Prefer small functions and existing platform features. Explain non-obvious constraints and tradeoffs in comments.
- Ship complete behavior and remove dead or replaced paths. Do not substitute placeholder data, fake success or swallowed errors for a missing implementation.
- Pin direct dependencies, review licenses and integrity, and update manifests and lockfile together. Keep runtime dependencies permissively licensed and development-only exceptions isolated as documented in the runtime decision.

## Security requirements

- Validate at request boundaries and again where input becomes a path, SQL identifier, unit name, configuration line or host action. Reject invalid input; do not silently transform it into a different authorized target.
- Use argv arrays, explicit executable paths and timeouts. Never interpolate untrusted data into shell strings.
- Authenticate principals from authoritative state. Enforce scope, ownership, reseller ACL, feature policy and suspension on every read, mutation and event channel, including before HTML hydration.
- Keep the API unprivileged, service credentials protected and kernel peer identity verified. A valid shared credential alone does not authorize an arbitrary process.
- Confine tenant file operations with the account identity and kernel path controls. Require real helper availability, cgroup/quota enforcement and race/failure tests; no unrestricted root fallback.
- Preserve Argon2id, session lifetime controls, CSRF, persistent lockout, MFA and atomic credential/session/token revocation. Production root authentication must meet its accepted MFA policy.
- Never place secrets in source, URLs, browser assets, logs or audit details. Redaction must cover nested structures and failure paths.
- Treat proxy headers as untrusted unless the ingress is authenticated and the exact public Host/origin matches the immutable listener profile. Preserve audience-bound session credential hashes and CSRF, role/route confinement and required mutation Origin checks. Secure cookie names alone do not isolate ports; Bearer tokens must not authenticate the interactive UI profiles. Qualify public TLS, backend exposure and renewal behavior on the actual deployment.
- Reserve public management ports `2083/2087/2096` and private loopback listeners `12083/12087/12096` from tenant forwards, proxy upstreams and web backends. A prior `2087`-only firewall/API environment needs an explicit reviewed additive migration; no background auto-opening or silent environment replacement is permitted.
- Audit intent and outcome durably. Prove failure behavior under disk exhaustion, crash and recovery; an optional log path or successful DB insert is not an end-to-end append-only guarantee.

## Protocol and quality targets

| Area | Target reference |
|---|---|
| HTTP and problem details | RFC 9110 and RFC 9457 |
| Time and locales | RFC 3339 timestamps, UTC storage, BCP 47 language tags |
| Passwords and second factors | Argon2id, RFC 9106; TOTP, RFC 6238 |
| Sessions and API tokens | Secure/HttpOnly/SameSite cookie policy, CSRF defenses and RFC 6750 bearer-token handling |
| ACME and DNS | RFC 8555, DNS/IDNA/CAA rules appropriate to the feature |
| Mail | SMTP/IMAP and SPF/DKIM/DMARC standards appropriate to the feature |
| Accessibility | WCAG 2.2 AA |
| Product quality | Security, reliability, performance, usability and maintainability acceptance |

References are implementation targets, not certification. Protocol support requires interoperability and negative testing against actual services. Keep generated API descriptions aligned with executable schemas; do not claim complete OpenAPI coverage without verifying it.

## Testing and evidence

- Test observable behavior, boundaries, authorization, failure recovery and resource limits. Use independent positive and negative controls.
- Keep portable, HTTP, browser, native Linux and external-service evidence separate. Fakes are useful when clearly identified; they cannot establish real host behavior.
- A missing prerequisite, skipped test, absent harness or failed cleanup leaves the relevant gate open. Do not rewrite earlier failures as successful runs.
- Bind evidence to source and artifact hashes, command, runtime, environment, timestamp, observed effects and cleanup. Verify the exact release rather than a nearby source revision.
- Keep catalog stages evidence-based: `researched`, `implemented`, `integrated`, `verified`, `out-of-scope`. Production navigation admits only qualifying verified capabilities.
- Check actual data, effective identities, service responses and failure outcomes. A dashboard status, successful render, HTTP 200 or command string is not a sufficient oracle.
- Run the fast lane after every change and the full lane once per release candidate. Rebuild a test of 2 s or more one layer down, then tag what stays slow `slow`; the slow count stays within its recorded budget.

See [TESTING.md](TESTING.md) for executable commands.

## UI and internationalization

[DESIGN-SYSTEM.md](DESIGN-SYSTEM.md) is the sole design reference for `xPanel` (`:2083`), `xWHM` (`:2087`), and `xMail` (`:2096`).

- Translate through the shared catalogs, not inline language pairs. Supported languages in the SPA (`apps/ui/src/lib/i18n.tsx`) use JSON message catalogs (`apps/ui/src/lib/locales/{en,ar}.json`); each catalog is a lazy chunk of its own, the first screen waits only for the catalog of the locale it shows, and a switch loads the new catalog before the language and direction change together, and backend messages use `xpanel-core/src/i18n.rs` (`backend_ar.json`). The server writes every error in English, its msgid; the API answers an error (`application/problem+json`) with its `message` and `detail` in the reader's `Accept-Language`, and text with no catalog entry stays as written. Each literal error message has Arabic in `backend_ar.json`: `every_error_message_a_reader_can_see_has_arabic` fails on a missing one. A message built with `format!` has its pattern in `backend_ar_patterns.json`, keyed as the code writes it with `{name}` (or `{v1}`, `{v2}`… for positional values) where a value goes; the API matches the English text to its pattern and puts the values into the Arabic, and `every_built_error_message_a_reader_can_see_has_arabic` fails on a missing one. `DEFAULT_OFFERED_LOCALES` declares each locale's BCP 47 tag, endonym, direction (`ltr`/`rtl`), and ISO 15924 script. A page's language is `?lang=` when it names a supported locale, then saved `localStorage` (`xpanel_ui_locale`), then `navigator.language`, then English. `node scripts/i18n-catalog.mjs check` verifies EN/AR key parity, non-empty Arabic strings, ASCII `0-9` digits, placeholder parity, the plural forms of a counted noun, and static UI key coverage.
- Support English and Arabic as maintained locales with appropriate direction and logical layout. Keep all displayed digits ASCII `0-9`, including dates, references, percentages and interpolated values.
- Align values directly beneath their labels on the same field edge. Isolate LTR values inside Arabic fields without moving them to the opposite edge. Measure actual browser geometry on desktop and mobile; extend the same contract to print and exported documents.
- Use meaningful labels, accessible names, visible focus, keyboard navigation, contrast and touch targets of at least 44 px where required by the interface contract.
- Dialogs and modal navigation must manage focus, Escape, Tab/Shift+Tab loops, background interaction and focus return. Test native disclosure controls and collapsed content. Reduced-motion styles must make a modal visible before focus entry; disable transitions and animations rather than leaving a tiny visibility-transition window.
- Show loading, empty, unavailable, error and no-permission states truthfully. Confirm consequential actions and display server-reported outcomes. Keep dedicated login screens compact, with the essential form visible on small screens and a server-selected surface identity.
- Preserve selected language, theme, density and authorized account context through document navigation, Back/Forward and reload. Test focus return across the `959/960px` shell breakpoint, keyboard shortcuts, long-form scroll and reduced-motion behavior. Laboratory timing samples do not establish production INP or capacity.
- Page search (`Ctrl+K`) lists all currently available authorized destinations and actions, with localized filtering, a clear no-match state, Arrow Up/Down selection and Enter navigation. It never invents unauthorized actions or unavailable capabilities. Keep its list scroll bounded and retain native editing inside inputs and textareas.
- Mail rendering must distinguish observations from usable operations. Keep Send disabled and non-submitting until the production delivery contract is connected and qualified; an inbox layout alone does not establish mailbox authentication, SMTP or IMAP.
- Never invent account context, generation numbers, references or successful service outcomes in the browser. User-facing public references must come from their authoritative persisted allocator.
- Product pages load fonts and assets from the panel's own origin only (`/fonts/plex/*.woff2` and `/assets/*`): no font CDN, preconnect or other external origin. The IBM Plex `.woff2` files ship unmodified with their license. Observe loaded font faces and network failures during acceptance.

### Typography and spacing roles

Use IBM Plex Sans for English interface text, IBM Plex Sans Arabic for Arabic interface text, and IBM Plex Mono for code, commands, file paths, technical identifiers, and dedicated wordmarks (ending in `sans-serif` fallback so embedded Arabic text stays connected). See [DESIGN-SYSTEM.md](DESIGN-SYSTEM.md) for the exact 7-step type scale (`12..32px`), Latin vs Arabic line-heights, spacing rhythm (`8px` label-to-value, `16px` sibling fields / phone card padding, `24px` groups / desktop card padding, `32px` sections), `44px` minimum interaction targets, and `48px` login inputs.

### First-screen content density and above-the-fold budget

Every workspace must bring the user's primary goal (data table, live metrics, active wizard step, file list, or mail stream) into immediate view on first paint without wasting vertical space on redundant chrome:

- **Compact command header:** Desktop topbar stays compact (`64px` target height) with one unified activity/notification affordance per purpose; page headers combine compact breadcrumbs, title, count/status pill, and primary/secondary actions in one cohesive band.
- **No duplicate card titles:** When a page has a single primary workspace (such as Accounts, Domains, Backups, Services, SSL, or Mail), do not repeat the page title inside a nested card header above the table or workspace.
- **No static notice walls above data:** Reserve full-width banners above the primary content strictly for active warnings, errors, or live operation state. Move static explanatory hints into concise header subtitles, inline help, or secondary disclosure controls.
- **Single-row unified toolbars and contextual bulk bars:** Combine quick status segments, search, and compact filter controls into one horizontal toolbar directly attached to the data table. Place `Select all` inside the table header column and render the bulk action bar only when at least one row is selected (`0 selected` must occupy zero vertical space above the table).
- **Above-the-fold Y-budget (desktop `1440x900`):** On list/table pages, the table header must begin at `y <= 290px` and the first data row at `y <= 340px`. On dashboards, wizards, and focused workspaces, primary content (KPIs, active wizard step, file/mail list) must begin at `y <= 260px`.
- **Arranging a page:** follow [the design system](DESIGN-SYSTEM.md), section 4.3.
- **Guided disclosure over vertical dumps:** Multi-step flows use true progressive wizards (one active step visible with its live change summary beside it, under it on a narrow screen), and multi-domain configuration pages use tabs or slide-over drawers rather than stacking ten or more cards vertically.

### Account actions and table access

Keep dialogs bound to the persisted internal account target while displaying its username/domain. One-click confirmation, Escape/focus return, disabled pending inputs, cleared passwords and single-flight submission are required. Unknown outcomes require review before retry, not a success toast or automatic second request. Global acknowledgement with `targetVerified: false` must remain verification-required.

Account writes require current-target authorization. Contact-email-only PATCH synchronizes the account and contact index with compensating rollback on index failure. Deletion refuses with HTTP 412 before changes when target-bound purge is unavailable; after an advertised purge contract is accepted, failure can return HTTP 503 with verification required and retained terminating state. These source contracts do not qualify native purge or production availability. Failures must preserve recovery evidence and must not imply completed native lifecycle effects. Tables require scoped headers and named keyboard-reachable scroll regions even when wrappers have multiple CSS classes.

## Release acceptance

Changes require appropriate tests, workspace typechecks, updated documentation and delivery evidence. Feature exposure additionally requires its acceptance gate; package-level green tests alone are insufficient.

Releases require verified artifacts, protected runtime paths, reproducible dependencies/native builds, a supported-environment matrix, consistent backups, tested failure/rollback procedures and measured service health. Review [runbooks](operations/runbooks.md) against actual commands before execution. Production approval also requires authenticated performance, security/recovery qualification and a measured pilot, as tracked in [STATUS.md](STATUS.md).
