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

The local server is nearly empty. Add a data mode to measure the pages with
records: `--data=long` completes every read with lists of forty, `short` with
two, `empty` with none (`server`, the default, changes nothing). The replies
come from the declared schemas in `reply_bodies.json`
(`tests/ui/fixtures/reply-data.mjs`): what the server answered stays, a list
the server filled stays whole, a service this machine lacks reads as present,
and the same call always gives the same data. The data looks like a system in
use: a fault here and there, and an account within its plan. What a declaration
leaves open, and the lists of files a page asks for with a POST, stand in
`tests/ui/fixtures/reply-records.mjs` in the shape the server sends. No picture
may show the machine the audit runs on: a reply that names it or one of its
public addresses fails the run. `--tabs` also opens each tab of a
page. `--geometry` leaves out axe. `--screenshots=1440` takes whole pages at the
named widths. The check of one page before and after a layout change is

```sh
node tests/ui/interface-audit.mjs --surfaces=xwhm --routes=/whm/panel/branding --data=long,short,empty \
  --widths=320,390,768,1024,1280,1440,1880 --tabs --screenshots=390,1440
```

Dead space is measured from the rendered boxes and fails the run by name
(rules in [the design system](../DESIGN-SYSTEM.md), section 4.3). Before each
run the measurement is checked on a page with known gaps. A page that gives no
answer for 120 seconds ends the run with its address.

| Failure | Measured |
|---|---|
| `inner-gap` | More than 24 pixels between the last visible content of a card, or of a bordered box, and its padding edge, or a hole of more than 120 pixels in it. A peer or a tile takes the height of its row and fails when half of it is blank. The end of a list that scrolls counts as content. |
| `outer-gap` | More than 120 pixels between the ends of two neighbouring columns with more of the page below them, or more than 240 pixels at the end of the page. The summary beside a wizard's step is left out: it is as tall as its content and follows the reader down a long step. |
| `orphan-card` | A card alone on the last row of a grid. |
| `uneven-peers` | Cards of a `peers` band or a number strip that differ by more than 1 pixel in width or height, or other neighbouring cards that differ by 2 to 48 pixels in height. A wizard's step beside its summary and a form beside its code preview are not cards of one kind. |
| `crowding` | Less than 8 pixels between two cards. |
| `header-edge` | A table column whose header and cells share no edge within 2 pixels: neither the start, nor the end, nor the middle of what they show. A label for screen readers only does not count, and the actions of a table count with the places of all rows. It fails on every page. |
| `action-edge` | The same action of a table starts more than 2 pixels apart in two rows. Pages with it are listed at the end of the run and do not fail until every table declares its `rowActions`. |
| `broken-word` | A badge, a cell or a button breaks a word across two lines. |
| `nested-scroll` | On a phone, an area inside the page scrolls. |
| `content-width`, `navigation-height` | The content fills up to 1680 pixels and is centred; the navigation colour reaches the end of the page. |

The `space` field holds the numbers with the element they belong to, and
`bands` lists the components in reading order with their natural heights. The
`UNCONVERTED` list in the audit names the pages whose dead space is known. It is
recorded and does not fail the run. Take a page off the list when you convert it
and never add one. A page that shows its error state under a data mode fails as
`render`, with the exception in `thrown`: either the generated reply is unlike a
real one, which is fixed in the generator, or the page has a defect.

The `KEPT` list names the gaps that a page keeps on purpose: its route, the signal, the largest size measured and the
reason. A larger gap, or another signal on the same page, still fails. The run prints every kept gap it meets.

Review measurements.json in the output directory. Each row records a route,
language, layout, color scheme and width. A blank page, unresolved loading,
incorrect heading count, unexpected route, language or theme, horizontal
document overflow, page exception or serious or critical axe violation fails
the run. At desktop widths of 1200 and up the audit enforces the first-screen
limits in the [design system](../DESIGN-SYSTEM.md). It checks the primary
workspace when present, otherwise the table header and first row. Both layouts
use the compact page header above navigation tabs. Axe checks the first selected width and the 1280 light views.
A null violations field means axe did not run at that width. The optional
screenshots show whole pages in the first color scheme, at 390 and 1280 unless
widths are named. Content heights,
control sizes, table positions and HTTP errors support further inspection.
The spaces field reports the measured edge distances between visible labels
and controls, consecutive form fields, groups and sections. It also records
the inline start inset of content in padded cards. Inspect distances against
8, 16, 24 and 32 pixels and the 16 or 24 pixel card inset respectively. Empty
arrays mean the corresponding layout was not present in the view.
A compact control can have a larger label or adequate separation. Tables below
a primary workflow need to be reviewed in the context of that workflow.

Without a data mode the local fixture can have unavailable host services and
empty lists. Inspect those states separately from successful reads.
Use the interaction journeys for keyboard behavior, policy and permission
changes, populated lists, upload, recovery and submission outcomes. Keep the
release browser shards and the design gates in the release procedure.
