import { canonicalNavigationRoute, catalogKeys, visibleRegisteredNavigation } from '@xpanel/catalog'
import { publicContactEmail } from '../../../display-name.ts'
import { alternateLocales, catalogKeywords, catalogText, type Translate } from '../../../i18n.ts'
import { projectActionState } from '../../../models/action-state.ts'
import type { UiTheme, UnavailableProps } from '../../contract.ts'
import { actionState } from '../components/action-state.ts'
import { pageHeader } from '../components/page-header.ts'
import { escapeHtml } from '../html.ts'
import { catalogIcon, icon } from '../icons.ts'
import { v2Messages } from '../messages.ts'
import type { PaletteEntry } from '../shell/overlays.ts'
import { renderV2Shell } from '../shell/shell.ts'
import { V2_SECURITY_SLOT } from './slots.ts'

export type V2ReadOnlyPage = (props: UnavailableProps) => string | undefined

const CHEV_RIGHT_HTML = icon('chevRight', 16).replace('class="v2-icon', 'class="v2-icon v2-nav__chev')

function registeredSidebar(t: Translate, props: UnavailableProps): string {
  const current = canonicalNavigationRoute(props.route)
  const nav = visibleRegisteredNavigation(props.visibility).find(item => item.surface === props.surface)
  const sections = (nav?.sections ?? []).map(section => {
    const name = catalogText(props.locale, `nav.section.${props.surface}.${section.id}.name`, section.name)
    const open = section.pages.some(page => page.route === current) ? ' open' : ''
    const pages = section.pages.map(page => `<li><a href="${escapeHtml(page.route)}" data-nav-route="${escapeHtml(page.route)}" data-nav-wiring="${props.qualifiedRoutes.has(page.route) ? 'live' : 'soon'}"${page.route === current ? ' aria-current="page"' : ''}>${escapeHtml(catalogText(props.locale, `nav.page.${props.surface}.${page.id}.name`, page.name))}</a></li>`).join('')
    return `<li data-nav-section="${escapeHtml(section.id)}"><details${open}><summary title="${escapeHtml(name)}" aria-label="${escapeHtml(name)}">${icon(catalogIcon(section.icon))}<span>${escapeHtml(name)}</span>${CHEV_RIGHT_HTML}</summary><ul aria-label="${escapeHtml(name)}">${pages}</ul></details></li>`
  }).join('')
  return `<nav class="v2-nav" aria-label="${escapeHtml(t('navigation'))}"><ul>${sections}</ul></nav>`
}

function registeredPaletteEntries(props: UnavailableProps): PaletteEntry[] {
  if (!props.signedIn || !props.visibility) return []
  const nav = visibleRegisteredNavigation(props.visibility).find(item => item.surface === props.surface)
  if (!nav) return []
  return nav.sections.flatMap(section => {
    const sectionLabel = catalogText(props.locale, `nav.section.${props.surface}.${section.id}.name`, section.name)
    return section.pages.map(page => {
      const label = catalogText(props.locale, `nav.page.${props.surface}.${page.id}.name`, page.name)
      return {
        key: `page:${page.route}`,
        kind: 'page' as const,
        label,
        section: sectionLabel,
        route: page.route,
        href: page.route,
        hint: page.route,
        search: [label, sectionLabel, page.route, ...page.keywords, ...catalogKeywords(props.locale, catalogKeys.pageKeywords(props.surface, page.id))].join(' '),
        persistable: true,
      }
    })
  })
}

function workspaceSummary(props: UnavailableProps): string {
  const view = props.summary
  if (!view) return ''
  return `<section class="v2-card v2-unavailable__summary" data-workspace-identity="true"${props.surface === 'xpanel' ? ' data-workspace-account-overview="true"' : ''} aria-labelledby="v2-workspace-summary-title"><h2 id="v2-workspace-summary-title">${escapeHtml(view.title)}</h2><dl class="v2-unavailable__facts">${view.fields.map(field => `<div data-workspace-field="${escapeHtml(field.key)}"><dt>${escapeHtml(field.label)}</dt><dd>${field.ltr ? `<bdi dir="ltr">${escapeHtml(field.value)}</bdi>` : escapeHtml(field.value)}</dd></div>`).join('')}</dl>${view.accountEmpty && view.accountEmptyText ? `<p data-workspace-account-empty="true">${escapeHtml(view.accountEmptyText)}</p>` : ''}${view.mfaHref && view.mfaText ? `<p data-mfa-optional-link><a href="${escapeHtml(view.mfaHref)}">${escapeHtml(view.mfaText)}</a></p>` : ''}</section>`
}

/** Missing qualified renderers are an integration error, never silently replaced by an unavailable card; an admitted caller without realm facts gets the unavailable summary. */
export function createV2UnavailableRenderer(readOnlyPage: V2ReadOnlyPage): UiTheme['renderUnavailable'] {
  return props => {
    const t = v2Messages.translator(props.locale)
    const hasReadOnly = props.admitted && props.readOnlyFacts !== undefined
    const layout = hasReadOnly ? readOnlyPage(props) : undefined
    if (hasReadOnly && !layout) throw new Error(`v2_unqualified_layout_missing:${props.surface}:${props.route}`)
    if (hasReadOnly && props.securityPage && layout!.split(V2_SECURITY_SLOT).length !== 2) throw new Error('v2_unqualified_security_slot_missing_or_duplicated')
    const contact = publicContactEmail(props.supportEmail)
    const path = props.route.startsWith('/') ? props.route : '/'
    const homeHref = props.surface === 'xwhm' ? '/whm' : props.surface === 'xmail' ? '/mail/inbox' : '/home'
    const currentRoute = canonicalNavigationRoute(props.route)
    const activeSection = visibleRegisteredNavigation(props.visibility)
      .find(item => item.surface === props.surface)
      ?.sections.find(section => section.pages.some(page => page.route === currentRoute))
    const sectionLabel = activeSection ? catalogText(props.locale, `nav.section.${props.surface}.${activeSection.id}.name`, activeSection.name) : undefined
    const fallbackHeader = pageHeader(t, {
      breadcrumb: [
        { label: t('Home'), href: homeHref },
        ...(sectionLabel && sectionLabel !== props.heading ? [{ label: sectionLabel }] : []),
        { label: props.heading },
      ],
      title: props.heading,
    })
    const href = (locale = props.locale, theme = props.theme) => `${path}?${new URLSearchParams({ lang: locale, theme, density: props.density })}`
    const content = `<section class="v2-unavailable" data-surface="${props.surface}" data-tool-availability="unverified"${props.securityPage ? ' data-security-page="true"' : ''}${props.surface === 'xpanel' && props.route === '/domains/reverse-proxy' ? ' data-unqualified-route="/domains/reverse-proxy"' : ''}>${layout ?? fallbackHeader}${props.securityPage && !layout ? V2_SECURITY_SLOT : ''}${props.actionState ? actionState(projectActionState({ ...props.actionState, locale: props.locale })) : ''}${props.securityPage ? '' : workspaceSummary(props)}${!props.securityPage && contact ? `<p>${escapeHtml(t('Write to'))} <a href="mailto:${escapeHtml(contact)}"><bdi dir="ltr">${escapeHtml(contact)}</bdi></a>.</p>` : ''}<div role="alert" data-auth-error hidden></div><p role="status" data-auth-status></p></section>`
    const paletteEntries = registeredPaletteEntries(props)
    const hasPalette = paletteEntries.length > 0
    return renderV2Shell(t, {
      branding: props.branding, surface: props.surface, activeRoute: props.route, visibility: props.visibility,
      homeHref,
      sidebarHtml: registeredSidebar(t, props), realtimeEnabled: false,
      ...(hasPalette
        ? { commandPalette: { entries: paletteEntries } }
        : { searchHtml: `<button type="button" class="v2-search" disabled aria-label="${escapeHtml(t('Search'))}" title="${escapeHtml(t('Unavailable'))}">${escapeHtml(t('Search'))}</button>` }),
      languages: alternateLocales(props.locale).map(locale => ({ tag: locale.tag, href: href(locale.tag) })),
      scheme: { current: props.theme, toggleHref: href(props.locale, props.theme === 'dark' ? 'light' : 'dark') },
      account: { signedIn: props.signedIn, username: props.session?.username, roleLabel: props.session?.role, signInHref: '/login', ...(props.signedIn ? { securityHref: props.surface === 'xwhm' ? '/whm/security/sign-in' : props.surface === 'xmail' ? '/mail/settings/security' : '/security/account' } : {}) },
      contentHtml: content,
    })
  }
}

export const V2_UNAVAILABLE_CSS = `.v2-unavailable,.v2-unavailable__panel,.v2-unavailable__summary{display:flex;flex-direction:column;gap:var(--space-3);min-inline-size:0}.v2-unavailable [data-auth-status]:empty{display:none}.v2-unavailable__panel,.v2-unavailable__summary{gap:var(--space-2);padding:var(--v2-panel-padding)}
.v2-unavailable__fields,.v2-unavailable__facts{display:grid;grid-template-columns:repeat(2,minmax(0,1fr));gap:12px}.v2-unavailable__field,.v2-unavailable__facts>div{display:flex;flex-direction:column;align-items:stretch;gap:var(--space-1);min-inline-size:0;text-align:start}.v2-unavailable__facts>div{gap:4px;padding:12px var(--space-2);border-radius:var(--radius-control);border:1px solid var(--line);background:var(--subtle)}.v2-unavailable__facts dt{font-size:12px;color:var(--muted)}.v2-unavailable__facts dd{font-size:13px;font-weight:500;overflow-wrap:anywhere}.v2-unavailable__facts bdi{display:inline;unicode-bidi:isolate}.v2-unavailable__field>label{padding-inline:13px;font-size:13px;line-height:1.25;font-weight:600}.v2-unavailable__field>input,.v2-unavailable__field>textarea,.v2-unavailable__field>select{inline-size:100%;text-align:var(--v2-control-align,start)}.v2-unavailable__actions{display:flex;flex-wrap:wrap;gap:var(--space-1)}.v2-unavailable [data-workspace-account-empty],.v2-unavailable [data-mfa-optional-link]{font-size:13px;color:var(--text-2)}
@media(max-width:600px){.v2-unavailable__fields,.v2-unavailable__facts{grid-template-columns:1fr}}`
