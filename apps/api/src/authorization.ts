import { tools } from '@xpanel/catalog'
import { join } from 'node:path'
import { assertAcl, assertCanSeeAccount, defaultServerRoles, fail, isUuid, roleDisabledFeatures, SERVER_OPERATIONS_STATE, validateServerRoles } from '@xpanel/core'
import type { Account, ResellerAcl } from '@xpanel/core'
import { readJsonIfExists } from '@xpanel/state'
import type { StateStore } from '@xpanel/state'
import type { AuthenticatedCaller } from './auth.ts'
import { assertDemoModeAdmits } from './demo-mode.ts'

export interface RoutePolicy {
  resource: string
  scopeAccess?: 'read' | 'write'
  acl?: ResellerAcl
  rootOnly?: boolean
  toolIds?: readonly string[]
}

export interface MailboxPrincipalAccess {
  mailbox: string
  serviceUserId: string
  account: Account
}

export type PrincipalContext =
  | { kind: 'root'; id: string; username: string }
  | { kind: 'reseller'; id: string; username: string }
  | { kind: 'user'; id: string; username: string; accountId: string }
  | { kind: 'mailbox'; id: string; username: string; accountId: string; mailbox: string; serviceUserId?: string }

const readMethods = new Set(['GET', 'HEAD', 'OPTIONS'])
const toolById = new Map(tools.map(tool => [tool.id, tool]))
// The authenticated caller is unique to this request; clients cannot supply or replace this policy binding.
const requestPolicies = new WeakMap<AuthenticatedCaller, RoutePolicy>()

export const extractMailboxBinding = (caller: AuthenticatedCaller): { kind: 'id' | 'address'; value: string } | null => {
  const extCaller = caller as AuthenticatedCaller & {
    mailbox?: string | null
    mailboxId?: string | null
    serviceUserId?: string | null
    principalKind?: string | null
  }
  const extPrincipal = caller.principal as {
    kind?: string
    username?: string
    mailbox?: string | null
    mailboxId?: string | null
    serviceUserId?: string | null
  }

  const directId = extCaller.mailboxId ?? extCaller.serviceUserId ?? extPrincipal.mailboxId ?? extPrincipal.serviceUserId
  if (typeof directId === 'string' && directId.trim().length > 0) {
    return { kind: 'id', value: directId.trim().toLowerCase() }
  }
  const directMailbox = extCaller.mailbox ?? extPrincipal.mailbox
  if (typeof directMailbox === 'string' && directMailbox.trim().length > 0) {
    return { kind: 'address', value: directMailbox.trim().toLowerCase() }
  }
  if ((extCaller.principalKind === 'mailbox' || extPrincipal.kind === 'mailbox') && typeof extPrincipal.username === 'string') {
    const candidate = extPrincipal.username.trim().toLowerCase()
    if (candidate.includes('@')) return { kind: 'address', value: candidate }
    if (isUuid(candidate as unknown)) return { kind: 'id', value: candidate }
  }

  for (const rawScope of caller.scopes) {
    if (!rawScope.startsWith('mailbox:')) continue
    const rawTarget: string = rawScope.slice('mailbox:'.length).trim().toLowerCase()
    if (!rawTarget || rawTarget === '*' || rawTarget === 'read' || rawTarget === 'write') continue
    if (rawTarget.includes('@')) return { kind: 'address', value: rawTarget }
    const colonIdx = rawTarget.indexOf(':')
    if (colonIdx > 0 && colonIdx < rawTarget.length - 1) {
      const localPart = rawTarget.slice(0, colonIdx)
      const domainPart = rawTarget.slice(colonIdx + 1)
      return { kind: 'address', value: `${localPart}@${domainPart}` }
    }
    if (isUuid(rawTarget as unknown)) return { kind: 'id', value: rawTarget }
  }
  return null
}

export const isMailboxPrincipal = (caller: AuthenticatedCaller): boolean => {
  const extCaller = caller as AuthenticatedCaller & { principalKind?: string | null }
  const extPrincipal = caller.principal as { kind?: string }
  return extCaller.principalKind === 'mailbox' || extPrincipal.kind === 'mailbox' || extractMailboxBinding(caller) !== null
}

export const isMailboxRouteAllowed = (pathname: string, method: string): boolean => {
  if (/^\/api\/webmail(?:\/|$)/.test(pathname)) return true
  if (/^\/api\/mail\/filters(?:\/|$)/.test(pathname)) return true
  if (method === 'GET' && pathname === '/api/auth/me') return true
  if ((pathname === '/api/auth/ui-preferences' || pathname === '/api/auth/personal-preferences') && (method === 'GET' || method === 'PUT')) return true
  if (method === 'POST' && (pathname === '/api/auth/logout' || pathname === '/api/auth/change-password')) return true
  return false
}

/** A grant is explicit: an empty set and unrelated root-owned grants never expand access. */
export const hasApiScope = (caller: AuthenticatedCaller, scope: string): boolean => {
  const resource = scope.slice(0, scope.lastIndexOf(':'))
  if (caller.scopes.includes('*') || caller.scopes.includes(scope) || caller.scopes.includes(`${resource}:*`)) {
    return true
  }
  if (isMailboxPrincipal(caller)) {
    const nonMailboxScopes = caller.scopes.filter(s => !s.startsWith('mailbox:'))
    if (nonMailboxScopes.length === 0 && (resource === 'webmail' || resource === 'mail' || resource === 'auth')) {
      return true
    }
  }
  return false
}

export const assertApiScope = (caller: AuthenticatedCaller, scope: string): void => {
  if (!hasApiScope(caller, scope)) return fail('FORBIDDEN', 'API token does not grant this operation', { requiredScope: scope })
}

/** Every protected route family declares a resource and a method-sensitive reseller privilege. */
export const policyForRequest = (pathname: string, method: string): RoutePolicy => {
  const read = readMethods.has(method)
  if (/^\/api\/auth(?:\/|$)/.test(pathname)) return { resource: 'auth' }
  // Issuance re-checks the exact target account or mailbox; these rows only admit the issuing role and feature.
  if (pathname === '/api/handoff/xpanel') return { resource: 'handoff', acl: 'edit-account' }
  if (pathname === '/api/handoff/xmail') return { resource: 'handoff', acl: 'edit-account', toolIds: ['email-accounts'] }
  if (pathname === '/api/events/recent') return { resource: 'events' }
  if (pathname === '/api/catalog') return { resource: 'catalog' }
  if (pathname === '/api/account/preferences') return { resource: 'account-preferences', toolIds: ['account-preferences'] }
  if (pathname === '/api/account/team-audit') return { resource: 'team-audit-log', acl: 'list-accounts', toolIds: ['team-audit-log'] }
  if (pathname === '/api/account/server-information') return { resource: 'server-information', acl: 'list-accounts', toolIds: ['xpanel-server-information'] }
  if (pathname === '/api/account/perl-modules' || pathname === '/api/account/perl-modules/log' || pathname === '/api/account/perl-modules/search') return { resource: 'perl-modules', acl: read ? 'list-accounts' : 'edit-account', toolIds: ['perl-modules'] }
  if (pathname === '/api/account/images') return { resource: 'images', acl: read ? 'list-accounts' : 'edit-account', toolIds: ['images'] }
  if (pathname === '/api/account/website-backups') return { resource: 'website-backups', acl: read ? 'list-accounts' : 'edit-account', toolIds: ['website-backups'] }
  if (/^\/api\/account\/collaboration(?:\/calendars(?:\/[0-9a-f]{32})?)?$/.test(pathname)) return { resource: 'webmail', acl: 'edit-account', toolIds: ['email-accounts', 'calendars-contacts-management', 'calendars-contacts-sharing', 'calendars-contacts-config'] }
  if (pathname === '/api/account/mailx/collections') return { resource: 'webmail', acl: 'edit-account', toolIds: ['email-accounts', 'calendars-contacts-management', 'calendars-contacts-config'] }
  if (pathname === '/api/account/mailx/greylisting') return { resource: 'mail', acl: read ? 'list-accounts' : 'edit-account', toolIds: ['email-accounts', 'greylisting'] }
  if (pathname === '/api/account/mailx/routing') return { resource: 'mail', acl: read ? 'list-accounts' : 'edit-account', toolIds: ['email-accounts', 'email-routing'] }
  if (pathname === '/api/account/mailx/deliverability') return { resource: 'mail', acl: 'list-accounts', scopeAccess: 'read', toolIds: ['email-accounts', 'email-deliverability'] }
  if (pathname === '/api/account/mailx/track-delivery') return { resource: 'mail', acl: 'list-accounts', toolIds: ['email-accounts', 'track-delivery'] }
  if (pathname === '/api/account/mailx/mail-tools/lists') return { resource: 'mail', acl: read ? 'list-accounts' : 'edit-account', toolIds: ['email-accounts', 'mailing-lists'] }
  if (/^\/api\/account\/mailx\/mail-tools(?:\/(?:learn|apply))?$/.test(pathname)) return { resource: 'mail', acl: read ? 'list-accounts' : 'edit-account', toolIds: ['email-accounts', 'spam-filters'] }
  if (/^\/api\/account\/mailx\/archive(?:\/retention)?$/.test(pathname)) return { resource: 'mail', acl: read ? 'list-accounts' : 'edit-account', toolIds: ['email-accounts', 'email-archive'] }
  if (pathname === '/api/admin/preferences') return { resource: 'admin-preferences', toolIds: ['aapanel-language-theme'] }
  if (/^\/api\/account\/file-restoration(?:\/(?:browse|preview|restore))?$/.test(pathname)) return { resource: 'backups', acl: 'edit-account', toolIds: ['file-restoration'], ...(method === 'POST' && !pathname.endsWith('/restore') ? { scopeAccess: 'read' as const } : {}) }
  if (pathname === '/api/admin/favorites') return { resource: 'admin-preferences', toolIds: ['whm-home-favorites'] }
  if (pathname === '/api/admin/notifications' || pathname === '/api/admin/notifications/read') return { resource: 'admin-preferences', toolIds: ['whm-notifications'] }
  if (/^\/api\/account\/backups(?:\/|$)/.test(pathname)) return { resource: 'backups', acl: 'edit-account', toolIds: [/(?:preview|preview\.csv|restore)$/.test(pathname) ? 'backup-restoration' : 'backup'], ...(method === 'POST' && /\/preview$/.test(pathname) ? { scopeAccess: 'read' as const } : {}) }
  if (/^\/api\/account\/cron(?:\/|$)/.test(pathname)) return { resource: 'cron', acl: pathname === '/api/account/cron/preview' ? 'list-accounts' : 'edit-account', toolIds: ['cron-jobs'], ...(method === 'POST' && pathname === '/api/account/cron/preview' ? { scopeAccess: 'read' as const } : {}) }
  if (pathname === '/api/account/ssh/keys') return { resource: 'ssh', acl: 'edit-account', toolIds: ['ssh-access'] }
  if (pathname === '/api/account/terminal') return { resource: 'shell', acl: 'edit-account', toolIds: ['terminal'] }
  if (/^\/api\/account\/dynamic-dns(?:\/|$)/.test(pathname)) return { resource: 'dynamic-dns', acl: 'edit-account', toolIds: ['dynamic-dns'] }
  if (pathname === '/api/account/optimize') return { resource: 'optimize', acl: 'list-accounts', toolIds: ['optimize-website'], scopeAccess: 'read' }
  // Apps, caches and containers each check their own plan feature in the agent.
  if (pathname === '/api/account/runtime' || pathname === '/api/account/runtime/log') return { resource: 'runtime', acl: read ? 'list-accounts' : 'edit-account', toolIds: [] }
  if (pathname === '/api/account/applications' || pathname === '/api/account/applications/jobs' || pathname === '/api/account/applications/recover') return { resource: 'applications', acl: read ? 'list-accounts' : 'edit-account', toolIds: ['application-manager'] }
  if (pathname === '/api/account/git') return { resource: 'git', acl: 'edit-account', toolIds: ['git-version-control'] }
  if (pathname === '/api/account/git/view') return { resource: 'git', acl: 'list-accounts', toolIds: ['git-version-control', 'gitweb'], scopeAccess: 'read' }
  if (pathname === '/api/account/email/disk-usage' || pathname === '/api/account/email/disk-usage/cleanup') return { resource: 'mail', acl: read ? 'list-accounts' : 'edit-account', toolIds: ['email-disk-usage'] }
  if (/^\/api\/account\/staging(?:\/|$)/.test(pathname)) return { resource: 'staging', acl: 'edit-account', toolIds: ['site-staging'], ...(method === 'POST' && pathname.endsWith('/review') ? { scopeAccess: 'read' as const } : {}) }
  if (pathname === '/api/account/packages') return { resource: 'account-packages', acl: 'edit-account', toolIds: ['php-pear-packages'] }
  if (pathname === '/api/account/database-remote-access') return { resource: 'databases', acl: 'edit-account', toolIds: ['remote-database-access'] }
  if (pathname === '/api/account/ftp/sessions' || pathname === '/api/account/ftp/sessions/disconnect') return { resource: 'files', acl: 'edit-account', toolIds: ['ftp-connections'] }
  if (pathname === '/api/account/ftp/anonymous') return { resource: 'files', acl: 'edit-account', toolIds: ['anonymous-ftp'] }
  if (pathname === '/api/account/ftp/monthly-report') return { resource: 'files', acl: 'list-accounts', toolIds: ['web-stats-ftp'] }
  if (/^\/api\/account\/database-engines\/(?:postgresql|phppgadmin)$/.test(pathname)) return { resource: 'databases', acl: 'list-accounts', toolIds: [pathname.endsWith('/postgresql') ? 'postgresql-databases' : 'phppgadmin'] }
  if (/^\/api\/account\/database-engines\/postgresql\/(?:users|databases)(?:\/|$)/.test(pathname)) return { resource: 'databases', acl: 'edit-account', toolIds: ['postgresql-databases'] }
  if (/^\/api\/account\/database-engines\/phpmyadmin(?:\/sign-on)?$/.test(pathname)) return { resource: 'databases', acl: 'edit-account', toolIds: ['phpmyadmin'] }
  if (pathname === '/api/account/database-engines/phppgadmin/sign-on') return { resource: 'databases', acl: 'edit-account', toolIds: ['phppgadmin'] }
  if (pathname === '/api/account/developer' || /^\/api\/account\/developer\/(?:functions|call|openapi)$/.test(pathname)) return { resource: 'developer', scopeAccess: 'read', toolIds: ['api-shell'] }
  if (pathname === '/api/metrics') return { resource: 'metrics', rootOnly: true, scopeAccess: 'read' }
  if (['/api/server/panel/developer', '/api/server/panel/integrations'].includes(pathname) || /^\/api\/server\/panel\/developer\/(?:functions|call|openapi)$/.test(pathname)) return { resource: 'server', rootOnly: true, scopeAccess: 'read' }
  if (/^\/api\/account\/pgp(?:\/|$)/.test(pathname)) return { resource: 'pgp', acl: 'edit-account', toolIds: ['email-encryption'] }
  if (/^\/api\/domains\/[0-9a-f-]{36}\/site-publisher(?:\/|$)/.test(pathname)) return { resource: 'site-publisher', acl: 'edit-account', toolIds: ['site-publisher'], ...(pathname.endsWith('/preview') ? { scopeAccess: 'read' as const } : {}) }
  if (/^\/api\/account\/logs\/[0-9a-f-]{36}\/(?:access|error)$/.test(pathname)) return { resource: 'logs', acl: 'list-accounts', toolIds: [pathname.endsWith('/access') ? 'raw-access' : 'errors'] }
  if (pathname === '/api/account/logs/settings' || /^\/api\/account\/logs\/archives(?:\/[^/]+)?$/.test(pathname)) return { resource: 'logs', acl: read ? 'list-accounts' : 'edit-account', toolIds: ['raw-access'] }
  if (/^\/api\/account\/logs\/[0-9a-f-]{36}\/access\/download$/.test(pathname)) return { resource: 'logs', acl: 'list-accounts', toolIds: ['raw-access'] }
  if (pathname === '/api/account/web-stats') return { resource: 'analytics', acl: method === 'GET' ? 'list-accounts' : 'edit-account', toolIds: method === 'GET' ? [] : ['metrics-editor'] }
  if (pathname.startsWith('/api/account/web-stats/webalizer/')) return { resource: 'analytics', acl: 'list-accounts', toolIds: ['web-stats-webalizer'] }
  if (pathname === '/api/server/web-stats' || pathname === '/api/server/web-stats/process') return { resource: 'server', rootOnly: true }
  if (pathname === '/api/account/home' || pathname === '/api/account/security/summary') return { resource: 'accounts', scopeAccess: 'read' }
  if (pathname === '/api/account/site-health') return { resource: 'health', acl: 'list-accounts', toolIds: ['account-health-overview'] }
  if (pathname === '/api/account/resources/live') return { resource: 'accounts', acl: 'list-accounts', toolIds: ['resource-usage'], scopeAccess: 'read' }
  if (pathname === '/api/account/resources/folders') return { resource: 'accounts', acl: 'list-accounts', toolIds: ['resource-usage'], scopeAccess: 'read' }
  if (pathname === '/api/account/php/ini' || pathname === '/api/account/php/ini/preview' || pathname === '/api/account/php/ini/apply') {
    const previewOrRead = read || pathname === '/api/account/php/ini/preview'
    return { resource: 'php', acl: previewOrRead ? 'list-accounts' : 'edit-account', toolIds: ['multiphp-ini-editor'], ...(method === 'POST' && pathname === '/api/account/php/ini/preview' ? { scopeAccess: 'read' as const } : {}) }
  }
  if (pathname === '/api/account/domains/proxy-rules' || /^\/api\/account\/domains\/proxy-rules\/(?:[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}|[a-z0-9.-]{1,253})$/.test(pathname)) {
    return { resource: 'domains', acl: read ? 'list-accounts' : 'edit-account', toolIds: ['domains'] }
  }
  if (pathname === '/api/account/proxy-projects' || /^\/api\/account\/proxy-projects\/[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}(?:\/rules)?$/.test(pathname)) {
    return { resource: 'domains', acl: read ? 'list-accounts' : 'edit-account', toolIds: ['domains'] }
  }
  if (/^\/api\/account\/domains\/[0-9a-f-]{36}\/certificate$/.test(pathname)) return { resource: 'domains', acl: 'list-accounts', toolIds: ['domains'], scopeAccess: 'read' }
  if (/^\/api\/account\/domains\/[0-9a-f-]{36}\/force-https$/.test(pathname)) return { resource: 'domains', acl: 'edit-account', toolIds: ['domains', 'force-https-redirect'] }
  if (/^\/api\/account\/domains\/[0-9a-f-]{36}\/redirect$/.test(pathname) || pathname === '/api/account/domains/rename-primary') return { resource: 'domains', acl: 'edit-account', toolIds: ['domains'] }
  if (pathname === '/api/account/databases/inspect' || pathname === '/api/account/databases/sql-preview') return { resource: 'databases', acl: 'list-accounts', toolIds: ['mysql-databases'], scopeAccess: 'read' }
  if (/^\/api\/account\/databases\/[0-9a-f-]{36}\/charset$/.test(pathname)) return { resource: 'databases', acl: 'edit-account', toolIds: ['mysql-databases'] }
  if (pathname === '/api/account/traffic-monitor') return { resource: 'analytics', acl: 'list-accounts', toolIds: ['traffic-monitor'], scopeAccess: 'read' }
  if (pathname === '/api/account/traffic-monitor/block-ip') return { resource: 'edge', acl: 'edit-account', toolIds: ['traffic-monitor', 'ip-blocker'] }
  if (/^\/api\/account\/email\/connect-devices(?:\/(?:autoconfig\.xml|apple\.mobileconfig|send-instructions))?$/.test(pathname)) return { resource: 'mail', acl: read ? 'list-accounts' : 'edit-account', toolIds: ['email-accounts', 'connect-devices'], ...(read ? { scopeAccess: 'read' as const } : {}) }
  if (pathname === '/api/account/web-disk') return { resource: 'files', acl: 'list-accounts', toolIds: ['web-disk'] }
  if (pathname === '/api/account/calendars-contacts/connection' || pathname === '/api/account/calendars-contacts/connection/apple.mobileconfig') return { resource: 'webmail', acl: 'list-accounts', toolIds: ['email-accounts', 'calendars-contacts-config'] }
  if (pathname === '/api/account/sec/waf') return { resource: 'waf', acl: read ? 'list-accounts' : 'edit-account', toolIds: ['modsecurity'] }
  if (pathname === '/api/account/ip-blocker' || pathname === '/api/account/edge-cache') return { resource: 'edge', acl: read ? 'list-accounts' : 'edit-account', toolIds: [pathname.endsWith('/ip-blocker') ? 'ip-blocker' : 'nginx-cache-control'] }
  if (pathname === '/api/account/leech-protection') return { resource: 'edge', acl: read ? 'list-accounts' : 'edit-account', toolIds: ['directory-privacy', 'leech-protection'] }
  if (/^\/api\/account\/sec\/cloudflare(?:\/zone|\/purge)?$/.test(pathname)) return { resource: 'cloudflare', acl: read ? 'list-accounts' : 'edit-account', toolIds: ['cloudflare-account'] }
  if (/^\/api\/account\/announcements(?:\/[0-9a-f-]{36}\/dismiss)?$/.test(pathname)) return { resource: 'accounts' }
  if (/^\/api\/account\/plugins(?:\/|$)/.test(pathname)) return { resource: 'accounts' }
  if (/^\/api\/account\/team(?:\/[0-9a-f-]{36}(?:\/(?:suspend|reinstate|password-link))?)?$/.test(pathname)) return { resource: 'team', acl: 'edit-account', toolIds: ['manage-team'] }
  if (pathname === '/api/account/database-insights') return { resource: 'database-insights', acl: 'list-accounts', toolIds: ['database-insights'] }
  if (pathname === '/api/account/virus-scan') return { resource: 'virus-scan', acl: read ? 'list-accounts' : 'edit-account', toolIds: ['virus-scanner'] }
  if (/^\/api\/account\/network-tools\/(?:dns|ping|traceroute|port)$/.test(pathname)) return { resource: 'network-tools', acl: 'list-accounts', toolIds: ['track-dns'], scopeAccess: 'read' }
  if (/^\/api\/certificate-workspace(?:\/|$)/.test(pathname)) return { resource: 'tls', acl: 'manage-ssl', toolIds: ['ssl-install'] }
  if (/^\/api\/security\/(?:workspace|ssh(?:\/keys)?)$/.test(pathname)) return { resource: 'security', rootOnly: true }
  if (pathname === '/api/search') return { resource: 'search', acl: 'list-accounts' }
  if (pathname === '/api/accounts/health') return { resource: 'accounts', acl: 'list-accounts', scopeAccess: 'read' }
  if (pathname === '/api/accounts/preflight') return { resource: 'accounts', acl: 'create-account', scopeAccess: 'read' }
  if (pathname === '/api/accounts/repair/preview') return { resource: 'accounts', rootOnly: true, scopeAccess: 'read' }
  if (pathname === '/api/accounts/repair/run') return { resource: 'accounts', rootOnly: true }
  if (/^\/api\/jobs(?:\/|$)/.test(pathname)) return { resource: 'jobs', rootOnly: true }
  if (pathname === '/api/server/mail-quality/check' || pathname === '/api/server/mail-trace') return { resource: 'server', rootOnly: true, scopeAccess: 'read' }
  if (/^\/api\/server\/default-index\/[^/]+\/preview$/.test(pathname)) return { resource: 'server', rootOnly: true, scopeAccess: 'read' }
  if (pathname === '/api/server/upgrade/preflight') return { resource: 'server', rootOnly: true, scopeAccess: 'read' }
  if (pathname === '/api/server/software-center/preview' || pathname === '/api/server/php/manage/preview') return { resource: 'server', rootOnly: true, scopeAccess: 'read' }
  if ([
    '/api/server/php/ini/preview',
    '/api/server/databases/tuning/preview',
    '/api/server/web-stack/preview',
    '/api/server/services/openlitespeed/config/preview',
    '/api/server/software/distro-packages/preview',
    '/api/server/software/app-installer/preview',
  ].includes(pathname)) return { resource: 'server', rootOnly: true, scopeAccess: 'read' }
  if (pathname === '/api/server/repair/preview') return { resource: 'server', rootOnly: true, scopeAccess: 'read' }
  if (pathname === '/api/server/services/pear/search' || pathname === '/api/server/sec/waf-vendors/preview') return { resource: 'server', rootOnly: true, scopeAccess: 'read' }
  if (/^\/api\/server\/panel\/languages(?:\/[A-Za-z0-9-]{1,35}\/catalog|\/copies(?:\/[A-Za-z0-9-]{1,35})?)?$/.test(pathname)) return { resource: 'languages', rootOnly: true }
  if (/^\/api\/server\/panel\/branding(?:\/(?:logo|favicon))?$/.test(pathname)) return { resource: 'branding', rootOnly: true }
  if (/^\/api\/server\/panel\/whmcs(?:\/(?:token|module|activity))?$/.test(pathname)) return { resource: 'whmcs', rootOnly: true }
  // Calls between linked servers carry a link token, which reaches nothing else.
  if (/^\/api\/server\/nodes\/peer\//.test(pathname)) return { resource: 'nodes', rootOnly: true }
  if (pathname === '/api/server/mail-log/delivery') return { resource: 'server', rootOnly: !read, acl: 'list-accounts', scopeAccess: 'read' }
  if (/^\/api\/(?:server|setup)(?:\/|$)/.test(pathname)) return { resource: 'server', rootOnly: true }
  if (/^\/api\/feature-lists(?:\/|$)/.test(pathname)) return { resource: 'feature-lists', acl: 'manage-feature-lists' }
  if (/^\/api\/plans(?:\/|$)/.test(pathname)) return { resource: 'plans', acl: 'manage-plans' }
  if (pathname === '/api/resellers/web-stats') return { resource: 'analytics', acl: 'edit-account' }
  if (/^\/api\/resellers(?:\/|$)/.test(pathname)) return { resource: 'resellers', rootOnly: !read }
  if (/^\/api\/accounts\/bandwidth\/(?:custom|reset|relief)$/.test(pathname)) return { resource: 'accounts', rootOnly: true }
  if (/^\/api\/accounts\/[^/]+\/files$/.test(pathname)) return { resource: 'files', acl: 'edit-account', toolIds: ['file-manager'] }
  if (/^\/api\/accounts\/[^/]+\/certificates(?:\/(?:install|[0-9a-f-]{36}))?$/.test(pathname)) return { resource: 'accounts', acl: 'manage-ssl', toolIds: ['ssl-install'] }
  if (/^\/api\/accounts\/[^/]+\/ssl(?:\/(?:keys|csrs|certificates)(?:\/[a-z0-9][a-z0-9_-]{0,63})?)?$/.test(pathname)) return { resource: 'tls', acl: 'manage-ssl', toolIds: [({ keys: 'ssl-private-keys', csrs: 'ssl-csrs' } as Record<string, string>)[pathname.split('/')[5] ?? ''] ?? 'ssl-certificates'] }
  // These delete a page, a file or a stuck move, not an account.
  if (/^\/api\/accounts\/(?:skeleton|web-templates|[^/]+\/rearrange)(?:\/|$)/.test(pathname)) return { resource: 'accounts', acl: read ? 'list-accounts' : 'edit-account' }
  // Polling an account creation needs the authority that started it.
  if (/^\/api\/accounts\/operations\/[^/]+$/.test(pathname)) return { resource: 'accounts', acl: 'create-account', scopeAccess: 'write' }
  if (/^\/api\/accounts(?:\/|$)/.test(pathname)) {
    const acl: ResellerAcl = read ? 'list-accounts'
      : /\/(?:suspend|unsuspend)$/.test(pathname) ? 'suspend-account'
      : method === 'DELETE' ? 'terminate-account'
      : pathname === '/api/accounts' && method === 'POST' ? 'create-account' : 'edit-account'
    return { resource: 'accounts', acl }
  }
  if (/^\/api\/ips(?:\/|$)/.test(pathname)) return { resource: 'ips', rootOnly: !read, acl: 'list-accounts' }
  if (pathname === '/api/mail/ips') return { resource: 'mail', rootOnly: true }
  if (/^\/api\/domains\/[^/]+\/htaccess(?:\/|$)/.test(pathname)) return { resource: 'files', acl: read ? 'list-accounts' : 'edit-account', toolIds: ['domain-htaccess'], ...(method === 'POST' && /\/htaccess$/.test(pathname) ? { scopeAccess: 'read' as const } : {}) }
  if (/^\/api\/domains\/[^/]+\/web-directives\/(?:error-pages|indexes|mime-types|handlers|hotlink|redirects)$/.test(pathname)) return { resource: 'files', acl: read ? 'list-accounts' : 'edit-account', toolIds: ['aapanel-url-rewrite', pathname.endsWith('/hotlink') ? 'hotlink-protection' : pathname.endsWith('/handlers') ? 'apache-handlers' : pathname.split('/').at(-1)!] }
  if (pathname === '/api/domains/force-https') return { resource: 'domains', acl: 'edit-account', toolIds: ['domains', 'force-https-redirect'] }
  if (pathname === '/api/domains/bulk-actions') return { resource: 'domains', rootOnly: true }
  if (/^\/api\/domains\/[^/]+\/site-settings$/.test(pathname)) return { resource: 'domains', acl: read ? 'list-accounts' : 'edit-account', toolIds: ['domains', 'manage-domain'] }
  if (/^\/api\/domains(?:\/|$)/.test(pathname)) return { resource: 'domains', acl: read ? 'list-accounts' : 'edit-account', toolIds: ['domains'] }
  if (/^\/api\/databases(?:\/|$)/.test(pathname)) return { resource: 'databases', acl: read ? 'list-accounts' : 'edit-account', toolIds: ['mysql-databases'] }
  if (/^\/api\/service-users(?:\/|$)/.test(pathname)) return { resource: 'service-users', acl: read ? 'list-accounts' : 'edit-account' }
  if (/^\/api\/dns\/zones\/[^/]+\/dnssec$/.test(pathname)) return { resource: 'dns', acl: 'manage-dns', toolIds: ['dnssec'] }
  if (/^\/api\/dns\/zones\/[^/]+\/zone-file$/.test(pathname)) return { resource: 'dns', acl: 'manage-dns', toolIds: ['dns-zone-manager'] }
  if (/^\/api\/dns(?:\/|$)/.test(pathname)) return { resource: 'dns', acl: 'manage-dns', toolIds: ['zone-editor'] }
  if (/^\/api\/mail\/boxtrapper(?:\/|$)/.test(pathname)) return { resource: 'mail', acl: read ? 'list-accounts' : 'edit-account', toolIds: ['sender-verification'] }
  // Filter routes enforce the exact account-wide or mailbox feature after trusted scope selection.
  if (/^\/api\/mail\/filters(?:\/|$)/.test(pathname)) return { resource: 'mail', acl: read ? 'list-accounts' : 'edit-account' }
  if (/^\/api\/mail\/quarantine(?:\/|$)/.test(pathname)) return { resource: 'mail', acl: read ? 'list-accounts' : 'edit-account', toolIds: ['spam-quarantine', 'email-accounts'] }
  if (/^\/api\/mail(?:\/|$)/.test(pathname)) {
    const toolId = pathname.includes('domain-forwarders') ? 'domain-forwarders' : pathname.includes('forwarders') ? 'forwarders' : pathname.includes('mailing-lists') ? 'mailing-lists' : pathname.includes('filters') ? 'email-filters' : 'email-accounts'
    return { resource: 'mail', acl: read ? 'list-accounts' : 'edit-account', toolIds: [toolId] }
  }
  if (pathname === '/api/webmail/inbox' && method === 'GET') return { resource: 'webmail', acl: 'edit-account', toolIds: ['webmail-message-list'] }
  if (/^\/api\/webmail\/inbox\/[1-9]\d*$/.test(pathname) && method === 'GET') return { resource: 'webmail', acl: 'edit-account', toolIds: ['webmail-message-read'] }
  if (/^\/api\/webmail\/inbox\/[1-9]\d*$/.test(pathname) && method === 'DELETE') return { resource: 'webmail', acl: 'edit-account', toolIds: ['webmail-message-read'] }
  if (/^\/api\/webmail\/inbox\/[1-9]\d*\/move$/.test(pathname) && method === 'POST') return { resource: 'webmail', acl: 'edit-account', toolIds: ['webmail-message-read'] }
  if (/^\/api\/webmail\/inbox\/[1-9]\d*\/flag$/.test(pathname) && (method === 'POST' || method === 'PATCH')) return { resource: 'webmail', acl: 'edit-account', toolIds: ['webmail-message-read'] }
  if (pathname === '/api/webmail/send' && method === 'POST') return { resource: 'webmail', acl: 'edit-account', toolIds: ['webmail-compose'] }
  if (pathname === '/api/webmail/drafts' && method === 'POST') return { resource: 'webmail', acl: 'edit-account', toolIds: ['webmail-compose'] }
  if (pathname === '/api/webmail/track-delivery' && method === 'GET') return { resource: 'webmail', acl: 'edit-account', toolIds: ['webmail-track-delivery'] }
  if (pathname === '/api/webmail/search-index') return { resource: 'webmail', acl: 'edit-account', toolIds: ['webmail-search-index'] }
  if (/^\/api\/webmail\/inbox\/[1-9]\d*\/report$/.test(pathname)) return { resource: 'webmail', acl: 'edit-account', toolIds: ['webmail-spam-marking'] }
  if (/^\/api\/webmail\/folders(?:\/(?:rename|delete|subscription))?$/.test(pathname) && (method === 'GET' || method === 'POST')) return { resource: 'webmail', acl: 'edit-account', toolIds: ['webmail-folders'] }
  if (/^\/api\/webmail\/disk-usage(?:\/(?:preview|cleanup|purge))?$/.test(pathname) && (method === 'GET' || method === 'POST')) return { resource: 'webmail', acl: 'edit-account', toolIds: ['webmail-disk-cleanup'] }
  if (/^\/api\/webmail\/connect-devices(?:\/(?:autoconfig\.xml|apple\.mobileconfig))?$/.test(pathname) && method === 'GET') return { resource: 'webmail', acl: 'edit-account', toolIds: ['webmail-mail-client-setup'] }
  if (pathname === '/api/webmail/connect-devices/send-instructions' && method === 'POST') return { resource: 'webmail', acl: 'edit-account', toolIds: ['webmail-mail-client-setup'] }
  if ((pathname === '/api/webmail/dav-config' || pathname === '/api/webmail/dav-config/apple.mobileconfig') && method === 'GET') return { resource: 'webmail', acl: 'edit-account', toolIds: ['webmail-dav-config'] }
  if (pathname === '/api/webmail/forwarders' && (method === 'GET' || method === 'PUT')) return { resource: 'webmail', acl: 'edit-account', toolIds: ['webmail-forwarders'] }
  if (pathname === '/api/webmail/preferences' && (method === 'GET' || method === 'PUT')) return { resource: 'webmail', acl: 'edit-account', toolIds: ['webmail-preferences'] }
  if (pathname === '/api/webmail/security/password' && method === 'POST') return { resource: 'webmail', acl: 'edit-account', toolIds: ['webmail-password'] }
  if (/^\/api\/webmail\/security\/2fa\/(?:setup|enable|disable)$/.test(pathname) && method === 'POST') return { resource: 'webmail', acl: 'edit-account', toolIds: ['webmail-two-factor'] }
  if (pathname === '/api/webmail/spam-preferences') return { resource: 'webmail', acl: 'edit-account', toolIds: ['webmail-spam-box', 'webmail-spam-autodelete'] }
  if (pathname === '/api/webmail/boxtrapper' || pathname === '/api/webmail/boxtrapper/queue') return { resource: 'webmail', acl: 'edit-account', toolIds: ['webmail-boxtrapper'] }
  if (/^\/api\/webmail\/mailing-lists(?:\/[^/]+)?$/.test(pathname)) return { resource: 'webmail', acl: 'edit-account', toolIds: ['webmail-mailing-lists'] }
  if (/^\/api\/webmail\/(?:search|search-message|attachment-workspace|attachment-download(?:\/[^/]+)?)$/.test(pathname) && method === 'GET') return { resource: 'webmail', acl: 'edit-account', toolIds: ['email-accounts'] }
  if (/^\/api\/webmail(?:\/|$)/.test(pathname)) return { resource: 'webmail', acl: 'edit-account', toolIds: ['email-accounts'] }
  if (/^\/api\/backups\/files(?:\/[a-z][a-z0-9]{0,15}(?:\/(?:browse|preview|restore))?)?$/.test(pathname)) return { resource: 'backups', acl: pathname.endsWith('/restore') ? 'edit-account' : 'list-accounts', toolIds: ['file-restore'], ...(method === 'POST' && !pathname.endsWith('/restore') ? { scopeAccess: 'read' as const } : {}) }
  if (/^\/api\/backups\/components\/[a-z][a-z0-9]{0,15}\/(?:inventory|preview|restore)$/.test(pathname)) return { resource: 'backups', acl: pathname.endsWith('/restore') ? 'edit-account' : 'list-accounts', toolIds: ['file-restore'], ...(method === 'POST' && !pathname.endsWith('/restore') ? { scopeAccess: 'read' as const } : {}) }
  if (/^\/api\/backups\/workspace\/(?:runs|destinations\/[0-9a-f-]{36}\/(?:retention|recover))$/.test(pathname)) return { resource: 'backups', rootOnly: true, toolIds: ['backup'] }
  if (/^\/api\/backups\/accounts\/[a-z][a-z0-9]{0,15}$/.test(pathname)) return { resource: 'backups', rootOnly: true, toolIds: ['backup-restoration'] }
  if (/^\/api\/backups(?:\/|$)/.test(pathname)) return { resource: 'backups', acl: 'transfer', toolIds: ['backup'] }
  // A destination packages, downloads and then discards accounts with the same lifecycle read token it uses for the source inventory.
  if (/^\/api\/transfers\/source\/accounts\/[a-z][a-z0-9]{0,15}\/package(?:\/[0-9a-f-]{36}(?:\/[^/]+)?)?$/.test(pathname)) return { resource: 'lifecycle', rootOnly: true, scopeAccess: 'read' }
  if (/^\/api\/(?:transfers|lifecycle)(?:\/|$)/.test(pathname)) return { resource: 'lifecycle', rootOnly: true }
  if (/^\/api\/web-features(?:\/|$)/.test(pathname)) return { resource: 'files', acl: 'edit-account', toolIds: [pathname.split('/').at(-1) === 'extras' ? 'file-manager' : pathname.split('/').at(-1)!] }
  if (/^\/api\/git(?:\/|$)/.test(pathname)) return { resource: 'git', acl: 'edit-account', toolIds: ['git-version-control'] }
  if (/^\/api\/(?:cache|containers|apps)(?:\/|$)/.test(pathname)) return { resource: pathname.split('/')[2]!, acl: 'edit-account', toolIds: [pathname.startsWith('/api/cache/') ? 'account-cache-services' : pathname.startsWith('/api/containers/') ? 'account-containers' : 'web-apps'] }
  if (/^\/api\/analytics(?:\/|$)/.test(pathname)) return { resource: 'analytics', acl: 'list-accounts' }
  if (/^\/api\/(?:firewall|generations|reconcile)(?:\/|$)/.test(pathname)) return { resource: pathname.split('/')[2]!, rootOnly: true }
  if (pathname === '/api/audit') return { resource: 'audit', acl: 'list-accounts' }
  return fail('FORBIDDEN', 'no authorization policy is declared for this route')
}

/** The account plan's own feature policy, independent of who is asking. */
/** Feature keys a disabled server role removes for every account, on top of the plan's own list; an unreadable file removes none. */
export const serverRoleFeatures = async (store: Pick<StateStore, 'rootDir'>): Promise<string[]> => {
  try { return roleDisabledFeatures(validateServerRoles(await readJsonIfExists<unknown>(join(store.rootDir, SERVER_OPERATIONS_STATE.roles)) ?? defaultServerRoles())) } catch { return [] }
}

export const assertAccountPlanFeatures = async (store: StateStore, account: Account, toolIds: readonly string[]): Promise<void> => {
  if (toolIds.length === 0) return
  let plan: Awaited<ReturnType<StateStore['getPlan']>> = null
  let list: Awaited<ReturnType<StateStore['getFeatureList']>> = null
  try {
    plan = await store.getPlan(account.planId)
    if (!plan || (typeof plan.id === 'string' && plan.id !== account.planId)) return fail('FORBIDDEN', 'account feature policy is unavailable')
    list = await store.getFeatureList(plan.featureListId)
  } catch (error) {
    if (error instanceof Error && 'code' in error && error.code === 'NOT_FOUND') {
      return fail('FORBIDDEN', 'account feature policy is unavailable')
    }
    throw error
  }
  if (!list || (typeof list.id === 'string' && list.id !== plan.featureListId)) return fail('FORBIDDEN', 'account feature policy is unavailable')
  const roleOff = await serverRoleFeatures(store)
  for (const id of toolIds) { const key = toolById.get(id)?.featureKey; if (roleOff.includes(id) || key && roleOff.includes(key)) return fail('FORBIDDEN', 'this feature is not available on this server', { reason: 'server_role_disabled' }) }
  for (const id of toolIds) {
    const tool = toolById.get(id)
    if (!tool) return fail('FORBIDDEN', 'operation feature policy is unavailable')
    if (list.disabled.includes(id) || (tool.featureKey && list.disabled.includes(tool.featureKey))) return fail('FORBIDDEN', 'this feature is disabled by the account plan')
  }
}

export const assertAccountFeatures = async (store: StateStore, caller: AuthenticatedCaller, account: Account, toolIds: readonly string[]): Promise<void> => {
  if (caller.principal.kind === 'root' && !isMailboxPrincipal(caller)) return
  await assertAccountPlanFeatures(store, account, toolIds)
}

export const requireMailboxPrincipalAccess = async (store: StateStore, caller: AuthenticatedCaller): Promise<MailboxPrincipalAccess> => {
  const binding = extractMailboxBinding(caller)
  if (!binding) return fail('FORBIDDEN', 'mailbox principal binding is unavailable')
  // Validated direct reads also support callers holding the authority writer lease.
  let serviceUser: Awaited<ReturnType<StateStore['getServiceUser']>> = null
  try {
    serviceUser = binding.kind === 'id'
      ? await store.getServiceUser(binding.value)
      : await store.getServiceUserByLogin(binding.value)
  } catch (error) {
    if (error instanceof Error && 'code' in error && error.code === 'NOT_FOUND') {
      return fail('FORBIDDEN', 'mailbox authorization is unavailable')
    }
    throw error
  }
  if (!serviceUser) return fail('FORBIDDEN', 'mailbox authorization is unavailable')
  if (caller.principal.kind === 'user' && caller.principal.accountId && serviceUser.accountId !== caller.principal.accountId) {
    return fail('FORBIDDEN', 'mailbox authorization is unavailable')
  }
  if (!serviceUser.services.email) return fail('FORBIDDEN', 'mailbox service user email capability is disabled')
  let account: Account | null = null
  try {
    account = await store.getAccount(serviceUser.accountId)
  } catch (error) {
    if (error instanceof Error && 'code' in error && error.code === 'NOT_FOUND') {
      return fail('FORBIDDEN', 'mailbox authorization is unavailable')
    }
    throw error
  }
  if (!account) return fail('FORBIDDEN', 'mailbox authorization is unavailable')
  if (caller.principal.kind === 'reseller') {
    assertCanSeeAccount(caller.principal, account)
  }
  if (account.status !== 'active') return fail('FORBIDDEN', 'hosting account is suspended or terminating')
  const policy = requestPolicies.get(caller)
  const requiredTools = new Set<string>(['email-accounts', ...(policy?.toolIds ?? [])])
  await assertAccountFeatures(store, caller, account, [...requiredTools])
  return {
    mailbox: serviceUser.login.toLowerCase(),
    serviceUserId: serviceUser.id,
    account,
  }
}

export const assertRequestAuthorized = async (store: StateStore, caller: AuthenticatedCaller, req: Request): Promise<void> => {
  const pathname = new URL(req.url).pathname
  const method = req.method.toUpperCase()
  const policy = policyForRequest(pathname, method)
  requestPolicies.set(caller, policy)
  let read = policy.scopeAccess === undefined ? readMethods.has(method) : policy.scopeAccess === 'read'
  if (policy.resource === 'files' && /\/accounts\/[^/]+\/files$/.test(pathname) && method === 'POST') {
    let body: unknown
    try { body = await req.clone().json() } catch { fail('VALIDATION', 'request body must be valid JSON') }
    read = !!body && typeof body === 'object' && 'op' in body && typeof body.op === 'string' && ['list', 'read', 'list-trash', 'get-bytes'].includes(body.op)
    policy.acl = read ? 'list-accounts' : 'edit-account'
  }
  if (isMailboxPrincipal(caller)) {
    if (!isMailboxRouteAllowed(pathname, method)) {
      return fail('FORBIDDEN', 'mailbox principals are confined to webmail and mailbox filter operations')
    }
  }
  if (caller.apiTokenId !== null) assertApiScope(caller, `${policy.resource}:${read ? 'read' : 'write'}`)
  if (!read) await assertDemoModeAdmits(store, caller, pathname)
  const passwordRecoveryRoute = (method === 'GET' && pathname === '/api/auth/me') ||
    (method === 'POST' && ['/api/auth/logout', '/api/auth/change-password'].includes(pathname))
  if (caller.principalRecord.forcePasswordChange && !passwordRecoveryRoute) return fail('FORBIDDEN', 'password change is required before continuing', { passwordChangeRequired: true })
  if (policy.rootOnly && (caller.principal.kind !== 'root' || isMailboxPrincipal(caller))) return fail('FORBIDDEN', 'root role is required for this operation')
  if (isMailboxPrincipal(caller)) {
    if (!/^\/api\/auth\/(?:me|logout)$/.test(pathname)) {
      await requireMailboxPrincipalAccess(store, caller)
    }
    return
  }
  if (caller.principal.kind === 'reseller') {
    const reseller = await store.getReseller(caller.principal.id)
    if (!reseller || reseller.username !== caller.principal.username) return fail('FORBIDDEN', 'reseller authorization is unavailable')
    if (policy.acl) assertAcl(caller.principal, reseller, policy.acl)
  }
  if (caller.principal.kind === 'user') {
    const account = await store.getAccount(caller.principal.accountId, { username: caller.principal.username })
    if (!account) return fail('UNAUTHENTICATED', 'hosting account is unavailable')
    if (account.status !== 'active' && !/^\/api\/auth\/(?:me|logout)$/.test(pathname)) return fail('FORBIDDEN', 'hosting account is suspended or terminating')
    await assertAccountFeatures(store, caller, account, policy.toolIds ?? [])
  }
}

export const assertAccountAuthorized = async (store: StateStore, caller: AuthenticatedCaller, account: Account, action: string, allowUserSelf = true): Promise<void> => {
  if (isMailboxPrincipal(caller)) return fail('FORBIDDEN', 'mailbox principals cannot access hosting account administration')
  const current = await store.getAccount(account.id, { username: account.username })
  if (!current) return fail('NOT_FOUND', 'account not found')
  assertCanSeeAccount(caller.principal, current)
  if (caller.principal.kind === 'user' && !allowUserSelf) return fail('FORBIDDEN', 'hosting administrator permission is required')
  if (caller.principal.kind !== 'root' && !action.startsWith('account.') && current.status !== 'active') return fail('FORBIDDEN', 'hosting account is suspended or terminating')
  const policy = requestPolicies.get(caller)
  if (!policy && caller.principal.kind !== 'root') return fail('PRECONDITION_FAILED', 'request authorization context is unavailable')
  if (caller.principal.kind === 'reseller') {
    const reseller = await store.getReseller(caller.principal.id)
    if (!reseller || reseller.username !== caller.principal.username) return fail('FORBIDDEN', 'reseller authorization is unavailable')
    if (policy?.acl) assertAcl(caller.principal, reseller, policy.acl)
  }
  await assertAccountFeatures(store, caller, current, policy?.toolIds ?? [])
}

export const ownedAccounts = async (store: StateStore, caller: AuthenticatedCaller): Promise<Account[]> => {
  if (isMailboxPrincipal(caller)) return []
  if (caller.principal.kind === 'root') return store.listAccounts()
  if (caller.principal.kind === 'reseller') {
    const reseller = await store.getReseller(caller.principal.id)
    if (!reseller || reseller.username !== caller.principal.username) return fail('FORBIDDEN', 'reseller authorization is unavailable')
    const candidates = await store.listAccounts({ ownerId: reseller.id })
    const policy = requestPolicies.get(caller)
    if (!policy) return fail('PRECONDITION_FAILED', 'request authorization context is unavailable')
    const allowed: Account[] = []
    for (const account of candidates) {
      if (policy.resource !== 'accounts' && account.status !== 'active') continue
      try { await assertAccountFeatures(store, caller, account, policy.toolIds ?? []) }
      catch (error) { if (error instanceof Error && 'code' in error && error.code === 'FORBIDDEN') continue; throw error }
      allowed.push(account)
    }
    return allowed
  }
  const account = await store.getAccount(caller.principal.accountId)
  return account && account.status === 'active' ? [account] : []
}

export const requireMailbox = async (store: StateStore, caller: AuthenticatedCaller, requested?: string | null): Promise<string> => {
  const mailbox = requested?.trim().toLowerCase()
  if (mailbox && !/^[^\s@/\\]+@[^\s@/\\]+$/.test(mailbox)) return fail('VALIDATION', 'mailbox must be an email address')
  if (isMailboxPrincipal(caller)) {
    const bound = await requireMailboxPrincipalAccess(store, caller)
    if (mailbox && mailbox !== bound.mailbox) return fail('NOT_FOUND', 'mailbox not found')
    return bound.mailbox
  }
  const all = await store.readSnapshot()
  if (mailbox) {
    const serviceUser = all.serviceUsers.find(user => user.services.email && user.login.toLowerCase() === mailbox)
    const account = serviceUser ? await store.getAccount(serviceUser.accountId) : null
    if (!account) return fail('NOT_FOUND', 'mailbox not found')
    await assertAccountAuthorized(store, caller, account, 'mailbox.access')
    await assertAccountFeatures(store, caller, account, ['email-accounts'])
    return mailbox
  }
  const ids = new Set((await ownedAccounts(store, caller)).map(account => account.id))
  const available = all.serviceUsers.filter(user => user.services.email && ids.has(user.accountId))
  if (available.length !== 1) return fail('VALIDATION', 'select exactly one mailbox')
  return requireMailbox(store, caller, available[0]!.login)
}

export const assertMailboxAuthorized = requireMailbox

export const requireDomainAccount = async (store: StateStore, caller: AuthenticatedCaller, domainName: string, action: string, requestedAccountId?: string | null): Promise<Account> => {
  const domain = (await store.listDomains()).find(item => item.name === domainName.toLowerCase())
  const account = domain ? await store.getAccount(domain.accountId) : null
  if (!account) return fail('NOT_FOUND', 'domain not found')
  await assertAccountAuthorized(store, caller, account, action)
  if (requestedAccountId && requestedAccountId !== account.id) return fail('FORBIDDEN', 'domain ownership cannot be supplied by the request')
  return account
}
