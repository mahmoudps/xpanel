# Testing xPanel

Run commands from the repository root using the Rust toolchain in [rust-toolchain.toml](../rust-toolchain.toml) (`1.100.1`, Edition `2024`) and the Node/pnpm toolchain in [.node-version](../.node-version) and [package.json](../package.json) (`pnpm 12.15.0`) for `apps/ui/` builds and browser/QA gates. Production servers run compiled Rust binaries and static `apps/ui/dist/` assets with **zero** Node.js or TypeScript runtime.

## Test lanes

| Lane | When | Command | Budget |
|---|---|---|---|
| Fast | After every change | The tests the change touches (`cargo test -p <crate> <filter>`), then `cargo test --workspace` | Under 5 min wall |
| Full | Once per release candidate, and in CI | `cargo test --workspace -- --include-ignored` | One run per source |
| Release / visual | Only when shipping, alone on the machine, from a clean commit | The browser, visual and native checks below | — |

- A Rust test that takes 2 s or more is tagged `slow` with `#[ignore = "slow"]` in the same change: the fast lane skips it, the full lane runs it with `--include-ignored`. No other `#[ignore]` is allowed.
- Rebuild before tagging: move a slow test's checks one layer down (state built once, one journey per flow) and tag only what stays slow. A test signs in through the login route only when sign-in is its subject; the others mint their session directly (`sign_in` in `phase4b_contract_rbac.rs`), because the API derives one Argon2id password at a time.
- `slow_tests_stay_within_the_recorded_budget` (`rust/crates/xpanel-core/tests/test_lanes.rs`) fails when the number of `slow` tests passes `SLOW_BUDGET`. Raising the budget needs the owner; lower it in the change that makes a slow test fast.
- Report the lane that ran ("fast lane passed"). The full lane runs on SQLite, the production index engine.
- A test's time is measured alone: run its binary from its crate folder with `RUSTC_BOOTSTRAP=1 <binary> --test-threads=1 -Zunstable-options --report-time`. Set the variable on the binary, never on `cargo`, which would rebuild the workspace. In a parallel run, tests that derive passwords also wait for each other's derivations.

## Rust workspace tests

```bash
cargo test --workspace                          # fast lane
cargo test --workspace -- --include-ignored     # full lane
```

`pnpm test:rust` and `pnpm test:rust:full` run the same two commands; `pnpm test:fast` includes the fast lane.

The full lane covers all 16 crates (`xpanel-setup`, `xpanel-core`, `xpanel-state`, `xpanel-db`, `xpanel-os`, `xpanel-peer-identity`, `xpanel-account-files`, `xpanel-terminal-pty`, `xpanel-agent`, `xpanel-api`, `xpanel-host-programs`, `xpanel-cli`, `xpanel-contract`, `xpanel-mcp`, `xpanel-assistant`, `xpanel-lifecycle`), including domain validation, catalog manifest parity, `flock(2)` writer fencing, SQLite strict durability/migrations, loopback HTTP/WS/CLI-socket contracts, systemd unit rendering, release verification, and upgrade/rollback unit/temp-dir tests. Passing it proves the asserted crate behavior in disposable directories; it does not prove real hosting services, live systemd isolation, or target-host capacity.

## UI build, typecheck, unit tests, and bundle budget (`@xpanel/ui`)

```bash
pnpm install --frozen-lockfile
pnpm --filter @xpanel/ui typecheck
pnpm --filter @xpanel/ui test
pnpm --filter @xpanel/ui build
pnpm --filter @xpanel/ui check:bundle
```

`pnpm --filter @xpanel/ui check:bundle` enforces the static `apps/ui/dist/` artifact budgets: initial JS `<= 200 KB` gzip, also with the catalog of each locale added (the first load in that locale), per-route lazy chunk `<= 60 KB` gzip (excluding the isolated `terminal-vendor` `@xterm/*` chunk), and total CSS `<= 40 KB` gzip. It fails when the initial JS holds a locale catalog, or when a catalog is not in exactly one lazy chunk of its own.

## Static design QA, i18n, and script tests

```bash
node scripts/design-qa-gates.mjs --static
node scripts/i18n-catalog.mjs check
node --test scripts/*.test.mjs
```

- `scripts/design-qa-gates.mjs --static` enforces zero raw hex colors outside `apps/ui/src/tokens/tokens.json`, zero physical `left`/`right` CSS properties, zero `!important`, zero inline `style=` attributes, zero forbidden prelaunch identifiers, and route parity against `apps/ui/src/surfaces/*/routes.ts`.
- `scripts/i18n-catalog.mjs check` enforces EN/AR key parity, non-empty strings, ASCII `0-9` digits and placeholder parity in the shell catalog `apps/ui/src/lib/locales/{en,ar}.json` and every namespace catalog `apps/ui/src/lib/locales/<namespace>/{en,ar}.json`. It fails a key passed to `t`, `translate` or `lookupMessage` that no catalog holds, a namespace key or template head (`` `xwhmServer.tuning.unit.${unit}` ``) with no message, a module that shows a namespace it does not load, a namespace the shell loads at boot, a namespace named like a shell group, any Arabic text in UI code outside the catalogs (the locale registry's endonym and the letters tool search folds are the only exceptions), and a ternary on the language whose branch is a string other than a language code, direction or language tag (`locale === 'ar' ? 'Plugins' : 'Add-ons'`). `scripts/test-i18n-catalog.test.mjs` covers each failure.
- `node --test scripts/*.test.mjs` verifies design QA gates, browser acceptance manifest/runner, visual fixture, public output, and dependency patch invariants.

## Chromium browser acceptance and SPA smoke

Install matching Chromium into the cache used by the harnesses:

```bash
export PLAYWRIGHT_BROWSERS_PATH="$PWD/.tools/playwright-browsers"
pnpm exec playwright install chromium
node scripts/test-browser.mjs --preflight
node scripts/test-browser.mjs
node tests/ui/playwright-spa-smoke.mjs --rust
```

### Real Rust + SPA application acceptance (`scripts/test-browser.mjs`)

- Launches ephemeral compiled `rust/bin/xpanel-agent` and `rust/bin/xpanel-api` processes against a disposable `/tmp/xp-pw-*` SQLite/state directory behind a loopback SPA proxy serving `apps/ui/dist/`.
- Missing Chromium, missing `apps/ui/dist/index.html`, missing compiled Rust binaries (when `cargo` cannot build them), or the wrong Node runtime produces `status: "blocked"` with exit code `2`.
- Exercises EN/AR login errors, light/dark themes, mobile RTL layout and field alignment, root bootstrap password change, CSRF denial, logout, account-owner scope isolation, static asset security headers, and `axe-core` WCAG 2.2 AA compliance. Does not qualify systemd cgroups, public TLS, or live mail/DNS/FTP daemons.

### Playwright SPA smoke & browser QA gates (`tests/ui/playwright-spa-smoke.mjs`, `scripts/design-qa-gates.mjs --browser`)

- `node tests/ui/playwright-spa-smoke.mjs --rust` tests unauthenticated login screens across EN/AR, light/dark, and `390x844` / `1440x900` plus authenticated dashboard/table Y-budgets, `CommandPalette` (`Ctrl+K`), `axe-core` WCAG 2.2 AA, self-hosted `/fonts/plex/*.woff2` loading, and ASCII `0-9` enforcement against the compiled Rust backend (`--surface=xpanel|xwhm|xmail`).
- `node scripts/browser-acceptance-runner.mjs --validate` / `--list` / `--shard=1..3/3` / `--aggregate=...` partitions the canonical browser acceptance inventory (`application`, `spa-xpanel`, `spa-xwhm`, `spa-xmail`) across 3 shards.
- `node scripts/design-qa-gates.mjs --browser` runs automated browser QA gates (`G1`–`G16`, including `axe-core`, CDP font & geometry checks, RTL/LTR alignment, and visual layout checks).

### Mailbox service availability

Run `node tests/ui/playwright-spa-smoke.mjs --rust --surface=xmail` for the local mailbox.
The Rust fixture does not install mail daemons. For the disposable mailbox only, a 409 response
must identify an unavailable engine on a folder, inbox, contact or contact-group read. The check
reports these paths in `hostGated` and matches browser resource errors to those responses. When
contacts are unavailable, the UI must show that status, suppress stale rows and disable creation
and import. The test creates a sender identity through the local form and checks that real table
in both languages. These checks do not qualify Dovecot or CardDAV.

Run `node tests/ui/playwright-spa-smoke.mjs --surface=xmail --dist=apps/ui/dist` for the
populated contacts fixture. The standalone and URL-based checks still require the contacts table.

### Offline shared interface checks

With the workspace installed and Chromium available, run these checks from the repository root.
Rebuild the UI after editing it so the browser uses the same scripts and styles that will ship.

```bash
pnpm --filter @xpanel/ui build
node tests/ui/tools-grid-skip-link.mjs
node tests/ui/sign-in-interface.mjs
node tests/ui/transfer-source-selection.mjs
node tests/ui/folder-path.mjs
node tests/ui/partial-restore.mjs
node tests/ui/form-feedback.mjs
node tests/ui/xwhm-security-forms.mjs
node tests/ui/setup-page.mjs
node apps/ui/scripts/test-table-navigation.mjs
```

- [Navigation](TOOLS-GRID-THEME.md#finding-a-tool) compares the rendered links in both interfaces with the
  Rust navigation catalog for an owner, a server administrator and a mailbox. It also checks focus, search,
  narrow layouts, password shortcuts and restricted sessions. Link coverage does not exercise each destination.
- [Sign-in](operations/sign-in-interface.md) exercises the login, second factor and password forms against
  synthetic responses. The real Rust acceptance suite remains necessary for session and API behavior.
- Form feedback: an invalid form is not sent and says why on its fields, the server's field error shows on its
  field, a result replaces the older error without covering a button, a saved row shows before the list is read
  again, and a tab that cannot be drawn leaves the page and its other tabs working. English and Arabic at 1280,
  390 and 320 px.
- Service, security and server forms: the header saves only the form on the screen, each form keeps its own save, an
  unsaved edit outlives a change of the tab, a firewall prefix list is never replaced unseen, the SSH form saves as one
  and asks before it closes a way to sign in, every changed page template is saved, the quotas start on the file system
  the page shows, and a DNS report reads every zone. English and Arabic at 1440 and 390 px, on generated replies.
- Folder paths: copies and moves a file through the file manager dialogs with typed, picked and missing folders.
- Partial restore: opens an archive of 30 files, chooses one after the first table page and reads the whole plan. English
  and Arabic at 1280 and 390 px.
- [Transfers](planning/SERVER-MIGRATION.md) uses two isolated source responses with a shared username to check
  selection resets, port validation and duplicate submission prevention without an SSH connection.
- [Tables](operations/table-navigation.md) builds the shared component in memory, checks mobile column
  positions, sorting, paging and selected IDs, then simulates a refresh while a filter is active.

## Native Linux and disposable-VM verification

Native host verification (`scripts/verify-isolation-linux.sh`, live `scripts/install.sh`, `xpanel-ctl doctor`) is privileged and destructive to host state. Run it **only** on a dedicated, disposable Linux VM with booted systemd, cgroup v2 (`cpu`, `memory`, `io`, `pids`), and supported quota filesystems—never on a workstation or production host.

## Exit status and honest interpretation

- Preflight checks (`--preflight`) report `ready` or `blocked` (exit `2`); availability is never a pass.
- Synthetic/loopback browser passes and unit/integration tests in `cargo test --workspace` prove their asserted contracts only. They do not qualify live hosting services, mail delivery, capacity, or the pending `0.1.83` Pure-Rust Stage cutover.
- Bind every report to the exact commit/tree, runtime versions, observed output, and cleanup confirmation. Never place real passwords, MFA material, tokens, private keys, session cookies, or customer data in logs, screenshots, or CI artifacts.

See the [acceptance matrix](planning/ACCEPTANCE-MATRIX.md) and [scenario mapping](planning/acceptance-scenario-mapping.json) for observable release acceptance gates.

## Mail privacy and deliverability

After building the SPA, run `node tests/ui/mail-receipts.mjs` for the [display report](operations/read-receipts.md) journey and `node apps/ui/scripts/test-email-deliverability.mjs` for [domain checks](operations/email-deliverability.md). Both use synthetic, offline inputs. They exercise English and Arabic at 320, 390 and 1280 pixels in light and dark modes. No real mail is sent and no public DNS or inbox placement is measured.
