// Signature theme stylesheet: built cleanly on tokens.ts with strict specificity,
// logical directional CSS only, and full coverage of all xPanel, xWHM, xMail,
// login, status, File Manager Explorer, IDE editor, overlays, and density modes.

import {
  SIGNATURE_DARK_TOKEN_DECLS,
  SIGNATURE_LIGHT_TOKEN_DECLS,
  SIGNATURE_NAV_DARK_TOKEN_DECLS,
  SIGNATURE_NAV_TOKEN_DECLS,
} from './tokens.ts'

const S = 'html[data-ui-skin="signature"][data-ui-theme="v2"]'

const SECTIONS: readonly string[] = [
  // 1. Design tokens (Light, Dark, Unified Obsidian-Emerald Sidebar, Arabic RTL typography)
  `${S}{${SIGNATURE_LIGHT_TOKEN_DECLS};${SIGNATURE_NAV_TOKEN_DECLS}}`,
  `${S}[data-theme="dark"]{${SIGNATURE_DARK_TOKEN_DECLS};${SIGNATURE_NAV_TOKEN_DECLS};${SIGNATURE_NAV_DARK_TOKEN_DECLS}}`,
  `${S}[data-surface="xpanel"]:not([data-theme="dark"]) .v2-side,${S}[data-surface="xmail"]:not([data-theme="dark"]) .v2-side,${S}:not([data-theme="dark"]) .v2-shell[data-surface="xpanel"]>.v2-side,${S}:not([data-theme="dark"]) .v2-shell[data-surface="xmail"]>.v2-side,${S}:not([data-theme="dark"]) .ds-shell[data-surface="xpanel"]>.ds-sidebar,${S}:not([data-theme="dark"]) .ds-shell[data-surface="xmail"]>.ds-sidebar{${SIGNATURE_NAV_TOKEN_DECLS}}`,
  `${S}:lang(ar){--font-sans:'IBM Plex Sans Arabic','IBM Plex Sans',system-ui,sans-serif;--lh-body:1.65;--lh-head:1.35}`,

  // 2. Canvas atmospheric backdrop (quiet jade-and-amber aurora mirrored cleanly in RTL)
  `${S} body{background-color:var(--bg);background-image:radial-gradient(1100px 520px at 100% -10%,var(--sig-aurora-a),transparent 60%),radial-gradient(900px 480px at -10% 0%,var(--sig-aurora-b),transparent 55%);background-attachment:fixed}`,
  `${S}[dir="rtl"] body{background-color:var(--bg);background-image:radial-gradient(1100px 520px at 0% -10%,var(--sig-aurora-a),transparent 60%),radial-gradient(900px 480px at 110% 0%,var(--sig-aurora-b),transparent 55%);background-attachment:fixed}`,
  `${S} .v2-main,${S} .v2-shell{background:transparent}`,

  // 3. Unified Obsidian-Emerald Sidebar & Navigation
  `${S} .v2-side{border-inline-end:1px solid var(--nav-line);background-color:var(--nav);background-image:linear-gradient(180deg,var(--sig-nav-sheen),transparent 240px)}`,
  `${S} .v2-brand__mark{background-color:var(--sig-brand-end);background-image:linear-gradient(145deg,var(--sig-brand-start),var(--sig-brand-end));color:var(--sig-brand-ink);box-shadow:var(--sig-brand-shadow)}`,
  `${S} .v2-brand__name{letter-spacing:.01em}`,
  `${S}[dir="rtl"] .v2-brand__name{letter-spacing:0}`,
  `${S} .v2-nav summary:hover,${S} .v2-nav a:hover,${S} .v2-side__foot a:hover{background:var(--nav-2);color:var(--nav-strong)}`,
  `${S} .v2-nav a[aria-current="page"],${S}[data-surface="xpanel"]:not([data-theme="dark"]) .v2-nav a[aria-current="page"],${S}[data-surface="xmail"]:not([data-theme="dark"]) .v2-nav a[aria-current="page"],${S}:not([data-theme="dark"]) .v2-shell[data-surface="xpanel"] .v2-nav a[aria-current="page"],${S}:not([data-theme="dark"]) .v2-shell[data-surface="xmail"] .v2-nav a[aria-current="page"]{background-color:var(--nav-2);background-image:linear-gradient(90deg,var(--sig-nav-active-a),var(--sig-nav-active-b));color:var(--nav-strong);font-weight:600;border-inline-start:3px solid var(--nav-accent);padding-inline-start:8px;box-shadow:inset 0 0 0 1px var(--sig-nav-active-ring)}`,
  `${S}[dir="rtl"] .v2-nav a[aria-current="page"],${S}[dir="rtl"]:not([data-theme="dark"]) .v2-shell[data-surface="xpanel"] .v2-nav a[aria-current="page"],${S}[dir="rtl"]:not([data-theme="dark"]) .v2-shell[data-surface="xmail"] .v2-nav a[aria-current="page"]{background-image:linear-gradient(270deg,var(--sig-nav-active-a),var(--sig-nav-active-b))}`,
  `${S} .v2-ctx{background:var(--sig-nav-ctx);border:1px solid var(--nav-line);border-radius:var(--radius-card)}`,
  `${S} .v2-ctx__avatar{background-color:var(--sig-brand-end);background-image:linear-gradient(145deg,var(--sig-brand-start),var(--sig-brand-end));color:var(--sig-brand-ink)}`,
  `${S} .v2-ctx__badge{background:var(--nav-2);border-color:var(--nav-line);color:var(--nav-text)}`,

  // 4. Frosted Glass Sticky Topbar & Controls
  `${S} .v2-top{background:color-mix(in srgb,var(--surface) 80%,transparent);backdrop-filter:saturate(1.4) blur(16px);border-block-end:1px solid color-mix(in srgb,var(--line) 82%,transparent)}`,
  `${S} .v2-search{background:var(--surface);border-color:var(--line);box-shadow:var(--sig-search-shadow)}`,
  `${S} .v2-search:hover:not(:disabled){border-color:var(--accent-line);background:var(--surface)}`,
  `${S} .v2-live[data-ws-indicator="connected"] .v2-live__dot{box-shadow:0 0 0 3px color-mix(in srgb,currentColor 20%,transparent)}`,
  `${S} .v2-server{background:var(--surface);border-color:var(--line)}`,
  `${S} .v2-account__panel{border-color:var(--line);box-shadow:var(--sig-lift)}`,
  `${S} .v2-account__avatar{background:var(--accent-soft);color:var(--accent);border:1px solid var(--accent-line)}`,

  // 5. Page Header, Breadcrumbs & Tabs
  `${S} .v2-page-head{border-block-end-color:color-mix(in srgb,var(--line) 88%,transparent)}`,
  `${S} .v2-page-head__title,${S} .v2-page-head h1{letter-spacing:-.015em;font-weight:700}`,
  `${S}[dir="rtl"] .v2-page-head__title,${S}[dir="rtl"] .v2-page-head h1{letter-spacing:0}`,
  `${S} .v2-subtabs>a[aria-current="page"]{background:var(--accent-soft);color:var(--accent);box-shadow:inset 0 0 0 1px var(--accent-line)}`,
  `${S} .v2-tabs>[role="tab"][aria-selected="true"]{color:var(--accent);border-block-end-color:var(--accent)}`,

  // 6. Cards, Live Dashboard KPIs, Sparklines & Meters
  `${S} .v2-card,${S} .v2-kpi{border-color:var(--line);box-shadow:var(--shadow)}`,
  `${S} .v2-card--flush>.v2-card__head{border-block-end:1px solid var(--line);background:color-mix(in srgb,var(--subtle) 65%,var(--surface))}`,
  `${S} .v2-kpi{position:relative;overflow:hidden}`,
  `${S} .v2-kpi::before{content:"";position:absolute;inset-block-start:0;inset-inline:0;block-size:3px;background:linear-gradient(90deg,var(--accent),var(--sig-brand-start));opacity:.9}`,
  `${S}[dir="rtl"] .v2-kpi::before{background:linear-gradient(270deg,var(--accent),var(--sig-brand-start))}`,
  `${S} .v2-kpi:hover{border-color:var(--accent-line);box-shadow:var(--sig-lift);transform:translateY(-1px)}`,
  `${S} .v2-kpi__value>:first-child{font-variant-numeric:tabular-nums}`,
  `${S} .v2-kpi__spark{color:var(--accent)}`,
  `${S} .v2-tile{border-radius:10px}`,
  `${S} .v2-pill{border-radius:var(--radius-pill)}`,

  // 7. Data Tables, Sticky Headers, Toolbars, Bulk Bars & Interactive Density Modes
  `${S} .v2-table-scroll{border-block-start-color:var(--line)}`,
  `${S} .v2-table thead th{position:sticky;inset-block-start:0;z-index:2;background:var(--subtle);color:var(--muted);font-weight:600;letter-spacing:.02em;box-shadow:inset 0 -1px 0 var(--line)}`,
  `${S}[dir="rtl"] .v2-table thead th{letter-spacing:0}`,
  `${S} .v2-table tbody tr:is(:hover,:focus-within)>:is(td,th[scope="row"]){background:color-mix(in srgb,var(--accent-soft) 65%,transparent)}`,
  `${S} .v2-table tbody tr:has(input[type="checkbox"]:checked)>:is(td,th[scope="row"]){background:var(--accent-soft)}`,
  `${S} .v2-filter{border-block-end:1px solid var(--line);background:color-mix(in srgb,var(--subtle) 55%,var(--surface))}`,
  `${S} .v2-bulk{background:var(--accent-soft);border-block:1px solid var(--accent-line)}`,
  `${S} .v2-pagination-bar{border-block-start:1px solid var(--line);background:var(--subtle)}`,
  `${S}[data-density="compact"] .v2-page{gap:14px}`,
  `${S}[data-density="compact"] .v2-kpi{padding:14px;gap:6px}`,
  `${S}[data-density="compact"] .v2-table thead th{padding-block:7px;padding-inline:12px}`,
  `${S}[data-density="compact"] .v2-table tbody :is(td,th){padding-block:8px;padding-inline:12px}`,
  `${S}[data-density="compact"] .v2-card--flush>:is(.v2-card__head,.v2-card__foot){padding-block:10px}`,
  `${S}[data-density="compact"] .v2-filter{padding-block:8px}`,

  // 8. Buttons, Forms, Validation, Stepped Wizards & Floating Save Bar
  `${S} .v2-btn:hover:not(:disabled,[aria-disabled="true"]){border-color:var(--line-strong)}`,
  `${S} .v2-btn:active:not(:disabled,[aria-disabled="true"]){transform:translateY(1px)}`,
  `${S} .v2-btn--primary:not(:disabled,[aria-disabled="true"]){background-color:var(--accent-fill);background-image:linear-gradient(180deg,color-mix(in srgb,var(--accent-fill) 88%,var(--on-accent)),var(--accent-fill));box-shadow:var(--sig-primary-shadow);color:var(--on-accent)}`,
  `${S} .v2-btn--primary:hover:not(:disabled,[aria-disabled="true"]){background-color:var(--accent-fill-hover);background-image:linear-gradient(180deg,color-mix(in srgb,var(--accent-fill-hover) 88%,var(--on-accent)),var(--accent-fill-hover));color:var(--on-accent)}`,
  `${S} :is(input,select,textarea):focus-visible,${S} .v2-btn:focus-visible,${S} a:focus-visible,${S} summary:focus-visible{outline:2px solid var(--focus);outline-offset:2px}`,
  `${S} .v2-field :is(input,select,textarea):focus,${S} .v2-login__field :is(input,select,textarea):focus{border-color:var(--accent);box-shadow:0 0 0 3px var(--sig-glow)}`,
  `${S} .v2-field :is(input,select,textarea)[aria-invalid="true"]{border-color:var(--bad);background:color-mix(in srgb,var(--bad-soft) 45%,var(--surface))}`,
  `${S} .v2-wizard-nav{border-color:var(--line);box-shadow:var(--shadow)}`,
  `${S} .v2-step:is([data-step-status="current"],[data-step-status="running"]) .v2-step__dot{box-shadow:0 0 0 4px var(--sig-glow)}`,
  `${S} .v2-save-bar{background:var(--nav);border-color:var(--nav-line);box-shadow:var(--sig-lift)}`,

  // 9. Overlays, Dialogs, Drawers, Command Palette, Toasts & Operations Dock
  `${S} :is(.v2-dialog__panel,.v2-drawer,.v2-cmdk__panel,.v2-sheet__panel,.v2-file-menu){box-shadow:var(--sig-lift);border-color:var(--line)}`,
  `${S} .v2-cmdk__head{border-block-end:1px solid var(--line)}`,
  `${S} .v2-cmdk__foot{border-block-start:1px solid var(--line)}`,
  `${S} .v2-cmdk__item[aria-selected="true"],${S} .v2-cmdk__row[aria-selected="true"]{background:var(--accent-soft)}`,
  `${S} .v2-cmdk__tile{background:var(--accent-soft);color:var(--accent);border:1px solid var(--accent-line)}`,
  `${S} .v2-dialog__head,${S} .v2-drawer__head{border-block-end:1px solid var(--line)}`,
  `${S} .v2-dialog__foot,${S} .v2-drawer__foot{border-block-start:1px solid var(--line)}`,
  `${S} #xp-toast-region>[data-toast-level]{border-color:var(--line-strong);box-shadow:var(--sig-lift)}`,
  `${S} .v2-ops-item{border-color:var(--line-strong);box-shadow:var(--sig-lift)}`,

  // 10. File Manager Explorer & IDE Code Editor Harmonization
  `${S} .v2-file-explorer{border-color:var(--line);box-shadow:var(--shadow)}`,
  `${S} .v2-file-ribbon{background:color-mix(in srgb,var(--subtle) 78%,var(--surface))}`,
  `${S} .v2-file-location{border-color:var(--line);background:var(--surface)}`,
  `${S} .v2-file-location:focus-within{border-color:var(--accent);box-shadow:0 0 0 3px var(--sig-glow)}`,
  `${S} .v2-file-tree-disclosure{background:color-mix(in srgb,var(--subtle) 72%,var(--surface))}`,
  `${S} .v2-file-card{border-color:var(--line)}`,
  `${S} .v2-file-card:hover{border-color:var(--accent-line);box-shadow:var(--shadow);transform:translateY(-1px)}`,
  `${S} .v2-file-editor__surface{border-color:var(--line);box-shadow:var(--shadow)}`,
  `${S} .v2-file-editor__code-wrap{background:var(--code);color:var(--code-text)}`,

  // 11. xMail 3-Pane Workspace Harmonization
  `${S} .v2-shell[data-surface="xmail"] .v2-mail-folder[aria-current="page"],${S} .v2-shell[data-surface="xmail"] a.v2-mail-folder[aria-current="page"]:hover{background-color:var(--nav-2);background-image:linear-gradient(90deg,var(--sig-nav-active-a),var(--sig-nav-active-b));color:var(--nav-strong);box-shadow:inset 0 0 0 1px var(--sig-nav-active-ring)}`,
  `${S}[dir="rtl"] .v2-shell[data-surface="xmail"] .v2-mail-folder[aria-current="page"],${S}[dir="rtl"] .v2-shell[data-surface="xmail"] a.v2-mail-folder[aria-current="page"]:hover{background-image:linear-gradient(270deg,var(--sig-nav-active-a),var(--sig-nav-active-b))}`,
  `${S} .v2-shell[data-surface="xmail"] .v2-mail-storage__track::-webkit-progress-value,${S} .v2-shell[data-surface="xmail"] .v2-mail-storage__track::-moz-progress-bar{background:var(--nav-accent)}`,
  `${S} .v2-mail-list,${S} .v2-mail-reader{border-color:var(--line);box-shadow:var(--shadow)}`,
  `${S} .v2-mail-row[aria-current="true"]{background:var(--accent-soft)}`,

  // 12. States: Directional Loading Shimmer, Empty, Error & Role-Guided 403 Status
  `${S} .v2-skeleton{background:linear-gradient(90deg,var(--sunken) 0%,color-mix(in srgb,var(--sunken) 52%,var(--surface)) 50%,var(--sunken) 100%);background-size:200% 100%;animation:sig-shimmer 1.4s linear infinite}`,
  `${S}[dir="rtl"] .v2-skeleton{animation-direction:reverse}`,
  `${S} .v2-state--empty{border-color:var(--line-strong);background:color-mix(in srgb,var(--subtle) 75%,var(--surface))}`,
  `${S} .v2-state__icon{border-radius:var(--radius-card);border-color:var(--accent-line);background:var(--accent-soft);color:var(--accent)}`,
  `${S} .v2-state--error{border-color:var(--bad-line);background:var(--bad-soft)}`,
  `${S} .v2-status-standalone{background:transparent}`,
  `${S} .v2-status-header{background:color-mix(in srgb,var(--surface) 82%,transparent);backdrop-filter:saturate(1.4) blur(14px);border-block-end:1px solid var(--line)}`,
  `${S} .v2-status-card{border-color:var(--line);box-shadow:var(--sig-lift)}`,
  `@keyframes sig-shimmer{from{background-position:200% 0}to{background-position:-200% 0}}`,

  // 13. Editorial Split Login Screens (:2083, :2087, :2096)
  `${S} .v2-login{background:transparent}`,
  `${S} .v2-login__about,${S} .v2-login[data-login-audience="xpanel"] .v2-login__about,${S} .v2-login[data-login-audience="xwhm"] .v2-login__about,${S} .v2-login[data-login-audience="xmail"] .v2-login__about{background-color:var(--nav);background-image:radial-gradient(circle at 14% 0%,var(--sig-login-a),transparent 54%),radial-gradient(circle at 90% 100%,var(--sig-login-b),transparent 50%);border-inline-end:1px solid var(--nav-line)}`,
  `${S} .v2-login__top{background:color-mix(in srgb,var(--surface) 80%,transparent);backdrop-filter:saturate(1.4) blur(16px);border-block-end:1px solid color-mix(in srgb,var(--line) 82%,transparent)}`,
  `${S} .v2-login__card{border-color:var(--line);box-shadow:var(--sig-lift)}`,
  `${S} .v2-login__mark{background-color:var(--sig-brand-end);background-image:linear-gradient(145deg,var(--sig-brand-start),var(--sig-brand-end));color:var(--sig-brand-ink);box-shadow:var(--sig-brand-shadow)}`,
  `${S} .v2-login__guards{background:var(--sig-nav-ctx);border-color:var(--nav-line)}`,

  // 14. Restrained Product-Grade Motion (GPU transform+opacity only, zero CLS, strict reduced-motion suppression)
  `@media (prefers-reduced-motion:no-preference){${S} .v2-nav summary,${S} .v2-nav a,${S} .v2-side__foot a{transition:background-color var(--dur-menu) var(--ease-out),color var(--dur-menu) var(--ease-out),border-color var(--dur-menu) var(--ease-out)}${S} .v2-kpi{transition:border-color var(--dur-menu) var(--ease-out),box-shadow var(--dur-menu) var(--ease-out),transform var(--dur-menu) var(--ease-out)}${S} .v2-table tbody tr{transition:background-color var(--dur-press) var(--ease-out)}${S} .v2-btn:not(:disabled,[aria-disabled="true"]){transition:background-color var(--dur-press) var(--ease-out),border-color var(--dur-press) var(--ease-out),box-shadow var(--dur-press) var(--ease-out),transform var(--dur-press) var(--ease-out)}${S} .v2-file-card{transition:border-color var(--dur-press) var(--ease-out),background-color var(--dur-press) var(--ease-out),box-shadow var(--dur-press) var(--ease-out),transform var(--dur-press) var(--ease-out)}}`,
  `@media (prefers-reduced-motion:reduce){${S} *,${S} *::before,${S} *::after,${S} body .v2-shell .v2-work *,${S} body .v2-shell .v2-work *::before,${S} body .v2-shell .v2-work *::after,${S} .v2-skeleton{animation:none;transition:none}}`,
]

export const SIGNATURE_CSS = SECTIONS.join('\n')
