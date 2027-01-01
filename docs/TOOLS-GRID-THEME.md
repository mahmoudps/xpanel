# tools-grid theme

`tools-grid` is the default UI theme for xPanel (`:2083`), xWHM (`:2087`) and xMail (`:2096`) (owner decision
2026-12-18); the standard theme stays selectable. It gives users who
move from another hosting control panel the layout they already know: a search-first tools home with collapsible
tool groups and an information column for the account panel, a searchable menu tree for the server panel, and a
tools home for webmail. It uses xPanel's own name, tokens, IBM Plex fonts and lucide icons; it copies no other
product's name, logo, artwork, stylesheet or images.

The reference for group names, group order and page placement is the familiar account and server panel information
architecture, checked on 2026-12-16 against a live server (read-only: menu and group labels only, no account data was
recorded). Product names in the mapping tables below are used only to identify the tools a migrating user knows;
cPanel® and WHM® are trademarks of WebPros International, LLC. xPanel is not affiliated with them.

## Selecting the theme

| How | Effect |
|---|---|
| No choice | The theme opens: it is the default. |
| `?ui=standard` on any panel URL | Switches to the standard theme and saves the choice in `localStorage` (`xpanel_interface`). |
| `?ui=tools-grid` | Returns to the default theme and forgets the saved choice. |
| Account menu → **Switch to the standard interface** (inside the theme) | Same as `?ui=standard`, without a reload. |
| Account menu → **Switch to the tools interface** (in the standard interface) | Same as `?ui=tools-grid`, without a reload. |

The choice follows the account. It is saved to the account's UI preference (`GET`/`PUT /api/auth/ui-preferences`,
which offers the built-in themes `tools-grid` and `standard` and the installed packages) and mirrored in
`localStorage`, which dresses the screens before sign-in. After sign-in a saved account choice wins over the
browser's; a `?ui=` in the address and a browser choice the account has never saved are written to the account. An
account with no saved choice, or a saved package that no longer validates, gets `tools-grid`. The standard theme gains
one account-menu entry and nothing else: no attribute or style.

`tools-grid` is the first built-in theme, beside `standard` (`BUILT_INS` in `rust/crates/xpanel-api/src/theme_packages.rs`,
`UI_THEME_IDS` in `apps/ui/src/themes/registry.ts`). Installed theme packages are colour sets over the standard layout:
they list after the two built-in themes in My Preferences, and choosing one leaves the tools layout. The `tools-grid`
id is reserved for packages, cannot be deleted or downloaded, and is not a clone source because it sets the layout,
not colours (`package_base`). Only a built-in choice is kept in `localStorage`; a package needs its stylesheet from the
server, so the screens before sign-in wear the default theme, `tools-grid`.

## Architecture

- **Seam:** `apps/ui/src/themes/registry.ts` (theme ids, resolution order `?ui=` → saved choice → default, the
  `data-ui-theme` attribute) and `apps/ui/src/themes/UiThemeShell.tsx`, which `router.tsx` renders in place of the
  shell. `main.tsx` applies the saved choice before the first paint, so the screens outside the shell (sign-in,
  team password, forced password change, offline, the boot screen) wear the theme too; the shell applies later
  switches. The standard theme is the existing `components/AppShell.tsx`, unchanged. `data-theme` stays light/dark;
  `data-ui-theme="tools-grid"` is set only while the theme is active.
- **Package:** `apps/ui/src/themes/tools-grid/`, loaded on demand (one lazy chunk, about 8 KB gzip):
  `catalog.ts` (the information architecture below), `tools.ts` (resolves groups against the route manifests and the
  signed-in principal's roles), `ToolsGridShell.tsx` (header, icon rail or menu tree, mobile drawer, Ctrl+K palette),
  `ToolsHome.tsx`, `AccountInfo.tsx`, `MailboxInfo.tsx`, `WhmTree.tsx`, `icons.ts`, `tools-grid.css`.
- **No shared styles:** every class is theme-owned (`tg-`); the one rule that re-presents a core component (the page
  header band) is scoped to `html[data-ui-theme="tools-grid"]`. Colours, type, spacing and radii are the xPanel
  tokens; there is no raw colour in the theme.
- **Accent:** the theme uses one blue accent on all three surfaces, the xWHM palette (`#1A51C2` light, `#7EB0FF`
  dark). It is set in `tokens/tokens.css` under `html[data-ui-theme="tools-grid"]`, so the standard theme keeps its own
  accents.
- **Pages are not forked:** every tool page is the same page component the standard theme renders, with the same API
  calls. The theme only changes the frame around it and where it is found.
- **Data:** the account panel's information column reads `GET /api/account/home`, the endpoint the standard home
  already uses. A value the server does not report is shown as "Not measured yet", never as zero.
- **Text:** English source strings live in `toolsGrid.*` of `apps/ui/src/lib/locales/en.json`, Arabic in `ar.json`.
  Page and group names reuse `nav.pages.*` and `nav.sections.*`.
- **Guards:** `themes/tools-grid/catalog.test.ts` fails when a manifest page has no place in the catalog, when a
  heading key or tile icon is missing, or when the theme claims a route the manifest owns.
  `themes/registry.test.ts` covers theme resolution and fails when a file outside a theme package imports it (other
  than `UiThemeShell.tsx`).
  Run `pnpm --filter @xpanel/ui build` then `node tests/ui/tools-grid-skip-link.mjs` to check the packaged CSS offline.
  The offline Chromium fixture covers xPanel, xWHM and xMail in English and Arabic, light and dark. It uses
  the built assets, measures overflow and runs axe at 320, 390 and 1280 px. It checks the skip link at six
  widths, focus in both navigation drawers, password shortcuts, search and section preferences. It exercises
  synthetic sessions. Authorization is enforced again by the API.

## Layouts

| Surface | Home (route) | Navigation | Tool pages |
|---|---|---|---|
| xPanel `:2083` | `/home`: title, tool search (`/` focuses it), nine collapsible groups (open state remembered per browser), last column with Notices, General information, Statistics and Plugins | Left icon rail: Tools, then one entry per group (opens and focuses the group on the home) | The existing page, under a ruled page-header band |
| xWHM `:2087` | `/whm`: title, tool search, every menu section as a card listing its tools, in columns (below) | Left searchable menu tree, sections in the order below; the section of the current tool stays open | The existing page |
| xMail `:2096` | `/` and `/mail`: webmail tools home with the mailbox in the right column | Left icon rail: Tools, then the four groups | The existing page (inbox keeps its three panes) |

All three share the header: product mark and name, Search tools (Ctrl+K palette), live-update status, language, light
or dark, and the account menu (Password & security, density, Switch to the standard interface, Sign out). Below 960 px
the rail or tree becomes a drawer (Escape and backdrop close it).

Press Tab to reveal the skip link below the header. On desktop it sits beside the icon rail, so the first
navigation link remains clickable. Press Enter to move keyboard focus to the main content.

## Finding a tool

The title count and the number beside each section reflect the available tools. On a first visit below
960 px, directories with more than four sections open the first section and show every other section
heading. Use **Expand all** or open an individual section. Each surface remembers narrow and wide layouts
separately in this browser, including an explicit choice to expand everything. Following a section link
opens it and focuses its heading.

Press **/** outside an editor to focus the home search. Search by page name in either shipped language,
the displayed group name or a route fragment. Matches open even inside a collapsed group. **Down** moves
to the first result and **Escape** clears the field. Clearing restores the previous layout. Search stays
local. The [command palette](operations/tool-search.md) also works inside tool pages.

Both interfaces keep Tab inside the open phone menu. Escape closes it and restores focus. Opening another
page or resizing to the desktop layout dismisses the drawer. The language switch appears when the other
language is offered. See [sign-in and passwords](operations/sign-in-interface.md) and
[table navigation](operations/table-navigation.md) for the controls inside pages.

## Server directory

**What the xWHM home keeps at hand.** Above the tools, root sees the failed jobs and failed changes nobody
marked read (`GET /api/admin/notifications`, at most 100, read marks per administrator) and the pinned pages
(`/api/admin/favorites`, at most 24); every administrator sees the registered applications its privileges allow
(`applications` in `GET /api/auth/me`, registered under Developer tools). The standard layout shows the same three on the
dashboard (`surfaces/xwhm/AdminHome.tsx`). The links of installed plugins appear on the xPanel home, grouped with the
account information, when the plan allows their feature.

**Columns of the homes.** Sections differ in length, so a plain grid leaves holes under the short ones.

- *Tiles (xPanel and xMail).* One column on a phone, two from 960 px and three from 1360 px, below which some English
  names would take three lines. `shareColumns` in `tools.ts` compares every way to share the sections out and takes the
  one whose columns end closest together; between splits that look equally level, the one closer to the catalog order.
  The first section stays first and each column keeps the catalog order. The information panels head the last column,
  and on a wide page they keep it to themselves while it ends within 120 px of the tools beside it. Heights follow from
  the number of tools, notices and plugins (`sectionHeight`, `panelsHeight`), so nothing is measured in the browser. The
  panels' height of the last visit is reserved while the account is read: the sections take their place once. In one
  column the account's notices stand above the tools, which are drawn when the account has answered, or after three
  seconds with the notices under them; the other panels follow the tools.
- *List (xWHM).* The sections run down CSS columns of at least 280 px in menu order; the browser keeps them level and
  never breaks a section.

A section that moves to another column when one is closed keeps keyboard focus on its heading. Screen-reader and tab
order follow the columns, as they read on screen.

**Motion and detail.** Hover, focus and selection change colour and depth only, as interruptible transitions on the
token durations (`--dur-menu`, `--dur-press`, `--dur-overlay`); buttons and tool icons scale to 0.96 while pressed.
Opening a section moves its links in from 4 px above at full contrast. Collapsing a section
removes its links immediately from layout and keyboard navigation. Nothing animates on the first paint
(`useMotionAfterFirstPaint` sets `data-motion` one frame later), and the token file sets every duration to 0 under
`prefers-reduced-motion`. The drawer slides with a fading backdrop. Every animated change also has a static cue:
the chevron, the current-entry bar on the rail, the filled tool icon on hover.

**Tool pages.** The pages are the core pages, unchanged; the theme re-presents their core components under
`html[data-ui-theme="tools-grid"]` only: buttons ease their colours and press to 0.96 (primary buttons carry a
pressed-key edge), fields take the accent edge and a soft halo on focus, table rows ease their hover and keep
tabular figures, tabs ease their active colour, a bulk-action bar slides in, dialogs grow from 0.96 and drawers slide
16 px from their edge (mirrored in Arabic) over a fading scrim.

The surface's own overview pages stay reachable: `/home?view=overview` (account overview: My sites, add domain,
webmail handoff, recent activity) from the information column, and `/whm?view=overview` (server dashboard) under
Server status.

## Placement of every xPanel page (account panel, `:2083`)

| Group | Pos | Page | Route | Manifest section |
|---|---|---|---|---|
| Email | 1 | Email accounts (`email-accounts`) | `/email/accounts` | email |
| Email | 2 | Forwarders (`forwarders`) | `/email/forwarders` | email |
| Email | 3 | Mailing lists (`mailing-lists`) | `/email/mailing-lists` | email |
| Email | 4 | Email filters (`email-filters`) | `/email/filters` | email |
| Email | 5 | Deliverability (`deliverability`) | `/email/deliverability` | email |
| Email | 6 | Spam filters (`spam-filters`) | `/email/spam-filters` | email |
| Email | 7 | Spam quarantine (`spam-quarantine`) | `/email/spam-quarantine` | email |
| Email | 8 | Email encryption (`encryption`) | `/email/encryption` | email |
| Email | 9 | Email archive (`email-archive`) | `/email/archive` | email |
| Email | 10 | Calendars and contacts (`calendars-contacts`) | `/email/calendars-contacts` | email |
| Files | 1 | File manager (`file-manager`) | `/files/manager` | files |
| Files | 2 | Directory privacy (`directory-privacy`) | `/files/directory-privacy` | files |
| Files | 3 | Web Disk (`web-disk`) | `/files/web-disk` | files |
| Files | 4 | FTP accounts (`ftp`) | `/files/ftp` | files |
| Files | 5 | Backup wizard (`backup`) | `/files/backup` | files |
| Files | 6 | Git & deployments (`git`) | `/files/git` | files |
| Files | 7 | Trash (`trash`) | `/files/trash` | files |
| Databases | 1 | phpMyAdmin (`phpmyadmin`) | `/databases/phpmyadmin` | databases |
| Databases | 2 | MariaDB databases (`mariadb`) | `/databases/mariadb` | databases |
| Databases | 3 | Remote database access (`remote-database-access`) | `/databases/remote-access` | databases |
| Databases | 4 | PostgreSQL databases (`postgresql`) | `/databases/postgresql` | databases |
| Databases | 5 | phpPgAdmin (`phppgadmin`) | `/databases/phppgadmin` | databases |
| Databases | 6 | Database insights (`database-insights`) | `/databases/insights` | databases |
| Domains | 1 | Site publisher (`site-publisher`) | `/domains/site-publisher` | domains |
| Domains | 2 | Domains (`domains`) | `/domains` | domains |
| Domains | 3 | Site settings (`site-settings`) | `/domains/site-settings` | domains |
| Domains | 4 | Staging sites (`staging`) | `/domains/staging` | domains |
| Domains | 5 | Redirects (`redirects`) | `/domains/redirects` | domains |
| Domains | 6 | Reverse proxy (`reverse-proxy`) | `/domains/reverse-proxy` | domains |
| Domains | 7 | Zone editor (`zone-editor`) | `/domains/zone-editor` | domains |
| Domains | 8 | Cloudflare (`cloudflare`) | `/domains/cloudflare` | domains |
| Domains | 9 | Dynamic DNS (`dynamic-dns`) | `/domains/dynamic-dns` | domains |
| Metrics | 1 | Site logs (`logs`) | `/metrics/logs` | metrics |
| Metrics | 2 | Site health (`site-health`) | `/health` | general |
| Metrics | 3 | Traffic & bandwidth (`traffic`) | `/metrics/traffic` | metrics |
| Metrics | 4 | Web statistics (`web-statistics`) | `/metrics/web-stats` | metrics |
| Metrics | 5 | Resources & quotas (`resources`) | `/resources` | general |
| Security | 1 | SSH access (`ssh-access`) | `/security/ssh` | security |
| Security | 2 | IP blocker (`ip-blocker`) | `/security/ip-blocker` | security |
| Security | 3 | SSL/TLS (`ssl`) | `/security/ssl` | security |
| Security | 4 | Certificate wizard (`issue-certificate`) | `/security/ssl/issue` | security |
| Security | 5 | Certificate files (`certificate-files`) | `/security/ssl/files` | security |
| Security | 6 | Account security (`account-security`) | `/security/account` | security |
| Security | 7 | Hotlink protection (`hotlink-protection`) | `/security/hotlink` | security |
| Security | 8 | Web application firewall (`waf`) | `/security/waf` | security |
| Software | 1 | Packages & modules (`packages`) | `/software/packages` | software |
| Software | 2 | App catalog (`app-installer`) | `/software/installer` | software |
| Software | 3 | WordPress (`wordpress`) | `/software/wordpress` | software |
| Software | 4 | Optimize website (`optimize-website`) | `/software/optimize` | software |
| Software | 5 | Applications (`applications`) | `/software/apps` | software |
| Software | 6 | PHP (`php`) | `/software/php` | software |
| Software | 7 | Containers (`containers`) | `/software/containers` | software |
| Software | 8 | Redis & Memcached (`cache`) | `/software/cache` | software |
| Software | 9 | .htaccess editor (`htaccess`) | `/software/htaccess` | software |
| Advanced | 1 | Terminal (`terminal`) | `/advanced/terminal` | advanced |
| Advanced | 2 | Cron jobs (`cron`) | `/advanced/cron` | advanced |
| Advanced | 3 | Network tools (`network-tools`) | `/advanced/network-tools` | advanced |
| Advanced | 4 | Directory indexes (`indexes`) | `/advanced/indexes` | advanced |
| Advanced | 5 | Error pages (`error-pages`) | `/advanced/error-pages` | advanced |
| Advanced | 6 | Apache handlers (`apache-handlers`) | `/advanced/handlers` | advanced |
| Advanced | 7 | MIME types (`mime-types`) | `/advanced/mime-types` | advanced |
| Advanced | 8 | Virus scanner (`virus-scanner`) | `/security/virus-scanner` | security |
| Advanced | 9 | API explorer (`api-shell`) | `/advanced/api-shell` | advanced |
| Preferences | 1 | Preferences (`account-preferences`) | `/preferences` | preferences |
| Preferences | 2 | Password & security (`account-password`) | `/account/password` | core route |
| Preferences | 3 | Language (`language`) | `/preferences/language` | preferences |
| Preferences | 4 | Service users (`user-manager`) | `/preferences/users` | preferences |
| Preferences | 5 | Account team (`manage-team`) | `/preferences/team` | preferences |
| General information column | link | Home (`home`) | `/home?view=overview` | general |
| General information column | link | Server information (`server-information`) | `/server-information` | general |

xPanel additions placed beside the tool a migrating user looks at first: Spam quarantine (after Spam filters), Email
archive (after Encryption), Trash (where file restoration sits), Database insights (end of Databases), Site settings
and Staging sites (after Domains), Reverse proxy (after Redirects), Cloudflare (after Zone editor), Certificate wizard
and Certificate files (after SSL/TLS), Containers, Redis & Memcached and .htaccess editor (end of Software), API
explorer (end of Advanced), Account team (end of Preferences). Git & deployments keeps the deploy extras on the Git
page. Site health and Resources & quotas move from General to Metrics, where site-quality and resource-usage tools sit.

## Reference account-panel tools → xPanel

| Group | Reference tool | xPanel page |
|---|---|---|
| Email | Email Accounts | Email accounts |
| Email | Forwarders | Forwarders |
| Email | Email Routing | Not provided in xPanel (server-wide: xWHM Mail routing) |
| Email | Autoresponders | Not provided in xPanel; per mailbox in xMail Autoresponder |
| Email | Default Address | Forwarders (catch-all handling) |
| Email | Mailing Lists | Mailing lists |
| Email | Track Delivery | Not provided in xPanel; per mailbox in xMail Track delivery; server-wide in xWHM Delivery reports |
| Email | Global Email Filters | Email filters |
| Email | Email Filters | Email filters; per mailbox in xMail Email filters |
| Email | Email Deliverability | Deliverability |
| Email | Address Importer | Email accounts → Import addresses |
| Email | Spam Filters | Spam filters |
| Email | Encryption | Email encryption |
| Email | BoxTrapper | Spam filters → BoxTrapper; per mailbox in xMail Spam |
| Email | Calendars and Contacts (Configuration, Sharing, Management) | Calendars and contacts; xMail Calendars & address books |
| Email | Email Disk Usage | Email accounts (mailbox usage); xMail Disk usage |
| Files | File Manager | File manager |
| Files | Images | File manager → Image tools on an image |
| Files | Directory Privacy | Directory privacy |
| Files | Disk Usage | Resources & quotas |
| Files | Web Disk | Web Disk |
| Files | FTP Accounts | FTP accounts |
| Files | Backup, Backup Wizard | Backup wizard |
| Files | Git Version Control | Git & deployments |
| Files | File and Directory Restoration | Trash (deleted items); Backup wizard (restore from a backup) |
| Databases | phpMyAdmin | phpMyAdmin |
| Databases | Manage My Databases, Database Wizard | MariaDB databases |
| Databases | Remote Database Access | Remote database access |
| Databases | PostgreSQL Databases, PostgreSQL Database Wizard | PostgreSQL databases |
| Databases | phpPgAdmin | phpPgAdmin |
| Domains | Site Publisher | Site publisher |
| Domains | Domains (addon, subdomain, alias) | Domains |
| Domains | Redirects | Redirects |
| Domains | Zone Editor | Zone editor |
| Domains | Dynamic DNS | Dynamic DNS |
| Domains | WordPress Management | WordPress |
| Metrics | Visitors, Errors, Raw Access | Site logs |
| Metrics | Site Quality Monitoring | Site health |
| Metrics | Bandwidth | Traffic & bandwidth |
| Metrics | Awstats, Analog Stats, Webalizer, Webalizer FTP, Metrics Editor | Web statistics |
| Metrics | Resource Usage | Resources & quotas |
| Security | SSH Access | SSH access |
| Security | IP Blocker | IP blocker |
| Security | SSL/TLS, SSL/TLS Status, Let's Encrypt | SSL/TLS, Certificate wizard, Certificate files |
| Security | Manage API Tokens, Two-Factor Authentication | Account security |
| Security | Hotlink Protection | Hotlink protection |
| Security | Leech Protection | Directory privacy |
| Security | ModSecurity | Web application firewall |
| Software | PHP PEAR Packages, Perl Modules, RubyGems | Packages & modules |
| Software | Site Software | App catalog |
| Software | Optimize Website | Optimize website |
| Software | Application Manager, Node.js and Python applications | Applications |
| Software | MultiPHP Manager, MultiPHP INI Editor, Select PHP Version | PHP |
| Advanced | Terminal | Terminal |
| Advanced | Cron Jobs | Cron jobs |
| Advanced | Track DNS | Network tools |
| Advanced | Indexes | Directory indexes |
| Advanced | Error Pages | Error pages |
| Advanced | Apache Handlers | Apache handlers |
| Advanced | MIME Types | MIME types |
| Advanced | Virus Scanner | Virus scanner |
| Preferences | Account Preferences, Contact Information | Preferences |
| Preferences | Password & Security | Password & security (`/account/password`); Account security |
| Preferences | Change Language | Language |
| Preferences | User Manager | Service users |
| Preferences | Manage Team | Account team |
| Home column | General Information, Statistics, Server Information | Information column; Server information |

Tools from third-party plugins seen on the reference server (backup, malware and site-protection vendors, social
media, web-application selectors) are not part of the base product and have no xPanel page.

## Placement of every xWHM page (server panel, `:2087`)

| Group | Pos | Page | Route | Manifest section |
|---|---|---|---|---|
| Server configuration | 1 | Set up this server (`setup`) | `/whm/server/setup` | server |
| Server configuration | 2 | Server tuning (`server-tuning`) | `/whm/server/tuning` | server |
| Server configuration | 3 | Panel settings (`panel-settings`) | `/whm/panel/settings` | panel |
| Server configuration | 4 | Scheduled tasks (`scheduled-tasks`) | `/whm/server/cron` | server |
| Server configuration | 5 | Server nodes (`server-nodes`) | `/whm/server/nodes` | server |
| Server configuration | 6 | Server role (`server-role`) | `/whm/server/role` | server |
| Server configuration | 7 | Server assistant (`server-assistant`) | `/whm/server/assistant` | server |
| Server configuration | 8 | Terminal (`terminal`) | `/whm/server/terminal` | server |
| Server configuration | 9 | File sharing links (`file-sharing`) | `/whm/server/file-sharing` | server |
| Server configuration | 10 | Panel data & recovery (`panel-data`) | `/whm/panel/data` | panel |
| Support | 1 | Support (`support`) | `/whm/support` | home |
| Networking setup | 1 | Networking (`networking`) | `/whm/server/networking` | server |
| Networking setup | 2 | Trusted proxies (`trusted-proxies`) | `/whm/server/trusted-proxies` | server |
| Security center | 1 | Security advisor (`security-advisor`) | `/whm/security` | security |
| Security center | 2 | Password and authenticator (`sign-in`) | `/whm/security/sign-in` | security |
| Security center | 3 | SSH (`ssh`) | `/whm/security/ssh` | security |
| Security center | 4 | Panel access (`panel-access`) | `/whm/security/panel-access` | security |
| Security center | 5 | Firewall (`firewall`) | `/whm/security/firewall` | security |
| Security center | 6 | Intrusion detection (`intrusion-detection`) | `/whm/security/intrusion` | security |
| Security center | 7 | Flood protection (`flood-protection`) | `/whm/security/flood` | security |
| Security center | 8 | Web application firewall (`waf`) | `/whm/security/waf` | security |
| Security center | 9 | Account isolation (`account-isolation`) | `/whm/security/isolation` | security |
| Security center | 10 | Antivirus (`antivirus`) | `/whm/security/antivirus` | security |
| Security center | 11 | Site cleaner (`site-cleaner`) | `/whm/security/cleaner` | security |
| Security center | 12 | Audit log (`audit-log`) | `/whm/audit` | home |
| Server contacts | 1 | Notifications (`notifications`) | `/whm/panel/notifications` | panel |
| Resellers | 1 | Resellers (`resellers`) | `/whm/resellers` | accounts |
| Resellers | 2 | Reseller privileges (`reseller-privileges`) | `/whm/resellers/privileges` | accounts |
| Resellers | 3 | IPs & nameservers (`reseller-ips-nameservers`) | `/whm/resellers/ips-nameservers` | accounts |
| Service configuration | 1 | Services (`services`) | `/whm/services` | services |
| Service configuration | 2 | Web server (`web-server`) | `/whm/services/web` | services |
| Service configuration | 3 | Default index files (`default-index`) | `/whm/services/default-index` | services |
| Service configuration | 4 | NGINX reverse proxy (`nginx-proxy`) | `/whm/services/nginx-proxy` | services |
| Service configuration | 5 | Mail server (`mail-server`) | `/whm/email/server` | email |
| Service configuration | 6 | FTP server (`ftp-server`) | `/whm/services/ftp` | services |
| Service configuration | 7 | FTP log analysis (`ftp-log-analysis`) | `/whm/services/ftp-log-analysis` | services |
| Service configuration | 8 | DNS server (`dns-server`) | `/whm/services/dns` | services |
| Service configuration | 9 | Service certificates (`service-certificates`) | `/whm/services/certificates` | services |
| Service configuration | 10 | Configuration health (`config-health`) | `/whm/services/health` | services |
| Locales | 1 | Languages (`languages`) | `/whm/panel/languages` | panel |
| Locales | 2 | My preferences (`my-preferences`) | `/whm/preferences` | panel |
| Backup | 1 | Server backups (`backups`) | `/whm/backups` | backups |
| Backup | 2 | Backup destinations (`backup-destinations`) | `/whm/backups/destinations` | backups |
| Backup | 3 | Restore accounts (`restore-accounts`) | `/whm/backups/restore` | backups |
| Backup | 4 | Restore files (`restore-files`) | `/whm/backups/files` | backups |
| Backup | 5 | Recovery (`recovery`) | `/whm/backups/recovery` | backups |
| Clusters | 1 | DNS cluster (`dns-cluster`) | `/whm/dns/cluster` | domains |
| Server status | 1 | Server dashboard (`dashboard`) | `/whm?view=overview` | home |
| Server status | 2 | Apache status (`web-status`) | `/whm/services/web-status` | services |
| Server status | 3 | Server information (`server-information`) | `/whm/monitoring/server-info` | monitoring |
| Server status | 4 | Jobs (`jobs`) | `/whm/jobs` | home |
| Account information | 1 | Accounts (`accounts`) | `/whm/accounts` | accounts |
| Account information | 2 | Account enhancements (`account-enhancements`) | `/whm/plans/enhancements` | accounts |
| Account information | 3 | Account health & repair (`account-health`) | `/whm/accounts/health` | accounts |
| Account information | 4 | Bandwidth (`bandwidth`) | `/whm/accounts/bandwidth` | accounts |
| Account functions | 1 | Create account (`create-account`) | `/whm/accounts/new` | accounts |
| Account functions | 2 | Templates (`templates`) | `/whm/accounts/templates` | accounts |
| Transfers | 1 | Convert addon domain (`convert-addon`) | `/whm/transfers/convert-addon` | backups |
| Transfers | 2 | Transfer tool (`transfer-tool`) | `/whm/transfers` | backups |
| Transfers | 3 | Move a server (`move-server`) | `/whm/move-server` | backups |
| Transfers | 4 | Server migration (`server-migration`) | `/whm/transfers/server` | backups |
| Transfers | 5 | Standby server (`standby`) | `/whm/transfers/standby` | backups |
| Themes | 1 | Branding & themes (`branding`) | `/whm/panel/branding` | panel |
| Packages | 1 | Plans (`plans`) | `/whm/plans` | accounts |
| Packages | 2 | Feature lists (`feature-lists`) | `/whm/plans/features` | accounts |
| DNS functions | 1 | Domains (`domains`) | `/whm/domains` | domains |
| DNS functions | 2 | DNS zones (`dns-zones`) | `/whm/dns` | domains |
| DNS functions | 3 | Cloudflare & DNS providers (`cloudflare-dns-providers`) | `/whm/dns/providers` | domains |
| Database services | 1 | Databases (`databases`) | `/whm/databases` | databases |
| Database services | 2 | Database users (`database-users`) | `/whm/databases/users` | databases |
| Database services | 3 | phpMyAdmin (`phpmyadmin`) | `/whm/databases/phpmyadmin` | databases |
| Database services | 4 | Database processes (`database-processes`) | `/whm/databases/processes` | databases |
| Database services | 5 | Database use (`database-use`) | `/whm/databases/use` | databases |
| Database services | 6 | Database tuning (`database-tuning`) | `/whm/databases/tuning` | databases |
| Database services | 7 | Database servers (`database-servers`) | `/whm/databases/servers` | databases |
| Database services | 8 | Database upgrade (`database-upgrade`) | `/whm/databases/upgrade` | databases |
| Database services | 9 | Redis (`redis`) | `/whm/databases/redis` | databases |
| Database services | 10 | MongoDB (`mongodb`) | `/whm/databases/mongodb` | databases |
| IP functions | 1 | IP addresses (`ip-addresses`) | `/whm/server/ips` | server |
| Software | 1 | PHP versions and handlers (`php`) | `/whm/software/php` | software |
| Software | 2 | Software center (`software-catalog`) | `/whm/software/catalog` | software |
| Software | 3 | App catalog (`site-software`) | `/whm/software/site-software` | software |
| Software | 4 | Module installers (`module-installers`) | `/whm/software/modules` | software |
| Software | 5 | System updates (`system-updates`) | `/whm/software/updates` | software |
| Software | 6 | App runtimes (`app-runtimes`) | `/whm/software/runtimes` | software |
| Software | 7 | Containers (`containers`) | `/whm/software/containers` | software |
| Software | 8 | Container engine (`container-engine`) | `/whm/software/containers/engine` | software |
| Software | 9 | Application deployments (`application-deployments`) | `/whm/software/deployments` | software |
| Software | 10 | Go & Java projects (`application-projects`) | `/whm/software/application-projects` | software |
| Software | 11 | Composer diagnostics (`composer`) | `/whm/software/composer` | software |
| Email | 1 | Mail queue (`mail-queue`) | `/whm/email/queue` | email |
| Email | 2 | Delivery reports (`delivery-reports`) | `/whm/email/delivery` | email |
| Email | 3 | Mail monitor (`mail-monitor`) | `/whm/email/monitor` | email |
| Email | 4 | Mail routing (`mail-routing`) | `/whm/email/routing` | email |
| Email | 5 | SMTP relay (`smtp-relay`) | `/whm/email/relay` | email |
| Email | 6 | Outbound mail routing (`outbound-spam`) | `/whm/email/outbound` | email |
| Email | 7 | Inbound spam protection (`inbound-spam`) | `/whm/email/spam` | email |
| Email | 8 | Mail quality (`mail-quality`) | `/whm/email/quality` | email |
| Email | 9 | Mailbox maintenance (`mailbox-maintenance`) | `/whm/email/maintenance` | email |
| Email | 10 | Mail BCC copies (`mail-bcc`) | `/whm/email/bcc` | email |
| Email | 11 | Mail campaigns & automation (`mail-marketing`) | `/whm/email/marketing` | email |
| System health | 1 | Server health (`server-health`) | `/whm/monitoring/health` | monitoring |
| System health | 2 | Alerts (`alerts`) | `/whm/monitoring/alerts` | monitoring |
| System health | 3 | Repair center (`repair-center`) | `/whm/monitoring/repair` | monitoring |
| System health | 4 | Processes (`processes`) | `/whm/monitoring/processes` | monitoring |
| System health | 5 | Disk usage (`disk-usage`) | `/whm/monitoring/disk` | monitoring |
| System health | 6 | Resource limits (`resource-limits`) | `/whm/monitoring/limits` | monitoring |
| System health | 7 | Performance history (`performance-history`) | `/whm/monitoring/performance` | monitoring |
| System health | 8 | Traffic monitor (`traffic-monitor`) | `/whm/monitoring/traffic` | monitoring |
| System health | 9 | IO monitor (`io-monitor`) | `/whm/monitoring/io` | monitoring |
| System health | 10 | Logs (`logs`) | `/whm/monitoring/logs` | monitoring |
| System health | 11 | Benchmark (`performance-benchmark`) | `/whm/monitoring/benchmark` | monitoring |
| Panel | 1 | Upgrade (`upgrade`) | `/whm/server/upgrade` | server |
| Panel | 2 | Announcements (`announcements`) | `/whm/accounts/announcements` | accounts |
| SSL/TLS | 1 | SSL/TLS (`ssl-certificates`) | `/whm/ssl` | domains |
| SSL/TLS | 2 | Install a certificate (`install-ssl`) | `/whm/ssl/install` | domains |
| Development | 1 | API & integrations (`api-tokens`) | `/whm/panel/api-tokens` | panel |
| Development | 2 | Developer tools (`developer-tools`) | `/whm/panel/developer` | panel |
| Plugins | 1 | Integrations (`integrations`) | `/whm/panel/integrations` | panel |
| Plugins | 2 | Billing systems (`whmcs`) | `/whm/panel/whmcs` | panel |
| Plugins | 3 | Add-on services (`addon-services`) | `/whm/software/addon-services` | software |

## Reference server-panel sections → xWHM

| Reference section (in order) | xWHM pages |
|---|---|
| Server Configuration (basic setup, root password, tweak settings, cron, server profile, time, terminal, update preferences, link server nodes) | Server configuration: Set up this server, Server tuning, Panel settings, Scheduled tasks, Server nodes, Server role, Server assistant, Terminal, File sharing links, Panel data & recovery. Root password: Security center → SSH. Analytics, quotas setup and marketplace: not provided. |
| Support | Support |
| Networking Setup (hostname, resolvers) | Networking, Trusted proxies |
| Security Center (brute-force protection, host access, root SSH keys, ModSecurity, password strength, security advisor, two-factor, compiler and traceroute access) | Security advisor, Password and authenticator, SSH, Panel access, Firewall, Intrusion detection, Flood protection, Web application firewall, Account isolation, Antivirus, Audit log |
| Server Contacts (contact manager, system mail preferences) | Notifications (with System mail) |
| Resellers | Resellers, Reseller privileges, IPs & nameservers |
| Service Configuration (Apache, mail server, FTP, nameserver selection, service SSL certificates, service manager) | Services, Web server, Default index files, NGINX reverse proxy, Mail server, FTP server, FTP log analysis, DNS server, Service certificates, Configuration health |
| Locales | Languages, My preferences |
| Backup (configuration, restoration, user selection, file and directory restoration) | Server backups, Backup destinations, Restore accounts, Restore files |
| Clusters (configuration cluster, DNS cluster, remote access key) | DNS cluster; configuration cluster: Server nodes → Shared settings; remote access key: not provided |
| System Reboot | Not provided as a page |
| Server Status (Apache status, daily process log, server information, service status, task queue) | Server dashboard (`/whm?view=overview`), Apache status, Server information, Jobs |
| Account Information (list accounts, parked domains, subdomains, suspended, over quota, bandwidth, account enhancements) | Accounts, Account enhancements, Account health & repair, Bandwidth |
| Account Functions (create, modify, suspend, terminate, quota, password, shell, IP, bandwidth limit, demo mode, web template) | Create account, Templates; the other functions are actions on Accounts |
| Multi Account Functions | Bulk actions on Accounts |
| Transfers (convert addon domain, transfer or restore, transfer tool) | Convert addon domain, Transfer tool, Server migration |
| Themes | Branding & themes |
| Packages (add, edit, delete, feature manager) | Plans, Feature lists |
| DNS Functions (zones, zone templates, email DNS records, park a domain, domain forwarding) | Domains, DNS zones, Cloudflare & DNS providers |
| Database Services (databases, users, access hosts, profiles, repair, processes, upgrade, phpMyAdmin) | Databases, Database users, phpMyAdmin, Database processes, Database tuning, Database servers, Database upgrade, Redis, MongoDB |
| IP Functions | IP addresses |
| Software (Perl modules, distro packages, module installers, PHP manager and INI editor, NGINX manager, system update, web server build) | PHP versions and handlers, Software center, App catalog, Module installers, System updates, App runtimes, Containers, Container engine, Application deployments, Go & Java projects, Composer diagnostics; NGINX: Service configuration → NGINX reverse proxy |
| Email (deliverability, country and domain filters, greylisting, delivery reports, queue, troubleshooter, mailbox conversion and repair, spam daemon, statistics, relayers) | Mail queue, Delivery reports, Mail monitor, Mail routing, SMTP relay, Outbound mail routing, Inbound spam protection, Mail quality, Mailbox maintenance, Mail BCC copies, Mail campaigns & automation |
| System Health (process killer, process manager, disk usage, running processes) | Server health, Alerts, Repair center, Processes, Disk usage, Resource limits, Performance history, Traffic monitor, IO monitor, Logs, Benchmark |
| Panel (product section: change log, customization, site software, plugins, news, upgrade) | Upgrade, Announcements; customization: Themes → Branding & themes; site software: Software → App catalog; plugins: Plugins |
| SSL/TLS (CSR, install, AutoSSL, SSL hosts, storage, configuration) | SSL/TLS, Install a certificate |
| Market | Not provided |
| Restart Services | Services (restart actions) |
| Development (API documentation, API tokens, hooks, plugin generator) | API & integrations, Developer tools |
| Plugins | Integrations, Billing systems, Add-on services |

## Placement of every xMail page (webmail, `:2096`)

| Group | Pos | Page | Route | Manifest section |
|---|---|---|---|---|
| Mail | 1 | Inbox (`inbox`) | `/mail/inbox` | mail |
| Mail | 2 | Compose (`compose`) | `/mail/compose` | mail |
| Mail | 3 | Folders (`folders`) | `/mail/folders` | mail |
| Mail | 4 | Mailbox utilities (`mail-later`) | `/mail/later` | mail |
| Calendars and contacts | 1 | Calendar (`calendar`) | `/mail/calendar` | calendar-contacts |
| Calendars and contacts | 2 | Contacts (`contacts`) | `/mail/contacts` | calendar-contacts |
| Calendars and contacts | 3 | Calendars & address books (`calendar-contact-settings`) | `/mail/settings/calendars` | calendar-contacts |
| Mailbox tools | 1 | Forwarders (`forwarders`) | `/mail/settings/forwarders` | rules-spam |
| Mailbox tools | 2 | Autoresponder (`autoresponder`) | `/mail/settings/autoresponder` | rules-spam |
| Mailbox tools | 3 | Email filters (`filters`) | `/mail/settings/filters` | rules-spam |
| Mailbox tools | 4 | Spam filters (`spam`) | `/mail/settings/spam` | rules-spam |
| Mailbox tools | 5 | Track delivery (`track-delivery`) | `/mail/tools/track-delivery` | mailbox |
| Mailbox tools | 6 | Mailing lists (`mailing-lists`) | `/mail/tools/mailing-lists` | mailbox |
| Mailbox tools | 7 | Connect devices (`connect-devices`) | `/mail/tools/connect-devices` | mailbox |
| Mailbox tools | 8 | Disk usage (`disk-usage`) | `/mail/tools/disk-usage` | mailbox |
| Mailbox tools | 9 | Overview (`overview`) | `/mail/overview` | mailbox |
| Preferences | 1 | Password & security (`security`) | `/mail/settings/security` | account |
| Preferences | 2 | Identities & signatures (`identities`) | `/mail/settings/identities` | account |
| Preferences | 3 | Preferences (`preferences`) | `/mail/settings/preferences` | account |

## Reference webmail tools → xMail

| Reference tool | xMail page |
|---|---|
| Webmail application (open mailbox) | Inbox, Compose, Folders, Mailbox utilities |
| Calendars and Contacts | Calendar, Contacts, Calendars & address books |
| Forwarders | Forwarders |
| Autoresponders | Autoresponder |
| Email Filters | Email filters |
| Spam Filters, BoxTrapper | Spam filters |
| Track Delivery | Track delivery |
| Mailing lists | Mailing lists |
| Configure Mail Client | Connect devices |
| Email Disk Usage | Disk usage |
| Password & Security | Password & security |
| Contact Information, Change Language | Preferences |
| Signatures and identities | Identities & signatures |

## Limits

- Tool pages keep their own internal layout; the theme does not rearrange forms and tables inside a page.
- After sign-in, xMail opens the inbox (`getDefaultHomeRoute` in `surfaces/manifests.ts` returns `/mail/inbox`, and
  the theme does not change core routing); the webmail tools home is one click away on the rail.
