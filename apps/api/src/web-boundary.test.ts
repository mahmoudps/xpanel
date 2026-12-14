import { createHash } from 'node:crypto'
import { existsSync } from 'node:fs'
import { cp, mkdir, mkdtemp, readFile, rm, writeFile } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { dirname, join } from 'node:path'
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it, vi } from 'vitest'
import { tools, unqualifiedTools, visibleTools } from '@xpanel/catalog'
import {
  createApiToken, createDb, createResellerPrincipal, createRootPrincipal, createSession, createTestDb, createUserPrincipal, setTotpSecret,
} from '@xpanel/db'
import { createStateStore, type TestStateStoreHandle } from '@xpanel/state'
import { SESSION_COOKIE_NAME, principalRecordToPrincipal, sha256Hex } from './auth.ts'
import { createApiApp, INGRESS_SECRET_HEADER, listenApiServer } from './server.ts'
import type { HostCatalogSource } from './host-catalog.ts'

const PUBLIC_VECTOR = '$argon2id$v=19$m=65536,t=3,p=4$MIIRqgvgQbgj220jfp0MPA$YfwJSVjtjSU0zzV/P3S9nnQ/USre2wvJMjfCIjrTQbg'
const SERVER_SECRET = 'web-boundary-fixture-secret-for-tests-only'
const INGRESS_SECRET = 'web-boundary-ingress-secret-32-bytes'
const PUBLIC_DB_AUTH = 'ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopq'
const observations: Record<string, unknown>[] = []
const future = () => new Date(Date.now() + 60_000).toISOString()
const protectedApiPaths = ['/api/auth/me', '/api/account/home', '/api/server/overview', '/api/webmail/context']

afterAll(async () => {
  const path = process.env.XPANEL_WEB_BOUNDARY_EVIDENCE
  if (!path) return
  await mkdir(dirname(path), { recursive: true })
  const source = await readFile(new URL('./server.ts', import.meta.url))
  await writeFile(path, `${JSON.stringify({
    capturedAt: new Date().toISOString(),
    proof: 'In-process production API boundary with real SQLite session authentication and an isolated state store; no host services or browser execution.',
    nodeVersion: process.version,
    serverSha256: createHash('sha256').update(source).digest('hex'),
    verifiedCatalogTools: tools.filter(tool => tool.status === 'verified' && tool.delivery.status === 'verified').length,
    observations,
  }, null, 2)}\n`)
})

const WEB_BOUNDARY_TMP = existsSync('/dev/shm') ? '/dev/shm' : tmpdir()

describe('production web boundary regressions', () => {
  let emptyDbBytes: Uint8Array
  let scopedTemplateDir: string
  let scopedMeta: {
    featureList: Awaited<ReturnType<TestStateStoreHandle['store']['createFeatureList']>>
    plan: Awaited<ReturnType<TestStateStoreHandle['store']['createPlan']>>
    owner: Awaited<ReturnType<TestStateStoreHandle['store']['createAccount']>>
    other: Awaited<ReturnType<TestStateStoreHandle['store']['createAccount']>>
    trashedDatabase: Awaited<ReturnType<TestStateStoreHandle['store']['createDatabase']>>
    otherDatabase: Awaited<ReturnType<TestStateStoreHandle['store']['createDatabase']>>
    otherDatabaseUser: Awaited<ReturnType<TestStateStoreHandle['store']['createDatabaseUser']>>
  }
  let db: ReturnType<typeof createDb>
  let state: TestStateStoreHandle
  let snapshotReads: number

  beforeAll(async () => {
    const tpl = await createTestDb()
    try { emptyDbBytes = tpl.sqlite.serialize() } finally { await tpl.close() }
    scopedTemplateDir = await mkdtemp(join(WEB_BOUNDARY_TMP, 'xpanel-web-bnd-tpl-'))
    const tplStore = createStateStore(scopedTemplateDir)
    const featureList = await tplStore.createFeatureList({ name: 'Summary fixture features', ownerId: null, disabled: [] })
    const plan = await tplStore.createPlan({
      name: 'Summary plan7', ownerId: null, featureListId: featureList.id,
      resources: { diskMb: 1000, bandwidthMbMonth: 'unlimited', ioReadBps: 1048576, ioWriteBps: 1048576, ioReadIops: 10, ioWriteIops: 10, memoryMb: 128, maxProcesses: 16, cpuPercent: 100 },
      caps: { addonDomains: 1, aliasDomains: 1, subdomains: 1, mailboxes: 1, forwarders: 1, mailingLists: 1, ftpAccounts: 1, databases: 1, phpWorkers: 1 },
      dedicatedIp: false, shell: 'none', defaultMailboxQuotaMb: 100,
    })
    const accountInput = {
      passwordHash: PUBLIC_VECTOR, planId: plan.id, ownerId: null, contactEmail: 'private-summary-contact@example.test', ipv4: '192.0.2.199', shell: 'none' as const,
      php: { version: '8.3', handler: 'fpm' as const, fpm: { mode: 'ondemand' as const, maxChildren: 1, startServers: 1, minSpareServers: 1, maxSpareServers: 1, maxRequests: 50, processIdleTimeoutSec: 10 }, ini: {} },
    }
    await tplStore.saveServerIp({ address: '192.0.2.199', version: 4, prefixLength: 24, interfaceName: 'test0', role: 'shared', ownerKind: 'root', ownerId: null, ptrHostname: null, isPrimary: true, notes: '' })
    const owner = await tplStore.createAccount({ ...accountInput, username: 'owner7', primaryDomain: 'owner7.example.test' })
    const other = await tplStore.createAccount({ ...accountInput, username: 'other7', primaryDomain: 'private-other-account.example.test' })
    const trashedDatabase = await tplStore.createDatabase({ accountId: owner.id, name: 'owner7_trashed' })
    await tplStore.trashDatabase(trashedDatabase.id)
    const otherDatabase = await tplStore.createDatabase({ accountId: other.id, name: 'other7_private' })
    const otherDatabaseUser = await tplStore.createDatabaseUser({
      accountId: other.id, name: 'other7_private', authPlugin: 'ed25519', authString: PUBLIC_DB_AUTH,
    })
    scopedMeta = { featureList, plan, owner, other, trashedDatabase, otherDatabase, otherDatabaseUser }
  })

  afterAll(async () => {
    if (scopedTemplateDir) await rm(scopedTemplateDir, { recursive: true, force: true })
  })

  beforeEach(async () => {
    db = createDb(':memory:')
    db.sqlite.deserialize(emptyDbBytes)
    const rootDir = await mkdtemp(join(WEB_BOUNDARY_TMP, 'xpanel-web-bnd-'))
    state = { store: createStateStore(rootDir), rootDir, close: () => rm(rootDir, { recursive: true, force: true }) }
    snapshotReads = 0
    const readSnapshot = state.store.readSnapshot.bind(state.store)
    state.store.readSnapshot = async () => { snapshotReads++; return readSnapshot() }
  })

  afterEach(async () => { await state.close(); await db.close() })

  const apiApp = () => createApiApp({ store: state.store, db: db.db, serverSecret: SERVER_SECRET })
  const request = (path: string, cookie?: string, authorization?: string, method = 'GET') => new Request(`http://localhost${path}`, {
    method,
    headers: { ...(cookie ? { cookie } : {}), ...(authorization ? { authorization } : {}) },
  })
  const session = async (principalId: string, mfaVerified = true) => {
    const token = 'web-boundary-session-fixture'
    await createSession(db.db, { principalId, tokenHash: sha256Hex(token), expiresAt: future(), mfaVerified })
    return `${SESSION_COOKIE_NAME}=${token}`
  }
  const root = async (opts: { enrolled?: boolean; forcePasswordChange?: boolean } = {}) => {
    const principal = await createRootPrincipal(db.db, { username: 'root', passwordHash: PUBLIC_VECTOR, forcePasswordChange: opts.forcePasswordChange ?? false })
    if (opts.enrolled !== false) await setTotpSecret(db.db, principal.id, new Uint8Array(32))
    return principal
  }
  const expectUnqualifiedCatalog = (value: unknown) => {
    expect(Array.isArray(value)).toBe(true)
    if (!Array.isArray(value)) throw new Error('The trusted catalog must remain explicit')
    expect(value).toEqual([])
  }
  const observe = async (id: string, response: Response, expectedStatus: number) => {
    const text = await response.text()
    observations.push({
      id,
      status: response.status,
      expectedStatus,
      statusPassed: response.status === expectedStatus,
      snapshotReads,
      sampleDataPresent: /alice-shop\.com|srv1\.xpanel\.test/.test(text),
    })
    expect.soft(response.status, id).toBe(expectedStatus)
    return text
  }

  it('rejects anonymous protected requests and forged cookies without reading hosting state', async () => {
    const app = apiApp()
    for (const path of protectedApiPaths) {
      await observe(`anonymous:${path}`, await app.fetch(request(path)), 401)
      for (const cookie of ['xpanel_ui_session=1', 'unrelated=xpanel_ui_session=1', `${SESSION_COOKIE_NAME}=forged`, `unrelated=${SESSION_COOKIE_NAME}=forged`]) {
        await observe(`forged-cookie:${path}`, await app.fetch(request(path, cookie)), 401)
      }
    }
    const gatedApp = createApiApp({
      store: state.store,
      db: db.db,
      serverSecret: SERVER_SECRET,
      entryPoint: 'xpanel',
      publicOrigin: 'https://panel.example.test:2083',
      allowedOrigins: ['https://panel.example.test:2083'],
      ingressSecret: INGRESS_SECRET,
      requireSecureCookies: true,
    })
    const forgedGate = await gatedApp.fetch(new Request('https://panel.example.test:2083/api/internal/ingress-gate', {
      headers: { 'x-original-uri': '/home', 'x-forwarded-proto': 'https' },
    }), { tls: true, remoteAddress: '127.0.0.1' })
    expect(forgedGate.status).toBe(403)
    const okGate = await gatedApp.fetch(new Request('https://panel.example.test:2083/api/internal/ingress-gate', {
      headers: { 'x-original-uri': '/home', 'x-forwarded-proto': 'https', [INGRESS_SECRET_HEADER]: INGRESS_SECRET },
    }), { tls: true, remoteAddress: '127.0.0.1' })
    expect(okGate.status).toBe(200)
    expect(snapshotReads).toBe(0)
  })

  it('does not publish prototype assets or unknown routes from the API server', async () => {
    const app = apiApp()
    for (const path of ['/reference-a.dc.html', '/reference-b.dc.html', '/support.js', '/assets/support.js']) {
      await observe(`prototype:${path}`, await app.fetch(request(path)), 404)
    }
    expect(snapshotReads).toBe(0)
  })

  it('refuses an account owner on administrative endpoints before reading state', async () => {
    const principal = await createUserPrincipal(db.db, { username: 'owner', passwordHash: PUBLIC_VECTOR, accountId: '10000000-0000-4000-8000-000000000001' })
    const app = apiApp()
    const cookie = await session(principal.id)
    for (const path of ['/api/server/overview', '/api/server/settings', '/api/server/ips/overview', '/api/server/security/access-summary']) {
      await observe(`owner-crosses-whm:${path}`, await app.fetch(request(path, cookie)), 403)
    }
    expect(snapshotReads).toBe(0)
  })

  it.each(['no-acl', 'root-only', 'route-acl'] as const)('denies reseller API admission before a hosting snapshot: %s', async condition => {
    const reseller = await state.store.createReseller({ username: 'boundaryreseller', passwordHash: PUBLIC_VECTOR,
      acl: condition === 'no-acl' ? [] : ['list-accounts'], maxAccounts: 2, totalDiskMb: 1024,
      totalBandwidthMb: 2048, oversell: { disk: false, bandwidth: false }, nameservers: [], delegatedIps: [],
    })
    const principal = await createResellerPrincipal(db.db, { id: reseller.id, username: reseller.username, passwordHash: PUBLIC_VECTOR })
    const cookie = await session(principal.id)
    const app = apiApp()
    const target = condition === 'no-acl'
      ? { path: '/api/accounts', method: 'GET' }
      : condition === 'root-only'
        ? { path: '/api/server/overview', method: 'GET' }
        : { path: '/api/accounts', method: 'POST' }
    snapshotReads = 0
    const req = target.method === 'POST'
      ? new Request(`http://localhost${target.path}`, { method: 'POST', headers: { cookie, 'content-type': 'application/json' }, body: '{}' })
      : request(target.path, cookie)
    await observe(`reseller-admission:${condition}:${target.path}`, await app.fetch(req), 403)
    expect(snapshotReads).toBe(0)
  })

  it.each([false, true])('exposes only the authenticated reseller security model on /api/auth/me with list-accounts=%s', async listAccounts => {
    const reseller = await state.store.createReseller({ username: 'selfreseller', passwordHash: PUBLIC_VECTOR,
      acl: listAccounts ? ['list-accounts'] : [], maxAccounts: 2, totalDiskMb: 1024,
      totalBandwidthMb: 2048, oversell: { disk: false, bandwidth: false }, nameservers: [], delegatedIps: [],
    })
    const principal = await createResellerPrincipal(db.db, { id: reseller.id, username: reseller.username, passwordHash: PUBLIC_VECTOR })
    if (listAccounts) await setTotpSecret(db.db, principal.id, new Uint8Array(32))
    const other = await root({ enrolled: !listAccounts })
    const getSettings = vi.spyOn(state.store, 'getServerSettings')
    const readWorkspace = vi.spyOn(state.store, 'readAccountWorkspace')
    const app = apiApp()
    const cookie = await session(principal.id)
    const meText = await observe(`reseller-self-security:${listAccounts}`, await app.fetch(request(`/api/auth/me?principalId=${other.id}&accountId=foreign-account-marker&surface=xpanel`, cookie)), 200)
    expect(JSON.parse(meText)).toMatchObject({
      surface: 'xwhm',
      mfaMode: 'optional',
      totpEnabled: listAccounts,
      mfaEnrollmentRequired: false,
      principal: { kind: 'reseller', id: principal.id, username: principal.username },
    })
    expect(meText).not.toContain(other.id)
    expect(meText).not.toContain('foreign-account-marker')
    expect(getSettings).not.toHaveBeenCalled()
    expect(readWorkspace).not.toHaveBeenCalled()
    expect(snapshotReads).toBe(0)
    for (const path of ['/api/server/settings', '/api/server/overview', '/api/server/ips/overview']) {
      expect((await app.fetch(request(path, cookie))).status).toBe(403)
    }
    expect(snapshotReads).toBe(0)
  })

  it.each(['missing', 'mismatched', 'disabled', 'password-change', 'revoked', 'expired', 'mfa-pending', 'api-token'] as const)('does not open reseller operations for a %s actor or session', async condition => {
    const reseller = condition === 'missing' ? undefined : await state.store.createReseller({ username: 'guardreseller', passwordHash: PUBLIC_VECTOR,
      acl: ['list-accounts'], maxAccounts: 2, totalDiskMb: 1024, totalBandwidthMb: 2048, oversell: { disk: false, bandwidth: false }, nameservers: [], delegatedIps: [],
    })
    const principal = await createResellerPrincipal(db.db, {
      ...(reseller ? { id: reseller.id } : {}), username: condition === 'mismatched' ? 'differentactor' : 'guardreseller', passwordHash: PUBLIC_VECTOR,
      disabled: condition === 'disabled', forcePasswordChange: condition === 'password-change',
    })
    if (condition === 'mfa-pending') await setTotpSecret(db.db, principal.id, new Uint8Array(32))
    const cookie = await session(principal.id, condition !== 'mfa-pending')
    let authorization: string | undefined
    if (condition === 'api-token') {
      const token = 'reseller-self-security-api-token-fixture'
      await createApiToken(db.db, { principalId: principal.id, name: 'Self security fixture', tokenHash: sha256Hex(token), scopes: ['*'], expiresAt: future() })
      authorization = `Bearer ${token}`
    }
    if (condition === 'revoked') await db.db.query('UPDATE sessions SET revoked_at = $1 WHERE principal_id = $2', [new Date().toISOString(), principal.id])
    if (condition === 'expired') await db.db.query('UPDATE sessions SET last_seen_at = $1 WHERE principal_id = $2', [new Date(Date.now() - 2 * 3600_000).toISOString(), principal.id])
    const getSettings = vi.spyOn(state.store, 'getServerSettings')
    const readWorkspace = vi.spyOn(state.store, 'readAccountWorkspace')
    const app = apiApp()
    const targetPath = condition === 'api-token' ? '/api/auth/sessions' : condition === 'missing' || condition === 'mismatched' ? '/api/accounts' : '/api/auth/sessions'
    const expectedStatus = ['disabled', 'revoked', 'expired'].includes(condition) ? 401 : 403
    await observe(`reseller-self-security-rejected:${condition}`, await app.fetch(request(targetPath, condition === 'api-token' ? undefined : cookie, authorization)), expectedStatus)
    expect(getSettings).not.toHaveBeenCalled()
    expect(readWorkspace).not.toHaveBeenCalled()
    expect(snapshotReads).toBe(0)
  })

  it('requires a real active account for account owners', async () => {
    const principal = await createUserPrincipal(db.db, { username: 'owner', passwordHash: PUBLIC_VECTOR, accountId: '10000000-0000-4000-8000-000000000001' })
    const cookie = await session(principal.id)
    const app = apiApp()
    await observe('missing-owner-account:/api/account/home', await app.fetch(request('/api/account/home', cookie)), 401)
    await observe('missing-owner-account:/api/webmail/context', await app.fetch(request('/api/webmail/context', cookie)), 401)
  })

  it.each(['mfa-pending', 'password-change', 'revoked', 'api-token'] as const)('requires a completed interactive session: %s', async (condition) => {
    const principal = await root({ forcePasswordChange: condition === 'password-change' })
    let cookie: string | undefined
    let authorization: string | undefined
    if (condition === 'api-token') {
      const token = 'web-boundary-api-token-fixture'
      await createApiToken(db.db, { principalId: principal.id, name: 'Web boundary fixture', tokenHash: sha256Hex(token), scopes: ['*'], expiresAt: future() })
      authorization = `Bearer ${token}`
    } else {
      cookie = await session(principal.id, condition !== 'mfa-pending')
      if (condition === 'revoked') await db.db.query('UPDATE sessions SET revoked_at = $1 WHERE principal_id = $2', [new Date().toISOString(), principal.id])
    }
    const app = apiApp()
    const path = condition === 'api-token' ? '/api/auth/sessions' : '/api/server/overview'
    const expectedStatus = condition === 'revoked' ? 401 : 403
    await observe(`interactive-session:${condition}`, await app.fetch(request(path, cookie, authorization)), expectedStatus)
    expect(snapshotReads).toBe(0)
  })

  it('opens administrative endpoints for root when two-factor authentication is not enrolled', async () => {
    const principal = await root({ enrolled: false })
    const app = apiApp()
    const cookie = await session(principal.id)
    const meText = await observe('root-mfa-unenrolled:/api/auth/me', await app.fetch(request('/api/auth/me', cookie)), 200)
    expect(JSON.parse(meText)).toMatchObject({
      surface: 'xwhm',
      mfaMode: 'optional',
      mfaEnrollmentRequired: false,
      totpEnabled: false,
    })
    await observe('root-mfa-unenrolled:/api/accounts', await app.fetch(request('/api/accounts', cookie)), 200)
    expect(snapshotReads).toBe(0)
    await observe('root-mfa-unenrolled:/api/server/overview', await app.fetch(request('/api/server/overview', cookie)), 200)
  })

  it('preserves the real catalog qualification state', async () => {
    const principal = await root()
    const cookie = await session(principal.id)
    const app = apiApp()
    if (!tools.some(tool => tool.status === 'verified' && tool.delivery.status === 'verified')) expect(visibleTools(tools, { principal: principalRecordToPrincipal(principal) })).toEqual([])
    const raw = await observe('unverified-catalog:/api/catalog', await app.fetch(request('/api/catalog', cookie)), 200)
    const body = JSON.parse(raw) as { tools: unknown[] }
    expectUnqualifiedCatalog(body.tools)
    expect(/alice-shop\.com|srv1\.xpanel\.test/.test(raw)).toBe(false)
    expect(snapshotReads).toBe(0)
  })

  it('hydrates only a bounded identity summary on /api/auth/me while tools remain unqualified', async () => {
    const principal = await root()
    const cookie = await session(principal.id)
    const app = apiApp()
    const meRaw = await observe('empty-state:/api/auth/me', await app.fetch(request('/api/auth/me', cookie)), 200)
    const me = JSON.parse(meRaw) as Record<string, unknown>
    expect(me).toMatchObject({
      surface: 'xwhm',
      principal: principalRecordToPrincipal(principal),
    })
    for (const key of ['whm', 'panel', 'mail']) expect(me).not.toHaveProperty(key)
    const catalogRaw = await observe('empty-state:/api/catalog', await app.fetch(request('/api/catalog', cookie)), 200)
    expectUnqualifiedCatalog((JSON.parse(catalogRaw) as { tools: unknown[] }).tools)
    expect(snapshotReads).toBe(0)
  })

  it('distinguishes unknown routes from role-denied APIs and cross-entrypoint isolation', async () => {
    const principal = await root()
    const cookie = await session(principal.id)
    const app = apiApp()
    await observe('route-404:unknown', await app.fetch(request('/api/not-a-real-endpoint', cookie)), 404)
    for (const path of ['/api/account/home', '/api/webmail/context']) {
      await observe(`root-owner-only:${path}`, await app.fetch(request(path, cookie)), 403)
    }
    const panelApp = createApiApp({
      store: state.store,
      db: db.db,
      serverSecret: SERVER_SECRET,
      entryPoint: 'xpanel',
      publicOrigin: 'https://panel.example.test:2083',
      allowedOrigins: ['https://panel.example.test:2083'],
    })
    await observe('route-404:cross-whm', await panelApp.fetch(new Request('https://panel.example.test:2083/api/server/overview')), 404)
    expect(snapshotReads).toBe(0)
  })

  it.each([false, true])('serves a scoped account overview over HTTP with populated owner database state: %s', async (populated) => {
    await cp(scopedTemplateDir, state.rootDir, { recursive: true, force: true, filter: source => !/[/\\]\.writer-(?:mutex\.sqlite|lock)/.test(source) })
    const { featureList, plan, owner, other, trashedDatabase, otherDatabase, otherDatabaseUser } = scopedMeta
    const databases = populated ? [await state.store.createDatabase({ accountId: owner.id, name: 'owner7_live' })] : []
    const databaseUsers = populated ? await Promise.all(['app', 'reader'].map(name => state.store.createDatabaseUser({
      accountId: owner.id, name: `owner7_${name}`, authPlugin: 'ed25519', authString: PUBLIC_DB_AUTH,
    }))) : []
    const principal = await createUserPrincipal(db.db, { username: owner.username, accountId: owner.id, passwordHash: PUBLIC_VECTOR })
    const cookie = await session(principal.id)
    const server = await listenApiServer(apiApp(), { host: '127.0.0.1', port: 0 })
    snapshotReads = 0
    try {
      const origin = `http://127.0.0.1:${server.port}`
      const response = await fetch(`${origin}/api/account/home`, { headers: { cookie }, redirect: 'manual' })
      const raw = await observe(`scoped-summary-http:${populated ? 'database-populated' : 'database-empty'}`, response, 200)
      const body = JSON.parse(raw) as {
        account: { id: string; username: string; primaryDomain: string; home: string; ipv4: string }
        plan: { id: string; name: string }
        databases: Array<{ id: string; name: string }>
        databaseUsers: Array<{ id: string; name: string; grants: unknown[] }>
      }
      expect(body.account).toMatchObject({ id: owner.id, username: owner.username, primaryDomain: owner.primaryDomain, home: owner.home, ipv4: owner.ipv4 })
      expect(body.plan).toMatchObject({ id: plan.id, name: plan.name })
      expect(body.databases.map(database => database.name)).toEqual(databases.map(database => database.name))
      expect(body.databaseUsers).toEqual(databaseUsers.map(user => ({ id: user.id, name: user.name, grants: user.grants })))
      for (const value of [otherDatabase.id, otherDatabase.name, otherDatabaseUser.id, otherDatabaseUser.name, trashedDatabase.id, trashedDatabase.name, PUBLIC_DB_AUTH, other.id, other.primaryDomain, featureList.id, PUBLIC_VECTOR]) {
        expect(raw).not.toContain(value)
      }
      await observe('scoped-summary-http:other-account', await fetch(`${origin}/api/account/home?accountId=${other.id}`, { headers: { cookie }, redirect: 'manual' }), 422)
      await observe('scoped-summary-http:anonymous', await fetch(`${origin}/api/account/home`, { redirect: 'manual' }), 401)
      expect(snapshotReads).toBe(0)
    } finally { await server.close() }
  })

  it('preserves one provider snapshot for API catalog reads', async () => {
    const principal = await root({ enrolled: false })
    const cookie = await session(principal.id)
    const snapshot = Object.freeze(unqualifiedTools.slice(0, 1))
    expect(snapshot.some(tool => tool.status === 'verified')).toBe(false)
    const load = vi.fn(async (_source: HostCatalogSource | null) => snapshot)
    const catalogProvider = { acceptanceIdentity: 'synthetic-unaccepted-snapshot', load, reset: () => {}, qualificationMode: () => false }
    const app = createApiApp({ store: state.store, db: db.db, serverSecret: SERVER_SECRET, catalogProvider })
    const response = await app.fetch(request('/api/catalog', cookie), { remoteAddress: '192.0.2.40' })
    expect(response.status).toBe(200)
    const body = await response.json() as { tools: unknown[] }
    expect(body.tools).toEqual(visibleTools(snapshot, { principal: principalRecordToPrincipal(principal) }))
    expect(body.tools).toEqual([])
    expect(load).toHaveBeenCalledTimes(1)
    expect(load.mock.calls.every(call => call[0] === null)).toBe(true)
    expect(snapshot).toHaveLength(1)
  })
})
