import { visibleRegisteredNavigation } from '@xpanel/catalog'
import { brandingProductName } from '../../../branding.ts'
import { publicContactEmail } from '../../../display-name.ts'
import { alternateLocales } from '../../../i18n.ts'
import { statusPageCopy } from '../../../models/status-page.ts'
import type { StatusPageModel, ThemeViewProps } from '../../contract.ts'
import { escapeHtml } from '../html.ts'
import { v2Messages } from '../messages.ts'
import { renderV2Shell } from '../shell/shell.ts'

const PRODUCTS = { xpanel: 'xPanel', xwhm: 'xWHM', xmail: 'xMail' } as const
const HOMES = { xpanel: '/home', xwhm: '/whm', xmail: '/mail/inbox' } as const

/** Keeps appearance and account routing context on same-listener navigation only. */
function statusHref(href: string | undefined, model: StatusPageModel): string | undefined {
  if (!href?.startsWith('/') || href.startsWith('//')) return undefined
  const url = new URL(href, 'https://status.invalid')
  if (!url.searchParams.has('lang')) url.searchParams.set('lang', model.locale)
  if (!url.searchParams.has('theme')) url.searchParams.set('theme', model.theme)
  if (!url.searchParams.has('density')) url.searchParams.set('density', model.density)
  if (model.accountId && url.pathname !== '/login' && !url.searchParams.has('accountId')) url.searchParams.set('accountId', model.accountId)
  return url.pathname + '?' + url.searchParams.toString()
}

export function renderV2Status(props: StatusPageModel & ThemeViewProps): string {
  const t = v2Messages.translator(props.locale)
  const copy = statusPageCopy(props.status, props.locale)
  const workspace = statusHref(props.workspaceHref, props)
  const retry = (props.status === 500 || props.status === 503) ? statusHref(props.retryHref, props) : undefined
  const contact = (props.status === 403 || props.status === 404) ? publicContactEmail(props.supportEmail) : undefined
  const principalKind = props.visibility?.principal.kind
  const roleSurfaceMismatch = props.status === 403 && !!props.visibility && (
    props.surface === 'xmail'
      ? principalKind !== 'user'
      : !visibleRegisteredNavigation(props.visibility).some(section => section.surface === props.surface)
  )
  const roleGuidance = !roleSurfaceMismatch ? '' : (
    props.surface === 'xpanel' && (principalKind === 'root' || principalKind === 'reseller')
      ? t('You are signed in as a server administrator. Open xWHM to manage accounts or launch xPanel for a specific hosting account.')
      : props.surface === 'xwhm' && principalKind === 'user'
        ? t('This hosting account can access xPanel, not the xWHM server administration surface.')
        : props.surface === 'xmail'
          ? t('xMail requires a mailbox sign-in with your full email address and mailbox password.')
          : ''
  )
  const workspaceLabel = roleSurfaceMismatch && workspace?.startsWith('/whm')
    ? t('Open xWHM')
    : roleSurfaceMismatch && workspace?.startsWith('/panel')
      ? t('Open xPanel')
      : t('Back to workspace')
  const actions = `${workspace ? `<a class="v2-btn v2-btn--primary" href="${escapeHtml(workspace)}">${escapeHtml(workspaceLabel)}</a>` : ''}${retry ? `<a class="v2-btn" href="${escapeHtml(retry)}">${escapeHtml(t('Try again'))}</a>` : ''}${roleSurfaceMismatch && props.signedIn ? `<button type="button" class="v2-btn" data-action="logout">${escapeHtml(t('Sign out'))}</button>` : ''}${!props.signedIn && props.status !== 421 && !workspace ? `<a class="v2-btn v2-btn--primary" href="${escapeHtml(statusHref('/login', props)!)}">${escapeHtml(t('Sign in'))}</a>` : ''}`
  const body = `<section class="v2-status-card v2-card" data-status-page="${props.status}"${roleSurfaceMismatch ? ' data-status-role-mismatch="true"' : ''} role="alert" aria-labelledby="v2-status-title"><p class="v2-status-code v2-num"><bdi dir="ltr">${props.status}</bdi></p><h1 id="v2-status-title">${escapeHtml(copy.title)}</h1><p>${escapeHtml(copy.explanation)}</p>${roleGuidance ? `<p data-status-role-guidance>${escapeHtml(roleGuidance)}</p>` : ''}${props.notice ? `<p data-status-notice>${escapeHtml(props.notice)}</p>` : ''}${contact ? `<p>${escapeHtml(t('Write to'))} <a href="mailto:${escapeHtml(contact)}"><bdi dir="ltr">${escapeHtml(contact)}</bdi></a>.</p>` : ''}<div class="v2-status-actions">${actions}</div></section>`
  if (!props.visibility || roleSurfaceMismatch) {
    const actorChip = props.signedIn && props.username ? `<span class="v2-status-actor"><bdi dir="ltr" class="v2-mono">${escapeHtml(props.username)}</bdi>${props.role ? ` <span class="v2-pill">${escapeHtml(props.role)}</span>` : ''}</span>` : ''
    return `<div class="v2-status-standalone${roleSurfaceMismatch ? ' v2-status-standalone--role' : ''}" data-surface="${props.surface}"><header class="v2-status-header"><strong dir="ltr">${escapeHtml(brandingProductName(props.branding, PRODUCTS[props.surface]))}</strong><div class="v2-status-header__meta">${props.hostname ? `<bdi dir="ltr" class="v2-mono">${escapeHtml(props.hostname)}</bdi>` : ''}${actorChip}</div></header><main id="main-content" class="v2-status-main" tabindex="-1">${body}</main></div>`
  }
  return renderV2Shell(t, {
    branding: props.branding, surface: props.surface, activeRoute: props.path,
    visibility: props.visibility, catalog: props.catalog, homeHref: HOMES[props.surface],
    realtimeEnabled: false,
    searchHtml: `<button type="button" class="v2-search" disabled aria-label="${escapeHtml(t('Search'))}" title="${escapeHtml(t('Unavailable'))}">${escapeHtml(t('Search'))}</button>`,
    languages: alternateLocales(props.locale).map(locale => ({ tag: locale.tag, href: statusHref(props.path, { ...props, locale: locale.tag }) ?? '/login' })),
    scheme: { current: props.theme, toggleHref: statusHref(props.path, { ...props, theme: props.theme === 'dark' ? 'light' : 'dark' }) ?? '/login' },
    ...(props.hostname ? { server: { name: props.hostname } } : {}),
    account: { signedIn: props.signedIn === true, ...(props.username ? { username: props.username } : {}), ...(props.role ? { roleLabel: props.role } : {}), signInHref: '/login', ...(props.signedIn ? { securityHref: props.surface === 'xwhm' ? '/whm/security/sign-in' : props.surface === 'xmail' ? '/mail/settings/security' : '/security/account' } : {}) },
    contentHtml: body,
  })
}

export const V2_STATUS_CSS = `.v2-status-card{display:flex;flex-direction:column;gap:var(--space-2);inline-size:min(100%,680px);margin-inline:auto;padding:var(--space-4);border-color:var(--line-strong);box-shadow:0 12px 32px rgba(7,14,26,.1),0 2px 6px rgba(7,14,26,.05)}
.v2-status-code{align-self:flex-start;padding:4px 12px;border-radius:var(--radius-chip);border:1px solid var(--accent-line);background:var(--accent-soft);font:600 24px/1.2 var(--font-mono);color:var(--accent)}
.v2-status-card>p:not(.v2-status-code){color:var(--text-2);line-height:1.6}
.v2-status-card [data-status-notice]{padding:12px var(--space-2);border-radius:var(--radius-control);border:1px solid var(--line);background:var(--subtle);font-size:13px}
.v2-status-actions{display:flex;flex-wrap:wrap;gap:var(--space-1);padding-block-start:var(--space-1)}.v2-status-actions:empty{display:none}
.v2-status-standalone{display:flex;flex-direction:column;min-block-size:100dvh;background:var(--bg)}.v2-status-header{display:flex;flex-wrap:wrap;align-items:center;justify-content:space-between;gap:var(--space-2);min-block-size:68px;padding:12px clamp(16px,3vw,32px);background:var(--surface);border-block-end:1px solid var(--line)}.v2-status-header>strong{font-size:18px;letter-spacing:-.01em}.v2-status-header__meta{display:flex;flex-wrap:wrap;align-items:center;gap:var(--space-2);font-size:13px;color:var(--muted)}.v2-status-actor{display:inline-flex;align-items:center;gap:6px}.v2-status-card [data-status-role-guidance]{padding:12px var(--space-2);border-radius:var(--radius-control);border:1px solid var(--accent-line);background:var(--accent-soft);color:var(--text);font-size:13px}.v2-status-main{flex:1;display:grid;align-content:center;padding:var(--space-4) var(--space-3)}
@media(max-width:600px){.v2-status-card{padding:var(--space-3) var(--space-2)}.v2-status-main{padding:var(--space-3) var(--space-2)}}`
