import { agentCallerHeaders } from '@xpanel/agent'
import { effectivePlan, fail, hasAcl } from '@xpanel/core'
import type {
  Account,
  AuditEntry,
  Certificate,
  FpmSettings,
  HostLimitObservation,
  Ipv6Range,
  RemoteServiceIps,
  ResellerAclList,
  ServerIpEntry,
  ServerSettings,
} from '@xpanel/core'
import {
  latestActive,
  listAudit,
  listMetricsHistory,
  previousGeneration,
  type Db,
} from '@xpanel/db'
import { resellerPolicy, type StateStore } from '@xpanel/state'
import { readRemoteServiceIps } from '../../agent/src/remote-service-ips.ts'
import { SEC_DEFAULTS, type SecListener } from '../../agent/src/sec-policy.ts'
import type { AuthenticatedCaller } from './auth.ts'
import { isMailboxPrincipal } from './authorization.ts'
import { readAutoSslScheduler } from './autossl.ts'
import type { EntryPoint } from './entry-points.ts'
import { mailboxAddressIndex, rewriteMailboxIds } from './mail/inbox.ts'
import { projectBandwidthReport } from './metering-workspace.ts'
import { readHostPerformance } from './monitoring-workspace.ts'
import { pluginFeatures } from './plugin-packages.ts'
import { accountUsage, readQuotaUsageReply, resellerUsage } from './reseller-usage.ts'
import { cachedSecRecord } from './sec-panel-access.ts'

export const WHM_OVERVIEW_PATH = '/api/server/overview'
export const WHM_RESELLERS_USAGE_PATH = '/api/resellers/usage'
export const WHM_ACCESS_SUMMARY_PATH = '/api/server/security/access-summary'
export const WHM_PHP_FPM_SUMMARY_PATH = '/api/server/php/fpm-summary'
export const WHM_IPS_OVERVIEW_PATH = '/api/server/ips/overview'
export const WHM_PLAN_FEATURE_PLUGINS_PATH = '/api/server/plan-features/plugins'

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

export interface OverviewHostSample {
  hostname?: string
  load1?: number
  load5?: number
  load15?: number
  cores?: number
  cpuModel?: string
  memory?: { totalBytes: number; availableBytes: number }
  disk?: { mount: string; totalBytes: number; usedBytes: number; availableBytes: number }
  inodes?: { mount: string; total: number; used: number; homeOnRoot?: boolean }
  system?: string
  kernel?: string
  uptimeSeconds?: number
  engine?: string
  panelVersion?: string
  panelDomain?: string
  sampledAt?: string
  nginxTest?: { ok: boolean; at: string }
  apacheTest?: { ok: boolean; at: string }
  enforcedLimits?: { cpu: boolean; memory: boolean; io: boolean; pids: boolean }
  observedLimits?: HostLimitObservation
}

export interface OverviewHostService {
  name: string
  unit: string
  version: string
  active: boolean
  enabled: boolean | null
  rssMb: number | null
  role: string
  installed: boolean
  checked: boolean
}

export interface OverviewCertificateRow {
  names: string[]
  notAfter: string
}

export interface OverviewPerformanceHistory {
  from: string
  to: string
  cpuPercent: Array<number | null>
  memoryMb: Array<number | null>
}

export interface ServerOverviewPayload {
  hostname: string | null
  panelHostname: string | null
  hostSample: OverviewHostSample | null
  services: OverviewHostService[] | null
  driftCount: number | null
  driftCheckedAt: string | null
  autoSsl: Awaited<ReturnType<typeof readAutoSslScheduler>> | null
  certificates: Array<Certificate | OverviewCertificateRow>
  nearLimits: Array<{ name: string; note: string }>
  generationId: number | null
  generationActivatedAt: string | null
  rollbackGenerationId: number | null
  performanceHistory: OverviewPerformanceHistory | null
  recentAudit: AuditEntry[]
  serverSettings: ServerSettings | null
}

export interface PanelAccessSummaryPayload {
  state: 'read' | 'invalid'
  entrancePath: string | null
  entranceListeners: readonly SecListener[]
  listeners: Record<SecListener, number>
}

export interface PhpFpmSummaryPayload {
  fpmPoolDefaults: FpmSettings | null
  fpmPoolCount: number
}

export interface ServerIpsOverviewPayload {
  ipPool: ServerIpEntry[]
  ipv6Ranges: Ipv6Range[]
  aclLists: ResellerAclList[]
  remoteServiceIps: RemoteServiceIps
}

export interface WhmOverviewRoutesPorts {
  entryPoint?: EntryPoint
  db: Db
  store: StateStore
  requireCaller(req: Request): Promise<AuthenticatedCaller>
  assertRoot(caller: AuthenticatedCaller, action: string): Promise<void>
  agentApp?: { fetch: (req: Request) => Promise<Response> } | null
  agentToken?: string
  readAutoSsl?: () => Promise<Awaited<ReturnType<typeof readAutoSslScheduler>> | null>
  now?: () => Date
}

const asRecord = (value: unknown): Record<string, unknown> | null =>
  value !== null && typeof value === 'object' && !Array.isArray(value) ? (value as Record<string, unknown>) : null

const agentNumber = (record: Record<string, unknown> | null, key: string): number | undefined => {
  const value = record?.[key]
  return typeof value === 'number' && Number.isFinite(value) && value >= 0 ? value : undefined
}

const agentText = (record: Record<string, unknown> | null, key: string): string | undefined => {
  const value = record?.[key]
  return typeof value === 'string' && value.length > 0 && value.length <= 200 && !/[\u0000-\u001f\u007f]/.test(value)
    ? value
    : undefined
}

/** Projects `GET /host/info` from the host agent into the bounded overview sample. */
export function mapOverviewHostInfo(info: unknown): OverviewHostSample | null {
  const record = asRecord(info)
  if (!record) return null
  const load = asRecord(record.load)
  const memory = asRecord(record.memory)
  const disk = asRecord(record.disk)
  const inodes = asRecord(record.inodes)
  const identity = asRecord(record.identity)
  const totalBytes = agentNumber(memory, 'totalBytes')
  const availableBytes = agentNumber(memory, 'availableBytes')
  const diskTotal = agentNumber(disk, 'totalBytes')
  const diskUsed = agentNumber(disk, 'usedBytes')
  const diskFree = agentNumber(disk, 'availableBytes')
  const inodeTotal = agentNumber(inodes, 'total')
  const inodeUsed = agentNumber(inodes, 'used')
  const inodeMount = agentText(inodes, 'mount')
  const uptimeRaw = identity?.uptimeSeconds
  const uptimeSeconds = typeof uptimeRaw === 'number' && Number.isFinite(uptimeRaw) && uptimeRaw >= 0 ? Math.floor(uptimeRaw) : undefined
  const coresRaw = identity?.cores
  const cores = typeof coresRaw === 'number' && Number.isInteger(coresRaw) && coresRaw >= 1 && coresRaw <= 4096 ? coresRaw : undefined
  const homeOnRoot = record.homeOnRoot === true || inodeMount === '/'
  const configChecks = asRecord(record.configChecks)
  const configCheck = (name: string): { ok: boolean; at: string } | undefined => {
    const check = asRecord(configChecks?.[name])
    const at = agentText(check, 'at')
    if (!check || typeof check.ok !== 'boolean' || !at || Number.isNaN(Date.parse(at))) return undefined
    return { ok: check.ok, at }
  }
  const sampledAt = agentText(record, 'sampledAt')
  const nginxTest = configCheck('nginx')
  const apacheTest = configCheck('apache')
  const limits = asRecord(identity?.enforcedLimits)
  const limitFlag = (key: string): boolean | undefined => (typeof limits?.[key] === 'boolean' ? (limits[key] as boolean) : undefined)
  const cpuEnforced = limitFlag('cpu')
  const memoryEnforced = limitFlag('memory')
  const ioEnforced = limitFlag('io')
  const pidsEnforced = limitFlag('pids')
  const enforcedLimits = cpuEnforced !== undefined && memoryEnforced !== undefined && ioEnforced !== undefined && pidsEnforced !== undefined
    ? { cpu: cpuEnforced, memory: memoryEnforced, io: ioEnforced, pids: pidsEnforced }
    : undefined
  const observed = asRecord(identity?.observedLimits)
  const checked = agentNumber(observed, 'checkedAccounts')
  const unread = agentNumber(observed, 'unavailableAccounts')
  const gapKeys = new Set(['memory', 'pids', 'io', 'cpu', 'disk'])
  const gaps = Array.isArray(observed?.gaps) && observed.gaps.every(value => typeof value === 'string' && gapKeys.has(value))
    ? (observed.gaps as HostLimitObservation['gaps'])
    : undefined
  const observedStatus = observed?.status
  const isValidObservedStatus = observedStatus === 'unavailable'
    || (checked !== undefined && checked > 0 && unread === 0
      && ((observedStatus === 'verified' && (gaps?.length ?? -1) === 0)
        || (observedStatus === 'gaps' && (gaps?.length ?? 0) > 0)))
  const observedLimits: HostLimitObservation | undefined = checked !== undefined && unread !== undefined
    && Number.isSafeInteger(checked) && Number.isSafeInteger(unread) && checked >= 0 && unread >= 0 && gaps && isValidObservedStatus
    ? { status: observedStatus as HostLimitObservation['status'], checkedAccounts: checked, unavailableAccounts: unread, gaps }
    : undefined

  return {
    ...(agentNumber(load, 'load1') !== undefined ? { load1: agentNumber(load, 'load1') } : {}),
    ...(agentNumber(load, 'load5') !== undefined ? { load5: agentNumber(load, 'load5') } : {}),
    ...(agentNumber(load, 'load15') !== undefined ? { load15: agentNumber(load, 'load15') } : {}),
    ...(totalBytes !== undefined && availableBytes !== undefined ? { memory: { totalBytes, availableBytes } } : {}),
    ...(typeof disk?.mount === 'string' && disk.mount.startsWith('/') && disk.mount.length <= 200
      && diskTotal !== undefined && diskUsed !== undefined && diskFree !== undefined
      ? { disk: { mount: disk.mount, totalBytes: diskTotal, usedBytes: diskUsed, availableBytes: diskFree } }
      : {}),
    ...(inodeMount && inodeMount.startsWith('/') && inodeTotal !== undefined && inodeUsed !== undefined
      && Number.isSafeInteger(inodeTotal) && Number.isSafeInteger(inodeUsed) && inodeUsed <= inodeTotal
      ? { inodes: { mount: inodeMount, total: inodeTotal, used: inodeUsed, ...(homeOnRoot ? { homeOnRoot: true } : {}) } }
      : {}),
    ...(agentText(identity, 'hostname') ? { hostname: agentText(identity, 'hostname') } : {}),
    ...(cores !== undefined ? { cores } : {}),
    ...(agentText(identity, 'model') ? { cpuModel: agentText(identity, 'model') } : {}),
    ...(agentText(identity, 'system') ? { system: agentText(identity, 'system') } : {}),
    ...(agentText(identity, 'kernel') ? { kernel: agentText(identity, 'kernel') } : {}),
    ...(uptimeSeconds !== undefined ? { uptimeSeconds } : {}),
    ...(agentText(identity, 'engine') ? { engine: agentText(identity, 'engine') } : {}),
    ...(agentText(identity, 'version') ? { panelVersion: agentText(identity, 'version') } : {}),
    ...(agentText(identity, 'panelDomain') ? { panelDomain: agentText(identity, 'panelDomain') } : {}),
    ...(sampledAt && !Number.isNaN(Date.parse(sampledAt)) ? { sampledAt } : {}),
    ...(nginxTest ? { nginxTest } : {}),
    ...(apacheTest ? { apacheTest } : {}),
    ...(enforcedLimits ? { enforcedLimits } : {}),
    ...(observedLimits ? { observedLimits } : {}),
  }
}

/** Projects `GET /host/services` from the host agent into service status rows. */
export function mapOverviewServices(payload: unknown): OverviewHostService[] | null {
  const services = asRecord(payload)?.services
  if (!Array.isArray(services)) return null
  return services.flatMap(row => {
    const service = asRecord(row)
    if (!service || typeof service.label !== 'string' || service.label.length === 0 || service.label.length > 80) return []
    const state = service.state
    const installed = state === 'active' || state === 'inactive' || state === 'failed'
    const checked = installed || state === 'not-installed'
    return [{
      name: service.label,
      unit: typeof service.unit === 'string' ? service.unit : '',
      version: '',
      active: state === 'active',
      enabled: null,
      rssMb: null,
      role: '',
      installed,
      checked,
    }]
  })
}

const fetchAgentJson = async (
  ports: Pick<WhmOverviewRoutesPorts, 'agentApp' | 'agentToken'>,
  caller: AuthenticatedCaller,
  path: string,
): Promise<unknown> => {
  if (!ports.agentApp || !ports.agentToken) return null
  try {
    const response = await ports.agentApp.fetch(new Request(`http://agent.local${path}`, {
      headers: agentCallerHeaders({ principalId: caller.principal.id, token: ports.agentToken }),
    }))
    return response.ok ? await response.json() : null
  } catch {
    return null
  }
}

const readMeasuredUsageSources = async (
  ports: Pick<WhmOverviewRoutesPorts, 'agentApp' | 'agentToken'>,
  caller: AuthenticatedCaller,
) => {
  const [quotaRaw, bandwidthRaw] = await Promise.all([
    fetchAgentJson(ports, caller, '/host/quota/usage'),
    fetchAgentJson(ports, caller, '/host/monitoring/bandwidth'),
  ])
  let bandwidth: ReturnType<typeof projectBandwidthReport> | null = null
  try {
    bandwidth = bandwidthRaw === null ? null : projectBandwidthReport(bandwidthRaw)
  } catch {
    bandwidth = null
  }
  const quota = readQuotaUsageReply(quotaRaw)
  return { quota, bandwidth }
}

/**
 * Root-only helper for `GET /api/accounts?includeUsage=1`.
 * Enforces root admission before querying host quota and bandwidth observations.
 */
export async function attachAccountUsage(
  accounts: readonly Account[],
  caller: AuthenticatedCaller,
  ports: Pick<WhmOverviewRoutesPorts, 'agentApp' | 'agentToken'>,
): Promise<{ accounts: readonly Account[]; accountUsage: ReturnType<typeof accountUsage> }> {
  if (caller.principal.kind !== 'root' || isMailboxPrincipal(caller)) {
    return fail('FORBIDDEN', 'root role is required for account usage observations', unchanged)
  }
  const { quota, bandwidth } = await readMeasuredUsageSources(ports, caller)
  return {
    accounts,
    accountUsage: accountUsage(accounts, quota, bandwidth),
  }
}

const requireRootAdmin = async (
  ports: Pick<WhmOverviewRoutesPorts, 'entryPoint' | 'requireCaller' | 'assertRoot'>,
  req: Request,
  action: string,
): Promise<AuthenticatedCaller> => {
  if (ports.entryPoint !== undefined && ports.entryPoint !== 'xwhm') {
    return fail('NOT_FOUND', 'route is unavailable on this entry point', unchanged)
  }
  const caller = await ports.requireCaller(req)
  if (isMailboxPrincipal(caller)) {
    return fail('FORBIDDEN', 'administrator access is required', unchanged)
  }
  await ports.assertRoot(caller, action)
  return caller
}

const WHM_ROUTES = new Set([
  WHM_OVERVIEW_PATH,
  WHM_RESELLERS_USAGE_PATH,
  WHM_ACCESS_SUMMARY_PATH,
  WHM_PHP_FPM_SUMMARY_PATH,
  WHM_IPS_OVERVIEW_PATH,
  WHM_PLAN_FEATURE_PLUGINS_PATH,
])

/**
 * xWHM server overview, usage, security, PHP-FPM, IP, and feature-plugin read routes:
 * - `GET /api/server/overview`
 * - `GET /api/resellers/usage`
 * - `GET /api/server/security/access-summary`
 * - `GET /api/server/php/fpm-summary`
 * - `GET /api/server/ips/overview`
 * - `GET /api/server/plan-features/plugins`
 */
export async function handleWhmOverviewRoutes(
  req: Request,
  url: URL,
  method: string,
  ports: WhmOverviewRoutesPorts,
): Promise<Response | null> {
  if (!WHM_ROUTES.has(url.pathname)) return null
  if (ports.entryPoint !== undefined && ports.entryPoint !== 'xwhm') {
    return fail('NOT_FOUND', 'route is unavailable on this entry point', unchanged)
  }
  if (method !== 'GET') return methodNotAllowed('GET')
  if (url.search) return fail('VALIDATION', 'this endpoint accepts no query selectors', unchanged)

  if (url.pathname === WHM_PLAN_FEATURE_PLUGINS_PATH) {
    const caller = await ports.requireCaller(req)
    if (isMailboxPrincipal(caller)) return fail('FORBIDDEN', 'administrator access is required', unchanged)
    if (caller.principal.kind === 'root') {
      await ports.assertRoot(caller, 'server.plan_features.plugins.read')
    } else if (caller.principal.kind === 'reseller') {
      const reseller = await ports.store.getReseller(caller.principal.id)
      if (!reseller || !hasAcl(caller.principal, reseller, 'manage-feature-lists')) {
        return fail('FORBIDDEN', 'feature list management privilege is required', unchanged)
      }
    } else {
      return fail('FORBIDDEN', 'administrator access is required', unchanged)
    }
    return jsonResponse({ pluginFeatures: await pluginFeatures(ports.store.rootDir).catch(() => []) })
  }

  if (url.pathname === WHM_ACCESS_SUMMARY_PATH) {
    await requireRootAdmin(ports, req, 'server.security.access_summary')
    const [accessRecord, gateRecord] = await Promise.all([
      cachedSecRecord(ports.store.rootDir, 'panel-access').catch(() => null),
      cachedSecRecord(ports.store.rootDir, 'panel-gate').catch(() => null),
    ])
    const payload: PanelAccessSummaryPayload = accessRecord === null || gateRecord === null
      ? {
          state: 'invalid',
          entrancePath: null,
          entranceListeners: [],
          listeners: { xpanel: 0, xwhm: 0, xmail: 0 },
        }
      : {
          state: 'read',
          entrancePath: (gateRecord?.policy ?? SEC_DEFAULTS['panel-gate']).entrance?.path ?? null,
          entranceListeners: (gateRecord?.policy ?? SEC_DEFAULTS['panel-gate']).entrance?.listeners ?? [],
          listeners: {
            xpanel: (accessRecord?.policy ?? SEC_DEFAULTS['panel-access']).listeners.xpanel.length,
            xwhm: (accessRecord?.policy ?? SEC_DEFAULTS['panel-access']).listeners.xwhm.length,
            xmail: (accessRecord?.policy ?? SEC_DEFAULTS['panel-access']).listeners.xmail.length,
          },
        }
    return jsonResponse(payload)
  }

  if (url.pathname === WHM_PHP_FPM_SUMMARY_PATH) {
    await requireRootAdmin(ports, req, 'server.php.read')
    const [phpFpmRecord, domains] = await Promise.all([
      cachedSecRecord(ports.store.rootDir, 'php-fpm-defaults').catch(() => null),
      ports.store.listDomains(),
    ])
    const fpmPoolCount = new Set(
      domains
        .filter(domain => domain.siteType === 'php' && domain.php.handler === 'fpm')
        .map(domain => `${domain.accountId}:${domain.php.version}`),
    ).size
    const payload: PhpFpmSummaryPayload = {
      fpmPoolDefaults: phpFpmRecord === null
        ? null
        : phpFpmRecord
          ? phpFpmRecord.policy.pool
          : SEC_DEFAULTS['php-fpm-defaults'].pool,
      fpmPoolCount,
    }
    return jsonResponse(payload)
  }

  if (url.pathname === WHM_IPS_OVERVIEW_PATH) {
    await requireRootAdmin(ports, req, 'server.ips.overview')
    const [snap, remoteServiceIps] = await Promise.all([
      ports.store.readSnapshot(),
      readRemoteServiceIps(ports.store.rootDir).catch(() => null),
    ])
    const payload: ServerIpsOverviewPayload = {
      ipPool: snap.ipPool ?? [],
      ipv6Ranges: snap.ipv6Ranges ?? [],
      aclLists: snap.aclLists ?? [],
      remoteServiceIps: remoteServiceIps ?? { smtp: [], nameservers: [] },
    }
    return jsonResponse(payload)
  }

  if (url.pathname === WHM_RESELLERS_USAGE_PATH) {
    const caller = await requireRootAdmin(ports, req, 'resellers.usage.read')
    const [snap, measured] = await Promise.all([
      ports.store.readSnapshot(),
      readMeasuredUsageSources(ports, caller),
    ])
    const visibleResellers = snap.resellers.map(resellerPolicy)
    return jsonResponse({
      resellers: resellerUsage(visibleResellers, snap.accounts, measured.quota, measured.bandwidth),
      accounts: accountUsage(
        snap.accounts.filter(account => account.ownerId !== null),
        measured.quota,
        measured.bandwidth,
      ),
    })
  }

  const caller = await requireRootAdmin(ports, req, 'server.overview.read')
  const now = ports.now ? ports.now() : new Date()
  const [
    snap,
    activeGeneration,
    rollbackGeneration,
    hostInfo,
    hostServices,
    hostDrift,
    overviewAudit,
    autoSsl,
    hostPerformance,
  ] = await Promise.all([
    ports.store.readSnapshot(),
    latestActive(ports.db).catch(() => null),
    previousGeneration(ports.db).catch(() => null),
    fetchAgentJson(ports, caller, '/host/info'),
    fetchAgentJson(ports, caller, '/host/services'),
    fetchAgentJson(ports, caller, '/host/drift'),
    listAudit(ports.db, { limit: 8 }).catch(() => []),
    (ports.readAutoSsl ? ports.readAutoSsl() : readAutoSslScheduler(ports.store)).catch(() => null),
    readHostPerformance(options => listMetricsHistory(ports.db, { scope: 'host', ...options }), '24h', now).catch(() => null),
  ])

  const mailboxAddresses = mailboxAddressIndex(
    snap.serviceUsers.filter(user => user.services.email && user.login.includes('@')).map(user => user.login),
  )
  const recentAudit = overviewAudit.map(entry => ({
    ...entry,
    actor: rewriteMailboxIds(entry.actor, mailboxAddresses),
    target: rewriteMailboxIds(entry.target, mailboxAddresses),
  }))

  const hostSample = mapOverviewHostInfo(hostInfo)
  const services = mapOverviewServices(hostServices)
  const driftRecord = asRecord(hostDrift)
  const driftCount = typeof driftRecord?.count === 'number' && Number.isSafeInteger(driftRecord.count) && driftRecord.count >= 0
    ? driftRecord.count
    : null
  const driftCheckedAt = typeof driftRecord?.checkedAt === 'string' && !Number.isNaN(Date.parse(driftRecord.checkedAt))
    ? driftRecord.checkedAt
    : null

  const hostInfoRecord = asRecord(hostInfo)
  const hostCertificates: OverviewCertificateRow[] = Array.isArray(hostInfoRecord?.certificates)
    ? hostInfoRecord.certificates.flatMap(item => {
        const row = asRecord(item)
        const names = Array.isArray(row?.names)
          ? row.names.filter((name): name is string => typeof name === 'string' && name.length > 0 && name.length <= 253)
          : []
        const notAfter = typeof row?.notAfter === 'string' ? row.notAfter : ''
        return names.length > 0 && !Number.isNaN(Date.parse(notAfter)) ? [{ names, notAfter }] : []
      })
    : []

  const numericCap = (value: unknown): number | null =>
    typeof value === 'number' && Number.isFinite(value) && value > 0 ? value : null

  const nearLimits = snap.accounts.flatMap(accountRow => {
    const storedPlan = snap.plans.find(item => item.id === accountRow.planId)
    if (!storedPlan) return []
    const accountPlan = effectivePlan(storedPlan, accountRow)
    const checks: Array<[string, number, number | null]> = [
      ['mailboxes', snap.serviceUsers.filter(user => user.accountId === accountRow.id && user.services.email).length, numericCap(accountPlan.caps.mailboxes)],
      ['addon domains', snap.domains.filter(domain => domain.accountId === accountRow.id && domain.kind === 'addon').length, numericCap(accountPlan.caps.addonDomains)],
      ['databases', [...snap.databases, ...(snap.postgresqlDatabases ?? [])].filter(dbRow => dbRow.accountId === accountRow.id && !dbRow.trashedAt).length, numericCap(accountPlan.caps.databases)],
    ]
    return checks.flatMap(([label, used, cap]) =>
      cap !== null && used / cap >= 0.8 ? [{ name: accountRow.username, note: `${used} / ${cap} ${label}` }] : [],
    )
  })

  const performanceHistory: OverviewPerformanceHistory | null = hostPerformance?.state === 'read' && hostPerformance.samples > 0
    ? {
        from: hostPerformance.from,
        to: hostPerformance.to,
        cpuPercent: hostPerformance.points.map(point => point.values.cpuPercent?.avg ?? null),
        memoryMb: hostPerformance.points.map(point => point.values.memoryMb?.avg ?? null),
      }
    : null

  const serverSettings = snap.server?.settings ?? null
  const payload: ServerOverviewPayload = {
    hostname: hostSample?.hostname ?? serverSettings?.hostname ?? null,
    panelHostname: hostSample?.panelDomain ?? null,
    hostSample,
    services,
    driftCount,
    driftCheckedAt,
    autoSsl,
    certificates: hostInfo
      ? [...hostCertificates, ...snap.certificates.map(cert => ({ names: cert.names, notAfter: cert.notAfter }))]
      : snap.certificates,
    nearLimits,
    generationId: activeGeneration?.id ?? null,
    generationActivatedAt: activeGeneration?.activatedAt ?? null,
    rollbackGenerationId: rollbackGeneration?.id ?? null,
    performanceHistory,
    recentAudit,
    serverSettings,
  }
  return jsonResponse(payload)
}
