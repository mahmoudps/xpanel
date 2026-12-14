import { createHash } from 'node:crypto'
import { mkdir, mkdtemp, rm, writeFile } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { afterAll, beforeAll, describe, expect, it } from 'vitest'
import { fail } from '@xpanel/core'
import type { Account, Domain, Plan, Reseller, ServerSettings } from '@xpanel/core'
import { activate, appendAudit, createGeneration, createTestDb, markTested, recordMetricsSample, type Db } from '@xpanel/db'
import type { StateSnapshot, StateStore } from '@xpanel/state'
import { PLUGIN_PACKAGE_FORMAT } from './plugin-packages.ts'
import type { AuthenticatedCaller } from './auth.ts'
import { attachAccountUsage, handleWhmOverviewRoutes, type WhmOverviewRoutesPorts } from './whm-overview-routes.ts'

const ROOT_ID = '11111111-1111-4111-8111-111111111111'
const RESELLER_ID = '22222222-2222-4222-8222-222222222222'
const PLAN_ID = '33333333-3333-4333-8333-333333333333'
const ACCOUNT_ID = '44444444-4444-4444-8444-444444444444'

const rootCaller: AuthenticatedCaller = {
  principal: { kind: 'root', id: ROOT_ID, username: 'root' },
  principalRecord: {} as AuthenticatedCaller['principalRecord'],
  sessionId: 'sess-root',
  sessionToken: 'tok-root',
  apiTokenId: null,
  scopes: [],
  csrfValid: true,
  mfaVerified: true,
}

const resellerCaller = (id = RESELLER_ID): AuthenticatedCaller => ({
  principal: { kind: 'reseller', id, username: 'res1' },
  principalRecord: {} as AuthenticatedCaller['principalRecord'],
  sessionId: 'sess-res',
  sessionToken: 'tok-res',
  apiTokenId: null,
  scopes: [],
  csrfValid: true,
  mfaVerified: true,
})

const userCaller: AuthenticatedCaller = {
  principal: { kind: 'user', id: 'u1', username: 'alice', accountId: ACCOUNT_ID },
  principalRecord: {} as AuthenticatedCaller['principalRecord'],
  sessionId: 'sess-user',
  sessionToken: 'tok-user',
  apiTokenId: null,
  scopes: [],
  csrfValid: true,
  mfaVerified: true,
}

const samplePlan: Plan = {
  id: PLAN_ID,
  name: 'Standard',
  ownerId: null,
  featureListId: '55555555-5555-4555-8555-555555555555',
  resources: { diskMb: 10240, bandwidthMbMonth: 102400, ioReadBps: 50_000_000, ioWriteBps: 50_000_000, ioReadIops: 2000, ioWriteIops: 2000, memoryMb: 1024, maxProcesses: 64, cpuPercent: 200 },
  caps: { addonDomains: 2, aliasDomains: 2, subdomains: 5, mailboxes: 5, forwarders: 5, mailingLists: 1, ftpAccounts: 5, databases: 5, phpWorkers: 4 },
  dedicatedIp: false,
  shell: 'jailed',
  defaultMailboxQuotaMb: 512,
}

const sampleAccount: Account = {
  id: ACCOUNT_ID,
  username: 'alice',
  uid: 1001,
  gid: 1001,
  home: '/home/alice',
  primaryDomain: 'alice.example.test',
  planId: PLAN_ID,
  ownerId: RESELLER_ID,
  status: 'active',
  suspendReason: null,
  contactEmail: 'alice@example.test',
  ipv4: '192.0.2.10',
  shell: 'jailed',
  createdAt: '2026-10-01T00:00:00.000Z',
}

const sampleDomain: Domain = {
  id: '66666666-6666-4666-8666-666666666666',
  accountId: ACCOUNT_ID,
  name: 'alice.example.test',
  kind: 'primary',
  parentId: null,
  docRoot: '/home/alice/public_html',
  siteType: 'php',
  upstream: null,
  redirect: null,
  php: { version: '8.3', handler: 'fpm', fpm: { mode: 'ondemand', maxChildren: 4, startServers: 1, minSpareServers: 1, maxSpareServers: 2, maxRequests: 100, processIdleTimeoutSec: 10 }, ini: {} },
  wildcard: false,
  certificateId: null,
  suspended: false,
  expiresAt: null,
  pathQuotaMb: 'unlimited',
}

const sampleReseller: Reseller = {
  id: RESELLER_ID,
  username: 'res1',
  acl: ['manage-feature-lists'],
  maxAccounts: 10,
  totalDiskMb: 102400,
  totalBandwidthMb: 1024000,
  oversell: { disk: false, bandwidth: false },
  nameservers: ['ns1.example.test'],
  delegatedIps: [],
}

const sampleSettings: ServerSettings = {
  hostname: 'host.example.test',
  nameservers: ['ns1.example.test'],
  adminEmail: 'root@example.test',
  engine: 'apache',
  apacheMpm: 'prefork',
  panelPort: 2087,
  sshPort: 22,
  nginx: { workerProcesses: 'auto', workerConnections: 1024, workerRlimitNofile: 4096, multiAccept: true, keepaliveTimeoutSec: 65 },
  apache: { startServers: 2, minSpareServers: 2, maxSpareServers: 5, maxRequestWorkers: 50, maxConnectionsPerChild: 1000, serverLimit: 50 },
  backendPort: 8080,
  backendTlsPort: 8443,
}

let db: Db
let closeDb: () => Promise<void>
let rootDir: string
let gen1Id: number
let gen2Id: number

beforeAll(async () => {
  const testDb = await createTestDb()
  db = testDb.db
  closeDb = testDb.close
  rootDir = await mkdtemp(join(tmpdir(), 'xp-whm-overview-'))

  const gen1 = await createGeneration(db, { checksum: '1'.repeat(64), actor: 'root' })
  await markTested(db, gen1.id)
  await activate(db, gen1.id)
  gen1Id = gen1.id

  const gen2 = await createGeneration(db, { checksum: '2'.repeat(64), actor: 'root' })
  await markTested(db, gen2.id)
  await activate(db, gen2.id)
  gen2Id = gen2.id

  await appendAudit(db, {
    actor: 'root',
    action: 'server.settings.updated',
    target: 'server:settings',
    detail: {},
    outcome: 'ok',
    principalId: ROOT_ID,
  })
  await recordMetricsSample(db, {
    scope: 'host',
    cpuPercent: 18.5,
    memoryMb: 1024,
    load1: 0.4,
    processes: 120,
    diskMb: 20480,
    at: new Date().toISOString(),
  })

  await mkdir(join(rootDir, 'extended', 'server'), { recursive: true })
  await writeFile(join(rootDir, 'extended', 'server', 'sec-panel-access.json'), JSON.stringify({
    version: 1,
    updatedAt: '2026-11-01T00:00:00.000Z',
    policy: { listeners: { xpanel: [{ cidr: '192.0.2.0/24', note: 'office' }], xwhm: [], xmail: [] } },
  }))
  await writeFile(join(rootDir, 'extended', 'server', 'sec-panel-gate.json'), JSON.stringify({
    version: 1,
    updatedAt: '2026-11-01T00:00:00.000Z',
    policy: { entrance: { path: 'gate1234', listeners: ['xwhm'] }, response: { kind: 'not-found', url: null }, basicAuth: null, stopped: [] },
  }))
  await writeFile(join(rootDir, 'extended', 'server', 'remote-service-ips.json'), JSON.stringify({
    smtp: ['198.51.100.10'],
    nameservers: ['198.51.100.20'],
  }))

  const svg = Buffer.from('<svg xmlns="http://www.w3.org/2000/svg" width="48" height="48"><rect width="48" height="48"/></svg>', 'utf8').toString('base64')
  const pkg = {
    format: PLUGIN_PACKAGE_FORMAT,
    name: 'backup-addon',
    items: [
      { id: 'jet', name: 'Backup Pro', group: 'Files', priority: 5, uri: '/files/backups', feature: 'plugin:backup-pro', icon: { type: 'image/svg+xml', data: svg } },
    ],
  }
  await mkdir(join(rootDir, 'extended', 'panel', 'plugins'), { recursive: true })
  await writeFile(join(rootDir, 'extended', 'panel', 'plugins', 'backup-addon.json'), JSON.stringify({
    version: 1,
    package: pkg,
    sha256: createHash('sha256').update(JSON.stringify(pkg)).digest('hex'),
    installedAt: '2026-11-01T00:00:00.000Z',
    installedBy: 'root',
  }))
})

afterAll(async () => {
  await rm(rootDir, { recursive: true, force: true })
  await closeDb()
})

const makeSnapshot = (): StateSnapshot => ({
  revision: 1,
  checksum: 'a'.repeat(64),
  uidAllocator: { nextUid: 1002, allocated: [] },
  accounts: [{ ...sampleAccount, suspendedAt: null }],
  plans: [samplePlan],
  featureLists: [],
  resellers: [sampleReseller],
  domains: [sampleDomain],
  databases: [{ id: 'd1', accountId: ACCOUNT_ID, engine: 'mariadb', name: 'alice_1', trashedAt: null }],
  postgresqlDatabases: [],
  databaseUsers: [],
  serviceUsers: [
    { id: 's1', accountId: ACCOUNT_ID, domainId: sampleDomain.id, localPart: 'a', passwordHash: 'h', login: 'a@alice.example.test', services: { email: true, ftp: false, webdisk: false }, mailboxQuotaMb: 100, ftpDir: 'public_html' },
    { id: 's2', accountId: ACCOUNT_ID, domainId: sampleDomain.id, localPart: 'b', passwordHash: 'h', login: 'b@alice.example.test', services: { email: true, ftp: false, webdisk: false }, mailboxQuotaMb: 100, ftpDir: 'public_html' },
    { id: 's3', accountId: ACCOUNT_ID, domainId: sampleDomain.id, localPart: 'c', passwordHash: 'h', login: 'c@alice.example.test', services: { email: true, ftp: false, webdisk: false }, mailboxQuotaMb: 100, ftpDir: 'public_html' },
    { id: 's4', accountId: ACCOUNT_ID, domainId: sampleDomain.id, localPart: 'd', passwordHash: 'h', login: 'd@alice.example.test', services: { email: true, ftp: false, webdisk: false }, mailboxQuotaMb: 100, ftpDir: 'public_html' },
  ],
  certificates: [{
    id: 'c1',
    accountId: ACCOUNT_ID,
    names: ['alice.example.test'],
    source: 'acme',
    challenge: 'http-01',
    notBefore: null,
    notAfter: '2027-02-01T00:00:00.000Z',
    autoRenew: true,
    certPath: '/etc/ssl/xpanel/c1.crt',
    keyPath: '/etc/ssl/xpanel/c1.key',
    chainPath: null,
    fingerprintSha256: null,
    lastError: null,
    renewedAt: null,
  }],
  zones: [],
  cronJobs: [],
  ipPool: [{ id: 'ip1', address: '192.0.2.10', version: 4, prefixLength: 24, interfaceName: 'eth0', role: 'shared', ownerKind: 'root', ownerId: null, ptrHostname: null, isPrimary: true, notes: '' }],
  ipv6Ranges: [],
  aclLists: [{ name: 'basic', acl: ['list-accounts'] }],
  firewall: { rules: [], prefixLists: [], enabled: true, blockPing: false },
  server: { settings: sampleSettings, setupCompletedAt: '2026-10-01T00:00:00.000Z', updatedAt: '2026-10-01T00:00:00.000Z' },
})

const makePorts = (over: Partial<WhmOverviewRoutesPorts> = {}): WhmOverviewRoutesPorts => {
  const snapshot = makeSnapshot()
  const store = {
    rootDir,
    readSnapshot: async () => snapshot,
    listDomains: async () => snapshot.domains,
    getReseller: async (id: string) => (id === RESELLER_ID ? sampleReseller : null),
  } as unknown as StateStore
  return {
    entryPoint: 'xwhm',
    db,
    store,
    requireCaller: async () => rootCaller,
    assertRoot: async caller => {
      if (caller.principal.kind !== 'root') fail('FORBIDDEN', 'root role is required')
    },
    agentApp: {
      fetch: async req => {
        const path = new URL(req.url).pathname
        if (path === '/host/info') {
          return Response.json({
            sampledAt: '2026-11-01T12:00:00.000Z',
            identity: { hostname: 'live.example.test', panelDomain: 'whm.example.test', cores: 4 },
            certificates: [{ names: ['whm.example.test'], notAfter: '2027-03-01T00:00:00.000Z' }],
          })
        }
        if (path === '/host/services') {
          return Response.json({ services: [{ label: 'Nginx', unit: 'nginx.service', state: 'active' }] })
        }
        if (path === '/host/drift') {
          return Response.json({ count: 0, checkedAt: '2026-11-01T12:00:00.000Z' })
        }
        if (path === '/host/quota/usage') {
          return Response.json({ state: 'read', observedAt: '2026-11-01T12:00:00.000Z', users: [{ username: 'alice', usedBytes: 2048 }] })
        }
        if (path === '/host/monitoring/bandwidth') {
          return Response.json({
            state: 'read',
            month: '2026-11',
            since: '2026-11-01T00:00:00.000Z',
            updatedAt: '2026-11-01T12:00:00.000Z',
            sources: { web: { state: 'read', since: '2026-11-01T00:00:00.000Z' }, mail: { state: 'unavailable', since: null }, ftp: { state: 'unavailable', since: null } },
            pendingBytes: 0,
            unavailableSites: 0,
            skippedLines: 0,
            accounts: [{
              username: 'alice',
              domain: 'alice.example.test',
              status: 'active',
              month: { web: { count: 10, receivedBytes: 100, sentBytes: 400 }, mail: null, ftp: null },
              totalBytes: 500,
              limitBytes: null,
              usedPercent: null,
              limitState: 'unmeasured',
              enforced: false,
              limited: false,
              customLimit: false,
              reliefThrough: null,
            }],
          })
        }
        return new Response(null, { status: 404 })
      },
    },
    agentToken: 'a'.repeat(64),
    ...over,
  }
}

describe('WHM overview and summary routes', { tags: ['feature'] }, () => {
  it('consolidates /api/server/overview with host telemetry, nearLimits, generations, performanceHistory, and audit', async () => {
    const url = new URL('https://whm.example.test:2087/api/server/overview')
    const res = await handleWhmOverviewRoutes(new Request(url), url, 'GET', makePorts())
    expect(res?.status).toBe(200)
    const body = await res!.json() as Record<string, any>
    expect(body.hostname).toBe('live.example.test')
    expect(body.panelHostname).toBe('whm.example.test')
    expect(body.services).toEqual([{ name: 'Nginx', unit: 'nginx.service', version: '', active: true, enabled: null, rssMb: null, role: '', installed: true, checked: true }])
    expect(body.driftCount).toBe(0)
    expect(body.nearLimits).toEqual([{ name: 'alice', note: '4 / 5 mailboxes' }])
    expect(body.generationId).toBe(gen2Id)
    expect(body.rollbackGenerationId).toBe(gen1Id)
    expect(body.certificates).toHaveLength(2)
    expect(body.performanceHistory.cpuPercent.some((v: number | null) => v === 18.5)).toBe(true)
    expect(body.recentAudit).toHaveLength(1)
    expect(body.serverSettings.hostname).toBe('host.example.test')
  })

  it('returns measured reseller & account usage and supports attachAccountUsage for root', async () => {
    const url = new URL('https://whm.example.test:2087/api/resellers/usage')
    const res = await handleWhmOverviewRoutes(new Request(url), url, 'GET', makePorts())
    expect(res?.status).toBe(200)
    const body = await res!.json() as Record<string, any>
    expect(body.resellers[RESELLER_ID]).toMatchObject({
      accounts: 1,
      disk: { state: 'read', bytes: 2048, unmeasured: 0 },
      traffic: { state: 'read', bytes: 500, unmeasured: 0, month: '2026-11' },
    })
    expect(body.accounts[ACCOUNT_ID]).toMatchObject({
      disk: { state: 'read', bytes: 2048 },
      traffic: { state: 'read', bytes: 500 },
    })

    const attached = await attachAccountUsage([sampleAccount], rootCaller, makePorts())
    expect(attached.accountUsage[ACCOUNT_ID]?.disk.bytes).toBe(2048)
    await expect(attachAccountUsage([sampleAccount], resellerCaller(), makePorts())).rejects.toMatchObject({ code: 'FORBIDDEN' })
  })

  it('serves access-summary, php fpm-summary, ips overview, and plan-features plugins', async () => {
    const accessUrl = new URL('https://whm.example.test:2087/api/server/security/access-summary')
    const accessRes = await handleWhmOverviewRoutes(new Request(accessUrl), accessUrl, 'GET', makePorts())
    expect(await accessRes!.json()).toEqual({
      state: 'read',
      entrancePath: 'gate1234',
      entranceListeners: ['xwhm'],
      listeners: { xpanel: 1, xwhm: 0, xmail: 0 },
    })

    const fpmUrl = new URL('https://whm.example.test:2087/api/server/php/fpm-summary')
    const fpmRes = await handleWhmOverviewRoutes(new Request(fpmUrl), fpmUrl, 'GET', makePorts())
    expect(await fpmRes!.json()).toMatchObject({
      fpmPoolDefaults: { mode: 'ondemand' },
      fpmPoolCount: 1,
    })

    const ipsUrl = new URL('https://whm.example.test:2087/api/server/ips/overview')
    const ipsRes = await handleWhmOverviewRoutes(new Request(ipsUrl), ipsUrl, 'GET', makePorts())
    expect(await ipsRes!.json()).toMatchObject({
      ipPool: [{ address: '192.0.2.10' }],
      ipv6Ranges: [],
      aclLists: [{ name: 'basic' }],
      remoteServiceIps: { smtp: ['198.51.100.10'], nameservers: ['198.51.100.20'] },
    })

    const pluginsUrl = new URL('https://whm.example.test:2087/api/server/plan-features/plugins')
    const pluginsRes = await handleWhmOverviewRoutes(new Request(pluginsUrl), pluginsUrl, 'GET', makePorts())
    expect(await pluginsRes!.json()).toEqual({
      pluginFeatures: [{ key: 'plugin:backup-pro', label: 'Backup Pro' }],
    })

    const resellerPluginsRes = await handleWhmOverviewRoutes(
      new Request(pluginsUrl),
      pluginsUrl,
      'GET',
      makePorts({ requireCaller: async () => resellerCaller() }),
    )
    expect(resellerPluginsRes?.status).toBe(200)
  })

  it('enforces xwhm entryPoint, root RBAC, method, and query validation', async () => {
    const url = new URL('https://whm.example.test:2087/api/server/overview')
    await expect(handleWhmOverviewRoutes(new Request(url), url, 'GET', makePorts({ entryPoint: 'xpanel' }))).rejects.toMatchObject({ code: 'NOT_FOUND' })
    expect((await handleWhmOverviewRoutes(new Request(url, { method: 'POST' }), url, 'POST', makePorts()))!.status).toBe(405)

    const withQuery = new URL('https://whm.example.test:2087/api/server/overview?foo=1')
    await expect(handleWhmOverviewRoutes(new Request(withQuery), withQuery, 'GET', makePorts())).rejects.toMatchObject({ code: 'VALIDATION' })

    await expect(handleWhmOverviewRoutes(new Request(url), url, 'GET', makePorts({
      requireCaller: async () => userCaller,
    }))).rejects.toMatchObject({ code: 'FORBIDDEN' })

    await expect(handleWhmOverviewRoutes(new Request(url), url, 'GET', makePorts({
      requireCaller: async () => resellerCaller(),
    }))).rejects.toMatchObject({ code: 'FORBIDDEN' })

    const pluginsUrl = new URL('https://whm.example.test:2087/api/server/plan-features/plugins')
    await expect(handleWhmOverviewRoutes(new Request(pluginsUrl), pluginsUrl, 'GET', makePorts({
      requireCaller: async () => resellerCaller('99999999-9999-4999-8999-999999999999'),
    }))).rejects.toMatchObject({ code: 'FORBIDDEN' })

    const other = new URL('https://whm.example.test:2087/api/plans')
    expect(await handleWhmOverviewRoutes(new Request(other), other, 'GET', makePorts())).toBeNull()
  })
})
