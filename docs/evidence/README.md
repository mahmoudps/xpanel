# Evidence surfaces and qualification boundaries

Status: tooling and governance documentation. Prelaunch; NO-GO. Nothing in this directory establishes product acceptance by itself. `rust/crates/xpanel-core/src/catalog_manifest.json` carries the `0.1.69` five-profile single-server catalog baseline (`516/536` in-scope tools, `20` `researched`), while live host admission and Pure-Rust `0.1.83` target qualification remain separated per release artifact.

## Trust model

- Acceptance evidence is stored detached from source and from the release artifact, and is loaded only from operator-controlled paths (`root`-owned, non-writable paths, externally reviewed SHA-256 pins, exact deployed `VerificationTarget`, and independently reviewed requirements). A digest supplied next to an untrusted file is never a trust anchor.
- A capability becomes accepted only when complete evidence covers the exact deployed source fingerprint and artifact digest, every declared profile (`ubuntu-22.04`, `ubuntu-24.04`, `almalinux-9`, `rocky-9`, `centos-stream-9`) independently supplies unit, HTTP, browser, Linux, and external results using real executors, semantic inventory validation passes, cleanup is confirmed, and trusted-operator pins match. One-profile results are intermediate development evidence.
- In `rust/crates/xpanel-core/src/catalog.rs`, `qualify_host_tools` is demotion-only: host probe reports can disable tools when prerequisites are missing, but cannot promote `researched`, `implemented`, or `integrated` tools to `verified`.

## Operational records are not CapabilityEvidence

Build, backup, acquisition, rotation, upgrade, cutover, and postflight records, health probes, and rendered SPA pages show that an operation happened; they prove nothing about a catalog tool's five-profile acceptance (pure health probes never create `verified` evidence). Operational receipts have no `toolId`, acceptance criterion, environment slot, profile-bound OS observation, independent external observer, or semantic check inventory.

Any future catalog update to `rust/crates/xpanel-core/src/catalog_manifest.json` requires complete detached evidence bound to the exact candidate source and release artifact across all declared profiles, reviewed separately from runtime code changes.

## Remaining real evidence required for `0.1.83` Pure-Rust qualification

1. A built and signed Pure-Rust + static-SPA release artifact (`rust/bin/*` + `apps/ui/dist/`) plus a reviewed `VerificationTarget` for the exact candidate source.
2. Real per-profile acceptance on all five declared profiles (`ubuntu-22.04`, `ubuntu-24.04`, `almalinux-9`, `rocky-9`, `centos-stream-9`), with the actual installed artifact and real browser and external observations. Synthetic Chromium fixtures (`scripts/test-browser.mjs`, `tests/ui/playwright-spa-smoke.mjs --rust`) use disposable test directories without systemd/TLS/real host daemons and cannot be relabeled as host/external qualification.
3. Independent Stage `0.1.82 -> 0.1.83` cutover and post-cutover verification (`xpanel-ctl cutover-from-0.1.82` and rollback verification).

What is not verified by this document: no `0.1.83` Stage deployment, host, browser, external, per-profile qualification, upgrade, or recovery proof is established here, and no production readiness claim follows.
