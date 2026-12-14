import { unqualifiedTools } from './data/index.ts'
import { navigation } from './data/navigation.ts'
import type { CatalogTool, NavPage, NavSurface } from './types.ts'
import { visibleTools, type VisibilityContext } from './visibility.ts'

/** Subdocuments inherit one canonical page's authority and capability placement. */
export const registeredDocumentAliases = Object.freeze([
  ...['/software/store', '/software/store/app', '/software/store/install', '/software/store/progress', '/software/store/installed', '/software/store/updates', '/software/store/error']
    .map(route => Object.freeze({ route, parentRoute: '/software/installer' })),
  ...['/whm/software/store', '/whm/software/store/extensions', '/whm/software/store/activity']
    .map(route => Object.freeze({ route, parentRoute: '/whm/software/site-software' })),
  // Search retains Inbox document authority; its own tool/feature gate stays independent.
  ...['/mail/sent', '/mail/drafts', '/mail/trash', '/mail/search']
    .map(route => Object.freeze({ route, parentRoute: '/mail/inbox' })),
  Object.freeze({ route: '/whm/resellers/more', parentRoute: '/whm/resellers' }),
  Object.freeze({ route: '/whm/dns/more', parentRoute: '/whm/dns' }),
  Object.freeze({ route: '/whm/services/more', parentRoute: '/whm/services' }),
  Object.freeze({ route: '/whm/backups/restore-more', parentRoute: '/whm/backups/restore' }),
])
const canonicalParents = new Map(registeredDocumentAliases.map(row => [row.route, row.parentRoute]))
export const canonicalNavigationRoute = (route: string): string => canonicalParents.get(route) ?? route

const pagesByRoute = new Map(navigation.flatMap(surface => surface.sections.flatMap(section => section.pages.map(page => [page.route, page] as const))))

const allowsPageRole = (page: NavPage, ctx: VisibilityContext): boolean => {
  if (ctx.principal.kind === 'user') return page.roles.includes('owner')
  if (ctx.principal.kind === 'root') return page.roles.some(role => role === 'root' || role === 'reseller' || role.startsWith('reseller:'))
  if (ctx.principal.kind !== 'reseller') return false
  return page.roles.some(role => role === 'reseller'
    || (role.startsWith('reseller:') && ctx.reseller?.acl.some(acl => role === `reseller:${acl}`)))
}

/** Role admission for a registered document, independent of tool qualification. */
export const canOpenRegisteredRoute = (route: string, ctx?: VisibilityContext): boolean => {
  const page = pagesByRoute.get(canonicalNavigationRoute(route))
  return ctx !== undefined && page !== undefined && allowsPageRole(page, ctx)
}

/** Registered documents may show disabled capabilities; this does not qualify any tool. */
export const visibleRegisteredNavigation = (
  ctx?: VisibilityContext,
  registry: readonly NavSurface[] = navigation,
): NavSurface[] => {
  if (ctx === undefined) return []
  return registry.map(surface => ({
    ...surface,
    sections: surface.sections.map(section => ({
      ...section,
      pages: section.pages.filter(page => allowsPageRole(page, ctx)),
    })).filter(section => section.pages.length > 0),
  })).filter(surface => surface.sections.length > 0)
}

/**
 * Mounted workspaces that open on their implemented core tool. The page's other tools stay
 * individually unqualified and the workspace keeps their controls disabled.
 */
const WORKSPACE_CORE_TOOLS: Readonly<Record<string, string>> = {
  // Primary host/reseller/recovery tabs open on their core tool; folded subtabs stay behind registered aliases.
  '/whm/resellers': 'reseller-center',
  '/whm/services': 'restart-web',
  '/whm/backups/restore': 'backup-restoration',
  '/whm/services/health': 'service-config-health',
  '/whm/panel/developer': 'api-explorer',
  '/whm/panel/integrations': 'integrations-hub',
  '/whm/panel/settings': 'aapanel-panel-general',
  '/whm/panel/branding': 'panel-branding',
  '/whm/panel/languages': 'application-locales',
  '/whm/panel/whmcs': 'whmcs-integration',
  // The owner proxy switch is a domain workspace write; the page's other aaPanel proxy tools stay unqualified.
  '/domains/reverse-proxy': 'domains',
  // The owner edits one site's settings; the page's aaPanel tools are root-only catalog entries, so manage-domain opens it.
  '/domains/site-settings': 'manage-domain',
  // Only the bounded Apache account file workflow; server/Nginx rewrite tooling stays unqualified.
  '/software/htaccess': 'domain-htaccess',
  '/email/calendars-contacts': 'calendars-contacts-management',
  '/mail/later': 'webmail-search',
  '/mail/settings/spam': 'webmail-spam-box',
  '/whm/software/updates': 'os-update',
  '/whm/software/catalog': 'software-center',
  // The software center's component catalog also holds these pages' module and runtime rows.
  '/whm/software/modules': 'software-center',
  '/whm/software/runtimes': 'software-center',
  '/whm/server/upgrade': 'panel-upgrade',
  // Read-only DNS checks; the bulk DNS record tools on this page stay unqualified.
  '/whm/email/quality': 'mail-quality',
  // Manual installation only; CSR generation stays unqualified.
  '/whm/ssl/install': 'install-ssl',
  // In-panel announcements only; the email-all tools stay unqualified.
  '/whm/accounts/announcements': 'panel-news',
  // Root-only facts and redacted bundle; tweak-support stays unqualified.
  '/whm/support': 'support-center',
  // Zone editor opens on core zone management; bulk TTL and diagnostics sit on the folded tab.
  '/whm/dns': 'dns-zone-manager',
  '/whm/monitoring/processes': 'process-manager',
  '/whm/monitoring/logs': 'aapanel-os-log-audit',
  '/whm/security/sign-in': 'security-policies',
  '/whm/transfers': 'review-transfers-and-restores',
  '/whm/email/delivery': 'mail-delivery-reports',
  '/whm/email/server': 'mta-basic-editor',
  // Routing is part of the same root-only Postfix observation; a reseller DNS ACL does not admit it.
  '/whm/email/routing': 'mta-basic-editor',
  '/whm/databases': 'databases-admin',
  '/whm/databases/users': 'db-users-admin',
  // Server version, status and variables come from the same root MariaDB connection as the process list.
  '/whm/databases/servers': 'db-process-list',
  // Read-only MariaDB observations; the full tuning/apply tool remains unqualified.
  '/whm/databases/tuning': 'db-process-list',
  '/whm/server/cron': 'aapanel-cron-tasks',
  '/whm/server/networking': 'change-hostname',
  '/whm/services/ftp': 'ftp-server-config',
  '/whm/services/certificates': 'service-ssl-certificates',
  '/whm/accounts/health': 'account-health',
  '/whm/panel/notifications': 'notification-center',
  '/whm/security/antivirus': 'aapanel-clamav',
  '/whm/security/isolation': 'account-isolation',
  '/whm/dns/cluster': 'dns-cluster',
  '/whm/server/nodes': 'linked-server-nodes',
  '/whm/server/ips': 'ip-addresses-list',
  '/whm/resellers/privileges': 'reseller-privileges',
  '/email/filters': 'global-email-filters',
  '/files/git': 'git-version-control',
  '/metrics/traffic': 'bandwidth',
  '/mail/settings/calendars': 'webmail-dav-config',
}

export type CatalogPageDisposition = 'live' | 'host-gated' | 'unavailable'

/** Explicit G1 dispositions for xWHM catalog pages with conditional, host-gated, or unverified capabilities. */
export const CATALOG_PAGE_DISPOSITIONS: Readonly<Record<string, CatalogPageDisposition>> = Object.freeze({
  '/whm/preferences': 'live',
  '/whm/email/bcc': 'live',
  '/whm/email/marketing': 'live',
  '/whm/services/nginx-proxy': 'live',
  '/whm/services/ftp-log-analysis': 'host-gated',
  '/whm/services/default-index': 'host-gated',
  '/whm/software/deployments': 'host-gated',
  '/whm/software/application-projects': 'host-gated',
  '/whm/software/composer': 'host-gated',
  '/whm/server/file-sharing': 'host-gated',
  '/whm/dns/providers': 'unavailable',
  '/whm/dns/cluster': 'unavailable',
  '/whm/transfers/server': 'unavailable',
  '/whm/server/nodes': 'unavailable',
})

const navCache = new WeakMap<readonly CatalogTool[], Map<string, NavSurface[]>>()

const visibilityCacheKey = (ctx: VisibilityContext, catalogLen: number): string => {
  const p = ctx.principal
  const pKey = p.kind === 'root' ? 'root'
    : p.kind === 'reseller' ? `reseller\0${ctx.reseller?.acl ? [...ctx.reseller.acl].join(',') : ''}`
      : `user\0${p.accountId.trim().length > 0 ? '1' : '0'}`
  const dfKey = ctx.disabledFeatures === undefined ? 'u' : ctx.disabledFeatures.size === 0 ? '' : [...ctx.disabledFeatures].sort().join(',')
  const atKey = ctx.allowedToolIds === undefined ? 'u' : ctx.allowedToolIds.size === 0 ? '' : [...ctx.allowedToolIds].sort().join(',')
  return `${catalogLen}\x1f${pKey}\x1f${dfKey}\x1f${atKey}`
}

const cloneNavSurfaces = (surfaces: readonly NavSurface[]): NavSurface[] =>
  surfaces.map(surface => ({
    ...surface,
    sections: surface.sections.map(section => ({
      ...section,
      pages: section.pages.slice(),
    })),
  }))

/** Pages require their full capability set or an explicitly scoped implemented workspace. */
export const visibleNavigation = (
  ctx?: VisibilityContext,
  catalog: readonly CatalogTool[] = unqualifiedTools,
  design: readonly NavSurface[] = navigation,
): NavSurface[] => {
  if (ctx === undefined) return []
  let byCtx: Map<string, NavSurface[]> | undefined
  let cacheKey = ''
  if (design === navigation) {
    byCtx = navCache.get(catalog)
    if (!byCtx) {
      byCtx = new Map()
      navCache.set(catalog, byCtx)
    }
    cacheKey = visibilityCacheKey(ctx, catalog.length)
    const cached = byCtx.get(cacheKey)
    if (cached !== undefined) return cloneNavSurfaces(cached)
  }
  const allowed = new Set(visibleTools(catalog, ctx).map(tool => tool.id))
  // Home opens once the session names an account. Its tools stay listed, qualified or not.
  const accountResolved = ctx.principal.kind === 'user' && ctx.principal.accountId.trim().length > 0
  if (allowed.size === 0 && !accountResolved) {
    if (byCtx) {
      if (byCtx.size >= 128) byCtx.clear()
      byCtx.set(cacheKey, [])
    }
    return []
  }
  const pageReady = (page: NavPage): boolean => {
    if (!allowsPageRole(page, ctx)) return false
    if (page.route === '/home' && accountResolved) return true
    if (page.tools.length === 0) return false
    // The mail routing policy API is root-only, so a reseller DNS ACL alone never admits this page.
    if (page.route === '/whm/email/routing' && ctx.principal.kind !== 'root') return false
    if (page.tools.every(id => allowed.has(id))) return true
    // The server dashboard reads the same host sample as Server Information.
    // Its own tools stay on this page, and the page opens once that probe is verified.
    if (page.route === '/whm' && allowed.has('server-information')) return true
    // The audit log opens once the audit_log probe can read the log. The page's
    // other tools stay listed and do not have to be verified first.
    if (page.route === '/whm/audit' && allowed.has('audit-log')) return true
    // Only these native operations admit the workspace; broader page tools remain
    // individually unqualified and their unavailable controls stay disabled.
    if (page.route === '/whm/plans/features') return allowed.has('feature-list-crud')
    if (['/whm/server/setup', '/whm/services/web', '/whm/security/ssh'].includes(page.route)) {
      return allowed.has('server-settings-edit')
    }
    if (page.route === '/software/php') return allowed.has('domain-php-settings')
    if (page.route === '/domains/zone-editor') return allowed.has('dns-zone-records')
    // Force HTTPS is one switch on this page; the API refuses it until that tool is qualified.
    if (page.route === '/domains') return allowed.has('domains') && allowed.has('create-domain')
    const core = WORKSPACE_CORE_TOOLS[page.route]
    return core !== undefined && allowed.has(core)
  }
  const result = design.map(surface => ({
    ...surface,
    sections: surface.sections.map(section => ({
      ...section,
      pages: section.pages.filter(pageReady),
    })).filter(section => section.pages.length > 0),
  })).filter(surface => surface.sections.length > 0)
  if (byCtx) {
    if (byCtx.size >= 128) byCtx.clear()
    byCtx.set(cacheKey, result)
    return cloneNavSurfaces(result)
  }
  return result
}
