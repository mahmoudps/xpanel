# Development runtime

Build and run the Pure-Rust backend (`rust/crates/*`) and the static SPA (`apps/ui/`) using the pinned toolchains in [rust-toolchain.toml](../rust-toolchain.toml), [.node-version](../.node-version), and [package.json](../package.json):

- **Frontend UI iteration:** `pnpm --filter @xpanel/ui dev` starts Vite for `apps/ui/`, and `pnpm --filter @xpanel/ui build` outputs static assets to `apps/ui/dist/`.
- **Backend API & agent:** `cargo run -p xpanel-agent` and `cargo run -p xpanel-api` (or compiled `rust/bin/xpanel-agent` and `rust/bin/xpanel-api`) run the control plane locally. Set `XPANEL_ENV=development` when running a local development API instance.

The `xpanel-api` server captures its trusted MFA policy (`MfaRuntimeMode::capture_from_env`) once at startup and shares it across REST and WebSocket authentication. Only exact `XPANEL_ENV=development` disables second-factor verification. `XPANEL_ENV=production`, an unset value, and every other value use optional enrollment: an enrolled account must verify its factor; an unenrolled account can sign in with its password. There is no request parameter or separate MFA environment override.

Development still verifies passwords and enforces lockouts, password changes, session expiry, CSRF, account isolation and role permissions. It preserves saved factors and recovery codes, does not consume recovery codes, and denies HTTP factor setup, enable and disable operations. Development sessions are never marked factor-verified; an enrolled account must authenticate again when the server resumes optional MFA mode.

Installed systemd units (`xpanel-api.service`, `xpanel-agent.service`, `xpanel-lifecycle.service`) always set `XPANEL_ENV=production`. Changing the process environment after a listener starts does not change that listener's policy; restart with the intended environment.

## Verification during development

During iteration, run `cargo test --workspace`, `@xpanel/ui` checks (`pnpm --filter @xpanel/ui typecheck`, `test`, `build`, `check:bundle`), `node scripts/design-qa-gates.mjs --static`, `node scripts/i18n-catalog.mjs check`, and browser checks (`node scripts/test-browser.mjs`, `node tests/ui/playwright-spa-smoke.mjs --rust`) as described in [testing](TESTING.md). Keep the full required release checks; a focused local result does not replace them. Build the release binaries with `scripts/build-release-binaries.sh`: it links them against glibc 2.34 (Enterprise Linux 9, the oldest supported host) with `cargo-zigbuild` and the zig version in `.zig-version`, refuses a binary that needs a newer glibc, and puts them in `rust/bin`. Set `CARGO_TARGET_DIR` to isolate the build cache. The build remaps compiler paths under the home and checkout directories and rejects any output still containing those paths. Reuse `xpanel-ctl release package` and its authenticated archive/checksums for an approved promotion rather than rebuilding separately for each target. Signing, recovery and native activation prerequisites remain governed by the [operations runbooks](operations/runbooks.md).
