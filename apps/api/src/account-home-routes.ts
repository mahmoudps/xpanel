import { join } from 'node:path'
import { agentCallerHeaders } from '@xpanel/agent'
import { fail } from '@xpanel/core'
import type {
  Account,
  AuditEntry,
  Certificate,
  Database,
  DatabaseUser,
  Domain,
  DomainCustomConfig,
  Plan,
  ServiceUser,
} from '@xpanel/core'
import {
  latestActive,
  listApiTokensForPrincipal,
  listAudit,
  listSessionsForPrincipal,
  type Db,
} from '@xpanel/db'
import { readJsonIfExists, type StateStore } from '@xpanel/state'
import type { AuthenticatedCaller } from './auth.ts'
import { assertAuthPersonalOwner } from './auth-personal.ts'
import { isMailboxPrincipal } from './authorization.ts'
import { isMailboxPrincipalUsername, type EntryPoint } from './entry-points.ts'
import { fetchAccountUsageObservation, type AccountUsageObservation } from './account-resources-live.ts'
import { validateAccountSshView } from './account-ssh-workspace.ts'
import { assertOwnerApiTokenFeatureAccess } from './owner-api-tokens-workspace.ts'
import { readAutoSslScheduler } from './autossl.ts'
import {
  accountAnnouncements,
  ANNOUNCEMENT_LIMITS,
  readSavedAnnouncements,
  type AccountAnnouncement,
} from './announcements-workspace.ts'
import { handlePluginPackagesRoute } from './plugin-packages.ts'
import { mailboxAddressIndex, rewriteMailboxIds } from './mail/inbox.ts'
import {
  handleSiteSettingsRoute,
  SITE_SETTINGS_ROUTE,
  type SiteSettingsPorts,
} from './site-settings-workspace.ts'

export const ACCOUNT_HOME_PATH = '/api/account/home'
export const ACCOUNT_SECURITY_SUMMARY_PATH = '/api/account/security/summary'

const UUID_RE = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/
const unchanged = { stateChanged: false } as const

const jsonResponse = (body: unknown, status = 200): Response =>
  new Response(JSON.stringify(body), {
    status,
    headers: {
      'content-type': 'application/json; charset=utf-8',
      'cache-control': 'private, no-store',
      'x-content-type-options': 'nosniff',
      'referrer-policy': 'same-origin',
    },
  })

const methodNotAllowed = (allow: string): Response =>
  new Response(null, { status: 405, headers: { allow, 'cache-control': 'no-store' } })

export interface AccountPluginHomeItem {
  plugin: string
  id: string
  name: string
  group: string
  priority: number
  uri: string
  icon: string
}

export interface AccountHomeAuditEntry {
  action: string
  actor: string
  target: string
  detail: Record<string, unknown>
  at: string
  outcome: AuditEntry['outcome']
}

export type AutoSslStatus = Awaited<ReturnType<typeof readAutoSslScheduler>>

export interface AccountHomePayload {
  account: Account
  plan: Omit<Plan, 'featureListId'>
  domains: Domain[]
  certificates: Certificate[]
  generationId: number | null
  generationActivatedAt: string | null
  autoSsl: AutoSslStatus | null
  usage: AccountUsageObservation | null
  databases: Database[]
  databaseUsers: Array<Pick<DatabaseUser, 'id' | 'name' | 'grants'>>
  serviceUsers: ServiceUser[]
  lastSignInAt: string | null
  recentAudit: AccountHomeAuditEntry[]
  announcements: AccountAnnouncement[]
  plugins: AccountPluginHomeItem[]
}

export interface AccountSecuritySummary {
  totpEnabled: boolean
  activeSessions: number | null
  apiTokens: number | null
  sshKeys: number | null
}

export interface AuthPersonalCapabilities {
  schemaVersion: 1
  provenance: 'interactive-owner'
  surface: 'xpanel'
  route: '/security/account'
  principalId: string
  accountId: string
  username: string
  state: 'ready' | 'denied'
  canChangePassword: boolean
  canReadSessions: boolean
  canRevokeSessions: boolean
  canReadApiTokens: boolean
  canManageApiTokens: boolean
}

export interface AccountSecuritySummaryPayload {
  accountSecuritySummary: AccountSecuritySummary | null
  authPersonal: AuthPersonalCapabilities
}

export interface AccountHomeRoutesPorts {
  entryPoint?: EntryPoint
  db: Db
  store: StateStore
  requireCaller(req: Request): Promise<AuthenticatedCaller>
  assertCanAccessAccount(caller: AuthenticatedCaller, account: Account, action: string): Promise<void>
  agentApp?: { fetch: (req: Request) => Promise<Response> } | null
  agentToken?: string
  readUsage?: (principalId: string, username: string) => Promise<AccountUsageObservation | null>
  readAutoSsl?: () => Promise<AutoSslStatus | null>
  readAnnouncements?: (account: Account) => Promise<AccountAnnouncement[]>
  readPlugins?: (caller: AuthenticatedCaller, account: Account) => Promise<AccountPluginHomeItem[]>
  readSshKeysCount?: (caller: AuthenticatedCaller, account: Account) => Promise<number | null>
  now?: () => Date
}

export type SiteSettingsWithCustomConfigPorts = SiteSettingsPorts & {
  entryPoint?: EntryPoint
  customConfigStore?: Pick<StateStore, 'getDomainCustomConfig'>
}

const stripServicePasswordHash = (user: ServiceUser): ServiceUser => {
  const safe = { ...user } as ServiceUser & { passwordHash?: unknown }
  delete safe.passwordHash
  return safe
}

const assertActiveOwnerCaller = async (
  ports: Pick<AccountHomeRoutesPorts, 'entryPoint' | 'store' | 'requireCaller' | 'assertCanAccessAccount'>,
  req: Request,
  action: string,
): Promise<{ caller: AuthenticatedCaller; account: Account; plan: Plan }> => {
  if (ports.entryPoint !== undefined && ports.entryPoint !== 'xpanel') {
    return fail('NOT_FOUND', 'route is unavailable on this entry point', unchanged)
  }
  const caller = await ports.requireCaller(req)
  if (
    caller.principal.kind !== 'user'
    || isMailboxPrincipal(caller)
    || isMailboxPrincipalUsername(caller.principal.username)
    || caller.principalRecord.kind !== 'user'
    || caller.principalRecord.accountId !== caller.principal.accountId
  ) {
    return fail('FORBIDDEN', 'hosting account owner access is required', unchanged)
  }
  const scoped = await ports.store.readAccountWorkspace(caller.principal.accountId, {
    username: caller.principal.username,
  })
  if (
    !scoped?.account
    || scoped.account.id !== caller.principal.accountId
    || scoped.account.status !== 'active'
    || !scoped.plan
    || !scoped.featureList
  ) {
    return fail('FORBIDDEN', 'active hosting account owner access is required', unchanged)
  }
  await ports.assertCanAccessAccount(caller, scoped.account, action)
  return { caller, account: scoped.account, plan: scoped.plan }
}

const readHomeAnnouncements = async (
  store: StateStore,
  account: Account,
  now: Date,
): Promise<AccountAnnouncement[]> => {
  try {
    const [rawSaved, rawDismissed] = await Promise.all([
      readJsonIfExists<unknown>(join(store.rootDir, 'extended', 'accounts', 'announcements.json')),
      readJsonIfExists<unknown>(join(store.rootDir, 'extended', 'accounts', 'announcement-dismissals', `${account.id}.json`)),
    ])
    const list = readSavedAnnouncements(rawSaved)
    if (!list) return []
    const dismissed = Array.isArray(rawDismissed)
      && rawDismissed.length <= ANNOUNCEMENT_LIMITS.records
      && rawDismissed.every((id): id is string => typeof id === 'string' && UUID_RE.test(id))
      ? [...new Set(rawDismissed)]
      : []
    return accountAnnouncements(list, account, dismissed, now.getTime())
  } catch {
    return []
  }
}

const readHomePlugins = async (
  store: StateStore,
  caller: AuthenticatedCaller,
): Promise<AccountPluginHomeItem[]> => {
  try {
    const pluginUrl = new URL('http://localhost/api/account/plugins')
    const pluginReq = new Request(pluginUrl, { method: 'GET' })
    const res = await handlePluginPackagesRoute(pluginReq, pluginUrl, 'GET', {
      store,
      requireCaller: async () => caller,
      assertRoot: async () => fail('FORBIDDEN', 'root role is required', unchanged),
      emitAudit: async () => fail('FORBIDDEN', 'audit unavailable here', unchanged),
    })
    if (!res || !res.ok) return []
    const body = await res.json() as { items?: unknown }
    return Array.isArray(body.items) ? body.items as AccountPluginHomeItem[] : []
  } catch {
    return []
  }
}

/** Builds the canonical DomainCustomConfig view, returning clean editable defaults when unsaved. */
export function buildCustomConfigView(
  domain: Pick<Domain, 'id' | 'accountId' | 'name'>,
  saved: DomainCustomConfig | null | undefined,
): DomainCustomConfig {
  return {
    domainId: domain.id,
    accountId: domain.accountId,
    domainName: domain.name,
    nginxInclude: saved?.nginxInclude ?? '',
    apacheInclude: saved?.apacheInclude ?? '',
    userIni: saved?.userIni ?? {},
    customHeaders: saved?.customHeaders ?? {},
    cacheBypassPaths: saved?.cacheBypassPaths ?? [],
    updatedAt: saved?.updatedAt ?? '',
    updatedBy: saved?.updatedBy ?? 'user',
  }
}

/** Reads a domain's custom configuration view with unsaved defaults when no file exists. */
export async function readCustomConfigView(
  store: Pick<StateStore, 'getDomainCustomConfig'>,
  domain: Pick<Domain, 'id' | 'accountId' | 'name'>,
): Promise<DomainCustomConfig> {
  const saved = await store.getDomainCustomConfig(domain.id).catch(() => null)
  return buildCustomConfigView(domain, saved)
}

/**
 * Wraps `handleSiteSettingsRoute` so both GET and PUT `/api/domains/:id/site-settings`
 * include `customConfigView` defaults cleanly when no custom-config record is saved yet.
 */
export async function handleSiteSettingsWithCustomConfig(
  req: Request,
  url: URL,
  method: string,
  ports: SiteSettingsWithCustomConfigPorts,
): Promise<Response | null> {
  const match = SITE_SETTINGS_ROUTE.exec(url.pathname)
  if (!match) return null
  if (ports.entryPoint !== undefined && ports.entryPoint !== 'xpanel') {
    return fail('NOT_FOUND', 'route is unavailable on this entry point', unchanged)
  }
  const response = await handleSiteSettingsRoute(req, url, method, ports)
  if (!response || !response.ok) return response

  const domain = await ports.store.getDomain(match[1]!)
  if (!domain) return response

  const body = await response.json() as Record<string, unknown>
  const customConfigStore = ports.customConfigStore
    ?? ('getDomainCustomConfig' in ports.store && typeof (ports.store as Partial<StateStore>).getDomainCustomConfig === 'function'
      ? ports.store as unknown as Pick<StateStore, 'getDomainCustomConfig'>
      : null)
  const customConfigView = customConfigStore
    ? await readCustomConfigView(customConfigStore, domain)
    : buildCustomConfigView(domain, null)
  return jsonResponse({ ...body, customConfigView }, response.status)
}

/**
 * Owner-scoped xPanel read endpoints:
 * - `GET /api/account/home`
 * - `GET /api/account/security/summary`
 */
export async function handleAccountHomeRoutes(
  req: Request,
  url: URL,
  method: string,
  ports: AccountHomeRoutesPorts,
): Promise<Response | null> {
  if (url.pathname !== ACCOUNT_HOME_PATH && url.pathname !== ACCOUNT_SECURITY_SUMMARY_PATH) {
    return null
  }
  if (ports.entryPoint !== undefined && ports.entryPoint !== 'xpanel') {
    return fail('NOT_FOUND', 'route is unavailable on this entry point', unchanged)
  }
  if (method !== 'GET') return methodNotAllowed('GET')
  if (url.search) return fail('VALIDATION', 'account read endpoints accept no query selectors', unchanged)

  if (url.pathname === ACCOUNT_HOME_PATH) {
    const { caller, account, plan } = await assertActiveOwnerCaller(ports, req, 'account.home.read')
    const now = ports.now ? ports.now() : new Date()
    const agent = ports.agentApp && ports.agentToken ? { fetch: ports.agentApp.fetch, token: ports.agentToken } : null

    const [
      ownedUsers,
      sessions,
      homeAudit,
      domains,
      databaseState,
      usage,
      activeGeneration,
      certificates,
      autoSsl,
      announcements,
      plugins,
    ] = await Promise.all([
      ports.store.listOwnedServiceUsers(account.username).catch((): ServiceUser[] => []),
      caller.team ? Promise.resolve([]) : listSessionsForPrincipal(ports.db, caller.principal.id).catch(() => []),
      caller.team ? Promise.resolve([]) : listAudit(ports.db, { mentions: account.username, limit: 8 }).catch(() => []),
      ports.store.listDomains({ accountId: account.id }).catch((): Domain[] => []),
      ports.store.readAccountDatabases(account.id, { username: account.username }),
      (ports.readUsage
        ? ports.readUsage(caller.principal.id, account.username)
        : fetchAccountUsageObservation(agent, caller.principal.id, account.username)
      ).catch(() => null),
      latestActive(ports.db).catch(() => null),
      ports.store.listCertificates(account.id).catch((): Certificate[] => []),
      (ports.readAutoSsl ? ports.readAutoSsl() : readAutoSslScheduler(ports.store)).catch(() => null),
      ports.readAnnouncements
        ? ports.readAnnouncements(account).catch((): AccountAnnouncement[] => [])
        : readHomeAnnouncements(ports.store, account, now),
      ports.readPlugins
        ? ports.readPlugins(caller, account).catch((): AccountPluginHomeItem[] => [])
        : readHomePlugins(ports.store, caller),
    ])

    const homeAddresses = mailboxAddressIndex(
      ownedUsers.flatMap(user => (user.services.email && user.login.includes('@') ? [user.login] : [])),
    )
    const lastSignInAt = [...sessions]
      .filter(session => session.id !== caller.sessionId)
      .sort((a, b) => b.createdAt.localeCompare(a.createdAt))[0]?.createdAt ?? null

    const { featureListId: _omitFeatureListId, ...ownerPlan } = plan
    const payload: AccountHomePayload = {
      account,
      plan: ownerPlan,
      domains,
      certificates,
      generationId: activeGeneration?.id ?? null,
      generationActivatedAt: activeGeneration?.activatedAt ?? null,
      autoSsl,
      usage,
      databases: databaseState.databases,
      databaseUsers: databaseState.databaseUsers.map(user => ({
        id: user.id,
        name: user.name,
        grants: user.grants,
      })),
      serviceUsers: ownedUsers.map(stripServicePasswordHash),
      lastSignInAt,
      recentAudit: homeAudit.map(entry => ({
        action: entry.action,
        actor: rewriteMailboxIds(entry.actor, homeAddresses),
        target: rewriteMailboxIds(entry.target, homeAddresses),
        detail: entry.detail,
        at: entry.at,
        outcome: entry.outcome,
      })),
      announcements,
      plugins,
    }
    return jsonResponse(payload)
  }

  const { caller, account } = await assertActiveOwnerCaller(ports, req, 'account.security.summary')
  let originalOwner = false
  try {
    assertAuthPersonalOwner(caller, ports.entryPoint)
    originalOwner = account.id === caller.principalRecord.accountId && account.status === 'active'
  } catch {
    originalOwner = false
  }

  let tokensAllowed = false
  if (originalOwner) {
    try {
      const tokenAccount = await assertOwnerApiTokenFeatureAccess(ports.store, caller)
      tokensAllowed = tokenAccount.id === account.id
    } catch {
      tokensAllowed = false
    }
  }

  let accountSecuritySummary: AccountSecuritySummary | null = null
  if (originalOwner) {
    const nowMs = (ports.now ? ports.now() : new Date()).getTime()
    const [activeSessions, apiTokens, sshKeys] = await Promise.all([
      listSessionsForPrincipal(ports.db, caller.principal.id)
        .then(rows => rows.filter(row => row.revokedAt === null && Date.parse(row.expiresAt) > nowMs).length)
        .catch(() => null),
      tokensAllowed
        ? listApiTokensForPrincipal(ports.db, caller.principal.id)
            .then(rows => rows.filter(tok => tok.revokedAt === null && Date.parse(tok.expiresAt) > nowMs).length)
            .catch(() => null)
        : Promise.resolve(null),
      ports.readSshKeysCount
        ? ports.readSshKeysCount(caller, account).catch(() => null)
        : ports.agentApp && ports.agentToken
          ? ports.agentApp
              .fetch(new Request(`http://agent.local/accounts/${encodeURIComponent(account.username)}/ssh/keys`, {
                headers: agentCallerHeaders({ principalId: caller.principal.id, token: ports.agentToken }),
              }))
              .then(async res => (res.ok ? validateAccountSshView(await res.json(), account, 'read').keys.length : null))
              .catch(() => null)
          : Promise.resolve(null),
    ])
    accountSecuritySummary = {
      totpEnabled: caller.principalRecord.totpEnabled === true,
      activeSessions,
      apiTokens,
      sshKeys,
    }
  }

  const payload: AccountSecuritySummaryPayload = {
    accountSecuritySummary,
    authPersonal: {
      schemaVersion: 1,
      provenance: 'interactive-owner',
      surface: 'xpanel',
      route: '/security/account',
      principalId: caller.principal.id,
      accountId: account.id,
      username: caller.principal.username,
      state: originalOwner ? 'ready' : 'denied',
      canChangePassword: originalOwner,
      canReadSessions: originalOwner,
      canRevokeSessions: originalOwner,
      canReadApiTokens: originalOwner && tokensAllowed,
      canManageApiTokens: originalOwner && tokensAllowed,
    },
  }
  return jsonResponse(payload)
}
