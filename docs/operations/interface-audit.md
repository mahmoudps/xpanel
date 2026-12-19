# Checking the panel interfaces

The standard shell and the tools directory use the same controls. The directory
links to the account and server overview. Its account facts give more room to
paths and domains. The usage and limit of a numeric quota keep their reading
order when the surrounding language changes. The mail directory is at /mail.

The server overview wraps service units and audit targets. A refresh failure
marks the last snapshot as out of date. The health page requires a current,
nonempty set of matching checks with a host reading before it reports a healthy
server. A count of unavailable checks, a missing reading or a failed refresh
cannot establish health. The detail drawer follows the identity of the selected
check when data changes. The operations summary keeps disk and memory on one
row, with a separate backup observation and review guidance.

For interaction details see [navigation](navigation-controls.md),
[controls and wizards](interactive-controls.md), [loading and errors](content-states.md),
[account tools](account-workspaces.md) and [mail](xmail-workspace.md).

## Repeat the route audit

Use the repository's pinned tools, locked dependencies, local Rust test binaries
and Chromium as for the browser acceptance run. First build the SPA. Run from
the repository root in an isolated test checkout.

```sh
pnpm --filter @xpanel/ui build
node tests/ui/interface-audit.mjs --out=test-results/interface --screenshots
```

The runner starts a disposable browser fixture. It enables the operations page
only for the fixture and clears host action grants. The browser allows local
reads, session creation and the fixture's interface preference. It rejects
external requests, blocks sockets and refuses other writes. The offline case
overrides only the local authentication context. No remote URL or saved login
is required. Screenshots are optional and contain test data. Keep test output
out of the release and the repository.

Each run reads current registered pages and aliases from the catalog. It also
checks login, the handoff page, both team password paths, offline mode, account
passwords, an unknown destination, the operations route and directory views.
The default widths are 320, 390, 1280 and 1440 CSS pixels. Both interface
layouts run in English and Arabic, with both color schemes. For a smaller run
select comma-separated values, for example

```sh
node tests/ui/interface-audit.mjs --surfaces=xwhm --routes=/whm/dns/more,/whm/panel/whmcs --jobs=1
```

Review measurements.json in the output directory. Each row records a route,
language, layout, color scheme and width. A blank page, unresolved loading,
incorrect heading count, unexpected route, language or theme, horizontal
document overflow, page exception or serious or critical axe violation fails
the run. At desktop widths of 1200 and up the audit enforces the first-screen
limits in the [design system](../DESIGN-SYSTEM.md). It checks the primary
workspace when present, otherwise the table header and first row. Both layouts
use the compact page header above navigation tabs. Axe checks the first selected width and the 1280 light views.
A null violations field means axe did not run at that width. The optional
screenshots cover Arabic light views at 390 and 1280. Content heights,
control sizes, table positions and HTTP errors support further inspection.
The spaces field reports the measured edge distances between visible labels
and controls, consecutive form fields, groups and sections. It also records
the inline start inset of content in padded cards. Inspect distances against
8, 16, 24 and 32 pixels and the 16 or 24 pixel card inset respectively. Empty
arrays mean the corresponding layout was not present in the view.
A compact control can have a larger label or adequate separation. Tables below
a primary workflow need to be reviewed in the context of that workflow.

The audit checks initial views. The local fixture can have unavailable host
services and empty lists. Inspect those states separately from successful reads.
Use the interaction journeys for keyboard behavior, policy and permission
changes, populated lists, upload, recovery and submission outcomes. Keep the
release browser shards and the design gates in the release procedure.
