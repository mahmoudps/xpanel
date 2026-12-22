# xPanel Design System

**Scope:** `xPanel` (`:2083`), `xWHM` (`:2087`), `xMail` (`:2096`), authentication, status, and unavailable screens (`apps/ui/`).  
**Authority:** Sole design specification for xPanel UI. Supersedes all prior portal design drafts and retired theme documents.

---

## 1. Design Philosophy & Portal Identity

xPanel delivers cPanel/WHM-grade operational clarity with restrained, high-contrast precision. All three portals share one unified token vocabulary, component library, and responsive shell, while Light Mode introduces subtle rail and accent differentiation:

| Portal | Port | Light Mode Sidebar | Primary Accent / Active Indicator | Layout Posture |
|---|---|---|---|---|
| **xPanel** | `:2083` | Crisp white (`#FFFFFF`, border `#E2E8F0`) | `#0A6A5F` (active soft `#E1F2EE`) | Account dashboard (My Sites, quick actions, quotas) + focused tool workspaces |
| **xWHM** | `:2087` | Deep navy/obsidian rail (`#0A1830`, border `#1C355E`) | `#1A51C2` content accent; `#4FE0C2` / `#6EA0FF` rail active & focus | Server administration overview, dense tables, progressive wizards |
| **xMail** | `:2096` | Crisp white (`#FFFFFF`, border `#E2E8F0`) | `#0A6A5F` (active soft `#E1F2EE`) | Dedicated 3-pane mail workbench (Folders, Message List, Reader/Composer) |

In **Dark Mode** (`[data-theme="dark"]`), all three portals converge onto unified deep obsidian/navy surfaces (`--bg: #090D16`, `--surface: #111827`, `--nav: #070B13`) with `>= 4.5:1` WCAG 2.2 AA contrast preserved on every semantic pair.

---

## 2. Color Tokens (`<= 35` Semantic Roles)

All colors derive from one canonical `apps/ui/src/tokens/tokens.json` source and compile into `apps/ui/src/tokens/tokens.css`. Raw hex literals, `!important`, and inline `style=` attributes (except dynamic chart bar widths) are forbidden in UI code.

| Category | CSS Custom Property | Light Mode | Dark Mode | Role |
|---|---|---|---|---|
| **Surfaces (4)** | `--bg` | `#F4F6FA` | `#090D16` | Page canvas |
| | `--surface` | `#FFFFFF` | `#111827` | Cards, sticky topbar, modals |
| | `--subtle` | `#F8FAFC` | `#161F31` | Table headers, hover/elevated fills |
| | `--sunken` | `#EEF2F6` | `#0D1321` | Disabled inputs, recessed wells |
| **Text (3)** | `--text` | `#0B1220` | `#F1F5F9` | Primary headings & body copy |
| | `--text-2` | `#334155` | `#CBD5E1` | Secondary labels & table metadata |
| | `--muted` | `#526074` | `#94A3B8` | Captions, hints, secondary timestamps |
| **Lines & Focus (3)** | `--line` | `#E2E8F0` | `#1E293B` | Card & table hairline borders |
| | `--line-strong` | `#64748B` | `#64748B` | Input borders, emphasized dividers |
| | `--focus` | `#0A6A5F` (xPanel/xMail) / `#1A51C2` (xWHM) | `#4FE0C2` (xPanel/xMail) / `#7EB0FF` (xWHM) | `2px` solid focus ring + `2px` offset |
| **Accent (6)** | `--accent` | `#0A6A5F` (xPanel/xMail) / `#1A51C2` (xWHM) | `#4FE0C2` (xPanel/xMail) / `#7EB0FF` (xWHM) | Accent text & active icon |
| | `--accent-fill` | `#0A6A5F` (xPanel/xMail) / `#1A51C2` (xWHM) | `#0D7369` (xPanel/xMail) / `#1D4ED8` (xWHM) | Primary button fill |
| | `--accent-fill-hover` | `#075249` (xPanel/xMail) / `#14409E` (xWHM) | `#0A5D55` (xPanel/xMail) / `#1E40AF` (xWHM) | Primary button hover fill |
| | `--accent-soft` | `#E1F2EE` (xPanel/xMail) / `#EFF5FF` (xWHM) | `rgba(79, 224, 194, 0.14)` / `rgba(126, 176, 255, 0.14)` | Active row, selected chip, pill bg |
| | `--accent-line` | `#9BD2C6` (xPanel/xMail) / `#BFDBFE` (xWHM) | `rgba(79, 224, 194, 0.34)` / `rgba(126, 176, 255, 0.32)` | Active border & pill stroke |
| | `--on-accent` | `#FFFFFF` | `#FFFFFF` | Text/icons on `--accent-fill` |
| **Status (12)** | `--ok`, `--ok-soft`, `--ok-line` | `#047857`, `#ECFDF5`, `#A7F3D0` | `#34D399`, `rgba(52, 211, 153, 0.14)`, `rgba(52, 211, 153, 0.34)` | Healthy, active, succeeded |
| | `--warn`, `--warn-soft`, `--warn-line` | `#9A4506`, `#FFFBEB`, `#FDE68A` | `#FBBF24`, `rgba(251, 191, 36, 0.14)`, `rgba(251, 191, 36, 0.34)` | Warning, pending, host-gated |
| | `--bad`, `--bad-soft`, `--bad-line` | `#B91C1C`, `#FEF2F2`, `#FECACA` | `#F87171`, `rgba(248, 113, 113, 0.14)`, `rgba(248, 113, 113, 0.34)` | Error, failed, destructive |
| | `--bad-fill` | `#B91C1C` | `#B91C1C` | Destructive button fill under `--on-accent` text |
| | `--info`, `--info-soft`, `--info-line` | `#1A51C2`, `#EFF5FF`, `#BFDBFE` | `#7EB0FF`, `rgba(126, 176, 255, 0.14)`, `rgba(126, 176, 255, 0.32)` | Informational & in-progress |
| **Code & Chart (4)** | `--code`, `--code-text`, `--code-muted`, `--chart-2` | `#0B1220`, `#E2E8F0`, `#94A3B8`, `#B45309` | `#060A12`, `#E2E8F0`, `#94A3B8`, `#2DD4BF` | Code blocks, terminal, secondary series |
| **Nav Rail (3 core)** | `--nav`, `--nav-2`, `--nav-line` | `#FFFFFF`, `#F1F5F9`, `#E2E8F0` (xPanel/xMail) / `#0A1830`, `#132647`, `#1C355E` (xWHM) | `#070B13`, `#131C2E`, `#1E293B` | Rail background, hover, divider |

All foreground/background combinations must maintain `>= 4.5:1` contrast (normal text) and `>= 3:1` (large text and UI boundaries).

---

## 3. Typography & Internationalization

### 3.1 Self-Hosted Font Families
Ship `.woff2` files exclusively from same-origin `/fonts/plex/` (zero external CDNs or preconnects):
- **English (`lang="en"`, `dir="ltr"`):** `'IBM Plex Sans', 'IBM Plex Sans Arabic', system-ui, sans-serif`
- **Arabic (`lang="ar"`, `dir="rtl"`):** `'IBM Plex Sans Arabic', 'IBM Plex Sans', system-ui, sans-serif`
- **Code, Paths, IDs & Wordmarks:** `'IBM Plex Mono', 'IBM Plex Sans Arabic', ui-monospace, Consolas, 'Liberation Mono', sans-serif` (always ends in `sans-serif` so embedded Arabic characters remain connected).
- Use `CodeBlock` for runnable examples and generated configuration previews, including Sieve and
  managed Apache directives. Keep source text unchanged in a focusable left-to-right pane. Translate
  surrounding controls and empty states. Copy only the exact source after an explicit click or keypress.
  Exclude line numbers, labels and empty-state messages from the clipboard.

### 3.2 7-Step Type Scale & Locale Line-Heights

| Role | Size / Weight | EN Line-Height | AR Line-Height | Usage |
|---|---|---|---|---|
| Micro / Table Header | `12px` / `600` | `18px` | `20px` | Table `thead`, status pills, shortcut hints |
| Caption / Helper | `13px` / `400` | `20px` | `22px` | Field help, secondary metadata, timestamps |
| Admin Body & Controls | `14px` / `400`–`600` | `22px` | `24px` | Table cells, inputs, buttons, sidebar links |
| Prose & Mobile Input | `16px` / `400` | `24px` (`1.5`) | `26px` (`1.65`) | Descriptions, banners, mobile touch inputs (prevents iOS zoom) |
| Section / Card Heading (`h2`) | `20px` / `600` | `26px` (`1.25`) | `28px` (`1.35`) | Section and card titles |
| Page Title (`h1`) | `26px` / `700` | `34px` | `36px` | Sticky header `h1` (matches sidebar & breadcrumb leaf) |
| KPI / Auth Code Display | `32px` / `700` | `38px` | `40px` | Primary stat strip metrics & status codes |

### 3.3 Digits, Alignment & Bidi Isolation
- **ASCII Digits Only:** Every rendered number, date, percentage, quota, count, and identifier uses ASCII `0-9` with `font-variant-numeric: tabular-nums`.
- **Technical Isolation:** Wrap domains, emails, IPs, paths, usernames, systemd units, and formatted timestamps in `<bdi dir="ltr">`.
  Inside a translated sentence, render it with `IsolatedText` (`components/Bdi.tsx`) so each named file name or pattern (`composer.json`, `cpmove-*.tar.gz`) gets its own isolate; mark `Select` options that list domains or paths `technical`.
- **Field-Value Alignment:** Labels sit directly above controls/values (`8px` gap) aligned on the inline-start edge; LTR values inside RTL forms keep their inline-start placement without flipping to the opposite side.
- **Logical CSS Only:** Use `margin-inline`, `padding-inline`, `inset-inline-start`, `border-inline-start`, and `text-align: start/end`. Physical `left`/`right` properties are prohibited.

---

## 4. Grid, Spacing, Density & First-Screen Y-Budget

### 4.1 Spacing & Radius Scales
- **Spacing Scale (`px`):** `4, 8, 12, 16, 24, 32, 48, 64` only.
  - `8px`: label-to-control / label-to-value
  - `16px`: sibling form fields, toolbar controls, mobile card padding
  - `24px`: desktop card padding, sibling content groups, field-group-to-actions
  - `32px`: major section gaps
- **Corner Radii:** `8px` (`--radius-control`), `12px` (`--radius-card`), `999px` (`--radius-pill`).

### 4.2 Layout Grid & Chrome
- **Grid:** a page is a stack of bands (section 4.3); the content is at most `1680px` wide (`--ds-max-width`) and centred beside the navigation.
- **Sidebar:** `264px` expanded, `72px` collapsed (`data-sidebar-collapsed="true"`), drawer overlay below `960px`. Its colour runs down to the end of the page while its links stay in the window.
- **Topbar:** `64px` compact sticky desktop header containing navigation trigger (mobile), Quick Search (`Ctrl+K`), live WebSocket status dot, server/account context, the **Alerts** button, locale/theme controls, and user menu.
- **Alerts button:** a bell in the topbar of both themes (`HeaderAlerts`), shown to a reader who can open an Alerts page or is xWHM root. Its badge counts the open (firing) alerts plus, for root, the failed operations not read yet; a list it could not read is never counted as empty. It opens a drawer: open alerts with a link to the Alerts page, then failed operations with **Mark all read** and a link to the audit log. Pages never carry their own notification lists. Below `960px` the language and theme switches move from the topbar into the account menu, so the bell fits at `320px`.
- **Density Modes:** `comfortable` (default) and `compact` (`[data-density="compact"]`).
- **Touch Targets:** `>= 44x44px` effective hit target on mobile (`>= 48px` height on auth inputs).

### 4.3 Bands
A page is a stack of horizontal bands, ordered by importance, visual weight and natural size. **Every card is exactly as tall as its content.** Space that is left over lies at the bottom of the page: never inside a card, and never beside a card with another band below it. In the last band the columns still end near each other, so the page does not run on beside an empty half.

| Band | Build it with |
|---|---|
| All bands of a page, under its header | `<Bands>`: `32px` between them. |
| Number cards, first | `<StatStrip>`. One row of two lines, about `92px` high: the label with its badge, then the value with its note beside it and its curve at the end; on a phone the note goes under the value. The cards of a row share these lines, so none is blank below. A date or a word is not a number card: it belongs in the page header. The columns always divide the cards: 3 is 1, then 3; 4 is 2, then 4; 5 is 1, then 5; 6 is 2, 3, then 6. |
| Many small states: checks, services, certificates | `<StatusSummary items={…}>` in one card: what needs attention first, each with its state and reason, then every other state by its name, the healthy ones last as names in one line that wraps. A state nobody checked is never counted as healthy. |
| Two components of similar height | `<Columns split="7:5">`, `24px` between them. Splits in twelfths: `6:6` (default) for equals, `7:5` and `8:4` for a main component with a lighter one, `5:7` and `4:8` for the reverse. A child without a neighbour is a band of the full width. |
| Related short cards beside a taller one | `<Column>` inside `Columns`: a stack with `16px` between the cards. |
| A log, an activity list or another long list beside shorter cards | `<Card held>` as the neighbour, with `<CardBody><ScrollRegion label={title}>…</ScrollRegion></CardBody>`. The card is never taller than its neighbour (or than `360px`, when the neighbour is shorter), its header stays put and its records scroll. With few records it is as short as they are, so keep the neighbour under about `400px`. Two lists of unknown length side by side are both `held`. |
| A long list on its own | `<ScrollRegion>` in a card of the full width: as long as its records, scrolling from `640px` on. |
| A table, a large form, a detailed result, a wide component | A band of its own. A `DataTable` grows with its rows to `640px`, then scrolls under its sticky header; a phone shows the page of rows at its natural height. A list of five rows or fewer has no search field. What acts on the whole list goes into `toolbarExtra`, not into a band above it. |
| A check result or a long message | `Dialog` or `Drawer`. It never opens inside a card and lengthens it. |

- **A small fact never gets a tile of its own when a line holds it.** Two or three thin cards that belong together are one card. A value stands once on a page, in its richest form, and a badge that every item shares stands once, in the header.
- **Card headers are one line:** `<CardHeader title state subtitle actions>`. The subtitle says only what the title does not, and shares the line when it fits.
- **Place by length.** Stack short cards until they match their neighbour. A short card never stands beside a long table or log. Where a length depends on the data, make that band the last one of the page or give the card the full width: a band is only level when both sides are known.
- **Names and values together.** A value stands beside or under its name. A row never holds a name on one edge and its value on the other with more than half of its width empty between them: put a count before the name, a state badge after it, or use as many columns as the width really fills. A heading with its actions keeps its two ends.
- **Tiles or rows.** A set whose number changes from server to server (services, checks) is a list of rows without boxes in a grid, so no box is left alone on the last row.
- **Never:** `align-items: stretch`, `flex: 1` or `height: 100%` on a card, a fixed height, `justify-between` that throws the parts of a card to its edges, a filler, a height computed in JavaScript, or a list cut short to fit its card.
- **Sizes come from the page, not the window.** `main` is the query container `page`, so a layout answers to the width beside the navigation: `@container page (min-width: 800px)`, or `@min-[50rem]/page:` in a class. Below `800px` a band is one column in source order.
- **Phones:** one column, natural height, and no scrolling inside the page except in a list longer than `640px`.
- **Order of a page:** header (title, state, last check, main action), what needs attention, the number strip, the main work, secondary panels in a level band, reference and explanations last.
- **Examples:** `HomePage.tsx` (table band, two level cards, quotas beside a held activity list), `DashboardPage.tsx` (rows without boxes, a held audit log), `MailMonitorPage.tsx` (counts before names, two held lists as the last band), `BrandingPage.tsx` (settings form in full width, two equal cards, a list last), `GitDeploymentsPage.tsx` (tables in full width, a file in a dialog).
- **Gate:** `tests/ui/interface-audit.mjs` measures the rendered boxes with a full, a short and an empty server (`--data=long,short,empty`). `inner-gap`: more than `24px` under the last content of a card. `outer-gap`: more than `120px` between neighbouring columns with another band below. `tail-gap`: more than `240px` between them in the last band. `split-row`: a name and its value at opposite edges. Also `orphan-card`, `nested-scroll`, `content-width` and `navigation-height`. Its `UNCONVERTED` list names the routes that still use older grids; converting a page removes its line, and nothing is ever added.

### 4.4 Above-the-Fold Y-Budget (`1440x900`)
- **Single-Band Page Header:** Breadcrumb + `h1` + status pill + 1 primary CTA + secondary `ActionMenu`. Never repeat `h1` inside a nested card heading above the workspace, and never stack static informational banners above primary KPIs or tables.
  - A host-gated read (the API answers `ENGINE_UNAVAILABLE` or `PRECONDITION_FAILED`) is a state, not an error: the status pill reads `Host-gated` and names what is missing as its detail. The error banner stays for real failures.
  - A page-wide scope (a time window) sits on the header's status line; a create form opens in a `Dialog` or `Drawer` from the primary CTA; a per-table scope (domain, account) and its filters sit in the table's attached toolbar, where each control sizes to its content.
- **Y-Budget Thresholds:**
  - List / Table pages: table `thead` top `y <= 290px`, first visible data row top `y <= 340px`.
  - Dashboards, Wizards & Focused Workspaces: primary workspace (KPI strip, active wizard step, file/mail list) `y <= 260px`.
  - The page template in the route catalog decides which budget applies (`data-ds-template`); a `StatStrip` (`data-ds-kpi-strip`) is a dashboard's primary workspace. On a list page the table is the primary data, so its summary `StatStrip` follows the table.
- **Pagination & Bulk Selection:** Default `<= 25` rows per page. Place `Select all` inside the table header column; render the contextual bulk bar **only when `>= 1` row is selected** (`0 selected` occupies `0px`).

---

## 5. Component Primitives & Motion

### 5.1 Core Primitives
- **Actions:** `Button` (`primary`, `secondary`, `ghost`, `danger`), `ActionMenu`, `Toast` (with `Undo` action). An error toast stays until it is dismissed, the next change is sent, a newer result arrives or another page opens. While a dialog or drawer is open its toasts sit inside it above the buttons, so they are reachable by keyboard and dismissing one closes nothing else; on a page the pressed control scrolls out from under them.
- **Layout:** `Bands`, `Columns`, `Column`, `StatusSummary` and `Card` with `CardHeader`, `CardBody` and `CardFooter` (section 4.3).
- **Data:** `DataTable` (sticky header, sortable columns, attached single-row filter/search toolbar, `<= 25` rows pagination, responsive 2-column phone rows), `StatusBadge` (`ok`, `warn`, `bad`, `info`), `StatStrip` (section 4.3), `ScrollRegion` (section 4.3), `Sparkline`, `EmptyState` (actionable), `ErrorState` (with `Retry`; its title names a failed read only when it offers a retry, otherwise the action: `failedAction` or the title of the dialog around it), `Skeleton` (dimension-locked to prevent layout shift).
- **Forms:** `Field` (label + control + inline error + help) checks itself when it is left and when its form is submitted: `required`, the control's own `type`, `min`, `max` and `step={1}`, then `problem`, the message for a value the server would refuse (shared formats in `lib/form-rules.ts`; a rule never refuses what the server takes). `Form` sends nothing while a field is wrong and moves to the first one; `Dialog`, `Drawer` and `Wizard` do the same for their primary button, and a page card passes `form={useForm()}` and calls `form.check()`. The server stays the authority: `form.refuse(error)` puts its field errors on the fields that carry its `name`. Never validate in a toast. Also `Input`, `Select`, `Combobox`, `Switch`, `CronBuilder` (human-readable EN/AR schedule summary + raw cron toggle). Every path input uses `FolderPathField`: live suggestions, a picker and a check of the real path. It takes an account folder or file (`expect="file"`), a path inside a site's root (`siteRoot`, with `rooted` for a URL path such as `/404.html`), or, for root, an absolute server path (`server`, listed through `GET /api/server/host-tools/directories`, which never follows a symbolic link); a document root accepts missing folders, which the server creates. A new password field passes `onGenerate` to `Input`: one shared generator (`generatePassword`) fills it with 16 characters from every character set, look-alikes left out.
- **Failures while drawing:** `RenderErrorBoundary` surrounds each page and each `Tabs` panel, so one that cannot be drawn shows an error with a retry in its place and leaves the navigation and the other tabs working.
- **Overlays & Flows:** `Dialog` / `ConfirmDialog` (Escape + focus return), `Drawer` (for `<= 5`-field edits), `Wizard` (single active step visible with its change summary under the step, `300ms` debounced preflight, dry-run change plan, live WebSocket job progress), `CommandPalette` (`Ctrl+K` / `Cmd+K` executing authorized actions and navigation).
- **Progress:** `ProgressBar` is the one bar: the native `<progress>` with a name and `aria-valuetext`, a value only when the server measured a share, and the platform's moving bar otherwise. `ProgressMeter` shows one backup, restore or transfer from the server's meter: the bar, the step list (state in words for screen readers), the current item, done of total units, bytes, speed, elapsed time and, only when measured, the time left, each value in `<bdi dir="ltr">`; it ends in a clear done, failed (with the reason) or stopped state, offers **Stop** only while a stoppable job runs, a **Log** disclosure once the job has written one (its newest 64 KiB, read again while it runs), and a polite live region announces a new step or the end, never each byte count. `JobProgress` renders a job from `/api/jobs/{id}` (xWHM) or `/api/account/jobs/{id}` (xPanel) through `useJobRun`, which follows the job a request started and settles with its result or its error. `RunningJobs` lists the jobs of a kind that run now, so a page opened or reloaded mid-run shows them again (`/api/jobs?kindPrefix=…&status=running` or `/api/account/jobs?…`). A record that keeps the id of its job reads it with `useJob`, so its last run shows running or ended after a reload: the server transfer panel draws the run's one meter, with its Stop, above the accounts table, which keeps each account's phase, results and log. A host job (packages, PHP, database engines, containers, Composer, repairs, scans, updates) shows its runner steps under their own titles; a job with one step and no measured share shows the moving bar with its elapsed time. No page draws its own bar, percentage or spinner for a job.
- **Confirmation rule:** the click is the approval, so nothing is typed or acknowledged and a reason is always an optional note. `ConfirmDialog` appears only before a deletion, something sent outside that cannot be called back, spending not shown on screen, weaker protection or lost access, interrupting a working service, or losing or overwriting data; it names the item (`targetLabel`), says what happens (`description`) and whether it can be undone (`reversible`, shown by the dialog itself, so a description never repeats it), and confirms with one click; all three props are required. Every other action runs at once, with `Undo` in its toast where the opposite call exists.
- **Values:** `formatNumber` groups quantities only; an identifier (UID, GID, PID, port, generation, serial) is printed as it is. `Bdi` lets a host name or a path break after a dot or a slash, never inside a word or a number. A disk is as full as `df` says: `diskUsedPercent` is used of what programs may use, and the space kept for root is named beside it. `webStackName` holds the one name of each web server setup.
- **Codes:** a state or reason code from the server is shown in words: `stateLabel`, `reasonLabel`, or the page's own catalog. `scripts/test-reason-labels.test.mjs` fails on a reason the server can send that has no words in either language.
- **Empty lists:** a `DataTable` invites the reader to create a record only when it is given the button that does it (`emptyAction`).
- **Footer:** `PanelFooter` ends every page of the three panels and the sign-in page, centred under a line that fades at both ends: `xPanel v<release>` links to the repository and `Technology by ATYAF` to the maker, in `--muted` with the names in `--text-2`. The release comes from `/api/auth/me`, so the sign-in page shows none. A short page still ends at the bottom of the window. `hidePoweredBy` in the branding removes it, and it is not printed.
- **Scrollbars:** one thin bar everywhere (`scrollbar-width: thin`, `::-webkit-scrollbar` for Safari), clear track, thumb from `--scrollbar-thumb` (`--line-strong` at 65 %, full on hover). A dark navigation sets its own thumb from `--nav-muted`; a theme does this in its own stylesheet.

### 5.2 Motion Tokens
- `--dur-press: 120ms` (press feedback)
- `--dur-menu: 160ms` (menus, popovers, subtle card hover)
- `--dur-overlay: 200ms` (dialogs, drawers)
- `--ease-out: cubic-bezier(0.2, 0.8, 0.2, 1)`
- `@media (prefers-reduced-motion: reduce)` collapses all transition/animation durations to `0ms` without `!important`. Keep `CLS < 0.05`.

---

## 6. Automated Quality Gates Contract

Every UI and design-system change must pass:
1. **`pnpm --filter @xpanel/ui typecheck`:** Strict TypeScript checking (`exit 0`).
2. **Static Design & i18n Gates (`node scripts/design-qa-gates.mjs --static`, `node scripts/i18n-catalog.mjs check`):** Zero raw hex outside `apps/ui/src/tokens/tokens.json`, zero physical `left`/`right` CSS properties, zero `!important`, zero inline `style=` (except chart widths and the Radix-owned tab list and panel styles), zero forbidden prelaunch identifiers, EN/AR key parity with ASCII `0-9` digits in the shell and namespace catalogs, no Arabic text in UI code, every named key present and loaded with its page, and 100% route parity between `apps/ui/src/surfaces/` and `rust/crates/xpanel-core/src/catalog_manifest.json` (`204` pages, no aliases).
3. **Bundle Size Gate (`pnpm --filter @xpanel/ui build` && `pnpm --filter @xpanel/ui check:bundle`):** Initial JS `<= 200 KB` gzip, also with the active locale's shell catalog added (each catalog is one lazy chunk of its own, never in the initial JS), per-route lazy chunk `<= 60 KB` gzip, each namespace catalog chunk included (excluding the isolated `@xterm/*` terminal vendor chunk), CSS `<= 40 KB` gzip.
4. **Automated Browser Gate (`node scripts/design-qa-gates.mjs --browser` & `node tests/ui/playwright-spa-smoke.mjs --rust`):** Across `en`/`ar` × `light`/`dark` × `desktop (1440x900)` / `mobile (390x844)`:
   - `axe-core` WCAG 2.2 AA (`0` serious/critical violations, visible focus, Escape/focus-return)
   - Same-origin CDP font check (`IBM Plex Sans` / `IBM Plex Sans Arabic` loaded, zero external CDN requests)
   - RTL/LTR directionality, zero non-ASCII digits, `8/16/24/32` spacing alignment, `>= 44x44px` mobile hit targets, zero horizontal overflow
   - Above-the-fold Y-budget (`thead <= 290px`, first row `<= 340px`, dashboard/wizard `<= 260px`), `CLS < 0.05`, `<= 1` `/api/auth/me` per load, `0` console/page/CSP errors.
