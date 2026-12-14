import { classicMailClientTemplates } from './mail-client-templates.ts'
import { LOCALES, localeDirection, translator, type Locale, type MessageValues } from '../i18n.ts'
import { MAIL_COMPOSE_EDITOR_SCRIPT, mailComposeEditorCopy } from '../mail-compose-editor-client.ts'
import { escapeHtml, renderAsyncActionState, type AsyncActionBannerProps } from '../tokens.ts'
import { renderLiveUpdatesIndicator, renderPageSearchButton, renderMobileNavToggle, renderMobileNavClose, renderMobileNavBackdrop } from '../shell.ts'
import { formatMailboxQuota } from './mail-truth.ts'
import { addressList, chipOf } from '../models/mail.ts'
import {renderMailVacationWorkspace} from './xmail-vacation.ts'

export const MONO = "'IBM Plex Mono', monospace"
const FONT_EN = "'IBM Plex Sans', sans-serif"
const FONT_AR = "sans-serif"
const FILTERS_ROUTE = '/mail/settings/filters'
const PORT_CSS = `.xp-board-port{line-height:normal;font-size:16px;font-kerning:auto;font-feature-settings:normal;font-synthesis:weight style small-caps;-webkit-font-smoothing:antialiased}
.xp-board-port a{color:light-dark(#1D5BD6,var(--xp-accent))}.xp-board-port a:hover{color:light-dark(#1546A8,var(--xp-accent-hover))}
.xp-board-port :focus-visible{outline:2px solid light-dark(#1D5BD6,var(--xp-accent));outline-offset:2px}
.xp-board-port :is([data-mail-format],[data-mail-action],nav a){transition:background-color 140ms ease-out,border-color 140ms ease-out,color 140ms ease-out}
.xp-board-port[data-board-port="xmail-compose"] [data-mail-format]:hover:not([aria-pressed="true"]){background:light-dark(#EEF0F3,var(--xp-bg-surface))}
.xp-board-port nav a:not([aria-current="page"]):hover{background:light-dark(#F3F7FE,var(--xp-bg-elevated))}
@media(prefers-reduced-motion:reduce){.xp-board-port :is([data-mail-format],[data-mail-action],nav a){transition:none}}
.xp-board-port p{max-inline-size:none}
:where(.xp-mc-shell){min-height:100vh;display:flex;flex-direction:column;background:light-dark(#F5F6F8,var(--xp-bg-canvas));font-family:${FONT_EN};color:light-dark(#101828,var(--xp-text-primary))}
:where(.xp-mc-shell[dir="rtl"]){font-family:${FONT_AR}}
:where(.xp-mc-header){display:flex;flex-wrap:wrap;align-items:center;gap:12px 16px;padding:12px 24px;background:light-dark(#FFFFFF,var(--xp-bg-surface));border-bottom:1px solid light-dark(#E2E6EC,var(--xp-border))}
:where(.xp-mc-brand){display:flex;align-items:center;gap:10px;min-height:44px;text-decoration:none}
:where(.xp-mc-brand__mark){width:36px;height:36px;border-radius:8px;background:light-dark(#0E7A4E,var(--xp-status-ok-fg));color:light-dark(#FFFFFF,var(--xp-text-on-accent));display:flex;align-items:center;justify-content:center;font-family:${MONO};font-size:18px;font-weight:600}
:where(.xp-mc-brand__name){font-family:${MONO};font-size:17px;font-weight:500;color:light-dark(#0E7A4E,var(--xp-status-ok-fg))}
:where(.xp-mc-search){flex:1 1 280px;max-width:520px;position:relative;display:flex;align-items:center;margin:0}
:where(.xp-mc-search svg){position:absolute;inset-inline-start:12px}
:where(.xp-mc-search input[type="search"]){width:100%;min-height:44px;padding-inline:38px 12px;border-radius:8px;border:1px solid light-dark(#D0D5DD,var(--xp-text-muted));background:light-dark(#FFFFFF,var(--xp-bg-surface));font-family:inherit;font-size:14px;color:light-dark(#101828,var(--xp-text-primary))}
:where(.xp-mc-spacer){flex:1 1 0;min-width:0}
:where(.xp-mc-mailbox){display:flex;align-items:center;gap:8px;min-width:0}
:where(.xp-mc-mailbox__addr){font-family:${MONO};font-size:13px;color:light-dark(#101828,var(--xp-text-primary))}
:where(.xp-mc-quota-head){display:flex;flex-direction:column;gap:4px;min-width:150px}
:where(.xp-mc-quota-head__meta){display:flex;flex-direction:column;gap:4px;font-size:12px}
:where(.xp-mc-quota-head__label){font-weight:600;color:light-dark(#344054,var(--xp-text-secondary))}
:where(.xp-mc-quota-head__val){color:light-dark(#475467,var(--xp-text-secondary));font-variant-numeric:tabular-nums}
:where(.xp-mc-bar){height:6px;border-radius:3px;background:light-dark(#E9ECF1,var(--xp-bg-elevated));overflow:hidden}
:where(.xp-mc-bar__fill){height:6px;background:light-dark(#1D5BD6,var(--xp-accent));border-radius:3px}
:where(.xp-mc-bar--sm){display:block;height:4px;border-radius:2px;background:light-dark(#E9ECF1,var(--xp-bg-elevated));overflow:hidden;max-width:320px}
:where(.xp-mc-bar--sm .xp-mc-bar__fill){display:block;height:4px;border-radius:2px}
:where(.xp-mc-header-link){display:inline-flex;align-items:center;justify-content:center;min-height:44px;min-width:44px;padding:0 10px;color:light-dark(#1D5BD6,var(--xp-accent));text-decoration:none}
:where(.xp-mc-signout){min-height:44px;padding:0 14px;border-radius:8px;border:1px solid light-dark(#D0D5DD,var(--xp-text-muted));background:light-dark(#FFFFFF,var(--xp-bg-surface));color:light-dark(#101828,var(--xp-text-primary));font-family:inherit;font-size:14px;font-weight:600}
:where(.xp-mc-body){flex:1 1 auto;display:flex;flex-wrap:wrap;align-items:stretch}
:where(.xp-mc-sidebar){flex:1 1 200px;max-width:100%;background:light-dark(#FFFFFF,var(--xp-bg-surface));border-inline-end:1px solid light-dark(#E2E6EC,var(--xp-border));padding:16px 12px;display:flex;flex-direction:column;gap:18px}
:where(.xp-mc-compose-cta){min-height:44px;display:flex;align-items:center;justify-content:center;gap:8px;padding:0 16px;border-radius:8px;border:1px solid light-dark(#1D5BD6,var(--xp-accent));background:light-dark(#1546A8,var(--xp-accent-hover));color:light-dark(#FFFFFF,var(--xp-text-on-accent));font-size:14px;font-weight:600;text-decoration:none}
:where(.xp-mc-nav-list){list-style:none;margin:0;padding:0;display:flex;flex-direction:column;gap:2px}
:where(.xp-mc-nav-section){display:flex;flex-direction:column;gap:2px}
:where(.xp-mc-nav-section--sep){padding-top:14px;border-top:1px solid light-dark(#EEF0F3,var(--xp-border))}
:where(.xp-mc-nav-label){font-size:11px;font-weight:600;color:light-dark(#5D6B7E,var(--xp-text-muted));padding:0 12px 4px}
:where(.xp-mc-nav-link){display:flex;align-items:center;gap:10px;min-height:44px;padding:0 12px;border-radius:8px;font-size:14px;color:light-dark(#344054,var(--xp-text-secondary));text-decoration:none}
:where(.xp-mc-nav-link--current){font-weight:600;color:light-dark(#1D5BD6,var(--xp-accent));background:light-dark(#E8EFFD,var(--xp-accent-soft))}
:where(.xp-mc-nav-link--setting){justify-content:space-between}
:where(.xp-mc-nav-link__text){flex:1 1 auto}
:where(.xp-mc-nav-meta){font-size:12px;color:light-dark(#475467,var(--xp-text-secondary))}
:where(.xp-mc-count-pill){min-width:24px;padding:1px 8px;border-radius:999px;background:light-dark(#1D5BD6,var(--xp-accent));color:light-dark(#FFFFFF,var(--xp-text-on-accent));font-size:12px;font-weight:600;text-align:center;font-variant-numeric:tabular-nums}
:where(.xp-mc-count-muted){font-size:12px;color:light-dark(#475467,var(--xp-text-secondary));font-variant-numeric:tabular-nums}
:where(.xp-mc-count-strong){font-size:12px;font-weight:600;color:light-dark(#344054,var(--xp-text-secondary));font-variant-numeric:tabular-nums}
:where(.xp-mc-main){flex:4.236 1 740px;min-width:0;padding:24px 24px 52px;display:flex;flex-wrap:wrap;gap:26px;align-items:stretch;container-type:inline-size}
:where(.xp-mc-card-editor){flex:1.618 1 0;min-width:min(100%,460px);display:flex;flex-direction:column;border-radius:12px;border:1px solid light-dark(#E2E6EC,var(--xp-border));background:light-dark(#FFFFFF,var(--xp-bg-surface))}
:where(.xp-mc-editor-head){display:flex;flex-wrap:wrap;align-items:center;justify-content:space-between;gap:12px;padding:16px 24px;border-bottom:1px solid light-dark(#EEF0F3,var(--xp-border))}
:where(.xp-mc-editor-head__title-group){display:flex;flex-direction:column;gap:2px}
:where(.xp-mc-breadcrumb){display:inline-flex;align-items:center;min-height:44px;min-width:44px;font-size:12px;color:light-dark(#475467,var(--xp-text-secondary))}
:where(.xp-mc-editor-title){margin:0;font-size:20px;font-weight:600}
:where(.xp-mc-saved-status){display:inline-flex;align-items:center;gap:6px;font-size:12px;color:light-dark(#475467,var(--xp-text-secondary))}
:where(.xp-mc-fields){display:flex;flex-direction:column;padding:8px 24px 0}
:where(.xp-mc-field-row){display:grid;grid-template-columns:minmax(0,1fr);gap:8px;padding:8px 0;border-bottom:1px solid light-dark(#EEF0F3,var(--xp-border))}
:where(.xp-mc-field-label){display:block;padding-inline:13px;font-size:13px;font-weight:600;color:light-dark(#344054,var(--xp-text-secondary))}
:where(.xp-mc-field-label--body){margin-bottom:8px}
:where(.xp-mc-select){text-align:left;flex:1 1 260px;min-width:0;min-height:44px;padding:0 12px;border-radius:8px;border:1px solid var(--xp-control-edge,#808b9c);background-color:light-dark(#FFFFFF,var(--xp-bg-surface));font-family:inherit;font-size:14px;color:light-dark(#101828,var(--xp-text-primary))}
:where(.xp-mc-input){text-align:left;flex:1 1 260px;min-width:0;min-height:44px;padding:0 12px;border-radius:8px;border:1px solid var(--xp-control-edge,#808b9c);background:light-dark(#FFFFFF,var(--xp-bg-surface));font-family:inherit;font-size:14px;color:light-dark(#101828,var(--xp-text-primary))}
:where(.xp-mc-id-tools){display:flex;flex-direction:column;gap:var(--xp-space-group,24px);padding-block:16px}
:where(.xp-mc-id-tools__btns){display:flex;flex-wrap:wrap;gap:var(--xp-space-field,16px)}
:where(.xp-mc-id-tools__status){margin:0;font-size:13px;line-height:1.6;overflow-wrap:anywhere}
:where(.xp-mc-recip-pair){display:flex;flex-wrap:wrap;column-gap:16px}
:where(.xp-mc-recip-box){min-width:0;display:flex;flex-direction:column;gap:8px}
:where(.xp-mc-recip-list){list-style:none;margin:0;padding:0;display:flex;order:1;flex-wrap:wrap;gap:6px}
:where(.xp-mc-recip-input){order:0;inline-size:100%;box-sizing:border-box;min-width:0;min-height:44px;padding:0 12px;text-align:left;border:1px solid var(--xp-control-edge,#808b9c);border-radius:8px;background:light-dark(#FFFFFF,var(--xp-bg-surface));font-family:${MONO};font-size:13px;color:light-dark(#101828,var(--xp-text-primary))}
:where([dir="rtl"] .xp-mc-select,[dir="rtl"] .xp-mc-input,[dir="rtl"] .xp-mc-recip-input,[dir="rtl"] .xp-mc-body-input){text-align:right}
:where(.xp-mc-recips-help){padding:6px 13px 0;font-size:12px;font-weight:500;color:light-dark(#5D6B7E,var(--xp-text-muted))}
:where(.xp-mc-toolbar){display:flex;flex-wrap:wrap;align-items:center;gap:4px;margin:16px 24px 0;padding:4px;border-radius:10px;border:1px solid light-dark(#E2E6EC,var(--xp-border));background:light-dark(#F8F9FB,var(--xp-bg-elevated))}
:where(.xp-mc-toolbar-sep){width:1px;height:24px;margin:0 4px;background:light-dark(#D0D5DD,var(--xp-border-strong))}
:where(.xp-mc-body-wrap){flex:1 1 auto;display:flex;flex-direction:column;padding:12px 24px 0}
:where(.xp-mc-body-input){flex:1 1 auto;min-height:300px;padding:16px 12px;text-align:left;border-radius:10px;border:1px solid var(--xp-control-edge,#808b9c);background:light-dark(#FFFFFF,var(--xp-bg-surface));font-size:14px;line-height:1.6;color:light-dark(#101828,var(--xp-text-primary));display:flex;flex-direction:column;gap:12px}
:where(.xp-mc-attach){display:flex;flex-direction:column;gap:10px;padding:20px 24px 0}
:where(.xp-mc-attach--product){gap:var(--xp-space-group,24px);padding:24px 24px 0}
:where(.xp-mc-attach__head){display:flex;flex-wrap:wrap;align-items:center;justify-content:space-between;gap:16px}
:where(.xp-mc-attach__title){margin:0;font-size:14px;font-weight:600}
:where(.xp-mc-attach__sum){font-weight:400;color:light-dark(#475467,var(--xp-text-secondary));font-variant-numeric:tabular-nums}
:where(.xp-mc-attach__btn-wrap){display:inline-flex;align-items:center;gap:8px}
:where(.xp-mc-btn-outline){display:inline-flex;align-items:center;box-sizing:border-box;min-height:44px;padding:0 14px;border-radius:8px;border:1px solid light-dark(#D0D5DD,var(--xp-text-muted));background:light-dark(#FFFFFF,var(--xp-bg-surface));color:light-dark(#101828,var(--xp-text-primary));font-family:inherit;font-size:14px;font-weight:600;text-decoration:none}
:where(.xp-mc-btn-attach){gap:8px}
:where(.xp-mc-btn-ghost){display:inline-flex;align-items:center;box-sizing:border-box;min-height:44px;padding:0 14px;border-radius:8px;border:1px solid transparent;background:transparent;color:light-dark(#1D5BD6,var(--xp-accent));font-family:inherit;font-size:14px;font-weight:600;text-decoration:none}
:where(.xp-mc-attach__list){list-style:none;margin:0;padding:0}
:where(.xp-mc-attach__list--fixture){display:flex;flex-direction:column;gap:8px}
:where(.xp-mc-attach__row){display:flex;align-items:center;gap:12px;padding:6px 6px 6px 10px;border-radius:10px;border:1px solid light-dark(#E2E6EC,var(--xp-border));background:light-dark(#FFFFFF,var(--xp-bg-surface))}
:where(.xp-mc-attach__ext){flex:none;width:34px;height:34px;border-radius:8px;background:light-dark(#EEF0F3,var(--xp-bg-elevated));color:light-dark(#344054,var(--xp-text-secondary));display:flex;align-items:center;justify-content:center;font-family:${MONO};font-size:10px;font-weight:600}
:where(.xp-mc-attach__meta){flex:1 1 auto;min-width:0;display:flex;flex-direction:column;gap:4px}
:where(.xp-mc-attach__name-row){display:flex;flex-wrap:wrap;gap:4px 10px;align-items:baseline}
:where(.xp-mc-attach__name){font-size:13px;font-weight:500;overflow-wrap:anywhere}
:where(.xp-mc-attach__state){font-size:12px;color:#5D6B7E;font-variant-numeric:tabular-nums}
:where(.xp-mc-attach__state--uploading){color:#1D5BD6}
:where(.xp-mc-attach__remove){flex:none;width:44px;height:44px;border-radius:8px;border:1px solid transparent;background:transparent;color:light-dark(#475467,var(--xp-text-secondary));display:flex;align-items:center;justify-content:center}
:where(.xp-mc-attach__help){font-size:12px;font-weight:500;color:light-dark(#5D6B7E,var(--xp-text-muted));line-height:1.6}
:where(.xp-mc-footer){display:flex;flex-wrap:wrap;align-items:center;gap:12px;margin-top:20px;padding:16px 24px;border-top:1px solid light-dark(#EEF0F3,var(--xp-border))}
:where(.xp-mc-btn-danger-text){min-height:44px;padding:0 14px;border-radius:8px;border:1px solid transparent;background:transparent;color:light-dark(#B42318,var(--xp-status-critical-fg));font-family:inherit;font-size:14px;font-weight:600}
:where(.xp-mc-draft-wrap){display:inline-flex;flex-wrap:wrap;align-items:center;gap:8px}
:where(.xp-mc-btn-draft){min-height:44px;padding:0 18px;border-radius:8px;border:1px solid light-dark(#D0D5DD,var(--xp-text-muted));background:light-dark(#FFFFFF,var(--xp-bg-surface));color:light-dark(#101828,var(--xp-text-primary));font-family:inherit;font-size:14px;font-weight:600}
:where(.xp-mc-draft-status){font-size:12px;line-height:1.6;max-inline-size:32ch;overflow-wrap:anywhere}
:where(.xp-mc-btn-send){min-height:44px;display:inline-flex;align-items:center;gap:8px;padding:0 20px;border-radius:8px;border:1px solid light-dark(#1D5BD6,var(--xp-accent));background:light-dark(#1D5BD6,var(--xp-accent));color:light-dark(#FFFFFF,var(--xp-text-on-accent));font-family:inherit;font-size:14px;font-weight:600}
:where(.xp-mc-aside){flex:1 1 0;min-width:min(100%,300px);display:flex;flex-direction:column;gap:26px}
:where(.xp-mc-card){display:flex;flex-direction:column;gap:12px;padding:20px;border-radius:12px;border:1px solid light-dark(#E2E6EC,var(--xp-border));background:light-dark(#FFFFFF,var(--xp-bg-surface))}
:where(.xp-mc-card__title){margin:0;font-size:16px;font-weight:600}
:where(.xp-mc-card__head){display:flex;justify-content:space-between;align-items:center;gap:8px;flex-wrap:wrap}
:where(.xp-mc-card__sub){font-size:12px;color:light-dark(#5D6B7E,var(--xp-text-muted))}
:where(.xp-mc-identity-dl){margin:0;display:grid;grid-template-columns:minmax(0,1fr);gap:12px;font-size:13px;line-height:1.4}
:where(.xp-mc-identity-row){display:grid;grid-template-columns:minmax(0,1fr);gap:8px;min-width:0}
:where(.xp-mc-identity-row dt){color:light-dark(#475467,var(--xp-text-secondary))}
:where(.xp-mc-identity-row dd){margin:0}
:where(.xp-mc-identity-dd-wrap){margin:0;overflow-wrap:anywhere}
:where(.xp-mc-identity-addr){margin:0;min-width:0;font-family:${MONO};overflow-wrap:anywhere}
:where(.xp-mc-storage-quota){font-size:13px;color:light-dark(#475467,var(--xp-text-secondary));font-variant-numeric:tabular-nums}
:where(.xp-mc-end-row){display:flex;justify-content:flex-end}
:where(.xp-mc-end-row--wrap){gap:8px;flex-wrap:wrap}
:where(.xp-mc-muted-note){margin:0;font-size:13px;line-height:1.4;color:light-dark(#5D6B7E,var(--xp-text-muted))}
:where(.xp-mc-rules-list){list-style:none;margin:0;padding:0;display:flex;flex-direction:column;gap:8px}
:where(.xp-mc-rule-item){display:flex;gap:10px;padding:10px 12px;border-radius:10px;border:1px solid light-dark(#E2E6EC,var(--xp-border));font-size:13px;line-height:1.4}
:where(.xp-mc-rule-num){flex:none;width:22px;height:22px;border-radius:50%;background:light-dark(#EEF0F3,var(--xp-bg-elevated));color:light-dark(#344054,var(--xp-text-secondary));display:flex;align-items:center;justify-content:center;font-size:12px;font-weight:600}
:where(.xp-mc-rule-code){font-family:${MONO}}
:where(.xp-mc-rule-strong){font-weight:600}
:where(.xp-mc-draft-p){margin:0;max-width:68ch}
:where(.xp-mc-draft-p--pre){white-space:pre-wrap}
:where([dir="rtl"] .xp-mc-draft-p){margin:0 0 0 auto}
:where(.xp-mc-fixture-ol){margin:0;padding-inline-start:22px;max-width:68ch;display:flex;flex-direction:column;gap:4px}
:where(.xp-mc-fixture-sig){margin:0;color:#475467;font-size:13px}
:where(.xp-mc-fixture-quote){margin:4px 0 0;padding-inline-start:14px;border-inline-start:3px solid #D0D5DD;color:#475467;font-size:13px;max-width:68ch}
:where(.xp-mc-fixture-quote__hdr){margin:0 0 6px}
:where(.xp-mc-fixture-quote__p){margin:0}
:where(.xp-mc-spf-pill){display:inline-flex;align-items:center;gap:6px;padding:2px 8px;border-radius:999px;background:#E7F5EE;color:#0E7A4E;font-size:12px;font-weight:600}
:where(.xp-mc-spf-dot){width:6px;height:6px;border-radius:50%;background:#0E7A4E}
${Array.from({ length: 101 }, (_, i) => `:where(.xp-bp-pct-${i}){width:${i}%}`).join('')}
@media(min-width:960px){html body .xp-board-port[data-mail-layout="reference"] [data-xp-sidebar]{flex:0 0 200px;inline-size:200px;position:static;block-size:auto;overflow:visible}}
html body .xp-board-port [data-mail-recip-box] > ul:empty{display:none}
.xp-board-port[data-board-port="xmail-compose"] [data-compose-attachment-list]{display:flex;flex-direction:column;gap:var(--xp-space-field,16px)}
.xp-board-port[data-board-port="xmail-compose"] [data-compose-attachment-list]:empty{display:none}
.xp-board-port[data-board-port="xmail-compose"] :is([data-mail-recip="cc"],[data-mail-recip="bcc"]){flex:1 1 240px;min-width:0}
/* The quota companion only balances the side column; stacked on one column it would repeat the header quota. */
@container (max-width:785px){html body .xp-board-port[data-board-port="xmail-compose"] section[aria-labelledby="storage-title"]{display:none}}
.xp-mail-vacation-fields{display:grid;grid-template-columns:repeat(auto-fit,minmax(min(100%,160px),1fr));gap:var(--xp-space-field,16px)}
.xp-mail-vacation-field{display:flex;flex-direction:column;gap:var(--xp-space-label,8px);min-inline-size:0}
.xp-mail-vacation-field label{font-size:13px;font-weight:600;color:var(--xp-text-secondary,#344054)}
.xp-mail-vacation-field input{inline-size:100%;min-inline-size:0;min-block-size:44px;box-sizing:border-box;padding:8px 12px;border:1px solid var(--xp-control-edge,#808b9c);border-radius:8px;background:var(--xp-bg-surface,#FFFFFF);color:var(--xp-text-primary,#101828);font:inherit}
.xp-mail-vacation-preview{margin:0;max-inline-size:100%;white-space:pre-wrap;overflow-wrap:anywhere;padding:var(--xp-space-field,16px);border-radius:8px;background:#0E1726;color:#E6EDF7;font:12px/1.6 'IBM Plex Mono',monospace}
html body .xp-board-port[data-board-port="xmail-compose"] [data-mail-recip-input]:read-only{background-color:light-dark(#F2F4F7,var(--xp-bg-subtle))}
.xp-board-port[data-board-port="xmail-compose"][data-locale="ar"] [data-mail-recip-input]::placeholder{font-family:sans-serif}
html body .xp-board-port[data-board-port="xmail-compose"] #compose-from{appearance:none;line-height:24px;padding-inline-end:28px;background-image:linear-gradient(45deg,transparent 50%,currentColor 50%),linear-gradient(135deg,currentColor 50%,transparent 50%);background-position:right 16px center,right 12px center;background-size:4px 4px;background-repeat:no-repeat}
/* The sender follows its option text (an address or a localized sentence); the arrow stays on the left in RTL pages. */
html[dir="rtl"] .xp-board-port[data-board-port="xmail-compose"] #compose-from{padding-left:28px;padding-right:12px;background-position:left 12px center,left 16px center}
@media(forced-colors:active){html body .xp-board-port[data-board-port="xmail-compose"] #compose-from{appearance:auto;background-image:none;padding-inline:12px}}
@media(max-width:959px){html body .xp-board-port[data-board-port="xmail-compose"] :is(input:not([type="hidden"]),select,[contenteditable="true"]){font-size:16px}}
.xp-board-port[data-board-port="xmail-compose"] [data-mail-format]{width:44px;height:44px;border-radius:8px;border:1px solid transparent;background:transparent;color:light-dark(#344054,var(--xp-text-secondary));display:flex;align-items:center;justify-content:center}
.xp-board-port[data-board-port="xmail-compose"] [data-mail-format][aria-pressed="true"]{border-color:light-dark(#C7D7F8,var(--xp-accent-border));background:light-dark(#E8EFFD,var(--xp-accent-soft));color:light-dark(#1D5BD6,var(--xp-accent))}
.xp-board-port[data-board-port="xmail-compose"] .xp-mail-chip{display:inline-flex;align-items:center;gap:6px;min-height:32px;padding:0 2px 0 10px;border-radius:999px;background:light-dark(#EEF0F3,var(--xp-bg-elevated));border:1px solid light-dark(#EEF0F3,var(--xp-border));font-size:13px;color:light-dark(#101828,var(--xp-text-primary));max-width:100%}
.xp-board-port[data-board-port="xmail-compose"] .xp-mail-chip[data-invalid="true"]{background:light-dark(#FEF3F2,var(--xp-status-critical-bg));border-color:light-dark(#F4B8B2,var(--xp-status-critical-border))}
.xp-board-port[data-board-port="xmail-compose"] .xp-mail-chip__name{font-weight:500;white-space:nowrap}
.xp-board-port[data-board-port="xmail-compose"] .xp-mail-chip__addr{font-family:'IBM Plex Mono',monospace;font-size:12px;color:light-dark(#101828,var(--xp-text-primary));overflow-wrap:anywhere}
.xp-board-port[data-board-port="xmail-compose"] .xp-mail-chip[data-invalid="true"] .xp-mail-chip__addr,.xp-board-port[data-board-port="xmail-compose"] .xp-mail-chip__warn{color:light-dark(#B42318,var(--xp-status-critical-fg))}
.xp-board-port[data-board-port="xmail-compose"] .xp-mail-chip__warn{font-size:12px;font-weight:600;white-space:nowrap}
.xp-board-port[data-board-port="xmail-compose"] .xp-mail-chip__remove{flex:none;width:44px;height:44px;border-radius:50%;border:none;background:transparent;color:light-dark(#475467,var(--xp-text-secondary));display:flex;align-items:center;justify-content:center}
.xp-board-port[data-board-port="xmail-compose"] [data-mail-feedback]:not([hidden]){margin:16px 24px 0;display:flex;gap:10px;padding:12px 14px;border-radius:10px;border:1px solid light-dark(#F4B8B2,var(--xp-status-critical-border));background:light-dark(#FEF3F2,var(--xp-status-critical-bg));font-size:13px;line-height:1.6}
.xp-board-port[data-board-port="xmail-compose"] [data-mail-feedback][data-tone="ok"]{border-color:light-dark(#A6DCC3,var(--xp-status-ok-border));background:light-dark(#F1FAF5,var(--xp-status-ok-bg))}
.xp-board-port[data-board-port="xmail-compose"] [data-mail-feedback][data-tone="warn"]{border-color:light-dark(#F9C9A0,var(--xp-status-warn-border));background:light-dark(#FFF6EE,var(--xp-status-warn-bg))}
.xp-board-port[data-board-port="xmail-compose"] .xp-mail-discard__label{font-size:13px;font-weight:600;color:light-dark(#B42318,var(--xp-status-critical-fg))}
.xp-board-port[data-board-port="xmail-compose"] .xp-mail-discard__keep{min-height:44px;padding:0 12px;border-radius:8px;border:1px solid light-dark(#D0D5DD,var(--xp-text-muted));background:light-dark(#FFFFFF,var(--xp-bg-surface));color:light-dark(#101828,var(--xp-text-primary));font-family:inherit;font-size:13px;font-weight:600}
.xp-board-port[data-board-port="xmail-compose"] .xp-mail-discard__go{min-height:44px;display:inline-flex;align-items:center;padding:0 12px;border-radius:8px;border:1px solid light-dark(#B42318,var(--xp-status-critical-fg));background:light-dark(#B42318,var(--xp-status-critical-fg));color:light-dark(#FFFFFF,var(--xp-text-on-accent));font-size:13px;font-weight:600;text-decoration:none}
.xp-board-port[data-board-port="xmail-compose"] .xp-mail-discard__ask{min-height:44px;padding:0 14px;border-radius:8px;border:1px solid transparent;background:transparent;color:light-dark(#B42318,var(--xp-status-critical-fg));font-family:inherit;font-size:14px;font-weight:600}
`

const glyph = (inner: string, size = 18): string =>
  `<svg aria-hidden="true" width="${size}" height="${size}" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round">${inner}</svg>`

const ICONS = {
  compose: glyph('<path d="M12 20h9"></path><path d="M16.5 3.5a2.1 2.1 0 0 1 3 3L7 19l-4 1 1-4z"></path>'),
  inbox: glyph('<path d="M4 4h16v16H4z"></path><path d="M4 14h4l2 3h4l2-3h4"></path>'),
  sent: glyph('<path d="M22 2L11 13"></path><path d="M22 2l-7 20-4-9-9-4z"></path>'),
  drafts: glyph('<path d="M14 3H6v18h12V7z"></path><path d="M14 3v4h4"></path>'),
  junk: glyph('<circle cx="12" cy="12" r="9"></circle><path d="M5.6 5.6l12.8 12.8"></path>'),
  trash: glyph('<path d="M4 7h16M9 7V4h6v3M6 7l1 13h10l1-13"></path>'),
  archive: glyph('<rect x="3" y="4" width="18" height="5" rx="1"></rect><path d="M5 9v11h14V9"></path><path d="M10 13h4"></path>'),
  folder: glyph('<path d="M3 6h6l2 2h10v11H3z"></path>'),
  check: glyph('<path d="M5 12l5 5 9-10"></path>', 14),
  attach: glyph('<path d="M21 11l-8.5 8.5a5 5 0 0 1-7-7L14 4a3.5 3.5 0 0 1 5 5l-8.5 8.5a2 2 0 0 1-3-3L15 7"></path>'),
  close: glyph('<path d="M6 6l12 12M18 6L6 18"></path>', 14),
  closeLg: glyph('<path d="M6 6l12 12M18 6L6 18"></path>'),
}

type IconName = keyof typeof ICONS
type CountKind = 'pill' | 'muted' | 'strong'

export interface FolderLink {
  label: string
  href: string
  icon: IconName
  current: boolean
  count?: { text: string; kind: CountKind }
  aria?: string
  observed?: string
}

interface Chip {
  field: string
  name: string
  addr: string
  invalid: boolean
}

interface AttachmentFile {
  name: string
  ext: string
  state: string
  stateColor: string
  uploading: boolean
  pct: string
  removeLabel: string
}

export interface ComposeModel {
  /** Board copy overrides; live screens use the neutral sentences. */
  feedback?: { sendOk: string; saved: string; savedNote: string }
  locale: Locale
  theme?: 'light' | 'dark'
  product: boolean
  canSend?: boolean
  canSaveDraft?: boolean
  canUseAttachments?: boolean
  mailbox: string
  quotaText: string
  quotaPct: number
  quotaMeasured: boolean
  composeHref: string
  inboxHref: string
  folders: FolderLink[]
  custom: FolderLink[]
  vacationHref: string
  vacationShort: string
  filtersHref: string
  filtersShort: string
  savedText: string
  fromOptions: Array<{ value: string; label: string }>
  fromValue: string
  fromAddr: string
  chips: Chip[]
  subject: string
  bodyHtml: string
  numbersOn: boolean
  attachments: AttachmentFile[]
  attachSummary: string
  attachHelp: string
  identityDkim: string
  identitySpf: string
  identitySize: string
  vacationStatus: string
  vacationOn: boolean
  vacationCanManage?: boolean
  vacationOpenLabel: string
  filtersCanManage?: boolean
  diskUsageCanManage?: boolean
  filterCount: string
  filterRules: string
  wsHtml: string
  actionHtml: string
  logoutAttr: string
  routeAttr: string
}

const tech = (value: string, rtl: boolean): string => rtl ? `<bdi dir="ltr">${escapeHtml(value)}</bdi>` : escapeHtml(value)

const pctClass = (value: number | string): string => {
  const n = typeof value === 'number' ? value : parseFloat(value)
  const clamped = Number.isFinite(n) ? Math.max(0, Math.min(100, Math.round(n))) : 0
  return `xp-bp-pct-${clamped}`
}

const countSpan = (count: { text: string; kind: CountKind }): string => {
  if (count.kind === 'pill') return `<span class="xp-mc-count-pill xp-bp-pill xp-bp-fs-12">${escapeHtml(count.text)}</span>`
  if (count.kind === 'muted') return `<span class="xp-mc-count-muted xp-bp-fs-12">${escapeHtml(count.text)}</span>`
  return `<span class="xp-mc-count-strong xp-bp-fs-12">${escapeHtml(count.text)}</span>`
}

const folderLink = (item: FolderLink): string => {
  const cls = item.current ? 'xp-mc-nav-link xp-mc-nav-link--current xp-bp-fs-14' : 'xp-mc-nav-link xp-bp-fs-14'
  const current = item.current ? ' aria-current="page"' : ''
  const observed = item.observed ? ` data-mail-folder="${escapeHtml(item.observed)}"` : ''
  const aria = item.aria ? ` aria-label="${escapeHtml(item.aria)}"` : ''
  return `<li${observed}><a href="${escapeHtml(item.href)}" data-nav-route="${escapeHtml(item.href)}"${current}${aria} class="${cls}">${ICONS[item.icon]}<span class="xp-mc-nav-link__text">${escapeHtml(item.label)}</span>${item.count ? countSpan(item.count) : ''}</a></li>`
}

const TOOLBAR: Array<{ key: string; label: string; title: string; icon: string; action?: boolean; sep?: boolean }> = [
  { key: 'bold', label: msgid('Bold'), title: msgid('Bold (Ctrl+B)'), icon: 'M7 5h6a3.5 3.5 0 0 1 0 7H7zM7 12h7a3.5 3.5 0 0 1 0 7H7z' },
  { key: 'italic', label: msgid('Italic'), title: msgid('Italic (Ctrl+I)'), icon: 'M19 4h-9M14 20H5M15 4L9 20' },
  { key: 'underline', label: msgid('Underline'), title: msgid('Underline (Ctrl+U)'), icon: 'M7 4v7a5 5 0 0 0 10 0V4M5 20h14' },
  { key: 'sep1', label: '', title: '', icon: '', sep: true },
  { key: 'bullets', label: msgid('Bulleted list'), title: msgid('Bulleted list'), icon: 'M9 6h11M9 12h11M9 18h11M4 6h.01M4 12h.01M4 18h.01' },
  { key: 'numbers', label: msgid('Numbered list'), title: msgid('Numbered list'), icon: 'M10 6h10M10 12h10M10 18h10M4 5h1v4M6 18H4l2-2.5a1.2 1.2 0 0 0-2-1' },
  { key: 'quote', label: msgid('Quote'), title: msgid('Quote'), icon: 'M6 8h4v4H6zM6 12c0 2.5-.8 4-2.5 5M14 8h4v4h-4zM14 12c0 2.5-.8 4-2.5 5' },
  { key: 'sep2', label: '', title: '', icon: '', sep: true },
  { key: 'link', label: msgid('Insert link'), title: msgid('Insert link (Ctrl+K)'), icon: 'M10 14a4 4 0 0 0 6 .5l3-3a4 4 0 0 0-5.7-5.7L12 7M14 10a4 4 0 0 0-6-.5l-3 3a4 4 0 0 0 5.7 5.7L12 17', action: true },
  { key: 'clear', label: msgid('Remove formatting'), title: msgid('Remove formatting'), icon: 'M5 5h11M10.5 5L8 19M4 20l16-16', action: true },
]

const toolbarHtml = (locale: Locale, numbersOn: boolean): string => TOOLBAR.map(item => {
  if (item.sep) return '<span aria-hidden="true" class="xp-mc-toolbar-sep"></span>'
  const on = !item.action && item.key === 'numbers' && numbersOn
  const label = translator(locale)(item.label)
  const title = translator(locale)(item.title)
  return `<button type="button" data-mail-format="${item.key}" data-mail-format-action="${item.action ? 'true' : 'false'}" aria-label="${escapeHtml(label)}" aria-pressed="${on ? 'true' : 'false'}" title="${escapeHtml(title)}"><svg aria-hidden="true" width="18" height="18" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="${item.icon}"></path></svg></button>`
}).join('')

const FIELD_LABELS: Readonly<Record<string, string>> = { to: msgid('To'), cc: msgid('Cc'), bcc: msgid('Bcc') }

const chipHtml = (chip: Chip, locale: Locale): string => {
  const rtl = localeDirection(locale) === 'rtl'
  const shown = chip.name ? `<${chip.addr}>` : chip.addr
  const fieldLabel = FIELD_LABELS[chip.field] ? translator(locale)(FIELD_LABELS[chip.field]!) : chip.field
  const invalid = chip.invalid ? `<span class="xp-mail-chip__warn xp-bp-fs-12">${translator(locale)('· check address')}</span>` : ''
  const addrCls = chip.name ? 'xp-mail-chip__addr xp-bp-mono xp-bp-fs-12 xp-bp-wrap' : 'xp-mail-chip__addr xp-mail-chip__addr--nameless xp-bp-mono xp-bp-fs-12 xp-bp-wrap'
  return `<li data-mail-chip="${escapeHtml(chip.field)}" data-addr="${escapeHtml(chip.addr)}" data-invalid="${chip.invalid ? 'true' : 'false'}" class="xp-mail-chip xp-bp-pill xp-bp-fs-13"><span class="xp-mail-chip__name">${escapeHtml(chip.name)}</span><span class="${addrCls}">${tech(shown, rtl)}</span>${invalid}<button type="button" data-mail-action="remove-chip" aria-label="${escapeHtml(`${translator(locale)('Remove')} ${chip.addr} ${translator(locale)('from')} ${fieldLabel}`)}" class="xp-mail-chip__remove">${ICONS.close}</button></li>`
}

const recipientRow = (field: string, label: string, inputId: string, chips: Chip[], locale: Locale): string => {
  const mine = chips.filter(chip => chip.field === field)
  const placeholder = mine.length ? (translator(locale)('Add another')) : (translator(locale)('Add a recipient'))
  return `<div data-mail-recip="${field}" class="xp-mc-field-row"><label for="${inputId}" class="xp-mc-field-label xp-bp-fs-13">${escapeHtml(label)}</label><div data-mail-recip-box="${field}" class="xp-mc-recip-box"><ul aria-label="${escapeHtml(`${label} ${translator(locale)('recipients')}`)}" class="xp-mc-recip-list">${mine.map(chip => chipHtml(chip, locale)).join('')}</ul><input id="${inputId}" data-mail-recip-input="${field}" type="text" dir="ltr" inputmode="email" autocomplete="email" aria-describedby="recips-help" placeholder="${escapeHtml(placeholder)}" class="xp-mc-recip-input xp-bp-mono xp-bp-fs-13"></div></div>`
}

const attachmentHtml = (file: AttachmentFile): string => `<li data-mail-file="true" class="xp-mc-attach__row"><span aria-hidden="true" class="xp-mc-attach__ext xp-bp-mono">${escapeHtml(file.ext)}</span><span class="xp-mc-attach__meta"><span class="xp-mc-attach__name-row"><span class="xp-mc-attach__name xp-bp-fs-13 xp-bp-wrap">${escapeHtml(file.name)}</span><span data-mail-file-state="true" class="xp-mc-attach__state${file.uploading ? ' xp-mc-attach__state--uploading' : ''} xp-bp-fs-12">${escapeHtml(file.state)}</span></span>${file.uploading ? `<span aria-hidden="true" class="xp-mc-bar--sm"><span class="xp-mc-bar__fill ${pctClass(file.pct)}"></span></span>` : ''}</span><button type="button" data-mail-action="remove-file" aria-label="${escapeHtml(file.removeLabel)}" class="xp-mc-attach__remove">${ICONS.closeLg}</button></li>`


export const renderCompose = (model: ComposeModel): string => {
  const rtl = localeDirection(model.locale) === 'rtl'
  const t = (message: string, values?: MessageValues): string => translator(model.locale)(message, values)
  const mailbox = `<bdi dir="ltr">${escapeHtml(model.mailbox)}</bdi>`
  const quota = tech(model.quotaText, rtl)
  // the side column is shorter than the editor; quota and its cleanup action fill it with real data
  const storage = model.product
    ? `<section aria-labelledby="storage-title" class="xp-mc-card"><h2 id="storage-title" class="xp-mc-card__title xp-bp-fs-16">${t('Mailbox quota')}</h2><span class="xp-mc-storage-quota xp-bp-fs-13">${quota}</span><div data-quota-ratio="${model.quotaMeasured ? 'measured' : 'unknown'}" aria-hidden="true" class="xp-mc-bar"><div class="xp-mc-bar__fill ${pctClass(model.quotaPct)}"></div></div>${model.diskUsageCanManage === true
      ? `<div class="xp-mc-end-row"><a href="/mail/tools/disk-usage" class="xp-mc-btn-outline xp-bp-fs-14">${t('Manage disk usage')}</a></div>`
      : `<p role="status" class="xp-mc-muted-note xp-bp-fs-13">${t('Disk usage tools are not available for this mailbox.')}</p>`}</section>`
    : ''
  // the filter page reads and writes the rules; compose only leads there
  const filterControls = model.filtersCanManage === true
    ? `<div class="xp-mc-end-row xp-mc-end-row--wrap"><a href="${FILTERS_ROUTE}#new-filter" class="xp-mc-btn-ghost xp-bp-fs-14">${t('Add filter')}</a><a href="${FILTERS_ROUTE}" class="xp-mc-btn-outline xp-bp-fs-14">${t('Manage filters')}</a></div>`
    : `<p role="status" class="xp-mc-muted-note xp-bp-fs-13">${t('Filters are not available for this mailbox.')}</p>`
  const copy = mailComposeEditorCopy(t, model.inboxHref, model.feedback)
  return `<div class="xp-board-port xp-shell xp-mc-shell" data-board-port="xmail-compose" data-surface="xmail" data-mail-layout="reference" data-mailbox="${escapeHtml(model.mailbox)}" data-locale="${model.locale}" data-product="${model.product ? 'true' : 'false'}"${copy}${rtl ? ' dir="rtl"' : ''}>
<style>${PORT_CSS}</style>
<a class="xp-skip-link" href="#main-content">${translator(model.locale)('Skip to content')}</a>
<header class="xp-mc-header">${renderMobileNavToggle(model.locale)}
  <a href="${escapeHtml(model.inboxHref)}" class="xp-mc-brand"><span aria-hidden="true" class="xp-mc-brand__mark xp-bp-mono">x</span><span class="xp-mc-brand__name xp-bp-mono">${rtl ? '<bdi dir="ltr">xMail</bdi>' : 'xMail'}</span></a>
  <form role="search" action="${escapeHtml(model.inboxHref)}" method="get" aria-label="${t('Search mail')}" class="xp-mc-search"><svg aria-hidden="true" width="18" height="18" viewBox="0 0 24 24" fill="none" stroke="light-dark(#5D6B7E,var(--xp-text-muted))" stroke-width="2" stroke-linecap="round"><circle cx="11" cy="11" r="7"></circle><path d="M20 20l-4-4"></path></svg><input type="hidden" name="lang" value="${model.locale}"><input type="hidden" name="theme" value="${model.theme ?? 'light'}"><input type="search" name="q" aria-label="${t('Search mail')}" placeholder="${t('Search sender, subject or text')}" class="xp-bp-fs-14"></form>
  <span class="xp-mc-spacer"></span>
  <div class="xp-mc-mailbox"><svg aria-hidden="true" width="18" height="18" viewBox="0 0 24 24" fill="none" stroke="light-dark(#475467,var(--xp-text-secondary))" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><rect x="3" y="5" width="18" height="14" rx="2"></rect><path d="M3 7l9 6 9-6"></path></svg><span class="xp-mc-mailbox__addr xp-bp-mono xp-bp-fs-13">${mailbox}</span></div>
  <div data-mail-quota class="xp-mc-quota-head"><div class="xp-mc-quota-head__meta xp-bp-fs-12"><span data-mail-quota-label class="xp-mc-quota-head__label">${t('Mailbox')}</span><span data-mail-quota-value class="xp-mc-quota-head__val">${quota}</span></div><div data-quota-ratio="${model.quotaMeasured ? 'measured' : 'unknown'}" aria-hidden="true" class="xp-mc-bar"><div class="xp-mc-bar__fill ${pctClass(model.quotaPct)}"></div></div></div>
  ${renderPageSearchButton(model.locale)}
  ${LOCALES.filter(info => info.tag !== model.locale).map(info => `<a href="?lang=${info.tag}" data-lang-switch="${info.tag}" lang="${info.tag}" class="xp-mc-header-link">${escapeHtml(info.nativeName)}</a>`).join('')}
  <a href="?theme=${model.theme === 'dark' ? 'light' : 'dark'}" data-theme-toggle="${model.theme === 'dark' ? 'light' : 'dark'}" class="xp-mc-header-link">${model.theme === 'dark' ? (translator(model.locale)('Light theme')) : (translator(model.locale)('Dark theme'))}</a>
  ${model.wsHtml}
  <button type="button"${model.logoutAttr} class="xp-mc-signout xp-bp-fs-14">${t('Sign out')}</button>
</header>
<div data-xp-shell-content="true" class="xp-mc-body">
  <nav aria-label="${t('Mail folders')}" class="xp-sidebar xp-mc-sidebar" id="xp-sidebar" tabindex="-1" data-xp-sidebar data-mail-pane="folders">${renderMobileNavClose(model.locale)}
    <a href="${escapeHtml(model.composeHref)}" aria-current="page"${model.routeAttr} class="xp-mc-compose-cta xp-bp-fs-14">${ICONS.compose}${t('Compose')}</a>
    <ul class="xp-mc-nav-list">${model.folders.map(folderLink).join('')}</ul>
    <div class="xp-mc-nav-section"><span id="my-folders" class="xp-mc-nav-label xp-bp-fs-11">${t('Your folders')}</span><ul aria-labelledby="my-folders" class="xp-mc-nav-list">${model.custom.map(folderLink).join('')}</ul></div>
    <div class="xp-mc-nav-section xp-mc-nav-section--sep"><span id="mbx-settings" class="xp-mc-nav-label xp-bp-fs-11">${t('Mailbox settings')}</span><ul aria-labelledby="mbx-settings" class="xp-mc-nav-list"><li><a href="${escapeHtml(model.vacationHref)}" class="xp-mc-nav-link xp-mc-nav-link--setting xp-bp-fs-14"><span>${t('Vacation responder')}</span><span class="xp-mc-nav-meta xp-bp-fs-12">${escapeHtml(model.vacationShort)}</span></a></li><li><a href="${escapeHtml(model.filtersHref)}" class="xp-mc-nav-link xp-mc-nav-link--setting xp-bp-fs-14"><span>${t('Filters')}</span><span class="xp-mc-nav-meta xp-bp-fs-12">${escapeHtml(model.filtersShort)}</span></a></li></ul></div>
  </nav>${renderMobileNavBackdrop(model.locale)}
  <main id="main-content" tabindex="-1" data-section="compose-drawer" class="xp-mc-main">
    ${model.actionHtml}
    <div role="group" aria-labelledby="compose-title" data-compose-form="true" data-mail-send-availability="available"${model.product ? ` data-compose-identities="true" data-compose-identities-can-read="true" data-compose-identities-manage="true" data-compose-mailbox="${escapeHtml(model.mailbox)}" data-compose-identities-state="unread" data-compose-send-enabled="${model.canSend === true}" data-compose-draft-enabled="${model.canSaveDraft === true}"` : ''} class="xp-mc-card-editor">
      <div class="xp-mc-editor-head">
        <div class="xp-mc-editor-head__title-group"><nav aria-label="${t('Breadcrumb')}"><a href="${escapeHtml(model.inboxHref)}" class="xp-mc-breadcrumb xp-bp-fs-12">${t('Inbox')}</a></nav><h1 id="compose-title" class="xp-mc-editor-title xp-bp-fs-20">${t('New message')}</h1></div>
        <span id="mail-send-status" role="status" class="xp-mc-saved-status xp-bp-fs-12">${ICONS.check}${escapeHtml(model.savedText)}</span>
      </div>
      <div class="xp-mc-fields">
        <div class="xp-mc-field-row"><label for="compose-from" class="xp-mc-field-label xp-bp-fs-13">${t('From')}</label><select id="compose-from" dir="auto"${model.product ? ' disabled aria-describedby="compose-identities-status"' : ''} class="xp-mc-select xp-bp-fs-14">${model.fromOptions.map(option => `<option value="${escapeHtml(option.value)}" data-addr="${escapeHtml(option.value)}"${option.value === model.fromValue ? ' selected' : ''}>${escapeHtml(option.label)}</option>`).join('')}</select></div>
        ${model.product ? `<div data-compose-identities-tools class="xp-mc-id-tools"><div class="xp-mc-id-tools__btns"><button type="button" class="xp-btn" data-compose-identities-refresh disabled>${t('Read sender identities')}</button><button type="button" class="xp-btn" data-compose-signature-insert disabled>${t('Insert signature')}</button></div><p id="compose-identities-status" data-compose-identities-status role="status" class="xp-mc-id-tools__status xp-bp-fs-13 xp-bp-wrap">${t('Saved sender identities have not been read.')}</p></div>` : ''}
        ${recipientRow('to', t('To'), 'compose-to', model.chips, model.locale)}
        <div class="xp-mc-recip-pair">${recipientRow('cc', t('Cc'), 'compose-cc', model.chips, model.locale)}${recipientRow('bcc', t('Bcc'), 'compose-bcc', model.chips, model.locale)}</div>
        <span id="recips-help" class="xp-mc-recips-help xp-bp-fs-12">${t('Press Enter or type a comma after each address. Bcc recipients are hidden from everyone else.')}</span>
        <div class="xp-mc-field-row"><label for="compose-subject" class="xp-mc-field-label xp-bp-fs-13">${t('Subject')}</label><input id="compose-subject" type="text" dir="auto" value="${escapeHtml(model.subject)}" class="xp-mc-input xp-bp-fs-14"></div>
      </div>
      <div role="toolbar" aria-label="${t('Formatting')}" aria-controls="compose-body" class="xp-mc-toolbar">${toolbarHtml(model.locale, model.numbersOn)}</div>
      <div class="xp-mc-body-wrap"><label id="compose-body-label" for="compose-body" class="xp-mc-field-label xp-mc-field-label--body xp-bp-fs-13">${t('Message body')}</label><div id="compose-body" role="textbox" dir="auto" aria-labelledby="compose-body-label" aria-multiline="true" aria-label="${t('Message body')}" contenteditable="true" spellcheck="true" class="xp-mc-body-input xp-bp-fs-14">${model.bodyHtml}</div></div>
      <section aria-labelledby="att-title"${model.product ? ` data-compose-attachments data-compose-attachment-enabled="${model.canUseAttachments === true}"` : ''} class="xp-mc-attach${model.product ? ' xp-mc-attach--product' : ''}">${classicMailClientTemplates('compose-attachments')}
        <div class="xp-mc-attach__head"><h2 id="att-title" class="xp-mc-attach__title xp-bp-fs-14">${t('Attachments')} <span${model.product ? ' data-compose-attachment-summary' : ''} class="xp-mc-attach__sum">· ${escapeHtml(model.attachSummary)}</span></h2><span class="xp-mc-attach__btn-wrap"><button type="button"${model.product ? ' data-compose-attachment-open disabled aria-controls="compose-file-input" aria-describedby="compose-attachment-status"' : ''} class="xp-mc-btn-outline xp-mc-btn-attach xp-bp-fs-14">${ICONS.attach}${t('Attach files')}</button></span></div>
        ${model.product ? '<input id="compose-file-input" data-compose-attachment-input type="file" multiple hidden disabled>' : ''}
        <ul${model.product ? ' data-compose-attachment-list' : ''} class="xp-mc-attach__list${model.product ? '' : ' xp-mc-attach__list--fixture'}">${model.product ? '' : model.attachments.map(attachmentHtml).join('')}</ul>
        <span${model.product ? ' id="compose-attachment-status" data-compose-attachment-status role="status"' : ''} class="xp-mc-attach__help xp-bp-fs-12">${model.product ? t('Choose up to 10 files, with a combined limit of 512 KiB. Files have not been read.') : escapeHtml(model.attachHelp)}</span>
      </section>
      <div data-mail-feedback="true" hidden></div>
      <div class="xp-mc-footer">
        <div data-mail-discard="true" role="group" aria-label="${t('Discard draft')}"><button type="button" data-mail-action="discard-ask" class="xp-mc-btn-danger-text xp-bp-fs-14">${t('Discard')}</button></div>
        <span class="xp-mc-spacer"></span>
        <span class="xp-mc-draft-wrap"><button type="button" data-mail-action="save-draft"${model.product ? ' disabled aria-describedby="mail-draft-status"' : ''} class="xp-mc-btn-draft xp-bp-fs-14">${t('Save draft')}</button>${model.product ? `<span id="mail-draft-status" data-mail-draft-status role="status" class="xp-mc-draft-status xp-bp-fs-12 xp-bp-wrap">${t('Draft saving has not been checked.')}</span>` : ''}</span>
        <button type="button" data-mail-send="true"${model.product ? ' disabled' : ''} aria-describedby="mail-send-status${model.product ? ' compose-identities-status' : ''}" class="xp-mc-btn-send xp-bp-fs-14">${ICONS.sent}${t('Send')}</button>
      </div>
    </div>
    <aside aria-label="${t('Mailbox settings')}" class="xp-mc-aside">
      <section aria-labelledby="identity-title" class="xp-mc-card">
        <h2 id="identity-title" class="xp-mc-card__title xp-bp-fs-16">${t('Sending as')}</h2>
        <dl class="xp-mc-identity-dl xp-bp-fs-13">
          <div data-mail-identity-field class="xp-mc-identity-row"><dt>${t('Address')}</dt><dd data-mail-from-addr="true" class="xp-mc-identity-addr xp-bp-mono xp-bp-wrap">${rtl ? `<bdi dir="ltr" class="xp-bp-wrap">${escapeHtml(model.fromAddr)}</bdi>` : escapeHtml(model.fromAddr)}</dd></div>
          ${model.product ? `<div data-mail-identity-field class="xp-mc-identity-row"><dt>${t('Sender name')}</dt><dd data-compose-identity-label class="xp-mc-identity-dd-wrap">${t('Pending')}</dd></div><div data-mail-identity-field class="xp-mc-identity-row"><dt>${t('Reply-To')}</dt><dd data-compose-reply-to class="xp-mc-identity-dd-wrap">${t('Pending')}</dd></div>` : ''}
          <div data-mail-identity-field class="xp-mc-identity-row"><dt>DKIM</dt><dd>${model.identityDkim}</dd></div>
          <div data-mail-identity-field class="xp-mc-identity-row"><dt>SPF, DMARC</dt><dd>${model.identitySpf}</dd></div>
          <div data-mail-identity-field class="xp-mc-identity-row"><dt>${t('Size limit')}</dt><dd>${model.identitySize}</dd></div>
        </dl>
      </section>
      ${renderMailVacationWorkspace({locale:model.locale,mailbox:model.mailbox,canManage:model.vacationCanManage===true,compact:true})}
      <section id="filters" aria-labelledby="filters-title" class="xp-mc-card">
        <div class="xp-mc-card__head"><h2 id="filters-title" class="xp-mc-card__title xp-bp-fs-16">${t('Filters')}</h2><span class="xp-mc-card__sub xp-bp-fs-12">${escapeHtml(model.filterCount)}</span></div>
        <ol class="xp-mc-rules-list">${model.filterRules}</ol>
        ${filterControls}
      </section>
      ${storage}
    </aside>
  </main>
</div>
${MAIL_COMPOSE_EDITOR_SCRIPT}
</div>`
}

export const renderXmailCompose = (model: ComposeModel): string => renderCompose(model)
const STANDARD: ReadonlyArray<{ id: string; label: string; icon: IconName }> = [
  { id: 'INBOX', label: msgid('Inbox'), icon: 'inbox' },
  { id: 'Sent', label: msgid('Sent'), icon: 'sent' },
  { id: 'Drafts', label: msgid('Drafts'), icon: 'drafts' },
  { id: 'Junk', label: msgctxt('xmail-compose', 'Junk'), icon: 'junk' },
  { id: 'Trash', label: msgctxt('xmail-compose', 'Trash'), icon: 'trash' },
  { id: 'Archive', label: msgid('Archive'), icon: 'archive' },
]

export interface XmailComposeMessage {
  uid: number
  folder: string
  unread: boolean
}

export interface XmailComposeRule {
  name: string
  condition: string
  action: string
  /** Omitted rules in the fixture count as active. An explicit false is a paused stored rule. */
  enabled?: boolean
}

export interface XmailComposeProps {
  locale?: Locale
  theme?: 'light' | 'dark'
  mailbox: string
  canSend?: boolean
  canSaveDraft?: boolean
  canUseAttachments?: boolean
  quotaUsedMb?: number
  quotaUsedBytes?: number
  quotaLimitMb?: number | 'unlimited'
  messages?: XmailComposeMessage[]
  realtimeEnabled?: boolean
  actionState?: AsyncActionBannerProps
  vacationEnabled?: boolean
  vacationCanManage?: boolean
  filtersCanManage?: boolean
  diskUsageCanManage?: boolean
  sieveRules?: XmailComposeRule[]
  identityDkim?: string
  identitySpf?: string
  identitySize?: string
  folderCounts?: Array<{ folder: string; total: number; unread: number }>
  draft?: { to?: string; cc?: string; subject?: string; body?: string }
}

const FILES = msgid('{count, plural, one {{count} file} other {{count} files}}')

/** Arabic attachment counts (zero, one, two, few and many forms come from the catalog). Kept for live-truth.test.ts. */
export const arabicFileCount = (count: number): string => translator('ar')(FILES, { count })

export const xmailComposeFromProps = (props: XmailComposeProps): ComposeModel => {
  const locale = props.locale ?? 'en'
  const rtl = localeDirection(locale) === 'rtl'
  const messages = props.messages ?? []
  const unread = messages.filter(message => message.folder === 'INBOX' && message.unread).length
  const observed = new Set(messages.map(message => message.folder).filter(folder => folder !== 'INBOX'))
  const folderHref = (id: string): string => id === 'INBOX' ? '/mail/inbox' : `/mail/inbox?folder=${encodeURIComponent(id)}`
  const folders: FolderLink[] = STANDARD.map(item => {
    const measured = props.folderCounts?.find(row => row.folder === item.id)
    const count = measured ? (item.id === 'INBOX' ? measured.unread : measured.total) : (item.id === 'INBOX' ? unread : 0)
    const link: FolderLink = { label: translator(locale)(item.label), href: folderHref(item.id), icon: item.icon, current: false }
    if (item.id !== 'INBOX') link.observed = item.id
    if (count > 0) link.count = { text: String(count), kind: item.id === 'INBOX' ? 'pill' : 'strong' }
    return link
  })
  const custom: FolderLink[] = [...observed].filter(folder => !STANDARD.some(item => item.id === folder)).map(folder => ({
    label: folder, href: folderHref(folder), icon: 'folder' as const, current: false, observed: folder,
  }))
  const quota = formatMailboxQuota(props.quotaUsedMb, props.quotaLimitMb, locale, props.quotaUsedBytes)
  const rules = props.sieveRules ?? []
  const knownRules = props.sieveRules !== undefined
  const activeRules = rules.filter(rule => rule.enabled !== false).length
  const ruleHtml = rules.map((rule, index) => {
    const paused = rule.enabled === false ? ' · ' + translator(locale)('paused') : ''
    return `<li class="xp-mc-rule-item xp-bp-fs-13"><span aria-hidden="true" class="xp-mc-rule-num xp-bp-fs-12">${index + 1}</span><span>${escapeHtml(rule.name)}${escapeHtml(paused)} <code class="xp-mc-rule-code xp-bp-mono">${rtl ? `<bdi dir="ltr">${escapeHtml(rule.condition)}</bdi>` : escapeHtml(rule.condition)}</code> ${rtl ? `<bdi dir="ltr">${escapeHtml(rule.action)}</bdi>` : escapeHtml(rule.action)}</span></li>`
  }).join('')
  const shownIdentity = (value: string | undefined): string => value ? `<bdi dir="auto">${escapeHtml(value)}</bdi>` : '—'
  const vacationKnown = props.vacationEnabled !== undefined
  const vacationOn = props.vacationEnabled === true
  const dash = '—'
  return {
    locale,
    theme: props.theme ?? 'light',
    product: true,
    canSend: props.canSend === true,
    canSaveDraft: props.canSaveDraft === true,
    canUseAttachments: props.canUseAttachments === true,
    mailbox: props.mailbox,
    quotaText: quota.text,
    quotaPct: quota.percent ?? 0,
    quotaMeasured: quota.percent !== null,
    composeHref: '/mail/compose',
    inboxHref: '/mail/inbox',
    folders,
    custom,
    vacationHref: '#vacation',
    vacationShort: vacationKnown ? (vacationOn ? (translator(locale)('Requested on')) : (translator(locale)('Requested off'))) : dash,
    filtersHref: '#filters',
    filtersShort: knownRules ? (translator(locale)('{activeRules} active', { activeRules })) : dash,
    savedText: dash,
    fromOptions: [{ value: props.mailbox, label: props.mailbox }],
    fromValue: props.mailbox,
    fromAddr: props.mailbox,
    chips: [
      ...addressList(props.draft?.to).map(addr => chipOf('to', addr)),
      ...addressList(props.draft?.cc).map(addr => chipOf('cc', addr)),
    ],
    subject: props.draft?.subject ?? '',
    bodyHtml: props.draft?.body
      ? `<p dir="auto" class="xp-mc-draft-p xp-mc-draft-p--pre"><bdi dir="auto">${escapeHtml(props.draft.body)}</bdi></p>`
      : '<p dir="auto" class="xp-mc-draft-p"></p>',
    numbersOn: false,
    attachments: [],
    attachSummary: translator(locale)(FILES, { count: 0 }),
    attachHelp: dash,
    identityDkim: shownIdentity(props.identityDkim),
    identitySpf: shownIdentity(props.identitySpf),
    identitySize: shownIdentity(props.identitySize),
    vacationStatus: vacationKnown ? (vacationOn ? translator(locale)(msgctxt('vacation-state', 'On')) : translator(locale)(msgctxt('vacation-state', 'Off'))) : translator(locale)('Pending'),
    vacationOn,
    vacationCanManage: props.vacationCanManage===true,
    filtersCanManage: props.filtersCanManage === true,
    diskUsageCanManage: props.diskUsageCanManage === true,
    vacationOpenLabel: translator(locale)('Set up responder'),
    filterCount: knownRules ? (translator(locale)('{length} Sieve rules', { length: rules.length })) : dash,
    filterRules: ruleHtml,
    wsHtml: renderLiveUpdatesIndicator(locale, props.realtimeEnabled === true),
    actionHtml: props.actionState ? renderAsyncActionState({ ...props.actionState, locale }) : '',
    logoutAttr: ' data-action="logout"',
    routeAttr: ' data-nav-route="/mail/compose"',
  }
}
