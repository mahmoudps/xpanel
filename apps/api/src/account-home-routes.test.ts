import { createHash } from 'node:crypto'
import { mkdir, mkdtemp, rm, writeFile } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { afterAll, beforeAll, describe, expect, it } from 'vitest'
import { fail } from '@xpanel/core'
import type { Account, Certificate, Database, DatabaseUser, Domain, DomainCustomConfig, FeatureList, Plan, ServiceUser } from '@xpanel/core'
import {
  activate,
  appendAudit,
  createApiToken,
  createGeneration,
  createSession,
  createTestDb,
  createUserPrincipal,
  markTested,
  type Db,
} from '@xpanel/db'
import type { StateStore } from '@xpanel/state'
import type { AuthenticatedCaller } from './auth.ts'
import {
  buildCustomConfigView,
  handleAccountHomeRoutes,
  handleSiteSettingsWithCustomConfig,
  type AccountHomeRoutesPorts,
  type SiteSettingsWithCustomConfigPorts,
} from './account-home-routes.ts'
import { PLUGIN_PACKAGE_FORMAT } from './plugin-packages.ts'
import { sessionTokenHash } from './entry-points.ts'

const HASH = '$argon2id$v=19$m=65536,t=3,p=4$MIIRqgvgQbgj220jfp0MPA$YfwJSVjtjSU0zzV/P3S9nnQ/USre2wvJMjfCIjrTQbg'
const ACCOUNT_ID = '11111111-1111-4111-8111-111111111111'
const PLAN_ID = '22222222-2222-4222-8222-222222222222'
const FEATURE_LIST_ID = '33333333-3333-4333-8333-333333333333'
const DOMAIN_ID = '44444444-4444-4444-8444-444444444444'
const CERT_ID = '55555555-5555-4555-8555-555555555555'
const ANNOUNCEMENT_ID = '66666666-6666-4666-8666-666666666666'

const baseAccount = (over: Partial<Account> = {}): Account => ({
  id: ACCOUNT_ID,
  username: 'alice',
  uid: 1001,
  gid: 1001,
  home: '/home/alice',
  primaryDomain: 'alice.example.test',
  planId: PLAN_ID,
  ownerId: null,
  status: 'active',
  suspendReason: null,
  contactEmail: 'alice@example.test',
  ipv4: '192.0.2.10',
  shell: 'jailed',
  createdAt: '2026-10-01T00:00:00.000Z',
  ...over,
})

const basePlan = (): Plan => ({
  id: PLAN_ID,
  name: 'Starter',
  ownerId: null,
  featureListId: FEATURE_LIST_ID,
  resources: {
    diskMb: 10240,
    bandwidthMbMonth: 102400,
    ioReadBps: 50_000_000,
    ioWriteBps: 50_000_000,
    ioReadIops: 2000,
    ioWriteIops: 2000,
    memoryMb: 1024,
    maxProcesses: 64,
    cpuPercent: 200,
  },
  caps: {
    addonDomains: 5,
    aliasDomains: 5,
    subdomains: 10,
    mailboxes: 10,
    forwarders: 10,
    mailingLists: 2,
    ftpAccounts: 5,
    databases: 5,
    phpWorkers: 4,
  },
  dedicatedIp: false,
  shell: 'jailed',
  defaultMailboxQuotaMb: 1024,
})

const baseFeatureList = (disabled: string[] = []): FeatureList => ({
  id: FEATURE_LIST_ID,
  name: 'Standard',
  ownerId: null,
  disabled,
})

const baseDomain = (over: Partial<Domain> = {}): Domain => ({
  id: DOMAIN_ID,
  accountId: ACCOUNT_ID,
  name: 'alice.example.test',
  kind: 'primary',
  parentId: null,
  docRoot: '/home/alice/public_html',
  siteType: 'php',
  upstream: null,
  redirect: null,
  php: {
    version: '8.3',
    handler: 'fpm',
    fpm: { mode: 'ondemand', maxChildren: 4, startServers: 1, minSpareServers: 1, maxSpareServers: 2, maxRequests: 100, processIdleTimeoutSec: 10 },
    ini: {},
  },
  wildcard: false,
  certificateId: CERT_ID,
  suspended: false,
  expiresAt: null,
  pathQuotaMb: 'unlimited',
  ...over,
})

let db: Db
let closeDb: () => Promise<void>
let rootDir: string
let principalId: string
let activeSessionId: string
let priorSessionCreatedAt: string

beforeAll(async () => {
  const testDb = await createTestDb()
  db = testDb.db
  closeDb = testDb.close
  rootDir = await mkdtemp(join(tmpdir(), 'xp-acct-home-'))

  const principal = await createUserPrincipal(db, {
    username: 'alice',
    accountId: ACCOUNT_ID,
    passwordHash: HASH,
  })
  principalId = principal.id

  const older = await createSession(db, {
    principalId,
    tokenHash: sessionTokenHash('older-session-token', 'xpanel'),
    expiresAt: new Date(Date.now() + 3600_000).toISOString(),
    mfaVerified: true,
  })
  priorSessionCreatedAt = older.createdAt

  const current = await createSession(db, {
    principalId,
    tokenHash: sessionTokenHash('current-session-token', 'xpanel'),
    expiresAt: new Date(Date.now() + 3600_000).toISOString(),
    mfaVerified: true,
  })
  activeSessionId = current.id

  await createApiToken(db, {
    principalId,
    name: 'deploy',
    tokenHash: createHash('sha256').update('tok-secret').digest('hex'),
    scopes: ['files:read'],
    expiresAt: new Date(Date.now() + 86_400_000).toISOString(),
  })

  const gen = await createGeneration(db, { checksum: 'a'.repeat(64), actor: 'root' })
  await markTested(db, gen.id)
  await activate(db, gen.id)

  await appendAudit(db, {
    actor: 'alice',
    action: 'domain.updated',
    target: 'account:alice',
    detail: { domain: 'alice.example.test' },
    outcome: 'ok',
    principalId,
  })

  await mkdir(join(rootDir, 'extended', 'accounts'), { recursive: true })
  await writeFile(join(rootDir, 'extended', 'accounts', 'announcements.json'), JSON.stringify([
    {
      id: ANNOUNCEMENT_ID,
      status: 'active',
      severity: 'info',
      title: { en: 'Maintenance', ar: 'صيانة' },
      body: { en: 'Scheduled window tonight.', ar: 'نافذة صيانة مجدولة الليلة.' },
      audience: { kind: 'all' },
      startsAt: null,
      endsAt: null,
      createdAt: '2026-10-20T00:00:00.000Z',
      createdBy: 'root',
      updatedAt: '2026-10-20T00:00:00.000Z',
      updatedBy: 'root',
    },
  ]))

  const svg = Buffer.from('<svg xmlns="http://www.w3.org/2000/svg" width="48" height="48"><circle cx="24" cy="24" r="20"/></svg>', 'utf8').toString('base64')
  const pkg = {
    format: PLUGIN_PACKAGE_FORMAT,
    name: 'demo-tools',
    items: [
      { id: 'sitebuilder', name: 'Site Builder', group: 'Software', priority: 10, uri: '/software/store', feature: null, icon: { type: 'image/svg+xml', data: svg } },
    ],
  }
  const sha256 = createHash('sha256').update(JSON.stringify(pkg)).digest('hex')
  await mkdir(join(rootDir, 'extended', 'panel', 'plugins'), { recursive: true })
  await writeFile(join(rootDir, 'extended', 'panel', 'plugins', 'demo-tools.json'), JSON.stringify({
    version: 1,
    package: pkg,
    sha256,
    installedAt: '2026-10-20T00:00:00.000Z',
    installedBy: 'root',
  }))
})

afterAll(async () => {
  await rm(rootDir, { recursive: true, force: true })
  await closeDb()
})

const makeCaller = (over: Partial<AuthenticatedCaller> = {}): AuthenticatedCaller => ({
  principal: { kind: 'user', id: principalId, username: 'alice', accountId: ACCOUNT_ID },
  principalRecord: {
    id: principalId,
    kind: 'user',
    username: 'alice',
    passwordHash: HASH,
    forcePasswordChange: false,
    totpSecretEnc: null,
    totpEnabled: false,
    totpRecoveryHashes: [],
    totpLastStep: null,
    accountId: ACCOUNT_ID,
    disabled: false,
    lastLoginAt: null,
    createdAt: '2026-10-01T00:00:00.000Z',
    updatedAt: '2026-10-01T00:00:00.000Z',
  },
  sessionId: activeSessionId,
  sessionToken: 'current-session-token',
  apiTokenId: null,
  scopes: [],
  csrfValid: true,
  mfaVerified: true,
  ...over,
})

const makeStore = (over: {
  account?: Account | null
  featureList?: FeatureList | null
  customConfig?: DomainCustomConfig | null
} = {}): StateStore => {
  const account = over.account === undefined ? baseAccount() : over.account
  const plan = basePlan()
  const featureList = over.featureList === undefined ? baseFeatureList() : over.featureList
  const domain = baseDomain()
  const cert: Certificate = {
    id: CERT_ID,
    accountId: ACCOUNT_ID,
    names: ['alice.example.test'],
    source: 'acme',
    challenge: 'http-01',
    notAfter: '2027-01-01T00:00:00.000Z',
    autoRenew: true,
  }
  const database: Database = { id: '77777777-7777-4777-8777-777777777777', accountId: ACCOUNT_ID, engine: 'mariadb', name: 'alice_app', trashedAt: null }
  const dbUser: DatabaseUser = { id: '88888888-8888-4888-8888-888888888888', accountId: ACCOUNT_ID, name: 'alice_usr', grants: [{ databaseId: database.id, privileges: ['ALL'] }] }
  const svcUser: ServiceUser = { id: '99999999-9999-4999-8999-999999999999', accountId: ACCOUNT_ID, login: 'info@alice.example.test', services: { email: true, ftp: false, webdisk: false }, mailboxQuotaMb: 512, ftpDir: 'public_html' }

  return {
    rootDir,
    readAccountWorkspace: async () => ({ account, plan, featureList }),
    listOwnedServiceUsers: async () => [svcUser],
    listDomains: async () => [domain],
    readAccountDatabases: async () => ({ databases: [database], databaseUsers: [dbUser] }),
    listCertificates: async () => [cert],
    getAccount: async () => account,
    getPlan: async () => plan,
    getFeatureList: async () => featureList,
    getDomain: async (id: string) => (id === domain.id ? domain : null),
    getDomainCustomConfig: async () => over.customConfig ?? null,
    getServerSettings: async () => ({ engine: 'apache' }) as never,
    updateDomain: async (_id: string, patch: Partial<Domain>) => ({ ...domain, ...patch }),
    deleteDomain: async () => true,
    readDomainWorkspace: async () => ({ source: { dependencies: [] } }) as never,
  } as unknown as StateStore
}

const makePorts = (over: Partial<AccountHomeRoutesPorts> = {}): AccountHomeRoutesPorts => ({
  entryPoint: 'xpanel',
  db,
  store: makeStore(),
  requireCaller: async () => makeCaller(),
  assertCanAccessAccount: async () => undefined,
  agentApp: {
    fetch: async req => {
      const url = new URL(req.url)
      if (url.pathname.startsWith('/host/account-usage')) {
        return Response.json({
          phpVersion: '8.3',
          diskBytes: 4096,
          memoryBytes: 65536,
          processCount: 2,
          bandwidth: 'unmeasured',
        })
      }
      return new Response(null, { status: 404 })
    },
  },
  agentToken: 'a'.repeat(64),
  ...over,
})

describe('account home and security summary routes', { tags: ['feature'] }, () => {
  it('consolidates /api/account/home with all required account-scoped fields', async () => {
    const url = new URL('https://panel.example.test:2083/api/account/home')
    const res = await handleAccountHomeRoutes(new Request(url), url, 'GET', makePorts())
    expect(res?.status).toBe(200)
    const body = await res!.json() as Record<string, any>
    expect(body.account.username).toBe('alice')
    expect(body.plan.id).toBe(PLAN_ID)
    expect(body.domains).toHaveLength(1)
    expect(body.certificates).toHaveLength(1)
    expect(body.generationId).toBeGreaterThan(0)
    expect(body.generationActivatedAt).toBeTruthy()
    expect(body.autoSsl).toMatchObject({ state: 'unavailable' })
    expect(body.usage).toMatchObject({ phpVersion: '8.3', diskBytes: 4096, bandwidth: 'unmeasured' })
    expect(body.databases).toHaveLength(1)
    expect(body.databaseUsers).toEqual([{ id: '88888888-8888-4888-8888-888888888888', name: 'alice_usr', grants: [{ databaseId: '77777777-7777-4777-8777-777777777777', privileges: ['ALL'] }] }])
    expect(body.serviceUsers[0]).not.toHaveProperty('passwordHash')
    expect(body.lastSignInAt).toBe(priorSessionCreatedAt)
    expect(body.recentAudit).toHaveLength(1)
    expect(body.announcements).toHaveLength(1)
    expect(body.plugins).toHaveLength(1)
    expect(body.plugins[0]).toMatchObject({ plugin: 'demo-tools', id: 'sitebuilder', icon: '/api/account/plugins/demo-tools/sitebuilder/icon' })
  })

  it('enforces entryPoint, method, query validation, and non-owner denial on /api/account/home', async () => {
    const url = new URL('https://panel.example.test:2083/api/account/home')
    await expect(handleAccountHomeRoutes(new Request(url), url, 'GET', makePorts({ entryPoint: 'xwhm' }))).rejects.toMatchObject({ code: 'NOT_FOUND' })
    expect((await handleAccountHomeRoutes(new Request(url, { method: 'POST' }), url, 'POST', makePorts()))!.status).toBe(405)

    const withQuery = new URL('https://panel.example.test:2083/api/account/home?accountId=other')
    await expect(handleAccountHomeRoutes(new Request(withQuery), withQuery, 'GET', makePorts())).rejects.toMatchObject({ code: 'VALIDATION' })

    await expect(handleAccountHomeRoutes(new Request(url), url, 'GET', makePorts({
      requireCaller: async () => makeCaller({ principal: { kind: 'root', id: 'r1', username: 'root' } }),
    }))).rejects.toMatchObject({ code: 'FORBIDDEN' })

    const mailboxUser = `mbx${'a'.repeat(28)}`
    await expect(handleAccountHomeRoutes(new Request(url), url, 'GET', makePorts({
      requireCaller: async () => makeCaller({ principal: { kind: 'user', id: principalId, username: mailboxUser, accountId: ACCOUNT_ID } }),
    }))).rejects.toMatchObject({ code: 'FORBIDDEN' })

    await expect(handleAccountHomeRoutes(new Request(url), url, 'GET', makePorts({
      store: makeStore({ account: baseAccount({ status: 'suspended' }) }),
    }))).rejects.toMatchObject({ code: 'FORBIDDEN' })
  })

  it('returns accountSecuritySummary and authPersonal capabilities for original owner, and denies team/impersonated sessions', async () => {
    const url = new URL('https://panel.example.test:2083/api/account/security/summary')
    const readyRes = await handleAccountHomeRoutes(new Request(url), url, 'GET', makePorts({
      readSshKeysCount: async () => 2,
    }))
    expect(readyRes?.status).toBe(200)
    const ready = await readyRes!.json() as Record<string, any>
    expect(ready.accountSecuritySummary).toEqual({
      totpEnabled: false,
      activeSessions: 2,
      apiTokens: 1,
      sshKeys: 2,
    })
    expect(ready.authPersonal).toMatchObject({
      state: 'ready',
      canChangePassword: true,
      canReadSessions: true,
      canRevokeSessions: true,
      canReadApiTokens: true,
      canManageApiTokens: true,
    })

    const impersonatedRes = await handleAccountHomeRoutes(new Request(url), url, 'GET', makePorts({
      requireCaller: async () => makeCaller({ impersonator: { principalId: 'root-id', login: 'root' } }),
    }))
    const impersonated = await impersonatedRes!.json() as Record<string, any>
    expect(impersonated.accountSecuritySummary).toBeNull()
    expect(impersonated.authPersonal).toMatchObject({
      state: 'denied',
      canChangePassword: false,
      canReadSessions: false,
      canReadApiTokens: false,
    })
  })

  it('returns clean unsaved customConfigView defaults on GET and PUT /api/domains/:id/site-settings', async () => {
    const domain = baseDomain()
    expect(buildCustomConfigView(domain, null)).toEqual({
      domainId: DOMAIN_ID,
      accountId: ACCOUNT_ID,
      domainName: 'alice.example.test',
      nginxInclude: '',
      apacheInclude: '',
      userIni: {},
      customHeaders: {},
      cacheBypassPaths: [],
      updatedAt: '',
      updatedBy: 'user',
    })

    const sitePorts: SiteSettingsWithCustomConfigPorts = {
      entryPoint: 'xpanel',
      store: makeStore() as unknown as SiteSettingsWithCustomConfigPorts['store'],
      customConfigStore: makeStore(),
      requireCaller: async () => makeCaller(),
      assertCanAccessAccount: async () => undefined,
      assertFeatures: async () => undefined,
      readJsonBody: async req => await req.json() as Record<string, unknown>,
      readAgent: async () => ({ state: 'ready' }) as never,
      mutateDomainWorkspace: async (_req, _caller, _account, _expected, _action, mutate) => ({
        value: await mutate({}),
        reconcile: null,
        view: { revision: 'b'.repeat(64) },
      }),
    }

    const url = new URL(`https://panel.example.test:2083/api/domains/${DOMAIN_ID}/site-settings`)
    const getRes = await handleSiteSettingsWithCustomConfig(new Request(url), url, 'GET', sitePorts)
    expect(getRes?.status).toBe(200)
    expect(await getRes!.json()).toMatchObject({
      quota: { state: 'ready' },
      customConfigView: {
        domainId: DOMAIN_ID,
        nginxInclude: '',
        apacheInclude: '',
        userIni: {},
        customHeaders: {},
        cacheBypassPaths: [],
        updatedAt: '',
        updatedBy: 'user',
      },
    })

    const putReq = new Request(url, {
      method: 'PUT',
      headers: { 'content-type': 'application/json' },
      body: JSON.stringify({ expectedRevision: 'b'.repeat(64), site: { visitorLogOff: true } }),
    })
    const putRes = await handleSiteSettingsWithCustomConfig(putReq, url, 'PUT', sitePorts)
    expect(putRes?.status).toBe(200)
    expect(await putRes!.json()).toMatchObject({
      stateChanged: true,
      customConfigView: { domainId: DOMAIN_ID, updatedAt: '' },
    })

    await expect(handleSiteSettingsWithCustomConfig(new Request(url), url, 'GET', {
      ...sitePorts,
      entryPoint: 'xwhm',
    })).rejects.toMatchObject({ code: 'NOT_FOUND' })
  })

  it('returns null for unrelated paths', async () => {
    const url = new URL('https://panel.example.test:2083/api/accounts')
    expect(await handleAccountHomeRoutes(new Request(url), url, 'GET', makePorts())).toBeNull()
    expect(await handleSiteSettingsWithCustomConfig(new Request(url), url, 'GET', {
      entryPoint: 'xpanel',
      store: makeStore() as unknown as SiteSettingsWithCustomConfigPorts['store'],
      requireCaller: async () => makeCaller(),
      assertCanAccessAccount: async () => undefined,
      assertFeatures: async () => undefined,
      readJsonBody: async () => ({}),
      readAgent: null,
      mutateDomainWorkspace: async () => {
        return fail('PRECONDITION_FAILED', 'unused')
      },
    })).toBeNull()
  })
})
