# Contributing to xPanel

Thank you for helping build xPanel. The project is prelaunch; contributions must preserve accurate delivery claims as well as working code.

## Before you start

- Read [architecture](docs/ARCHITECTURE.md), [engineering standards](docs/STANDARDS.md) and [current status](docs/STATUS.md).
- For anything larger than a small fix, open an issue first so the approach can be agreed before you write code.
- Report security problems privately through [SECURITY.md](SECURITY.md).

## Setup and verification

Install and activate the Rust toolchain pinned in [rust-toolchain.toml](rust-toolchain.toml) (`1.100.1`, Edition `2024`) plus Node `>=26.12.1 <27` ([.node-version](.node-version)) and pnpm `12.15.0` ([package.json](package.json)) for building `apps/ui/` and running browser/design QA gates. Production servers run compiled Rust binaries and static `apps/ui/dist/` assets with **zero** Node.js or TypeScript runtime.

```bash
cargo test --workspace
pnpm install --frozen-lockfile
pnpm --filter @xpanel/ui typecheck
pnpm --filter @xpanel/ui test
pnpm --filter @xpanel/ui build
pnpm --filter @xpanel/ui check:bundle
node scripts/design-qa-gates.mjs --static
node scripts/i18n-catalog.mjs check
node --test scripts/*.test.mjs
node scripts/test-browser.mjs
node tests/ui/playwright-spa-smoke.mjs --rust
```

Run these commands from the repository root.

Follow [TESTING.md](docs/TESTING.md) for Chromium, Playwright SPA smoke, design QA gates, and native Linux commands. Missing browser or Linux prerequisites are blocked checks, never passing results. Native tests require a deliberately disposable VM; do not run them on a workstation or a server containing useful workloads.

## What a good change looks like

- **Complete:** update callers, validation, errors, tests and documentation together. Remove replaced code rather than leaving competing implementations or dormant compatibility branches.
- **In the right layer:** keep domain rules (`xpanel-core`) and renderers (`xpanel-os`) pure. `xpanel-api` must not execute privileged host commands; `xpanel-agent` owns host side effects through explicit contracts and confined Rust helpers (`xpanel-account-files`, `xpanel-terminal-pty`, `xpanel-host-programs`).
- **Authoritative:** import types, schemas, constants and rules from their defining crate or `apps/ui/src/tokens/tokens.json`. Preserve the distinction between desired configuration (`xpanel-state`) and identity/security authority (`xpanel-db`).
- **Tested:** cover observable behavior, invalid input, authorization, limits and relevant failure paths. Add positive controls so denial tests cannot pass because all operations are disabled.
- **Secure:** validate boundary inputs and their use as paths, identifiers, unit names or configuration. Use argv arrays and timeouts for external commands. Never commit credentials, state databases or customer data.
- **Bounded:** stream large content, constrain concurrency and response size, and measure changes that affect resource budgets.
- **Accessible:** use translated user-facing text, ASCII digits, keyboard access and correct field alignment in English and Arabic. Verify geometry in a real browser.
- **Honest:** distinguish fixtures, portable execution, real browsers, native Linux and live services. Do not mark a catalog capability verified from a test name or rendered page.

Code, comments, commits and technical documentation use English. User-facing translations may use their target language.

## Commits and pull requests

- Use [Conventional Commits](https://www.conventionalcommits.org/), for example `fix(core): reject wildcard primary domains`.
- Keep pull requests focused. Explain the concrete behavior change, why it is needed, the verification performed and remaining limits.
- Cargo workspace tests (the full lane, `cargo test --workspace -- --include-ignored`; see [testing lanes](docs/TESTING.md#test-lanes)), `@xpanel/ui` typecheck/unit/build/bundle checks, static design gates, and i18n checks must pass. Run browser (`scripts/test-browser.mjs`, `tests/ui/playwright-spa-smoke.mjs --rust`), native, or service checks where the change affects their contracts.
- Review dependency changes against the [runtime policy](docs/decisions/runtime.md), including exact pins in `Cargo.lock` and `pnpm-lock.yaml`, license compatibility, and keeping production servers free of Node.js/TypeScript dependencies.

## Contributor License Agreement

Before your first pull request can be merged you must agree to the [xPanel Contributor License Agreement](CLA.md). Add this sentence as a comment on your pull request:

> I have read the xPanel Contributor License Agreement and I agree to it.

You only need to do this once. The agreement lets the project keep offering xPanel under the AGPL and under commercial terms; you keep the copyright in your contribution.

## Code of conduct

Everyone taking part in this project follows the [Code of Conduct](CODE_OF_CONDUCT.md).
