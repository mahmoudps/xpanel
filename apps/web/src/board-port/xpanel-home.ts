import { renderUserMenu, type UserMenuModel } from '../chrome.ts'
import { LOCALES, SOURCE_LOCALE, alternateLocales, localeDirection, localeInfo, translator, type Locale } from '../i18n.ts'
import { ARABIC_TYPE_CSS } from '../arabic-type.ts'
import { isolateLtrRuns, metaPieces } from '../bidi-runs.ts'
import { formatDisplayName } from '../display-name.ts'
import { escapeHtml, formatAsciiBytes, formatAsciiRate, formatUtcClock } from '../tokens.ts'
import { renderLiveUpdatesIndicator, renderPageSearchButton } from '../shell.ts'
import { HOME_TOOL_MATCHING_FUNCTIONS } from '../home-tools-client.ts'
import { pageScript, pageScriptTag } from '../page-scripts.ts'


type IconName = keyof typeof ICONS

const ICONS = {
  home: 'M3 11l9-7 9 7M5 9.5V20h14V9.5M10 20v-6h4v6',
  gauge: 'M3.5 17a8.5 8.5 0 1 1 17 0M12 17l3.5-5',
  folder: 'M3 7a2 2 0 0 1 2-2h4l2 2.5h8a2 2 0 0 1 2 2V18a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2z',
  archive: 'M3 4h18v5H3zM5 9v11h14V9M10 13h4',
  globe: 'M3 12a9 9 0 1 0 18 0a9 9 0 1 0-18 0M3 12h18M12 3c2.5 2.6 3.8 5.6 3.8 9s-1.3 6.4-3.8 9c-2.5-2.6-3.8-5.6-3.8-9S9.5 5.6 12 3z',
  sliders: 'M4 7h9M17 7h3M4 17h3M11 17h9M13 7a2 2 0 1 0 4 0a2 2 0 1 0-4 0M7 17a2 2 0 1 0 4 0a2 2 0 1 0-4 0',
  zone: 'M9 6h11M9 12h11M9 18h11M4.5 6h.01M4.5 12h.01M4.5 18h.01',
  database: 'M4 6a8 3 0 1 0 16 0a8 3 0 1 0-16 0M4 6v12c0 1.7 3.6 3 8 3s8-1.3 8-3V6M4 12c0 1.7 3.6 3 8 3s8-1.3 8-3',
  mail: 'M5 5h14a2 2 0 0 1 2 2v10a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V7a2 2 0 0 1 2-2zM3 7l9 6 9-6',
  inbox: 'M3 13l3-8h12l3 8v6H3zM3 13h5l1.5 2.5h5L16 13h5',
  code: 'M8 7l-5 5 5 5M16 7l5 5-5 5M13.5 5l-3 14',
  filecode: 'M14 3H7a2 2 0 0 0-2 2v14a2 2 0 0 0 2 2h10a2 2 0 0 0 2-2V8zM14 3v5h5M10 12.5l-2 2 2 2M14 12.5l2 2-2 2',
  clock: 'M3 12a9 9 0 1 0 18 0a9 9 0 1 0-18 0M12 7v5l3 2',
  chart: 'M4 20h16M7 17v-6M12 17V7M17 17v-3',
  lock: 'M7 11h10a2 2 0 0 1 2 2v6a2 2 0 0 1-2 2H7a2 2 0 0 1-2-2v-6a2 2 0 0 1 2-2zM8 11V8a4 4 0 0 1 8 0v3',
  shield: 'M12 3l7 3v5c0 4.4-3 8.3-7 10c-4-1.7-7-5.6-7-10V6z',
  shieldcheck: 'M12 3l7 3v5c0 4.4-3 8.3-7 10c-4-1.7-7-5.6-7-10V6zM9 12l2 2 4-4',
  users: 'M5.5 8a3.5 3.5 0 1 0 7 0a3.5 3.5 0 1 0-7 0M3 20c0-3.3 2.7-6 6-6s6 2.7 6 6M16 4.5a3.5 3.5 0 0 1 0 7M21 20c0-2.8-1.6-5-4-5.7',
  pie: 'M3 12a9 9 0 1 0 18 0a9 9 0 1 0-18 0M12 3v9l6.4 6.4',
  trash: 'M4 7h16M9 7V4h6v3M6 7l1 13h10l1-13M10 11v5M14 11v5',
  key: 'M4 15a4 4 0 1 0 8 0a4 4 0 1 0-8 0M11 12l9-9M16 7l3 3',
  redirect: 'M4 12h12M12 7l5 5-5 5M20 5v14',
  forward: 'M15 5l6 6-6 6M21 11H10a6 6 0 0 0-6 6v2',
  filter: 'M3 5h18l-7 8v6l-4 1v-7z',
  alert: 'M12 3l9.5 17h-19zM12 10v4M12 17h.01',
  updown: 'M7 20V4M3 8l4-4 4 4M17 4v16M13 16l4 4 4-4',
  download: 'M12 4v11M7 10l5 5 5-5M5 20h14',
  phone: 'M9 3h6a2 2 0 0 1 2 2v14a2 2 0 0 1-2 2H9a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2zM11 17h2',
  tune: 'M4 6h16M4 12h16M4 18h16M8 4v4M15 10v4M10 16v4',
  terminal: 'M5 4h14a2 2 0 0 1 2 2v12a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V6a2 2 0 0 1 2-2zM7 9l3 3-3 3M13 15h4',
  cpu: 'M8 7h8a1 1 0 0 1 1 1v8a1 1 0 0 1-1 1H8a1 1 0 0 1-1-1V8a1 1 0 0 1 1-1zM10 3v4M14 3v4M10 17v4M14 17v4M3 10h4M3 14h4M17 10h4M17 14h4',
  lines: 'M4 6h16M4 10h16M4 14h10M4 18h7',
  language: 'M4 5h9M8.5 3v2M6 5c.8 3.4 3 6 6 7.5M11 5c-.8 3.4-3 6-6 7.5M13 21l4-9 4 9M14.5 18h5',
  'password': 'M5 7h14a2 2 0 0 1 2 2v6a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V9a2 2 0 0 1 2-2zM7.5 12h.01M12 12h.01M16.5 12h.01',
  at: 'M8 12a4 4 0 1 0 8 0a4 4 0 1 0-8 0M16 12v1.5a2.5 2.5 0 0 0 5 0V12a9 9 0 1 0-3.5 7.1',
} as const

export const MONO = "'IBM Plex Mono', monospace"

const PCT_CSS = Array.from({ length: 101 }, (_, n) => `:where(.xp-bp-pct-${n}){width:${n}%}`).join('')

const PORT_CSS = `.xp-board-port{line-height:normal;font-size:16px;font-kerning:auto;font-feature-settings:normal;font-synthesis:weight style small-caps;-webkit-font-smoothing:antialiased}
.xp-board-port a{color:light-dark(#1D5BD6,var(--xp-accent,#1D5BD6))}.xp-board-port a:hover{color:light-dark(#1546A8,var(--xp-accent-hover,#1546A8))}
.xp-board-port :focus-visible{outline:2px solid light-dark(#1D5BD6,var(--xp-border-focus,#1D5BD6));outline-offset:2px}
.xp-board-port :is([data-tool] > a,nav a,[data-action="logout"]){transition:background-color 140ms ease-out,border-color 140ms ease-out,color 140ms ease-out}
.xp-board-port [data-tool] > a:hover{background-color:light-dark(#F3F7FE,var(--xp-bg-elevated,#F3F7FE))}
@media(prefers-reduced-motion:reduce){.xp-board-port :is([data-tool] > a,nav a,[data-action="logout"]){transition:none}}
.xp-board-port p{max-inline-size:none}
:where(.xp-bp-mono){font-family:'IBM Plex Mono',monospace}
:where(.xp-bp-num){font-variant-numeric:tabular-nums}
:where(.xp-bp-wrap){overflow-wrap:anywhere}
:where(.xp-bp-pill){display:inline-flex;align-items:center;border-radius:999px;font-size:12px;font-weight:600}
:where(.xp-bp-fs-11){font-size:11px}:where(.xp-bp-fs-12){font-size:12px}:where(.xp-bp-fs-13){font-size:13px}:where(.xp-bp-fs-14){font-size:14px}:where(.xp-bp-fs-15){font-size:15px}:where(.xp-bp-fs-16){font-size:16px}:where(.xp-bp-fs-17){font-size:17px}:where(.xp-bp-fs-18){font-size:18px}:where(.xp-bp-fs-22){font-size:22px}
${PCT_CSS}
:where(.xp-xh-flex-none){flex:none}:where(.xp-xh-flex-1){flex:1 1 auto}
:where(.xp-xh-fw-500){font-weight:500}:where(.xp-xh-fw-600){font-weight:600}
:where(.xp-xh-lh-16){line-height:1.6}:where(.xp-xh-lh-17){line-height:1.7}
:where(.xp-xh-ta-right){text-align:right}
:where(.xp-xh-rel){position:relative}
:where(.xp-xh-color-muted){color:light-dark(#5D6B7E,var(--xp-text-muted,#5D6B7E))}
:where(.xp-xh-color-disabled){color:light-dark(#98A2B3,var(--xp-text-muted,#98A2B3))}
:where(.xp-xh-color-sec){color:light-dark(#475467,var(--xp-text-secondary,#475467))}
:where(.xp-xh-color-sec-dark){color:light-dark(#344054,var(--xp-text-secondary,#344054))}
:where(.xp-xh-color-pri){color:light-dark(#101828,var(--xp-text-primary,#101828))}
:where(.xp-xh-color-accent){color:light-dark(#1D5BD6,var(--xp-accent,#1D5BD6))}
:where(.xp-xh-color-warn){color:light-dark(#B54708,var(--xp-status-warn-fg,#B54708))}
:where(.xp-xh-pill){gap:6px;padding:4px 10px}
:where(.xp-xh-pill-dot){width:6px;height:6px;border-radius:50%}
:where(.xp-xh-pill--ok){background:light-dark(#E7F5EE,var(--xp-status-ok-bg,#E7F5EE));color:light-dark(#0E7A4E,var(--xp-status-ok-fg,#0E7A4E))}
:where(.xp-xh-pill-dot--ok){background:light-dark(#0E7A4E,var(--xp-status-ok-fg,#0E7A4E))}
:where(.xp-xh-pill--bad){background:light-dark(#FDECEA,var(--xp-status-critical-bg,#FDECEA));color:light-dark(#B42318,var(--xp-status-critical-fg,#B42318))}
:where(.xp-xh-pill-dot--bad){background:light-dark(#B42318,var(--xp-status-critical-fg,#B42318))}
:where(.xp-xh-pill--warn){background:light-dark(#FFF6EE,var(--xp-status-warn-bg,#FFF6EE));color:light-dark(#B54708,var(--xp-status-warn-fg,#B54708))}
:where(.xp-xh-pill-dot--warn){background:light-dark(#B54708,var(--xp-status-warn-fg,#B54708))}
:where(.xp-xh-pill--accent){background:light-dark(#E8EFFD,var(--xp-accent-soft,#E8EFFD));color:light-dark(#1D5BD6,var(--xp-accent,#1D5BD6))}
:where(.xp-xh-pill-dot--accent){background:light-dark(#1D5BD6,var(--xp-accent,#1D5BD6))}
:where(.xp-xh-pill--neutral){background:light-dark(#EEF0F3,var(--xp-bg-elevated,#EEF0F3));color:light-dark(#344054,var(--xp-text-secondary,#344054))}
:where(.xp-xh-pill-dot--neutral){background:light-dark(#344054,var(--xp-text-secondary,#344054))}
:where(.xp-xh-nav-link){display:flex;align-items:center;gap:10px;min-height:44px;padding:0 12px;border-radius:8px;text-decoration:none;color:light-dark(#344054,var(--xp-text-secondary,#344054));background:light-dark(transparent,var(--xp-bg-surface,transparent));font-weight:500}
:where(.xp-xh-nav-link--current){color:light-dark(#1D5BD6,var(--xp-accent,#1D5BD6));background:light-dark(#E8EFFD,var(--xp-accent-soft,#E8EFFD));font-weight:600}
:where(.xp-xh-nav-link--current-rtl){box-shadow:inset -3px 0 0 light-dark(#1D5BD6,var(--xp-border-focus,#1D5BD6))}
:where(.xp-xh-nav-link--rtl){box-shadow:none}
:where(.xp-xh-nav-link--disabled){color:light-dark(#98A2B3,var(--xp-text-muted,#98A2B3));cursor:not-allowed}
:where(.xp-xh-nav-group){display:flex;flex-direction:column;gap:4px}
:where(.xp-xh-nav-group--phone){gap:2px}
:where(.xp-xh-nav-label){padding:0 12px;font-weight:600;color:light-dark(#5D6B7E,var(--xp-text-muted,#5D6B7E))}
:where(.xp-xh-nav-label--ltr){letter-spacing:0.02em}
:where(.xp-xh-nav-list){list-style:none;margin:0;padding:0;display:flex;flex-direction:column;gap:2px}
:where(.xp-xh-lang-link){min-height:44px;display:inline-flex;align-items:center;padding:0 12px;border-radius:8px;font-weight:600;text-decoration:none}
:where(.xp-xh-lang-link--phone){align-self:center;border-radius:0}
:where(.xp-xh-font-rtl){font-family:sans-serif}:where(.xp-xh-font-ltr){font-family:'IBM Plex Sans',sans-serif}:where(.xp-xh-font-inherit){font-family:inherit}
:where(.xp-xh-meta-value){flex:none;flex-shrink:0;white-space:nowrap}
:where(.xp-xh-meta){display:inline-flex;align-items:baseline;gap:0.35em;flex:1 1 auto;min-width:0;font-variant-numeric:tabular-nums}
:where(.xp-xh-flip){transform:scaleX(-1)}:where(.xp-xh-noflip){transform:none}
:where(.xp-xh-tool-hint){flex:none;font-variant-numeric:tabular-nums}
:where(.xp-xh-tool-row){display:flex;align-items:center;gap:10px;min-height:44px;padding:0 8px;border-radius:8px;text-decoration:none;color:light-dark(#101828,var(--xp-text-primary,#101828))}
:where(.xp-xh-tool-row--phone){gap:12px;min-height:48px}
:where(.xp-xh-tool-row--disabled){color:light-dark(#98A2B3,var(--xp-text-muted,#98A2B3));cursor:not-allowed}
:where(.xp-xh-tool-well){flex:none;width:30px;height:30px;border-radius:8px;background:light-dark(#F3F7FE,var(--xp-accent-soft,#F3F7FE));border:1px solid light-dark(#E8EFFD,var(--xp-accent-border,#E8EFFD));color:light-dark(#1D5BD6,var(--xp-accent,#1D5BD6));display:flex;align-items:center;justify-content:center}
:where(.xp-xh-tool-well--phone){width:32px;height:32px}
:where(.xp-xh-tool-name){flex:1 1 auto;min-width:0;font-weight:500}
:where(.xp-xh-search-icon){position:absolute;inset-inline-start:12px;top:13px}
:where(.xp-xh-dd){margin:0;text-align:end}:where(.xp-xh-dd--plan){font-weight:600}:where(.xp-xh-dd--stack){display:flex;flex-direction:column;align-items:flex-end;gap:2px}
:where(.xp-xh-side-meter){display:flex;flex-direction:column;gap:5px}
:where(.xp-xh-side-meter-head){display:flex;justify-content:space-between;gap:8px}
:where(.xp-xh-bar-sm){height:6px;border-radius:3px;background:light-dark(#E9ECF1,var(--xp-border,#E9ECF1));overflow:hidden}
:where(.xp-xh-bar-sm-fill){height:6px;border-radius:3px;background:light-dark(#1D5BD6,var(--xp-accent,#1D5BD6))}
:where(.xp-xh-bar-fill--accent){background:light-dark(#1D5BD6,var(--xp-accent,#1D5BD6))}
:where(.xp-xh-bar-fill--warn){background:light-dark(#B54708,var(--xp-status-warn-fg,#B54708))}
:where(.xp-xh-bar-fill--bad){background:light-dark(#B42318,var(--xp-status-critical-fg,#B42318))}
:where(.xp-xh-desktop-root){min-height:100vh;display:flex;flex-wrap:wrap;background:light-dark(#F5F6F8,var(--xp-bg-canvas,#F5F6F8));color:light-dark(#101828,var(--xp-text-primary,#101828))}
:where(.xp-xh-desktop-nav){flex:1 1 248px;max-width:100%;background:light-dark(#FFFFFF,var(--xp-bg-surface,#FFFFFF));border-inline-end:1px solid light-dark(#E2E6EC,var(--xp-border,#E2E6EC));padding:20px 14px;display:flex;flex-direction:column;gap:16px}
:where(.xp-xh-brand-link){display:flex;align-items:center;gap:10px;min-height:44px;padding:0 4px;text-decoration:none;color:light-dark(#1D5BD6,var(--xp-accent,#1D5BD6))}
:where(.xp-xh-brand-mark){width:36px;height:36px;border-radius:8px;background:#101828;color:#FFFFFF;display:flex;align-items:center;justify-content:center;font-weight:600}
:where(.xp-xh-brand-mark--sm){width:28px;height:28px;border-radius:7px;background:#101828;color:#FFFFFF;display:flex;align-items:center;justify-content:center;font-weight:600}
:where(.xp-xh-side-card){display:flex;flex-direction:column;gap:12px;padding:14px;border-radius:12px;border:1px solid light-dark(#E2E6EC,var(--xp-border,#E2E6EC));background:light-dark(#F8F9FB,var(--xp-bg-elevated,#F8F9FB))}
:where(.xp-xh-side-head){display:flex;align-items:flex-start;justify-content:space-between;gap:8px}
:where(.xp-xh-side-ident){display:flex;flex-direction:column;gap:2px;min-width:0}
:where(.xp-xh-side-ident--rtl){align-items:flex-start}
:where(.xp-xh-plan-pill){padding:3px 9px;background:light-dark(#EEF0F3,var(--xp-bg-elevated,#EEF0F3));color:light-dark(#344054,var(--xp-text-secondary,#344054))}
:where(.xp-xh-main){flex:999 1 560px;min-width:0;display:flex;flex-direction:column}
:where(.xp-xh-header){display:flex;flex-wrap:wrap;align-items:center;gap:12px;padding:12px clamp(16px,3vw,32px);background:light-dark(#FFFFFF,var(--xp-bg-surface,#FFFFFF));border-bottom:1px solid light-dark(#E2E6EC,var(--xp-border,#E2E6EC))}
:where(.xp-xh-header-search-wrap){position:relative;flex:1 1 260px;max-width:420px}
:where(.xp-xh-header-search){width:100%;min-height:44px;padding-inline-start:40px;padding-inline-end:44px;border-radius:8px;border:1px solid light-dark(#D0D5DD,var(--xp-border-strong,#D0D5DD));background:light-dark(#F8F9FB,var(--xp-bg-elevated,#F8F9FB));font-family:inherit;color:light-dark(#101828,var(--xp-text-primary,#101828))}
:where(.xp-xh-search-kbd){position:absolute;inset-inline-end:10px;top:11px;min-width:22px;height:22px;padding:0 6px;display:flex;align-items:center;justify-content:center;border-radius:6px;border:1px solid light-dark(#D0D5DD,var(--xp-border-strong,#D0D5DD));background:light-dark(#FFFFFF,var(--xp-bg-surface,#FFFFFF));color:light-dark(#475467,var(--xp-text-secondary,#475467))}
:where(.xp-xh-domain-pill){gap:6px;padding:4px 10px;background:light-dark(#EEF0F3,var(--xp-bg-elevated,#EEF0F3));color:light-dark(#344054,var(--xp-text-secondary,#344054))}
:where(.xp-xh-logout){min-height:44px;padding:0 12px;border-radius:8px;border:1px solid light-dark(#D0D5DD,var(--xp-border-strong,#D0D5DD));background:light-dark(#FFFFFF,var(--xp-bg-surface,#FFFFFF));color:light-dark(#344054,var(--xp-text-secondary,#344054));font-family:inherit;font-weight:600;cursor:pointer}
:where(.xp-xh-logout--phone){flex:none;padding:0 10px}
:where(.xp-xh-container){width:100%;max-width:1180px;margin:0 auto;padding:24px clamp(16px,3vw,32px) 52px;display:flex;flex-direction:column;gap:26px}
:where(.xp-xh-page-head){display:flex;flex-wrap:wrap;align-items:flex-end;justify-content:space-between;gap:12px 24px}
:where(.xp-xh-page-title-wrap){display:flex;flex-direction:column;gap:6px;min-width:0;max-width:68ch}
:where(.xp-xh-h1){margin:0;font-weight:600}
:where(.xp-xh-lede){margin:0;color:light-dark(#475467,var(--xp-text-secondary,#475467))}
:where(.xp-xh-gen-wrap){display:flex;flex-wrap:wrap;align-items:center;gap:8px;color:light-dark(#475467,var(--xp-text-secondary,#475467))}
:where(.xp-xh-banner){display:flex;flex-wrap:wrap;align-items:center;gap:4px 12px;padding:0 14px;border-radius:10px;border:1px solid light-dark(#F9C9A0,var(--xp-status-warn-border,#F9C9A0));background:light-dark(#FFF6EE,var(--xp-status-warn-bg,#FFF6EE))}
:where(.xp-xh-banner-body){flex:1 1 320px;padding:11px 0}:where(.xp-xh-banner-body--rtl){padding:10px 0}
:where(.xp-xh-banner-link){min-height:44px;display:inline-flex;align-items:center;font-weight:600}
:where(.xp-xh-cols){display:flex;flex-wrap:wrap;align-items:flex-start;gap:26px}
:where(.xp-xh-tools-col){flex:1.618 1 420px;min-width:0;display:flex;flex-direction:column;gap:16px}
:where(.xp-xh-tools-head){display:flex;flex-wrap:wrap;align-items:baseline;justify-content:space-between;gap:8px}
:where(.xp-xh-h2){margin:0;font-weight:600}:where(.xp-xh-h2--changes){margin:0 0 8px;font-weight:600}
:where(.xp-xh-filter-wrap){display:flex;flex-direction:column;gap:8px}
:where(.xp-xh-filter-input){width:100%;min-height:44px;padding-inline-start:40px;padding-inline-end:12px;border-radius:8px;border:1px solid light-dark(#D0D5DD,var(--xp-border-strong,#D0D5DD));background:light-dark(#FFFFFF,var(--xp-bg-surface,#FFFFFF));font-family:inherit;color:light-dark(#101828,var(--xp-text-primary,#101828))}
:where(.xp-xh-filter-input--rtl){text-align:start}
:where(.xp-xh-tools-grid){display:grid;grid-template-columns:repeat(auto-fill,minmax(min(100%,280px),1fr));gap:16px}
:where(.xp-xh-group-card){display:flex;flex-direction:column;gap:6px;padding:16px 12px 10px;border-radius:12px;background:light-dark(#FFFFFF,var(--xp-bg-surface,#FFFFFF));border:1px solid light-dark(#E2E6EC,var(--xp-border,#E2E6EC))}
:where(.xp-xh-group-head){display:flex;align-items:baseline;justify-content:space-between;gap:8px;padding:0 8px}
:where(.xp-xh-group-list){list-style:none;margin:0;padding:0;display:flex;flex-direction:column}
:where(.xp-xh-aside){flex:1 1 260px;min-width:0;display:flex;flex-direction:column;gap:26px}
:where(.xp-xh-aside-card){display:flex;flex-direction:column;gap:10px;padding:20px;border-radius:12px;background:light-dark(#FFFFFF,var(--xp-bg-surface,#FFFFFF));border:1px solid light-dark(#E2E6EC,var(--xp-border,#E2E6EC))}
:where(.xp-xh-aside-card--usage){gap:16px}:where(.xp-xh-aside-card--changes){gap:4px}
:where(.xp-xh-info-dl){margin:0;display:flex;flex-direction:column}
:where(.xp-xh-info-row){display:flex;justify-content:space-between;align-items:baseline;gap:12px;padding:9px 0}
:where(.xp-xh-info-row--sep){border-top:1px solid light-dark(#EEF0F3,var(--xp-border,#EEF0F3))}
:where(.xp-xh-usage-head){display:flex;align-items:center;justify-content:space-between;gap:8px}
:where(.xp-xh-usage-link){min-height:44px;display:inline-flex;align-items:center;font-weight:600}
:where(.xp-xh-usage-list){list-style:none;margin:0;padding:0;display:flex;flex-direction:column;gap:14px}
:where(.xp-xh-meter-item){display:flex;flex-direction:column;gap:6px}
:where(.xp-xh-meter-head){display:flex;justify-content:space-between;gap:8px}
:where(.xp-xh-bar-md){height:8px;border-radius:4px;background:light-dark(#E9ECF1,var(--xp-border,#E9ECF1));overflow:hidden}
:where(.xp-xh-bar-md-fill){height:8px;border-radius:4px}
:where(.xp-xh-changes-list){list-style:none;margin:0;padding:0;display:flex;flex-direction:column}
:where(.xp-xh-change-item){display:flex;flex-direction:column;gap:4px}
:where(.xp-xh-change-item--only){padding:0}:where(.xp-xh-change-item--first){padding:0 0 12px}:where(.xp-xh-change-item--mid){padding:12px 0}:where(.xp-xh-change-item--last){padding:12px 0 0}
:where(.xp-xh-change-item--sep){border-top:1px solid light-dark(#EEF0F3,var(--xp-border,#EEF0F3))}
:where(.xp-xh-change-head){display:flex;flex-wrap:wrap;align-items:center;gap:8px}
:where(.xp-xh-change-action){align-self:flex-start;min-height:44px;display:inline-flex;align-items:center;font-weight:600}
:where(.xp-xh-empty-changes){margin:0;color:light-dark(#5D6B7E,var(--xp-text-muted,#5D6B7E))}
:where(.xp-xh-drawer-wrap){position:absolute;inset:0;z-index:10}
:where(.xp-xh-drawer-backdrop){position:absolute;inset:0;width:100%;height:100%;padding:0;border:none;background:light-dark(#10182866,var(--xp-nav-backdrop,#10182866))}
:where(.xp-xh-drawer-panel){position:absolute;top:0;bottom:0;inset-inline-start:0;width:304px;background:light-dark(#FFFFFF,var(--xp-bg-surface,#FFFFFF));border-inline-end:1px solid light-dark(#E2E6EC,var(--xp-border,#E2E6EC));display:flex;flex-direction:column}
:where(.xp-xh-drawer-head){flex:none;display:flex;align-items:center;gap:8px;padding:8px 12px;border-bottom:1px solid light-dark(#E2E6EC,var(--xp-border,#E2E6EC))}
:where(.xp-xh-drawer-close){flex:none;width:44px;height:44px;display:flex;align-items:center;justify-content:center;border-radius:8px;border:1px solid light-dark(#D0D5DD,var(--xp-border-strong,#D0D5DD));background:light-dark(#FFFFFF,var(--xp-bg-surface,#FFFFFF));color:light-dark(#344054,var(--xp-text-secondary,#344054))}
:where(.xp-xh-drawer-nav){flex:1 1 auto;min-height:0;overflow-y:auto;padding:12px 14px 20px;display:flex;flex-direction:column;gap:14px}
:where(.xp-xh-drawer-card){display:flex;align-items:center;justify-content:space-between;gap:8px;padding:10px 12px;border-radius:12px;border:1px solid light-dark(#E2E6EC,var(--xp-border,#E2E6EC));background:light-dark(#F8F9FB,var(--xp-bg-elevated,#F8F9FB))}
:where(.xp-xh-drawer-ident){display:flex;flex-direction:column;gap:2px;min-width:0}
:where(.xp-xh-phone-root){width:390px;height:844px;position:relative;overflow:hidden;display:flex;flex-direction:column;background:light-dark(#F5F6F8,var(--xp-bg-canvas,#F5F6F8));color:light-dark(#101828,var(--xp-text-primary,#101828))}
:where(.xp-xh-phone-header){flex:none;min-height:64px;display:flex;align-items:center;gap:8px;padding:8px 12px;background:light-dark(#FFFFFF,var(--xp-bg-surface,#FFFFFF));border-bottom:1px solid light-dark(#E2E6EC,var(--xp-border,#E2E6EC))}
:where(.xp-xh-phone-menu-btn){flex:none;width:44px;height:44px;display:flex;align-items:center;justify-content:center;border-radius:8px;border:1px solid light-dark(#D0D5DD,var(--xp-border-strong,#D0D5DD));background:light-dark(#FFFFFF,var(--xp-bg-surface,#FFFFFF));color:light-dark(#344054,var(--xp-text-secondary,#344054))}
:where(.xp-xh-phone-brand){display:flex;align-items:center;gap:8px;min-height:44px;padding:0 4px;text-decoration:none}
:where(.xp-xh-phone-main){flex:1 1 auto;min-height:0;overflow-y:auto;padding:16px 16px 32px;display:flex;flex-direction:column;gap:16px}
:where(.xp-xh-phone-intro){display:flex;flex-direction:column;gap:4px}
:where(.xp-xh-sr-only){position:absolute;width:1px;height:1px;overflow:hidden;clip:rect(0 0 0 0);white-space:nowrap}
:where(.xp-xh-phone-usage){display:flex;flex-direction:column;gap:4px}
:where(.xp-xh-phone-meter-list){list-style:none;margin:0 -16px;padding:0 16px 6px;display:flex;gap:8px;overflow-x:auto;scroll-snap-type:x mandatory;scroll-padding-inline:16px}
:where(.xp-xh-phone-meter-card){flex:none;width:150px;scroll-snap-align:start;display:flex;flex-direction:column;gap:6px;padding:12px;border-radius:12px;background:light-dark(#FFFFFF,var(--xp-bg-surface,#FFFFFF));border:1px solid light-dark(#E2E6EC,var(--xp-border,#E2E6EC))}
:where(.xp-xh-phone-tools-head){display:flex;align-items:baseline;justify-content:space-between;gap:8px}
:where(.xp-xh-phone-groups){display:flex;flex-direction:column;gap:8px;margin-top:-8px}
:where(.xp-xh-phone-group){border-radius:12px;background:light-dark(#FFFFFF,var(--xp-bg-surface,#FFFFFF));border:1px solid light-dark(#E2E6EC,var(--xp-border,#E2E6EC));overflow:hidden}
:where(.xp-xh-phone-group-btn){width:100%;min-height:52px;display:flex;align-items:center;gap:12px;padding:0 16px;border:none;background:transparent;font-family:inherit;font-weight:600;color:light-dark(#101828,var(--xp-text-primary,#101828));text-align:start}
:where(.xp-xh-phone-group-panel){display:none;flex-direction:column;list-style:none;margin:0;padding:4px 8px 8px;border-top:1px solid light-dark(#EEF0F3,var(--xp-border,#EEF0F3))}
:where(.xp-xh-phone-group-panel--open){display:flex}
:where(.xp-xh-rot-180){transform:rotate(180deg)}
:where(.xp-xh-phone-footer){display:flex;flex-wrap:wrap;align-items:center;gap:8px}
[hidden]{display:none}
#xpanel-home-drawer-host:not([hidden]){display:contents}
:where(.xp-xh-tool-empty){display:flex;flex-direction:column;align-items:center;justify-content:center;gap:10px;padding:40px 24px;border-radius:12px;background:light-dark(#FFFFFF,var(--xp-bg-surface,#FFFFFF));border:1px dashed light-dark(#C9CFD8,var(--xp-border-strong,#C9CFD8));text-align:center}
:where(.xp-xh-tool-empty--phone){justify-content:flex-start;gap:8px;padding:28px 20px}
:where(.xp-xh-empty-copy){margin:0;color:light-dark(#5D6B7E,var(--xp-text-muted,#5D6B7E))}
:where(.xp-xh-copy-narrow){max-width:46ch}
[data-home-desktop] [aria-labelledby="info-title"]{padding:var(--xp-space-card,24px);gap:var(--xp-space-group,24px)}
[data-home-desktop] [aria-labelledby="info-title"] dl{gap:var(--xp-space-field,16px)}
[data-home-desktop] [aria-labelledby="info-title"] dl>div{flex-direction:column;align-items:stretch;gap:var(--xp-space-label,8px);padding:0;border:0}
[data-home-desktop] [aria-labelledby="info-title"] dd{text-align:start;align-items:stretch;min-inline-size:0;overflow-wrap:anywhere}
[data-home-desktop] label[for="tool-filter"]{box-sizing:border-box;padding-inline-start:41px}
[data-home-desktop] #tool-filter{text-align:match-parent}
[data-home-desktop][dir="rtl"] #tool-filter{padding-right:40px;padding-left:12px;text-align:right}

[data-home-desktop] .xp-user-menu,[data-home-phone] .xp-user-menu{flex:none;margin:0}
[data-home-desktop] .xp-user-menu__summary,[data-home-phone] .xp-user-menu__summary,[data-home-desktop] .xp-home-avatar,[data-home-phone] .xp-home-avatar{box-sizing:border-box;display:flex;align-items:center;justify-content:center;inline-size:44px;block-size:44px;min-block-size:44px;padding:0;border:1px solid light-dark(#C7D7F8,var(--xp-accent-border,#C7D7F8));border-radius:50%;background:light-dark(#E8EFFD,var(--xp-accent-soft,#E8EFFD));color:light-dark(#1D5BD6,var(--xp-accent,#1D5BD6));font-family:'IBM Plex Mono',monospace;font-size:15px;font-weight:600;list-style:none}
[data-home-desktop] .xp-user-menu__summary,[data-home-phone] .xp-user-menu__summary{cursor:pointer}
[data-home-desktop] .xp-user-menu__summary::-webkit-details-marker,[data-home-phone] .xp-user-menu__summary::-webkit-details-marker{display:none}
[data-home-desktop] .xp-user-menu__avatar,[data-home-phone] .xp-user-menu__avatar{inline-size:auto;block-size:auto;border:0;border-radius:0;background:transparent;color:inherit;font:inherit}
[data-home-desktop] .xp-user-menu__identity,[data-home-phone] .xp-user-menu__identity{position:absolute;inline-size:1px;block-size:1px;overflow:hidden;clip-path:inset(50%);white-space:nowrap}
[data-home-desktop] .xp-user-menu__panel,[data-home-phone] .xp-user-menu__panel{box-sizing:border-box;min-inline-size:0;inline-size:min(320px,calc(100vw - 32px));max-inline-size:calc(100vw - 32px);max-block-size:min(640px,calc(100dvh - 96px));overflow:auto;overscroll-behavior:contain}
${ARABIC_TYPE_CSS}`

export interface Hint {
  text: string
  mono: boolean
  dir: 'ltr' | 'rtl'
}

export interface ToolDef {
  id: string
  icon: IconName
  href: string
  /** Message of the tool name. */
  name: string
  /** Message of the English search keywords; its translation holds the locale's own keywords. */
  keys: string
  flip?: boolean
}

interface NavItem { label: string; href: string; icon: IconName }
interface NavGroup { label: string; items: NavItem[] }

const tool = (id: string, icon: IconName, href: string, name: string, keys: string, flip = false): ToolDef =>
  ({ id, icon, href, name, keys, ...(flip ? { flip: true } : {}) })

export const num = (text: string): Hint => ({ text, mono: false, dir: 'ltr' })
export const mono = (text: string): Hint => ({ text, mono: true, dir: 'ltr' })
export const plain = (text: string, monoFace = false): Hint => ({ text, mono: monoFace, dir: 'ltr' })

const GROUPS: Array<{ label: string; tools: ToolDef[] }> = [
  { label: msgid('Files'), tools: [
    tool('files.manager', 'folder', '/files/manager', msgid('File manager'), msgid('file manager upload edit permissions chmod')),
    tool('files.backup', 'archive', '/files/backup', msgctxt('xpanel-home', 'Backup wizard'), msgid('backup restore archive download')),
    tool('files.ftp', 'users', '/files/ftp', msgid('FTP & Web Disk users'), msgid('ftp webdisk sftp')),
    tool('files.disk', 'pie', '/resources', msgid('Disk usage'), msgid('disk usage quota space')),
    tool('files.trash', 'trash', '/files/trash', msgctxt('xpanel-home', 'Trash'), msgid('trash deleted recycle restore')),
  ] },
  { label: msgid('Databases'), tools: [
    tool('db.list', 'database', '/databases/mariadb', msgctxt('xpanel-home', 'MariaDB databases'), msgid('mariadb mysql databases sql')),
    tool('db.users', 'key', '/databases/mariadb', msgid('Database users'), msgid('database users privileges grant')),
    tool('db.trash', 'trash', '/databases/mariadb', msgid('Database trash'), msgid('database trash drop restore deleted')),
  ] },
  { label: msgid('Domains'), tools: [
    tool('domains.list', 'globe', '/domains', msgid('Domains'), msgid('domains addon alias subdomain wildcard rename')),
    tool('domains.site', 'sliders', '/domains/site-settings', msgid('Site settings'), msgid('site settings document root static proxy node python suspend')),
    tool('domains.zone', 'zone', '/domains/zone-editor', msgid('Zone editor'), msgid('dns zone records mx txt cname')),
    tool('domains.redirect', 'redirect', '/domains/site-settings', msgctxt('xpanel-home', 'Redirects'), msgid('redirects redirect 301 302 rewrite'), true),
  ] },
  { label: msgctxt('xpanel-home', 'Email'), tools: [
    tool('email.accounts', 'mail', '/email/accounts', msgid('Email accounts'), msgid('email accounts mailbox imap smtp quota')),
    tool('email.forward', 'forward', '/email/accounts', msgid('Forwarders'), msgid('forwarders forward alias'), true),
    tool('email.filters', 'filter', '/email/accounts', msgid('Filters'), msgid('filters spam rules sieve')),
    // Webmail opens per mailbox from Email accounts with a one-time sign-in; xPanel links no other panel.
    tool('email.webmail', 'inbox', '/email/accounts', msgid('xMail webmail'), msgid('webmail xmail inbox read compose')),
  ] },
  { label: msgid('Metrics'), tools: [
    tool('metrics.visitors', 'users', '/metrics/traffic', msgid('Visitors'), msgid('visitors stats traffic analytics')),
    tool('metrics.errors', 'alert', '/metrics/traffic', msgid('Errors'), msgid('errors 404 500 status codes')),
    tool('metrics.bandwidth', 'updown', '/metrics/traffic', msgctxt('xpanel-home', 'Bandwidth'), msgid('bandwidth traffic transfer')),
    tool('metrics.logs', 'download', '/metrics/traffic', msgid('Raw access logs'), msgid('raw access logs nginx log download')),
  ] },
  { label: msgid('Security'), tools: [
    tool('security.ssl', 'lock', '/security/ssl', msgid('SSL/TLS'), msgid('ssl tls https certificate autossl wildcard')),
    tool('security.2fa', 'phone', '/security/account', msgctxt('xpanel-home', 'Two-factor authentication'), msgid('2fa two-factor totp otp')),
    tool('security.api', 'key', '/security/account', msgid('API tokens'), msgid('api tokens token automation')),
    tool('security.path', 'shieldcheck', '/files/directory-privacy', msgid('Path protection'), msgid('path protection directory privacy password folder')),
  ] },
  { label: msgid('Software'), tools: [
    tool('software.php', 'code', '/software/php', msgid('PHP version & handler'), msgid('php version handler fpm cgi workers')),
    tool('software.ini', 'tune', '/software/php', msgid('PHP settings'), msgid('php settings ini user.ini memory_limit extensions')),
    tool('software.htaccess', 'filecode', '/software/htaccess', msgctxt('xpanel-home', '.htaccess editor'), msgid('htaccess rewrite apache')),
    tool('software.apps', 'terminal', '/domains/site-settings', msgid('Node.js & Python apps'), msgid('node python app proxy')),
  ] },
  { label: msgid('Advanced'), tools: [
    tool('advanced.cron', 'clock', '/advanced/cron', msgid('Cron jobs'), msgid('cron jobs schedule timer')),
    tool('advanced.resources', 'gauge', '/resources', msgid('Resources & quotas'), msgid('resources quotas limits slice io memory cgroup')),
    tool('advanced.processes', 'cpu', '/resources', msgid('Processes'), msgid('processes process pid kill tasks')),
    tool('advanced.logs', 'lines', '/domains/site-settings', msgid('Site logs'), msgid('site logs error log apache nginx')),
  ] },
  { label: msgid('Preferences'), tools: [
    // groupViews points this row at the next language.
    tool('prefs.language', 'language', '?lang', msgid('Language'), msgid('language arabic english locale')),
    tool('prefs.password', 'password', '/security/account', msgid('Password'), msgid('password change sign-in')),
    tool('prefs.contact', 'at', '/security/account', msgid('Contact email'), msgid('contact email notifications')),
  ] },
]

const NAV: NavGroup[] = [
  { label: msgid('General'), items: [
    { label: msgid('Home'), href: '/home', icon: 'home' },
    { label: msgid('Resources & quotas'), href: '/resources', icon: 'gauge' },
  ] },
  { label: msgid('Files'), items: [
    { label: msgid('File manager'), href: '/files/manager', icon: 'folder' },
    { label: msgctxt('xpanel-home', 'Backup wizard'), href: '/files/backup', icon: 'archive' },
  ] },
  { label: msgid('Domains'), items: [
    { label: msgid('Domains'), href: '/domains', icon: 'globe' },
    { label: msgid('Site settings'), href: '/domains/site-settings', icon: 'sliders' },
    { label: msgid('Zone editor'), href: '/domains/zone-editor', icon: 'zone' },
  ] },
  { label: msgid('Databases'), items: [{ label: msgid('MariaDB'), href: '/databases/mariadb', icon: 'database' }] },
  { label: msgctxt('xpanel-home', 'Email'), items: [
    { label: msgid('Email & users'), href: '/email/accounts', icon: 'mail' },
    { label: msgid('xMail'), href: '/email/accounts', icon: 'inbox' },
  ] },
  { label: msgid('Software'), items: [
    { label: msgid('PHP'), href: '/software/php', icon: 'code' },
    { label: msgid('.htaccess'), href: '/software/htaccess', icon: 'filecode' },
  ] },
  { label: msgid('Advanced'), items: [
    { label: msgid('Cron jobs'), href: '/advanced/cron', icon: 'clock' },
    { label: msgid('Metrics'), href: '/metrics/traffic', icon: 'chart' },
  ] },
  { label: msgid('Security'), items: [
    { label: msgid('SSL/TLS'), href: '/security/ssl', icon: 'lock' },
    { label: msgid('Security'), href: '/security/account', icon: 'shield' },
  ] },
]

const iconSvg = (name: IconName, size: number, cls = ''): string =>
  `<svg aria-hidden="true" width="${size}" height="${size}" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"${cls ? ` class="${cls}"` : ''}><path d="${ICONS[name]}"></path></svg>`

const bareIcon = (name: IconName, cls = ''): string =>
  `<svg width="18" height="18" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"${cls ? ` class="${cls}"` : ''}><path d="${ICONS[name]}"></path></svg>`

const TOOL_COUNT = msgid('{count, plural, one {# tool} other {# tools}}')

/** The languages a switch offers: every registered locale except the current one. */

const pillTone = (bg: string, fg: string): 'ok' | 'bad' | 'warn' | 'accent' | 'neutral' => {
  const key = `${bg.toUpperCase()}:${fg.toUpperCase()}`
  if (key === '#E7F5EE:#0E7A4E') return 'ok'
  if (key === '#FDECEA:#B42318') return 'bad'
  if (key === '#FFF6EE:#B54708') return 'warn'
  if (key === '#E8EFFD:#1D5BD6') return 'accent'
  return 'neutral'
}

const pill = (label: string, bg: string, fg: string): string => {
  const tone = pillTone(bg, fg)
  return `<span class="xp-bp-pill xp-xh-pill xp-xh-pill--${tone}"><span aria-hidden="true" class="xp-xh-pill-dot xp-xh-pill-dot--${tone}"></span>${escapeHtml(label)}</span>`
}

const meterPaint = (pct: number): { barClass: string; noteColorClass: string; noteWeightClass: string } => ({
  barClass: pct >= 95 ? 'xp-xh-bar-fill--bad' : pct >= 80 ? 'xp-xh-bar-fill--warn' : 'xp-xh-bar-fill--accent',
  noteColorClass: pct >= 80 ? 'xp-xh-color-warn' : 'xp-xh-color-muted',
  noteWeightClass: pct >= 80 ? 'xp-xh-fw-600' : 'xp-xh-fw-500',
})

export interface HomeMeter {
  label: string
  value: string
  pct: number
  note: string
}

export interface HomeChange {
  pill: string
  pillBg: string
  pillFg: string
  titleHtml: string
  detailHtml: string
  actionHref?: string
  actionLabel?: string
}

export interface HomeInfoRow {
  label: string
  valueHtml: string
  ddStyle: string
}

export interface HomeToolView {
  href: string
  icon: IconName
  name: string
  hint: string
  hintFont: string
  hintDir: 'ltr' | 'rtl'
  flip: boolean
  keys: string
  /** False when this account has not qualified the tool. The row stays visible. */
  enabled: boolean
}

export interface HomeGroupView {
  label: string
  countText: string
  size: number
  tools: HomeToolView[]
  open: boolean
}

export interface HomeNavView {
  id: string
  label: string
  items: Array<{ href: string; route?: string; label: string; icon: IconName; current: boolean; enabled?: boolean }>
}

export interface HomeDesktopModel {
  locale: Locale
  theme?: 'dark' | 'light'
  realtimeEnabled?: boolean
  username: string
  domain: string
  planLabel: string
  diskLabel: string
  diskValue: string
  diskPct: number
  procLabel: string
  procValue: string
  procPct: number
  nav: HomeNavView[]
  title: string
  ledeHtml: string
  pill: { label: string; bg: string; fg: string } | null
  generationHtml: string
  bannerHtml: string | null
  bannerHref: string
  bannerLabel: string
  countText: string
  groups: HomeGroupView[]
  infoTitle: string
  info: HomeInfoRow[]
  usageTitle: string
  usageLink: string
  meters: HomeMeter[]
  changesTitle: string
  changes: HomeChange[]
  emptyChanges: string
  metricsUnavailable: boolean
  actionHtml: string
  signOutLabel?: string
  /** Supplied by the authenticated surface; labels never imply authentication. */
  userMenu?: UserMenuModel
}

export interface HomePhoneModel {
  locale: Locale
  theme?: 'dark' | 'light'
  realtimeEnabled?: boolean
  username: string
  domain: string
  planLabel: string
  title: string
  titleTag: 'h1' | 'div'
  ledeHtml: string
  countText: string
  groups: HomeGroupView[]
  meters: HomeMeter[]
  nav: HomeNavView[]
  metricsUnavailable: boolean
  actionHtml: string
  signOutLabel?: string
  /** Supplied by the authenticated surface; labels never imply authentication. */
  userMenu?: UserMenuModel
}

const ALWAYS_LIVE_HREFS = new Set(['/security/account'])

/** A missing set keeps the board specimen fully linked. A set enables only qualified routes. */
const toolEnabled = (href: string, qualified: ReadonlySet<string> | undefined): boolean => {
  if (qualified === undefined) return true
  if (href.startsWith('?')) return true
  return ALWAYS_LIVE_HREFS.has(href) || qualified.has(href)
}

export const navViews = (locale: Locale, idPrefix: string): HomeNavView[] => {
  const t = translator(locale)
  return NAV.map((group, index) => ({
    id: `${idPrefix}${index}`,
    label: t(group.label),
    items: group.items.map(item => ({
      href: item.href,
      label: t(item.label),
      icon: item.icon,
      current: item.href === '/home',
    })),
  }))
}

export const groupViews = (locale: Locale, phone: boolean, hints: (tool: ToolDef) => Hint, qualified?: ReadonlySet<string>): HomeGroupView[] => {
  const t = translator(locale)
  const soon = t(msgctxt('xpanel-home', 'Coming soon'))
  return GROUPS.map(group => {
    const tools = group.tools.map(item => {
      const hint = hints(item)
      const href = item.id === 'prefs.language' ? `?lang=${alternateLocales(locale)[0]!.tag}` : item.href
      const enabled = toolEnabled(href, qualified)
      const name = t(item.name)
      // Search matches the English keywords and the current locale's own keywords.
      const localKeys = t(item.keys)
      return {
        href,
        icon: item.icon,
        name,
        hint: enabled ? hint.text : soon,
        hintFont: enabled && hint.mono ? MONO : 'inherit',
        hintDir: enabled ? hint.dir : localeDirection(locale),
        flip: Boolean(item.flip),
        keys: localKeys === item.keys ? `${name} ${item.keys}` : `${name} ${item.keys} ${localKeys}`,
        enabled,
      }
    })
    return {
      label: t(group.label),
      countText: t(TOOL_COUNT, { count: tools.length }),
      size: tools.length,
      tools,
      open: false,
    }
  })
}

export const totalCount = (groups: HomeGroupView[], locale: Locale, phone: boolean): string => {
  const count = groups.reduce((sum, group) => sum + group.size, 0)
  const t = translator(locale)
  // The approved LTR phone board shortens the count; the RTL phone board keeps the full sentence.
  if (phone && localeDirection(locale) === 'ltr') return t(TOOL_COUNT, { count })
  return t('{count, plural, one {# tool} other {# tools}} in {groups} groups', { count, groups: groups.length })
}

const linkClass = (current: boolean, rtl: boolean, phone: boolean): string => [
  'xp-xh-nav-link',
  phone ? 'xp-bp-fs-15' : 'xp-bp-fs-14',
  current ? 'xp-xh-nav-link--current' : '',
  rtl ? (current ? 'xp-xh-nav-link--current-rtl' : 'xp-xh-nav-link--rtl') : '',
].filter(Boolean).join(' ')

const navHtml = (groups: HomeNavView[], locale: Locale, phone: boolean): string => {
  const rtl = localeDirection(locale) === 'rtl'
  const unavailable = translator(locale)('Unavailable')
  const labelClass = rtl ? 'xp-xh-nav-label xp-bp-fs-12' : 'xp-xh-nav-label xp-xh-nav-label--ltr xp-bp-fs-11'
  return groups.map(group => {
    const items = group.items.map(item => item.enabled === false
      ? `<li><span aria-disabled="true" class="${linkClass(false, rtl, phone)} xp-xh-nav-link--disabled">${iconSvg(item.icon, 18, 'xp-xh-flex-none')}<span>${escapeHtml(item.label)} · ${unavailable}</span></span></li>`
      : `<li><a href="${escapeHtml(item.href)}" data-nav-route="${escapeHtml(item.route ?? item.href)}" aria-current="${item.current ? 'page' : 'false'}" class="${linkClass(item.current, rtl, phone)}">${iconSvg(item.icon, 18, 'xp-xh-flex-none')}<span>${escapeHtml(item.label)}</span></a></li>`).join('')
    return `<div class="${phone ? 'xp-xh-nav-group xp-xh-nav-group--phone' : 'xp-xh-nav-group'}">
        <span id="${group.id}" class="${labelClass}">${escapeHtml(group.label)}</span>
        <ul aria-labelledby="${group.id}" class="xp-xh-nav-list">${items}</ul>
      </div>`
  }).join('')
}

/** Links to the other registered languages, each named and tagged in its own language. */
const langLinks = (locale: Locale, phone: boolean): string => alternateLocales(locale).map(info => {
  const dir = info.dir === 'ltr' && localeDirection(locale) === 'rtl' ? ' dir="ltr"' : ''
  const fontClass = info.dir === 'rtl' ? 'xp-xh-font-rtl' : 'xp-xh-font-ltr'
  const phoneClass = phone ? ' xp-xh-lang-link--phone' : ''
  return `<a href="?lang=${info.tag}" data-lang-switch="${info.tag}" lang="${info.tag}" hreflang="${info.tag}"${dir} class="xp-xh-lang-link${phoneClass} ${fontClass} xp-bp-fs-14">${escapeHtml(info.nativeName)}</a>`
}).join('')

const metaHtml = (text: string, dir: 'ltr' | 'rtl', font: string, colorClass: string): string => {
  const pieces = metaPieces(text)
  if (pieces.length === 0) return ''
  const fontClass = font === MONO ? 'xp-bp-mono' : 'xp-xh-font-inherit'
  const body = pieces.map(piece => piece.kind === 'value'
    ? `<bdi data-meta-value dir="ltr" class="xp-xh-meta-value">${escapeHtml(piece.text)}</bdi>`
    : `<span data-meta-label>${escapeHtml(piece.text)}</span>`).join('')
  return `<span data-meta title="${escapeHtml(text)}" dir="${dir}" class="xp-xh-meta xp-bp-fs-12 ${colorClass} ${fontClass}">${body}</span>`
}

const toolRow = (item: HomeToolView, rtl: boolean, phone: boolean): string => {
  const svgClass = rtl ? (item.flip ? 'xp-xh-flip' : 'xp-xh-noflip') : ''
  const hintColorClass = item.enabled ? 'xp-xh-color-muted' : 'xp-xh-color-disabled'
  const hintFontClass = item.hintFont === MONO ? 'xp-bp-mono' : 'xp-xh-font-inherit'
  const hint = rtl
    ? metaHtml(item.hint, item.hintDir, item.hintFont, hintColorClass)
    : `<span class="xp-xh-tool-hint xp-bp-fs-12 ${hintColorClass} ${hintFontClass}">${escapeHtml(item.hint)}</span>`
  const wellClass = phone ? 'xp-xh-tool-well xp-xh-tool-well--phone' : 'xp-xh-tool-well'
  const rowClass = phone ? 'xp-xh-tool-row xp-xh-tool-row--phone xp-bp-fs-15' : 'xp-xh-tool-row xp-bp-fs-14'
  const icon = `<span aria-hidden="true" class="${wellClass}">${bareIcon(item.icon, svgClass)}</span><span class="xp-xh-tool-name">${escapeHtml(item.name)}</span>${hint}`
  if (!item.enabled) {
    return `<li data-tool="true" data-tool-wiring="soon" data-tool-keys="${escapeHtml(item.keys)}"><span aria-disabled="true" class="${rowClass} xp-xh-tool-row--disabled">${icon}</span></li>`
  }
  return `<li data-tool="true" data-tool-keys="${escapeHtml(item.keys)}"><a href="${escapeHtml(item.href)}" class="${rowClass}">${icon}</a></li>`
}

const tech = (value: string, rtl: boolean): string => rtl && !/[\u0600-\u06FF]/.test(value) ? `<bdi dir="ltr">${escapeHtml(value)}</bdi>` : escapeHtml(value)

export const monoSpan = (value: string, rtl: boolean): string => rtl
  ? `<bdi dir="ltr" class="xp-bp-mono xp-bp-fs-13">${escapeHtml(value)}</bdi>`
  : `<span class="xp-bp-mono xp-bp-fs-13">${escapeHtml(value)}</span>`

const searchIcon = `<svg aria-hidden="true" width="18" height="18" viewBox="0 0 24 24" fill="none" stroke="light-dark(#5D6B7E,var(--xp-text-muted,#5D6B7E))" stroke-width="2" stroke-linecap="round" class="xp-xh-search-icon"><path d="M4 11a7 7 0 1 0 14 0a7 7 0 1 0-14 0M20 20l-4-4"></path></svg>`

const warnIcon = `<svg aria-hidden="true" width="18" height="18" viewBox="0 0 24 24" fill="none" stroke="light-dark(#B54708,var(--xp-status-warn-fg,#B54708))" stroke-width="2" stroke-linecap="round" class="xp-xh-flex-none"><path d="M12 3l9 16H3z"></path><path d="M12 10v4M12 17h.01"></path></svg>`

const DD_MONO = 'xp-xh-dd xp-bp-fs-13 xp-bp-mono'
const DD_WRAP = 'xp-xh-dd xp-bp-fs-13 xp-bp-mono xp-bp-wrap'
const DD_PLAN = 'xp-xh-dd xp-bp-fs-13 xp-xh-dd--plan'
const DD_STACK = 'xp-xh-dd xp-xh-dd--stack'

export const infoRows = (input: {
  locale: Locale
  username: string
  uid: number
  domain: string
  home: string
  ipv4: string
  plan: string
  php: string
  slice: string
  signInHtml: string
}): HomeInfoRow[] => {
  const t = translator(input.locale)
  const rtl = localeDirection(input.locale) === 'rtl'
  const labels = [
    msgid('Username'), msgid('Primary domain'), msgctxt('xpanel-home', 'Home directory'), msgid('Shared IP'),
    msgid('Plan'), msgid('Default PHP'), msgid('Isolation slice'), msgctxt('xpanel-home', 'Last sign-in'),
  ].map(label => t(label))
  const values: Array<[string, string]> = [
    [tech(`${input.username} · uid ${input.uid}`, rtl), DD_MONO],
    [tech(input.domain, rtl), DD_WRAP],
    [tech(input.home, rtl), DD_MONO],
    [tech(input.ipv4, rtl), DD_MONO],
    [tech(input.plan, rtl), DD_PLAN],
    [tech(input.php, rtl), DD_MONO],
    [tech(input.slice, rtl), DD_WRAP],
    [input.signInHtml, DD_STACK],
  ]
  return labels.map((label, index) => ({ label, valueHtml: values[index]?.[0] ?? '', ddStyle: values[index]?.[1] ?? DD_MONO }))
}

const signInEmpty = (rtl: boolean): string => rtl
  ? `<bdi dir="ltr" class="xp-bp-fs-13 xp-bp-num">—</bdi>`
  : `<span class="xp-bp-fs-13 xp-bp-num">—</span>`

const finite = (value: number | 'unlimited' | undefined): number | null => typeof value === 'number' ? value : null

const storage = (mb: number): string => formatAsciiBytes(mb * 1024 * 1024)

const ratio = (count: number, cap: number | null): string => cap === null ? String(count) : `${count} / ${cap}`

const USER_COUNT = msgid('{count, plural, one {# user} other {# users}}')

const liveHint = (item: ToolDef, facts: LiveFacts, phone: boolean): Hint => {
  const t = translator(facts.locale)
  const dir = localeDirection(facts.locale)
  const dash: Hint = { text: '—', mono: false, dir: 'ltr' }
  const words = (text: string): Hint => ({ text, mono: false, dir })
  switch (item.id) {
    case 'files.manager': return mono(facts.home)
    case 'files.ftp': return words(t(USER_COUNT, { count: facts.ftpUsers }))
    case 'files.disk': {
      const diskLine = resourceLine(facts, 'disk')
      return diskLine === '—' ? dash : num(diskLine)
    }
    case 'files.trash': return words(t('{count, plural, one {# item} other {# items}}', { count: facts.trashFiles }))
    case 'db.list': return num(ratio(facts.databases, facts.databaseCap))
    case 'db.users': return words(t(USER_COUNT, { count: facts.databaseUsers }))
    case 'domains.list': {
      const shown = ratio(facts.addonDomains, facts.addonCap)
      return num(facts.addonCap === null ? shown : t('{ratio} addon', { ratio: shown }))
    }
    case 'domains.site': return words(t('{count, plural, one {# site} other {# sites}}', { count: facts.sites }))
    case 'domains.zone': return words(t('{count, plural, one {# zone} other {# zones}}', { count: facts.zones }))
    case 'email.accounts': return num(ratio(facts.mailboxes, facts.mailboxCap))
    // The approved LTR phone board leaves this hint empty; the RTL phone board shows it.
    case 'email.webmail': return phone && dir === 'ltr' ? plain('') : words(t(msgctxt('xpanel-home', 'Open')))
    case 'software.php': return facts.phpShort ? mono(phone ? facts.phpShort : (facts.phpHint ?? facts.phpShort)) : dash
    case 'software.ini': return mono('.user.ini')
    case 'advanced.processes': return resourceLine(facts, 'processes') === '—' ? dash : num(resourceLine(facts, 'processes'))
    case 'prefs.language': return words(localeInfo(facts.locale).nativeName)
    default: return dash
  }
}

interface LiveFacts {
  locale: Locale
  username: string
  domain: string
  home: string
  uid: number
  ipv4: string
  planLabel: string
  php: string
  phpShort: string | null
  phpHint: string | null
  slice: string
  addonDomains: number
  addonCap: number | null
  databases: number
  databaseCap: number | null
  databaseUsers: number
  mailboxes: number
  mailboxCap: number | null
  ftpUsers: number
  trashFiles: number
  zones: number
  sites: number
  diskLimit: string | null
  bandwidthLimit: string | null
  /** This month's metered traffic; null when not metered. */
  bandwidthBytes: number | null
  bandwidthLimited: boolean
  memoryLimit: string | null
  processLimit: string | null
  ioLimit: string | null
  /** False when the slice has no io.max cap. Null when usage was not sampled. */
  ioEnforced: boolean | null
  sampled: boolean
  diskBytes: number | null
  memoryBytes: number | null
  processCount: number | null
  diskCapBytes: number | null
  memoryCapBytes: number | null
  processCap: number | null
  generationId?: number
  signInHtml?: string
  changes?: HomeChange[]
}

const blankMeter = (label: string, value: string, pct = 0): HomeMeter => ({ label, value, pct, note: '—' })

const ioLine = (facts: LiveFacts): string => {
  if (!facts.sampled) return '—'
  if (facts.ioEnforced === false) return translator(facts.locale)('not enforced')
  if (facts.ioEnforced === true && facts.ioLimit) return facts.ioLimit
  return '—'
}

const resourceLine = (facts: LiveFacts, kind: 'disk' | 'memory' | 'processes' | 'bandwidth'): string => {
  const limit = kind === 'disk' ? facts.diskLimit : kind === 'memory' ? facts.memoryLimit : kind === 'processes' ? facts.processLimit : facts.bandwidthLimit
  if (kind === 'bandwidth') {
    if (!facts.sampled) return limit ? `— / ${limit}` : '—'
    const label = facts.bandwidthBytes === null ? translator(facts.locale)('not measured yet') : formatAsciiBytes(facts.bandwidthBytes)
    const line = limit ? `${label} / ${limit}` : label
    return facts.bandwidthLimited ? `${line} · ${translator(facts.locale)('limit page served')}` : line
  }
  const used = kind === 'disk' ? facts.diskBytes : kind === 'memory' ? facts.memoryBytes : facts.processCount
  if (!facts.sampled || used === null) return limit ? `— / ${limit}` : '—'
  const shown = kind === 'processes' ? String(used) : formatAsciiBytes(used)
  return limit ? `${shown} / ${limit}` : shown
}

const resourcePct = (facts: LiveFacts, kind: 'disk' | 'memory' | 'processes'): number => {
  if (!facts.sampled) return 0
  const used = kind === 'disk' ? facts.diskBytes : kind === 'memory' ? facts.memoryBytes : facts.processCount
  const cap = kind === 'disk' ? facts.diskCapBytes : kind === 'memory' ? facts.memoryCapBytes : facts.processCap
  if (used === null || cap === null || cap <= 0) return 0
  return Math.max(0, Math.min(100, Math.round((used / cap) * 100)))
}

const liveDesktopMeters = (facts: LiveFacts): HomeMeter[] => {
  const t = translator(facts.locale)
  return [
    blankMeter(t('Disk'), resourceLine(facts, 'disk'), resourcePct(facts, 'disk')),
    blankMeter(t('Monthly bandwidth'), resourceLine(facts, 'bandwidth')),
    blankMeter(t('IO write cap'), ioLine(facts)),
    blankMeter(t('Memory'), resourceLine(facts, 'memory'), resourcePct(facts, 'memory')),
    blankMeter(t('Processes'), resourceLine(facts, 'processes'), resourcePct(facts, 'processes')),
    blankMeter(t('Addon domains'), ratio(facts.addonDomains, facts.addonCap)),
    blankMeter(t('Mailboxes'), ratio(facts.mailboxes, facts.mailboxCap)),
    blankMeter(t('Databases'), ratio(facts.databases, facts.databaseCap)),
  ]
}

const livePhoneMeters = (facts: LiveFacts): HomeMeter[] => {
  const t = translator(facts.locale)
  const labels = [
    msgid('Monthly bandwidth'), msgid('Disk'), msgid('Processes'), msgid('Memory'), msgid('Mailboxes'), msgid('Databases'), msgid('Addon domains'),
  ].map(label => t(label))
  const values = [
    resourceLine(facts, 'bandwidth'), resourceLine(facts, 'disk'),
    resourceLine(facts, 'processes'), resourceLine(facts, 'memory'),
    ratio(facts.mailboxes, facts.mailboxCap), ratio(facts.databases, facts.databaseCap), ratio(facts.addonDomains, facts.addonCap),
  ]
  const pcts = [0, resourcePct(facts, 'disk'), resourcePct(facts, 'processes'), resourcePct(facts, 'memory'), 0, 0, 0]
  return labels.map((label, index) => blankMeter(label, values[index] ?? '—', pcts[index] ?? 0))
}

/** The home lede: the primary domain (already marked up) and how many addon domains the account has. */
export const homeLede = (locale: Locale, domainHtml: string, addonDomains: number): string =>
  translator(locale)('Tools for {domain}{count, plural, =0 {} one { and # addon domain} other { and # addon domains}}. Your plan’s feature list decides which tools appear here.', { domain: domainHtml, count: addonDomains })

const liveLede = (facts: LiveFacts): string =>
  homeLede(facts.locale, monoSpan(facts.domain, localeDirection(facts.locale) === 'rtl'), facts.addonDomains)

const livePhoneLede = (facts: LiveFacts): string => {
  const rtl = localeDirection(facts.locale) === 'rtl'
  const plan = facts.planLabel === '—' ? '—' : translator(facts.locale)('{plan} plan', { plan: tech(facts.planLabel, rtl) })
  return `${monoSpan(facts.domain, rtl)} · ${plan} · ${monoSpan(`uid ${facts.uid}`, rtl)}`
}

const liveGeneration = (facts: LiveFacts): { pill: { label: string; bg: string; fg: string }; html: string } => {
  const neutral = { label: '—', bg: '#EEF0F3', fg: '#344054' }
  if (!facts.generationId) return { pill: neutral, html: '<span>—</span>' }
  const t = translator(facts.locale)
  if (localeDirection(facts.locale) === 'rtl') return { pill: neutral, html: `<span>${t('Generation {id}', { id: `<bdi dir="ltr" class="xp-bp-num">${facts.generationId}</bdi>` })}</span>` }
  return { pill: neutral, html: `<span class="xp-bp-num">${t('Generation {id}', { id: facts.generationId })}</span>` }
}

const desktopFromFacts = (facts: LiveFacts, actionHtml: string, qualified?: ReadonlySet<string>, signOutLabel?: string): HomeDesktopModel => {
  const { locale } = facts
  const t = translator(locale)
  const groups = groupViews(locale, false, item => liveHint(item, facts, false), qualified)
  const generation = liveGeneration(facts)
  return {
    locale, username: facts.username, domain: facts.domain, planLabel: facts.planLabel,
    diskLabel: t('Disk'), diskValue: resourceLine(facts, 'disk'), diskPct: resourcePct(facts, 'disk'),
    procLabel: t('Processes'), procValue: resourceLine(facts, 'processes'), procPct: resourcePct(facts, 'processes'),
    nav: navViews(locale, 'nav-group-'),
    title: t('Home'), ledeHtml: liveLede(facts),
    pill: generation.pill, generationHtml: generation.html,
    bannerHtml: null, bannerHref: '/metrics/traffic', bannerLabel: t('See bandwidth by domain'),
    countText: totalCount(groups, locale, false), groups,
    infoTitle: t('General information'),
    info: infoRows({ locale, username: facts.username, uid: facts.uid, domain: facts.domain, home: facts.home, ipv4: facts.ipv4, plan: facts.planLabel, php: facts.php, slice: facts.slice, signInHtml: facts.signInHtml ?? signInEmpty(localeDirection(locale) === 'rtl') }),
    usageTitle: t('Resource usage'), usageLink: t('Details'),
    meters: liveDesktopMeters(facts),
    changesTitle: t('Recent changes'), changes: facts.changes ?? [],
    emptyChanges: t('No changes are recorded for this account yet.'),
    metricsUnavailable: !facts.sampled, actionHtml,
    ...(signOutLabel ? { signOutLabel } : {}),
  }
}

const phoneFromFacts = (facts: LiveFacts, actionHtml: string, titleTag: 'h1' | 'div', qualified?: ReadonlySet<string>, signOutLabel?: string): HomePhoneModel => {
  const { locale } = facts
  const groups = groupViews(locale, true, item => liveHint(item, facts, true), qualified).map((group, index) => ({ ...group, open: index === 0 }))
  return {
    locale, username: facts.username, domain: facts.domain, planLabel: facts.planLabel,
    title: translator(locale)('Home'), titleTag, ledeHtml: livePhoneLede(facts),
    countText: totalCount(groups, locale, true), groups, meters: livePhoneMeters(facts),
    nav: navViews(locale, 'm-nav-group-'), metricsUnavailable: !facts.sampled, actionHtml,
    ...(signOutLabel ? { signOutLabel } : {}),
  }
}

export interface XpanelHomeProps {
  locale?: Locale
  theme?: 'dark' | 'light'
  realtimeEnabled?: boolean
  account: { username: string; uid: number; home: string; primaryDomain: string; ipv4: string }
  plan?: {
    name: string
    resources?: {
      diskMb: number | 'unlimited'
      bandwidthMbMonth: number | 'unlimited'
      memoryMb: number | 'unlimited'
      maxProcesses: number | 'unlimited'
      ioWriteBps: number | 'unlimited'
    }
    caps?: {
      addonDomains: number | 'unlimited'
      mailboxes: number | 'unlimited'
      databases: number | 'unlimited'
    }
  }
  domains?: Array<{ kind: string; name: string; php?: { version: string; handler: string } }>
  databases?: Array<{ trashedAt: string | null }>
  databaseUsers?: readonly unknown[]
  serviceUsers?: Array<{ services: { email: boolean; ftp: boolean } }>
  files?: Array<{ trashed?: boolean }>
  dnsRecords?: Array<{ zone: string }>
  generationId?: number
  actionHtml?: string
  /** Routes this account may open. Omit it for the board specimen, which links every tool. */
  qualifiedRoutes?: ReadonlySet<string>
  signOutLabel?: string
  /** Supplied by the authenticated surface; labels never imply authentication. */
  userMenu?: UserMenuModel
  lastSignInAt?: string
  recentChanges?: HomeChange[]
  /** A host sample. Absent means the meters stay unknown. */
  usage?: {
    phpVersion: string | null
    diskBytes: number | null
    memoryBytes: number | null
    processCount: number | null
    bandwidth: 'unmeasured'
    ioEnforced?: boolean | null
    bandwidthMonth?: { month: string; totalBytes: number | null; limitBytes: number | null; usedPercent: number | null; enforced: boolean; limited: boolean }
  }
}

const factsFromProps = (props: XpanelHomeProps): LiveFacts => {
  const locale = props.locale ?? SOURCE_LOCALE
  const domains = props.domains ?? []
  const primary = domains.find(domain => domain.kind === 'primary') ?? domains.find(domain => domain.name === props.account.primaryDomain)
  const handler = primary?.php?.handler
  const unitVersion = props.usage?.phpVersion && /^\d+\.\d+$/.test(props.usage.phpVersion) ? props.usage.phpVersion : null
  const version = unitVersion ?? primary?.php?.version ?? null
  const phpName = unitVersion ? 'PHP-FPM' : handler === 'fpm' ? 'PHP-FPM' : handler === 'cgi' ? 'CGI' : handler === 'suphp' ? 'suPHP' : handler === 'lsphp' ? 'lsphp' : null
  const resources = props.plan?.resources
  const caps = props.plan?.caps
  const io = finite(resources?.ioWriteBps)
  const diskMb = finite(resources?.diskMb)
  const memoryMb = finite(resources?.memoryMb)
  return {
    locale,
    username: props.account.username,
    domain: props.account.primaryDomain,
    home: props.account.home,
    uid: props.account.uid,
    ipv4: props.account.ipv4,
    planLabel: props.plan?.name ? formatDisplayName(props.plan.name) : '—',
    php: version && phpName ? `${version} · ${phpName}` : '—',
    phpShort: version,
    phpHint: version ? (unitVersion || handler === 'fpm' ? `${version} · FPM` : version) : null,
    slice: `xpanel-${props.account.uid}.slice`,
    addonDomains: domains.filter(domain => domain.kind === 'addon').length,
    addonCap: finite(caps?.addonDomains),
    databases: (props.databases ?? []).filter(database => !database.trashedAt).length,
    databaseCap: finite(caps?.databases),
    databaseUsers: props.databaseUsers?.length ?? 0,
    mailboxes: (props.serviceUsers ?? []).filter(user => user.services.email).length,
    mailboxCap: finite(caps?.mailboxes),
    ftpUsers: (props.serviceUsers ?? []).filter(user => user.services.ftp).length,
    trashFiles: (props.files ?? []).filter(file => file.trashed).length,
    zones: new Set((props.dnsRecords ?? []).map(record => record.zone)).size,
    sites: domains.length,
    diskLimit: diskMb === null ? null : storage(diskMb),
    bandwidthLimit: finite(resources?.bandwidthMbMonth) === null ? null : storage(finite(resources?.bandwidthMbMonth) ?? 0),
    bandwidthBytes: props.usage?.bandwidthMonth?.totalBytes ?? null,
    bandwidthLimited: props.usage?.bandwidthMonth?.limited === true,
    memoryLimit: memoryMb === null ? null : formatAsciiBytes(memoryMb * 1024 * 1024),
    processLimit: finite(resources?.maxProcesses) === null ? null : String(finite(resources?.maxProcesses)),
    ioLimit: io === null ? null : formatAsciiRate(io),
    ioEnforced: typeof props.usage?.ioEnforced === 'boolean' ? props.usage.ioEnforced : null,
    sampled: props.usage !== undefined,
    diskBytes: props.usage?.diskBytes ?? null,
    memoryBytes: props.usage?.memoryBytes ?? null,
    processCount: props.usage?.processCount ?? null,
    diskCapBytes: diskMb === null ? null : diskMb * 1024 * 1024,
    memoryCapBytes: memoryMb === null ? null : memoryMb * 1024 * 1024,
    processCap: finite(resources?.maxProcesses),
    ...(props.lastSignInAt ? { signInHtml: localeDirection(locale) === 'rtl' ? `<bdi dir="ltr">${escapeHtml(formatUtcClock(props.lastSignInAt))}</bdi>` : escapeHtml(formatUtcClock(props.lastSignInAt)) } : {}),
    ...(props.recentChanges ? { changes: props.recentChanges } : {}),
    ...(props.generationId ? { generationId: props.generationId } : {}),
  }
}

export const xpanelHomeFromProps = (props: XpanelHomeProps): { desktop: HomeDesktopModel; phone: HomePhoneModel } => {
  const facts = factsFromProps(props)
  const actionHtml = props.actionHtml ?? ''
  const theme = props.theme ?? 'dark'
  const desktop = desktopFromFacts(facts, actionHtml, props.qualifiedRoutes, props.signOutLabel)
  const phone = phoneFromFacts(facts, actionHtml, 'div', props.qualifiedRoutes, props.signOutLabel)
  return {
    desktop: { ...desktop, theme, realtimeEnabled: props.realtimeEnabled === true, ...(props.userMenu ? { userMenu: props.userMenu } : {}) },
    phone: { ...phone, theme, realtimeEnabled: props.realtimeEnabled === true, ...(props.userMenu ? { userMenu: props.userMenu } : {}) },
  }
}

const homeUserMenu = (model: { locale: Locale; username: string; userMenu?: UserMenuModel }, instanceId: 'xp-home-desktop' | 'xp-home-phone'): string => {
  const userMenu = model.userMenu
  if (userMenu) return renderUserMenu({ ...userMenu, instanceId })
  return '<span class="xp-home-avatar" role="img" aria-label="' + escapeHtml(translator(model.locale)('Account')) + '">' + escapeHtml(model.username.slice(0, 1).toLowerCase()) + '</span>'
}

const homeControls = (model: { locale: Locale; theme?: 'dark' | 'light'; realtimeEnabled?: boolean }): string => {
  const { locale } = model
  const nextTheme = model.theme === 'dark' ? 'light' : 'dark'
  const themeLabel = translator(locale)(nextTheme === 'light' ? msgctxt('xpanel-home', 'Light') : msgctxt('xpanel-home', 'Dark'))
  return `${renderPageSearchButton(locale)}${renderLiveUpdatesIndicator(locale, model.realtimeEnabled === true)}<a href="?theme=${nextTheme}" class="xp-btn xp-btn--ghost" data-theme-toggle="${nextTheme}">${themeLabel}</a>`
}

const pctClass = (pct: number): string => `xp-bp-pct-${Math.max(0, Math.min(100, Math.round(pct)))}`

const sideMeter = (label: string, value: string, pct: number, rtl: boolean): string => {
  const shown = rtl ? `<bdi dir="ltr" class="xp-xh-color-sec-dark xp-xh-fw-500 xp-bp-num">${escapeHtml(value)}</bdi>` : `<span class="xp-xh-color-sec-dark xp-xh-fw-500 xp-bp-num">${escapeHtml(value)}</span>`
  return `<div class="xp-xh-side-meter"><div class="xp-xh-side-meter-head xp-bp-fs-12"><span class="xp-xh-color-sec">${escapeHtml(label)}</span>${shown}</div><div aria-hidden="true" class="xp-xh-bar-sm"><div class="xp-xh-bar-sm-fill ${pctClass(pct)}"></div></div></div>`
}

export const renderDesktop = (model: HomeDesktopModel): string => {
  const { locale } = model
  const t = translator(locale)
  const rtl = localeDirection(locale) === 'rtl'
  const brand = rtl
    ? `<bdi dir="ltr" class="xp-bp-mono xp-bp-fs-17 xp-xh-fw-500 xp-xh-color-accent">xPanel</bdi>`
    : `<span class="xp-bp-mono xp-bp-fs-17 xp-xh-fw-500 xp-xh-color-accent">xPanel</span>`
  const identityAlignClass = rtl ? ' xp-xh-side-ident--rtl' : ''
  const planPill = rtl ? `<bdi dir="ltr">${escapeHtml(model.planLabel)}</bdi>` : escapeHtml(model.planLabel)
  const domainPill = rtl ? `<bdi dir="ltr">${escapeHtml(model.domain)}</bdi>` : escapeHtml(model.domain)
  const countClass = rtl ? 'xp-bp-fs-12 xp-xh-color-muted' : 'xp-bp-fs-12 xp-xh-color-muted xp-bp-num'
  const groups = model.groups.map((group, index) => {
    const tools = group.tools.map(item => toolRow(item, rtl, false)).join('')
    return `<section data-tool-group="true" data-show="flex" data-size="${group.size}" data-group-label="${escapeHtml(group.label)}" aria-labelledby="tools-group-${index}" class="xp-xh-group-card">
                <div class="xp-xh-group-head">
                  <h3 id="tools-group-${index}" class="xp-xh-h2 xp-bp-fs-15">${escapeHtml(group.label)}</h3>
                  <span data-group-count="true" data-rest="${escapeHtml(group.countText)}" class="${countClass}">${escapeHtml(group.countText)}</span>
                </div>
                <ul class="xp-xh-group-list">${tools}</ul>
              </section>`
  }).join('')
  const info = model.info.map((row, index) => `<div class="${index ? 'xp-xh-info-row xp-xh-info-row--sep' : 'xp-xh-info-row'}"><dt class="xp-bp-fs-13 xp-xh-color-sec">${escapeHtml(row.label)}</dt><dd class="${row.ddStyle}">${row.valueHtml}</dd></div>`).join('')
  const meters = model.meters.map(meter => {
    const paint = meterPaint(meter.pct)
    const value = rtl
      ? `<bdi dir="ltr" class="xp-xh-color-sec xp-bp-num">${escapeHtml(meter.value)}</bdi>`
      : `<span class="xp-xh-color-sec xp-bp-num">${escapeHtml(meter.value)}</span>`
    return `<li class="xp-xh-meter-item"><div class="xp-xh-meter-head xp-bp-fs-13"><span class="xp-xh-fw-600">${escapeHtml(meter.label)}</span>${value}</div><div aria-hidden="true" class="xp-xh-bar-md"><div class="xp-xh-bar-md-fill ${paint.barClass} ${pctClass(meter.pct)}"></div></div><span class="xp-bp-fs-12 ${paint.noteColorClass}">${rtl ? isolateLtrRuns(meter.note) : escapeHtml(meter.note)}</span></li>`
  }).join('')
  const lineClass = rtl ? 'xp-xh-lh-17' : 'xp-xh-lh-16'
  const changes = model.changes.length
    ? `<ol class="xp-xh-changes-list">${model.changes.map((change, index) => {
        const last = index === model.changes.length - 1
        const padClass = model.changes.length === 1 ? 'xp-xh-change-item--only' : index === 0 ? 'xp-xh-change-item--first' : last ? 'xp-xh-change-item--last' : 'xp-xh-change-item--mid'
        const sepClass = index === 0 ? '' : ' xp-xh-change-item--sep'
        const action = change.actionHref ? `<a href="${escapeHtml(change.actionHref)}" class="xp-xh-change-action xp-bp-fs-13">${escapeHtml(change.actionLabel ?? '')}</a>` : ''
        return `<li class="xp-xh-change-item ${padClass}${sepClass}"><div class="xp-xh-change-head">${pill(change.pill, change.pillBg, change.pillFg)}<span class="xp-bp-fs-14 xp-xh-fw-600">${change.titleHtml}</span></div>${change.detailHtml ? `<span class="xp-bp-fs-12 xp-xh-color-muted ${lineClass}">${change.detailHtml}</span>` : ''}${action}</li>`
      }).join('')}</ol>`
    : `<p role="status" class="xp-xh-empty-changes xp-bp-fs-13 ${lineClass}">${escapeHtml(model.emptyChanges)}</p>`
  const banner = model.bannerHtml
    ? `<div role="status" class="xp-xh-banner xp-bp-fs-13 ${lineClass}">${warnIcon}<span class="${rtl ? 'xp-xh-banner-body xp-xh-banner-body--rtl' : 'xp-xh-banner-body'}">${model.bannerHtml}</span><a href="${escapeHtml(model.bannerHref)}" class="xp-xh-banner-link">${escapeHtml(model.bannerLabel)}</a></div>`
    : ''
  const filterDir = rtl ? ' dir="auto"' : ''
  const filterClass = rtl ? 'xp-xh-filter-input xp-xh-filter-input--rtl xp-bp-fs-14' : 'xp-xh-filter-input xp-bp-fs-14'
  return `<div class="xp-board-port xp-xh-desktop-root" data-home-desktop="true" data-locale="${locale}"${rtl ? ' dir="rtl"' : ''}>
  <style>${PORT_CSS}</style>
  <nav data-xp-sidebar aria-label="${t('xPanel navigation')}" class="xp-xh-desktop-nav">
    <a href="/home" class="xp-xh-brand-link">
      <span aria-hidden="true" class="xp-xh-brand-mark xp-bp-mono xp-bp-fs-18">x</span>
      ${brand}
    </a>
    <div class="xp-xh-side-card">
      <div class="xp-xh-side-head">
        <div class="xp-xh-side-ident${identityAlignClass}">
          ${rtl ? `<bdi dir="ltr" class="xp-bp-mono xp-bp-fs-14 xp-xh-fw-600 xp-xh-color-pri">${escapeHtml(model.username)}</bdi><bdi dir="ltr" class="xp-bp-mono xp-bp-fs-12 xp-xh-color-muted xp-bp-wrap">${escapeHtml(model.domain)}</bdi>` : `<span class="xp-bp-mono xp-bp-fs-14 xp-xh-fw-600 xp-xh-color-pri">${escapeHtml(model.username)}</span><span class="xp-bp-mono xp-bp-fs-12 xp-xh-color-muted xp-bp-wrap">${escapeHtml(model.domain)}</span>`}
        </div>
        <span class="xp-bp-pill xp-xh-plan-pill">${planPill}</span>
      </div>
      ${sideMeter(model.diskLabel, model.diskValue, model.diskPct, rtl)}
      ${sideMeter(model.procLabel, model.procValue, model.procPct, rtl)}
    </div>
    ${navHtml(model.nav, locale, false)}
  </nav>
  <main id="main-content" tabindex="-1" data-home-main="desktop" class="xp-xh-main">
    <header class="xp-xh-header">
      <div role="search" class="xp-xh-header-search-wrap">
        ${searchIcon}
        <input id="home-header-search" type="search" aria-describedby="tool-filter-count" aria-label="${t('Find a tool, domain or mailbox')}" placeholder="${t('Find a tool')}" class="xp-xh-header-search xp-bp-fs-14">
        <kbd aria-hidden="true" class="xp-xh-search-kbd xp-bp-mono xp-bp-fs-12">/</kbd>
      </div>
      <span class="xp-xh-flex-1"></span>
      <span class="xp-bp-pill xp-xh-domain-pill xp-bp-mono">${domainPill}</span>
      ${homeControls(model)}
      ${langLinks(locale, false)}
      ${model.signOutLabel ? `<button type="button" data-action="logout" class="xp-xh-logout xp-bp-fs-14">${escapeHtml(model.signOutLabel)}</button>` : ''}
      ${homeUserMenu(model, 'xp-home-desktop')}
    </header>
    <div class="xp-xh-container">
      ${model.actionHtml}
      <div class="xp-xh-page-head">
        <div class="xp-xh-page-title-wrap">
          <h1 class="xp-xh-h1 xp-bp-fs-22">${escapeHtml(model.title)}</h1>
          <p class="xp-xh-lede xp-bp-fs-14 ${lineClass}">${model.ledeHtml}</p>
        </div>
        <div class="xp-xh-gen-wrap xp-bp-fs-13">
          ${model.pill ? pill(model.pill.label, model.pill.bg, model.pill.fg) : ''}
          ${model.generationHtml}
        </div>
      </div>
      ${banner}
      <div class="xp-xh-cols">
        <section data-tool-section="true" aria-labelledby="tools-title" class="xp-xh-tools-col">
          <div class="xp-xh-tools-head">
            <h2 id="tools-title" class="xp-xh-h2 xp-bp-fs-16">${t('Tools')}</h2>
            <span id="tool-filter-count" role="status" data-rest="${escapeHtml(model.countText)}" class="${countClass}">${escapeHtml(model.countText)}</span>
          </div>
          <div class="xp-xh-filter-wrap">
            <label for="tool-filter" class="xp-bp-fs-13 xp-xh-fw-600">${t('Filter tools')}</label>
            <div class="xp-xh-rel">
              ${searchIcon}
              <input id="tool-filter" type="search"${filterDir} class="${filterClass}" autocomplete="off" placeholder="${t('Type part of a name, such as cron or ssl')}" aria-describedby="tool-filter-count">
            </div>
          </div>
          <div class="xp-xh-tools-grid">${groups}</div>
        </section>
        <aside aria-label="${t('Account summary')}" class="xp-xh-aside">
          <section aria-labelledby="info-title" class="xp-xh-aside-card">
            <h2 id="info-title" class="xp-xh-h2 xp-bp-fs-16">${escapeHtml(model.infoTitle)}</h2>
            <dl class="xp-xh-info-dl">${info}</dl>
          </section>
          <section aria-labelledby="usage-title"${model.metricsUnavailable ? ' data-resource-metrics="unavailable"' : ''} class="xp-xh-aside-card xp-xh-aside-card--usage">
            <div class="xp-xh-usage-head">
              <h2 id="usage-title" class="xp-xh-h2 xp-bp-fs-16">${escapeHtml(model.usageTitle)}</h2>
              <a data-usage-link="true" href="/resources" class="xp-xh-usage-link xp-bp-fs-13">${escapeHtml(model.usageLink)}</a>
            </div>
            <ul class="xp-xh-usage-list">${meters}</ul>
          </section>
          <section aria-labelledby="changes-title" class="xp-xh-aside-card xp-xh-aside-card--changes">
            <h2 id="changes-title" class="xp-xh-h2--changes xp-bp-fs-16">${escapeHtml(model.changesTitle)}</h2>
            ${changes}
          </section>
        </aside>
      </div>
    </div>
  </main>
</div>`
}

const drawerHtml = (model: HomePhoneModel): string => {
  const { locale } = model
  const t = translator(locale)
  const rtl = localeDirection(locale) === 'rtl'
  const card = rtl
    ? `<bdi dir="ltr" class="xp-bp-mono xp-bp-fs-14 xp-xh-fw-600 xp-xh-ta-right">${escapeHtml(model.username)}</bdi><bdi dir="ltr" class="xp-bp-mono xp-bp-fs-12 xp-xh-color-muted xp-xh-ta-right xp-bp-wrap">${escapeHtml(model.domain)}</bdi>`
    : `<span class="xp-bp-mono xp-bp-fs-14 xp-xh-fw-600">${escapeHtml(model.username)}</span><span class="xp-bp-mono xp-bp-fs-12 xp-xh-color-muted xp-bp-wrap">${escapeHtml(model.domain)}</span>`
  return `<template id="xpanel-home-drawer"><div class="xp-xh-drawer-wrap"><button type="button" data-home-action="close-menu" aria-label="${t('Close navigation')}" tabindex="-1" class="xp-xh-drawer-backdrop"></button><div id="m-drawer" tabindex="-1" role="dialog" aria-modal="true" aria-label="${t('xPanel navigation')}" class="xp-xh-drawer-panel"><div class="xp-xh-drawer-head"><span aria-hidden="true" class="xp-xh-brand-mark--sm xp-bp-mono xp-bp-fs-15">x</span><span class="xp-xh-flex-1 xp-bp-mono xp-bp-fs-17 xp-xh-fw-500 xp-xh-color-accent">xPanel</span><button type="button" data-home-action="close-menu" aria-label="${t('Close navigation')}" class="xp-xh-drawer-close"><svg aria-hidden="true" width="18" height="18" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round"><path d="M6 6l12 12M18 6L6 18"></path></svg></button></div><nav data-xp-sidebar aria-label="${t('xPanel navigation')}" class="xp-xh-drawer-nav"><div class="xp-xh-drawer-card"><div class="xp-xh-drawer-ident">${card}</div><span class="xp-bp-pill xp-xh-plan-pill">${rtl ? `<bdi dir="ltr">${escapeHtml(model.planLabel)}</bdi>` : escapeHtml(model.planLabel)}</span></div>${navHtml(model.nav, locale, true)}</nav></div></div></template>`
}

export const renderPhone = (model: HomePhoneModel): string => {
  const { locale } = model
  const t = translator(locale)
  const rtl = localeDirection(locale) === 'rtl'
  const title = model.titleTag === 'h1'
    ? `<h1 class="xp-xh-h1 xp-bp-fs-22">${escapeHtml(model.title)}</h1>`
    : `<div role="heading" aria-level="1" class="xp-xh-h1 xp-bp-fs-22">${escapeHtml(model.title)}</div>`
  const meters = model.meters.map(meter => {
    const paint = meterPaint(meter.pct)
    const value = rtl
      ? `<bdi dir="ltr" class="xp-bp-fs-15 xp-xh-fw-600 xp-bp-num">${escapeHtml(meter.value)}</bdi>`
      : `<span class="xp-bp-fs-15 xp-xh-fw-600 xp-bp-num">${escapeHtml(meter.value)}</span>`
    return `<li class="xp-xh-phone-meter-card"><span class="xp-bp-fs-12 xp-xh-color-sec">${escapeHtml(meter.label)}</span>${value}<div aria-hidden="true" class="xp-xh-bar-sm"><div class="xp-xh-bar-sm-fill ${paint.barClass} ${pctClass(meter.pct)}"></div></div><span class="xp-bp-fs-12 ${paint.noteColorClass} ${paint.noteWeightClass}">${rtl ? isolateLtrRuns(meter.note) : escapeHtml(meter.note)}</span></li>`
  }).join('')
  const groups = model.groups.map((group, index) => {
    const tools = group.tools.map(item => toolRow(item, rtl, true)).join('')
    const open = group.open
    return `<section data-tool-group="true" data-show="block" data-size="${group.size}" data-group-label="${escapeHtml(group.label)}" aria-labelledby="m-group-${index}" class="xp-xh-phone-group">
          <h3 id="m-group-${index}" class="xp-xh-h2 xp-bp-fs-15">
            <button type="button" data-home-action="toggle-group" data-user-open="${open ? 'true' : 'false'}" aria-expanded="${open ? 'true' : 'false'}" aria-controls="m-group-tools-${index}" class="xp-xh-phone-group-btn xp-bp-fs-15">
              <span class="xp-xh-flex-1">${escapeHtml(group.label)}</span>
              <span data-group-count="true" data-rest="${escapeHtml(group.countText)}" class="xp-bp-fs-12 xp-xh-fw-500 xp-xh-color-muted xp-bp-num">${escapeHtml(group.countText)}</span>
              <svg aria-hidden="true" width="18" height="18" viewBox="0 0 24 24" fill="none" stroke="light-dark(#475467,var(--xp-text-secondary,#475467))" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" class="${open ? 'xp-xh-flex-none xp-xh-rot-180' : 'xp-xh-flex-none'}"><path d="M6 9l6 6 6-6"></path></svg>
            </button>
          </h3>
          <ul id="m-group-tools-${index}" data-tool-panel="true" class="${open ? 'xp-xh-phone-group-panel xp-xh-phone-group-panel--open' : 'xp-xh-phone-group-panel'}">${tools}</ul>
        </section>`
  }).join('')
  const brand = rtl
    ? `<bdi dir="ltr" class="xp-bp-mono xp-bp-fs-17 xp-xh-fw-500 xp-xh-color-accent">xPanel</bdi>`
    : `<span class="xp-bp-mono xp-bp-fs-17 xp-xh-fw-500 xp-xh-color-accent">xPanel</span>`
  const filterClass = rtl ? 'xp-xh-filter-input xp-xh-filter-input--rtl xp-bp-fs-16' : 'xp-xh-filter-input xp-bp-fs-16'
  return `<div class="xp-board-port xp-xh-phone-root" data-home-phone="true" data-locale="${locale}"${rtl ? ' dir="rtl"' : ''}>
  <style>${PORT_CSS}</style>
  <header class="xp-xh-phone-header">
    <button type="button" id="xpanel-home-menu" data-home-action="open-menu" aria-label="${t('Open navigation')}" aria-expanded="false" aria-controls="m-drawer" class="xp-xh-phone-menu-btn"><svg aria-hidden="true" width="20" height="20" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round"><path d="M4 7h16M4 12h16M4 17h16"></path></svg></button>
    <a href="/home" class="xp-xh-phone-brand">${`<span aria-hidden="true" class="xp-xh-brand-mark--sm xp-bp-mono xp-bp-fs-15">x</span>`}${brand}</a>
    <span class="xp-xh-flex-1"></span>
    ${model.signOutLabel ? `<button type="button" data-action="logout" class="xp-xh-logout xp-xh-logout--phone xp-bp-fs-13">${escapeHtml(model.signOutLabel)}</button>` : ''}
    ${homeUserMenu(model, 'xp-home-phone')}
  </header>
  <main tabindex="-1" data-home-main="phone" class="xp-xh-phone-main">
    ${model.actionHtml}
    <div class="xp-xh-phone-intro">${title}<p class="xp-xh-lede xp-bp-fs-13 ${rtl ? 'xp-xh-lh-17' : 'xp-xh-lh-16'}">${model.ledeHtml}</p></div>
    <div class="xp-xh-rel">
      <label for="m-filter" class="xp-xh-sr-only">${t('Filter tools')}</label>
      ${searchIcon}
      <input id="m-filter" type="search"${rtl ? ' dir="auto"' : ''} autocomplete="off" placeholder="${t('Find a tool')}" aria-describedby="m-filter-count" class="${filterClass}">
    </div>
    <section aria-labelledby="m-usage-title"${model.metricsUnavailable ? ' data-resource-metrics="unavailable"' : ''} class="xp-xh-phone-usage">
      <div class="xp-xh-usage-head">
        <h2 id="m-usage-title" class="xp-xh-h2 xp-bp-fs-15">${t('Usage')}</h2>
        <a data-usage-link="true" href="/resources" class="xp-xh-usage-link xp-bp-fs-13">${t('All limits')}</a>
      </div>
      <ul tabindex="0" aria-label="${t('Usage meters, scroll sideways for more')}" class="xp-xh-phone-meter-list">${meters}</ul>
    </section>
    <div class="xp-xh-phone-tools-head">
      <h2 class="xp-xh-h2 xp-bp-fs-15">${t('Tools')}</h2>
      <span id="m-filter-count" role="status" data-rest="${escapeHtml(model.countText)}" class="xp-bp-fs-12 xp-xh-color-muted xp-bp-num">${escapeHtml(model.countText)}</span>
    </div>
    <div data-tool-section="true" class="xp-xh-phone-groups">${groups}</div>
    <div class="xp-xh-phone-footer">${homeControls(model)}${langLinks(locale, true)}</div>
  </main>
  <div id="xpanel-home-drawer-host" hidden></div>
  ${drawerHtml(model)}
</div>`
}

export const HOME_SOURCE = `
(function () {
  ${HOME_TOOL_MATCHING_FUNCTIONS}
  var wireFilter = function (inputId, countId, rootSel, phone, peerId) {
    var input = document.getElementById(inputId)
    var peer = peerId ? document.getElementById(peerId) : null
    var count = document.getElementById(countId)
    var root = document.querySelector(rootSel)
    if (!input || !root) return
    var rtl = root.getAttribute('dir') === 'rtl'
    var update = function () {
      if (peer) peer.value = input.value
      var raw = input.value.trim()
      var q = normalizeHomeToolQuery(raw)
      var groups = root.querySelectorAll('[data-tool-group]')
      var shown = 0
      var total = 0
      for (var i = 0; i < groups.length; i++) {
        var group = groups[i]
        var size = Number(group.getAttribute('data-size') || '0')
        total += size
        var label = group.getAttribute('data-group-label') || ''
        var tools = group.querySelectorAll('[data-tool]')
        var hits = 0
        for (var j = 0; j < tools.length; j++) {
          var tool = tools[j]
          var keys = tool.getAttribute('data-tool-keys') || ''
          var hit = homeToolMatches(q, label, keys)
          tool.hidden = !hit
          if (hit) hits += 1
        }
        group.hidden = !hits
        if (hits) shown += hits
        var badge = group.querySelector('[data-group-count]')
        if (badge) badge.textContent = q === '' ? (badge.getAttribute('data-rest') || '') : xpT('{hits} of {size}', { hits: hits, size: size })
        if (phone) {
          var panel = group.querySelector('[data-tool-panel]')
          var toggle = group.querySelector('[data-home-action="toggle-group"]')
          var remembered = toggle && toggle.getAttribute('data-user-open') === 'true'
          var expand = q !== '' ? hits > 0 : remembered
          if (panel) panel.classList.toggle('xp-xh-phone-group-panel--open', !!expand)
          if (toggle) {
            toggle.setAttribute('aria-expanded', expand ? 'true' : 'false')
            var chev = toggle.querySelector('svg')
            if (chev) chev.classList.toggle('xp-xh-rot-180', !!expand)
          }
        }
      }
      if (count) {
        if (q === '') count.textContent = count.getAttribute('data-rest') || ''
        // The approved LTR phone board shortens the count; the RTL phone board keeps the full sentence.
        else if (phone && !rtl) count.textContent = xpT('{shown} of {total} match', { shown: shown, total: total })
        else count.textContent = xpT('{shown, plural, one {# of {total} tools matches} other {# of {total} tools match}}', { shown: shown, total: total })
      }
      var empty = root.querySelector('[data-tool-empty]')
      var slot = root.querySelector('[data-tool-section]')
      if (!empty && slot && q && shown === 0) {
        empty = document.createElement('div')
        empty.setAttribute('data-tool-empty', 'true')
        empty.className = phone ? 'xp-xh-tool-empty xp-xh-tool-empty--phone' : 'xp-xh-tool-empty'
        if (!phone) {
          var icon = document.createElementNS('http://www.w3.org/2000/svg', 'svg')
          icon.setAttribute('aria-hidden', 'true')
          icon.setAttribute('width', '40')
          icon.setAttribute('height', '40')
          icon.setAttribute('viewBox', '0 0 24 24')
          icon.setAttribute('fill', 'none')
          icon.setAttribute('stroke', 'light-dark(#5D6B7E,var(--xp-text-muted,#5D6B7E))')
          icon.setAttribute('stroke-width', '1.6')
          icon.setAttribute('stroke-linecap', 'round')
          var path = document.createElementNS('http://www.w3.org/2000/svg', 'path')
          path.setAttribute('d', 'M4 11a7 7 0 1 0 14 0a7 7 0 1 0-14 0M20 20l-4-4')
          icon.appendChild(path)
          empty.appendChild(icon)
        }
        var heading = document.createElement('h3')
        heading.className = phone ? 'xp-xh-h2 xp-bp-fs-15' : 'xp-xh-h2 xp-bp-fs-16'
        var queryNode = rtl ? document.createElement('bdi') : document.createElement('span')
        queryNode.setAttribute('data-empty-query', 'true')
        // The query node replaces a marker, so the translation decides where the query sits.
        var marker = '\\u0001'
        var around = xpT('No tool matches “{query}”', { query: marker }).split(marker)
        heading.appendChild(document.createTextNode(around[0] || ''))
        heading.appendChild(queryNode)
        heading.appendChild(document.createTextNode(around[1] || ''))
        var copy = document.createElement('p')
        copy.className = 'xp-xh-empty-copy xp-bp-fs-13 ' + (phone ? 'xp-xh-lh-16' : (rtl ? 'xp-xh-lh-17 xp-xh-copy-narrow' : 'xp-xh-lh-16 xp-xh-copy-narrow'))
        empty.appendChild(heading)
        empty.appendChild(copy)
        slot.appendChild(empty)
      }
      if (empty) {
        empty.hidden = !(q && shown === 0)
        var query = empty.querySelector('[data-empty-query]')
        var body = empty.querySelector('p')
        if (query) query.textContent = raw
        if (body) body.textContent = phone
          ? (xpT('Clear the field or try a shorter word, such as “mail”.'))
          : (xpT('Clear the field or try a shorter word, such as “mail”. Tools that your plan’s feature list hides do not appear here.'))
      }
    }
    input.addEventListener('input', update)
    if (peer) peer.addEventListener('input', function () { input.value = peer.value; update() })
  }
  wireFilter('tool-filter', 'tool-filter-count', '[data-home-desktop]', false, 'home-header-search')
  wireFilter('m-filter', 'm-filter-count', '[data-home-phone]', true)
  var homeOverlay = null
  var lastHomeFocus = null
  var homeFocusSelector = 'a[href], button:not([disabled]), input:not([disabled]):not([type="hidden"]), select:not([disabled]), textarea:not([disabled]), details > summary:first-of-type, [tabindex], [contenteditable="true"]'
  var visibleHomeElement = function (element) {
    if (!element || !element.isConnected || element.closest('[hidden], [inert]') || !element.getClientRects().length) return false
    if (typeof element.checkVisibility === 'function' && !element.checkVisibility()) return false
    var visibility = window.getComputedStyle(element).visibility
    return visibility !== 'hidden' && visibility !== 'collapse'
  }
  var homeFocusTargets = function (drawer) {
    return Array.prototype.filter.call(drawer.querySelectorAll(homeFocusSelector), function (element) {
      return element.tabIndex >= 0 && !element.matches(':disabled') && visibleHomeElement(element)
    })
  }
  var otherHomeModal = function () {
    return Array.prototype.find.call(document.querySelectorAll('dialog[open], [role="dialog"][aria-modal="true"]'), function (element) {
      if (homeOverlay && element === homeOverlay.drawer) return false
      return !element.closest('[hidden]') && element.getClientRects().length &&
        window.getComputedStyle(element).visibility !== 'hidden' &&
        (element.matches('dialog[open]') || !element.closest('[inert]'))
    })
  }
  var focusHomeDrawer = function () {
    if (!homeOverlay || otherHomeModal()) return
    var targets = homeFocusTargets(homeOverlay.drawer)
    var link = targets.find(function (element) { return element.tagName === 'A' })
    ;(link || targets[0] || homeOverlay.drawer).focus({ preventScroll: true })
  }
  var closeHomeMenu = function (restoreFocus) {
    var state = homeOverlay
    if (!state) return
    var ownedFocus = state.host.contains(document.activeElement) || document.activeElement === document.body
    homeOverlay = null
    state.host.hidden = true
    state.trigger.setAttribute('aria-expanded', 'false')
    state.inert.forEach(function (previous) {
      if (previous.value === null) previous.element.removeAttribute('inert')
      else previous.element.setAttribute('inert', previous.value)
    })
    state.scroll.forEach(function (previous) {
      previous.values.forEach(function (property) { previous.element.style.removeProperty(property.name) })
      previous.values.forEach(function (property) {
        if (property.value) previous.element.style.setProperty(property.name, property.value, property.priority)
      })
    })
    if (restoreFocus && ownedFocus && !otherHomeModal() && visibleHomeElement(state.trigger)) state.trigger.focus({ preventScroll: true })
  }
  var openHomeMenu = function (trigger) {
    if (homeOverlay || window.innerWidth > 800 || !visibleHomeElement(trigger) || otherHomeModal()) return
    var host = document.getElementById('xpanel-home-drawer-host')
    var template = document.getElementById('xpanel-home-drawer')
    if (!host || !template || !template.content) return
    if (!host.firstElementChild) host.appendChild(template.content.cloneNode(true))
    var drawer = host.querySelector('#m-drawer')
    if (!drawer) return
    var state = { host: host, drawer: drawer, trigger: trigger, inert: [], scroll: [] }
    host.hidden = false
    trigger.setAttribute('aria-expanded', 'true')
    // Save and restore sibling state at each ancestor, as with the shared shell overlays.
    var current = host
    while (current.parentElement) {
      Array.prototype.forEach.call(current.parentElement.children, function (sibling) {
        if (sibling === current) return
        state.inert.push({ element: sibling, value: sibling.getAttribute('inert') })
        sibling.setAttribute('inert', '')
      })
      current = current.parentElement
      if (current === document.body) break
    }
    ;[document.body, document.documentElement, trigger.closest('[data-home-phone]')].forEach(function (element) {
      if (!element) return
      var values = ['overflow', 'overflow-x', 'overflow-y'].map(function (name) {
        return { name: name, value: element.style.getPropertyValue(name), priority: element.style.getPropertyPriority(name) }
      })
      state.scroll.push({ element: element, values: values })
      element.style.setProperty('overflow', 'hidden', 'important')
    })
    homeOverlay = state
    focusHomeDrawer()
  }
  var syncHomeMain = function () {
    var desktop = document.querySelector('[data-home-main="desktop"]')
    var phone = document.querySelector('[data-home-main="phone"]')
    var active = window.innerWidth <= 800 ? phone : desktop
    ;[desktop, phone].forEach(function (element) { if (element && element.id === 'main-content') element.removeAttribute('id') })
    if (active) active.id = 'main-content'
  }
  syncHomeMain()
  document.addEventListener('keydown', function (event) {
    if (!homeOverlay || event.isComposing || otherHomeModal()) return
    // Release the home sheet before the shared client opens its command palette.
    if ((event.ctrlKey || event.metaKey) && event.key.toLowerCase() === 'k') { closeHomeMenu(true); return }
    event.stopPropagation()
    if (event.key === 'Escape') { event.preventDefault(); closeHomeMenu(true); return }
    if (event.key !== 'Tab') return
    var targets = homeFocusTargets(homeOverlay.drawer)
    var first = targets[0], last = targets[targets.length - 1], focused = document.activeElement
    if (!first) { event.preventDefault(); homeOverlay.drawer.focus({ preventScroll: true }) }
    else if (event.shiftKey && (focused === first || focused === homeOverlay.drawer || !homeOverlay.drawer.contains(focused))) { event.preventDefault(); last.focus({ preventScroll: true }) }
    else if (!event.shiftKey && (focused === last || !homeOverlay.drawer.contains(focused))) { event.preventDefault(); first.focus({ preventScroll: true }) }
  }, true)
  document.addEventListener('focusin', function (event) {
    if (event.target.closest && event.target.closest('[data-board-port="xpanel-home"]')) lastHomeFocus = event.target
    if (homeOverlay && !homeOverlay.drawer.contains(event.target) && !otherHomeModal()) focusHomeDrawer()
  })
  window.addEventListener('resize', function () {
    var focused = document.activeElement
    if (focused === document.body && lastHomeFocus && !visibleHomeElement(lastHomeFocus)) focused = lastHomeFocus
    var wasHome = focused && focused.closest && focused.closest('[data-board-port="xpanel-home"]')
    syncHomeMain()
    if (window.innerWidth > 800) closeHomeMenu(false)
    if (wasHome && !visibleHomeElement(focused) && !otherHomeModal()) {
      var main = document.getElementById('main-content')
      if (visibleHomeElement(main)) main.focus({ preventScroll: true })
    }
  })
  window.addEventListener('pagehide', function () { closeHomeMenu(false) })
  document.addEventListener('click', function (event) {
    var target = event.target
    if (!target || !target.closest) return
    var navigation = target.closest('a[href]')
    if (homeOverlay && navigation && homeOverlay.drawer.contains(navigation)) closeHomeMenu(false)
    var button = target.closest('[data-home-action]')
    if (!button) return
    var action = button.getAttribute('data-home-action')
    if (action === 'toggle-group') {
      var panel = document.getElementById(button.getAttribute('aria-controls') || '')
      var nextOpen = button.getAttribute('data-user-open') !== 'true'
      button.setAttribute('data-user-open', nextOpen ? 'true' : 'false')
      var phoneRoot = button.closest('[data-home-phone]')
      var phoneInput = phoneRoot ? phoneRoot.querySelector('#m-filter') : null
      var filtering = !!(phoneInput && phoneInput.value.trim())
      var show = filtering ? true : nextOpen
      button.setAttribute('aria-expanded', show ? 'true' : 'false')
      if (panel) panel.classList.toggle('xp-xh-phone-group-panel--open', !!show)
      var chevron = button.querySelector('svg')
      if (chevron) chevron.classList.toggle('xp-xh-rot-180', !!show)
    }
    if (action === 'open-menu') openHomeMenu(button)
    if (action === 'close-menu') closeHomeMenu(true)
  })
})()
`
export const HOME_SCRIPT = pageScriptTag(pageScript('xpanel-home', HOME_SOURCE), 'xpanel-home-client')

const RESPONSIVE_CSS = `.xp-home-phone-only{display:none}.xp-home-phone-only > [data-home-phone]{width:100%;min-inline-size:0;max-inline-size:100%}@media (max-width:800px){.xp-home-desk-only{display:none}.xp-home-phone-only{display:block}}`

export const renderXpanelHome = (model: { desktop: HomeDesktopModel; phone: HomePhoneModel }): string =>
  `<div data-board-port="xpanel-home"><style>${RESPONSIVE_CSS}</style><div class="xp-home-desk-only">${renderDesktop(model.desktop)}</div><div class="xp-home-phone-only">${renderPhone(model.phone)}</div>${HOME_SCRIPT}</div>`
