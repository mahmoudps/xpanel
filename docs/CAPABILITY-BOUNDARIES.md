# Capability boundaries

A registered document is a navigation destination, not an authorization or service-readiness receipt. Document admission uses the acting principal and the registered role/ACL. An authenticated reseller's own sign-in security page exposes only that reseller's security state, independently of account-list permissions; it grants no global administration access. An unqualified destination shows a disabled summary with bounded account metadata. Unknown destinations remain 404; an unauthorized registered destination remains 403. Opening a view does not qualify its tools.

| Surface | Data and action boundary |
| --- | --- |
| Account Home | Account-scoped persisted identity, plan, users, databases and explicitly read usage. Missing measurements remain unavailable. |
| Account resources | Stored plan limits remain distinct from per-account observations. Whole-server IO data is never an account usage projection. |
| Files, databases, DNS, certificates and terminal | Existing native controllers retain their API authorization and host preconditions. Read-only composed views do not impersonate those operations. |
| Mail accounts | Scoped service users and actual stored domain choices; existing authorized mailbox endpoints own mutations. |
| Mail inbox | The authenticated mailbox session, current account/service policy and folder control access. Live invalidations do not fabricate message UIDs or unread counts. |
| Preferences, mail collections and health | Unread differs from observed empty. Domain metadata does not prove DNS, SMTP, TLS or delivery health. |
| Account list and plans | Filters operate on authorized loaded rows. Plan edits use the stored plan and PATCH; creation uses POST. Submitted resource values use the displayed units. |
| Application catalog | Read-only pages inherit their canonical installer page's role and capability. Missing signed catalogs, job reads or installer services leave actions disabled. |
| Server analytics | One cached resource pipeline. A missing, stale, incomplete or unmeasured snapshot is unavailable, rather than a numeric zero. |
| Website analytics | Fed only by the bandwidth meter's reads of the edge site access logs and kept as bounded hour and day aggregates across agent restarts. A window covers complete hours (1h, 24h) or complete UTC days (7d, 30d); one not read completely, or a stale read, is unavailable, rather than a partial count. |
| Account diagnostics | Site health resolves, requests and inspects each site from the host. Database insights reads sizes and tables of the account's own databases. Traffic monitor reads the account's own edge log, lists the pages the site itself takes longest to answer (one row for a page with a number or an identifier in its address, without the query), and marks an address as blocked only from the account's saved blocker. Server information runs the installed programs for their versions. What could not be read is unavailable with its reason, rather than a zero. |
| FTP activity | Sign-ins and transfers come from the server journal, the one source that both families write. The monthly report covers only the days the journal still holds. |
| Database users and logs | Each database user shows its account, its grants on the server and how they differ from the saved grants. Error and slow logs are read from the file the server names, or from its journal; a disabled slow log says so. |
| Support | The summary and the bundle hold the release, system, service states, job counts and drift counts by reason. They hold no log text, credentials or account records; a failed job shows its redacted error. |
| Site disk limit | An XFS project quota on the document root, and only on XFS mounted with `prjquota`. Elsewhere the page names what is missing and a new limit is refused. The page compares the saved limit with the one the filesystem reports. |
| Host limits and DNS | Enforcement requires assigned-plan values and actual device/unit evidence. Reconciliation compares actual prior zone content before reusing a serial. |
| Services and security centre | A saved switch is not an observation. Traceroute modes, the SMTP rule, pam_limits, ModSecurity and web status are reported from the host itself; a host without them shows that state, and WAF deploy refuses rules that nothing would enforce. |
| Lifecycle | Privileged effects require persisted intent and the native root/FD/process ownership protocol. A parsed artifact or portable test cannot grant that authority. |

## Authentication modes

The `xpanel-api` startup process captures its trusted runtime policy once (`MfaRuntimeMode::capture_from_env`). `XPANEL_ENV=development` disables runtime two-factor challenges and enrollment actions while preserving stored factors, password verification, account/session authorization and recovery data. `XPANEL_ENV=production`, an unset environment and an unknown environment use optional enrollment. Existing enrolled factors are enforced in that mode. Request headers, query parameters, cookies and bodies cannot switch modes. A development session does not acquire a persisted factor-verification claim.

## Verification layers

Checks separate Rust workspace unit/integration suites (`cargo test --workspace`), `@xpanel/ui` TypeScript/Vitest/bundle-budget checks, static design/i18n QA gates (`scripts/design-qa-gates.mjs --static`, `scripts/i18n-catalog.mjs check`), and Chromium SPA/application acceptance (`scripts/test-browser.mjs`, `tests/ui/playwright-spa-smoke.mjs --rust`, `scripts/design-qa-gates.mjs --browser`). The confined `xpanel-account-files` helper is compiled as a Rust binary (`rust/bin/xpanel-account-files`). Browser fixtures that use synthetic hosts or loopback proxies do not qualify live hosting, SMTP delivery, DNS propagation, systemd isolation or production lifecycle execution. Those require their separate native qualification environment and real observations.

Strict board evidence uses independent capture witnesses, exact dimensions, page and tile limits, all mandatory screens and a failing negative control. External reference inputs are prerequisites; missing inputs produce a blocked result. Screenshot equality or a diagnostic script exit is not an authenticity or production-readiness receipt.
