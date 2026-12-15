# Browser acceptance

Run from the repository root with the pinned Node runtime (`.node-version`):

```sh
node scripts/test-browser.mjs
node scripts/test-browser.mjs --preflight
```

The suite launches the Chromium revision matched to `@playwright/test`. By default its cache is `.tools/playwright-browsers`; `PLAYWRIGHT_BROWSERS_PATH` may select another cache. Missing Chromium, unavailable dependencies, missing `apps/ui/dist`, missing Rust binaries, or the wrong Node runtime produce an explicit `blocked` result with exit code `2`. Preflight reports availability as `ready`, never successful application proof.

Each scenario creates a disposable SQLite/state directory (`/tmp/xp-pw-*`) and boots ephemeral compiled `rust/bin/xpanel-agent` and `rust/bin/xpanel-api` processes behind a loopback SPA proxy serving `apps/ui/dist`. Because the suite runs unprivileged without systemd isolation, TLS, or real Linux service daemons, it cannot prove Linux workloads, TLS transport, quota enforcement, or production cgroup isolation.

The scenarios exercise English and Arabic login errors, both themes, mobile RTL layout and field alignment, actual root bootstrap password change, CSRF denial, logout, account-owner scope enforcement, static asset security headers, and `axe-core` WCAG 2.2 AA compliance. Login and session creation happen through the actual UI; the test never injects session cookies or tokens.

`browser-results.json` records controlled step/status observations, source hashes across `apps/ui/`, `rust/crates/xpanel-{api,agent}/`, and `tests/browser/`, browser/runtime versions, and explicit limitations. Set `XPANEL_BROWSER_OUTPUT` to choose the report directory; its default is `test-results/browser`.
