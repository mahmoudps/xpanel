import { randomUUID } from 'node:crypto'
import { cp } from 'node:fs/promises'
import { sep } from 'node:path'
import { afterAll, beforeAll, describe, expect, it } from 'vitest'
import { defaultPlan, parseWebsiteAnalyticsSnapshot, type Account, type Domain, type PhpSettings, type WebsiteAnalyticsSnapshot } from '@xpanel/core'
import { createSession, createTestDb, createUserPrincipal, type PrincipalRecord, type Row, type TestDbHandle } from '@xpanel/db'
import { createTestStateStore, type TestStateStoreHandle } from '@xpanel/state'
import { SESSION_COOKIE_NAME, sha256Hex } from './auth.ts'
import { createApiApp } from './server.ts'

const HASH = '$argon2id$v=19$m=65536,t=3,p=4$MIIRqgvgQbgj220jfp0MPA$YfwJSVjtjSU0zzV/P3S9nnQ/USre2wvJMjfCIjrTQbg'
const SECRET = 'website-traffic-selection-fixture-secret'
const AGENT_TOKEN = 'a'.repeat(64)
const PRIMARY_NAME = 'owner-traffic.example.test'
const ADDON_NAME = 'addon.owner-traffic.example.test'
const FOREIGN_NAME = 'other-traffic.example.test'
const php: PhpSettings = { version: '8.3', handler: 'fpm',
  fpm: { mode: 'ondemand', maxChildren: 1, startServers: 1, minSpareServers: 1, maxSpareServers: 1, maxRequests: 50, processIdleTimeoutSec: 10 }, ini: {} }
let database: TestDbHandle, baseline: TestStateStoreHandle
let account: Account, other: Account, primary: Domain, addon: Domain, foreign: Domain, principal: PrincipalRecord
let principalSnapshot: Row[], auditSnapshot: Row[]

beforeAll(async () => {
  database = await createTestDb()
  baseline = await createTestStateStore()
  const feature = await baseline.store.createFeatureList({ name: 'Traffic selection fixture', ownerId: null, disabled: [] })
  const defaults = defaultPlan({ featureListId: feature.id, name: 'Traffic selection fixture' })
  const plan = await baseline.store.createPlan({ name: defaults.name, featureListId: feature.id, ownerId: null,
    resources: defaults.resources, caps: defaults.caps, dedicatedIp: false, shell: 'none', defaultMailboxQuotaMb: defaults.defaultMailboxQuotaMb })
  await baseline.store.saveServerIp({ address: '192.0.2.77', version: 4, prefixLength: 24, interfaceName: 'test0', role: 'shared',
    ownerKind: 'root', ownerId: null, ptrHostname: null, isPrimary: true, notes: '' })
  const makeAccount = (username: string, primaryDomain: string) => baseline.store.createAccount({ username, primaryDomain,
    passwordHash: HASH, planId: plan.id, ownerId: null, contactEmail: username + '@example.test', ipv4: '192.0.2.77', shell: 'none', php })
  account = await makeAccount('trafficowner', PRIMARY_NAME)
  other = await makeAccount('trafficother', FOREIGN_NAME)
  addon = await baseline.store.createDomain({ accountId: account.id, name: ADDON_NAME, kind: 'addon', parentId: null,
    docRoot: account.home + '/addon', siteType: 'php', upstream: null, redirect: null, php, wildcard: false,
    certificateId: null, suspended: false, expiresAt: null, pathQuotaMb: 'unlimited' })
  primary = (await baseline.store.listDomains({ accountId: account.id })).find(domain => domain.kind === 'primary')!
  foreign = (await baseline.store.listDomains({ accountId: other.id })).find(domain => domain.kind === 'primary')!
  if (!primary || !foreign) throw new Error('Traffic fixture is missing a primary domain')
  principal = await createUserPrincipal(database.db, { username: account.username, accountId: account.id, passwordHash: HASH })
  principalSnapshot = await database.db.query('SELECT * FROM principals ORDER BY id')
  auditSnapshot = await database.db.query('SELECT * FROM audit_log ORDER BY id')
})
afterAll(async () => {
  try { await database?.close() }
  finally { await baseline?.close() }
})

interface Fixture { state: TestStateStoreHandle; cookie: string }
/** One prepared state snapshot; actual session creation/touches reset in one SQL transaction per case. */
async function withFixture(run: (fixture: Fixture) => Promise<void>): Promise<void> {
  const state = await createTestStateStore()
  try {
    const mutex = baseline.store.getWriterLock().mutexFilePath
    const lockDirectory = baseline.store.getWriterLock().lockDirPath
    await cp(baseline.rootDir, state.rootDir, { recursive: true, filter: source =>
      source !== mutex && !source.startsWith(mutex + '-') && source !== lockDirectory && !source.startsWith(lockDirectory + sep),
    })
    expect(await database.db.query('SELECT id FROM sessions')).toEqual([])
    const raw = 'traffic-selection-session-' + randomUUID()
    await createSession(database.db, { principalId: principal.id, tokenHash: sha256Hex(raw), mfaVerified: true,
      expiresAt: new Date(Date.now() + 60_000).toISOString() })
    await run({ state, cookie: `${SESSION_COOKIE_NAME}=${raw}` })
  } finally {
    try {
      // HTTP executes outside this transaction: its state guard must precede SQL.
      // Reset the actual session row, never a symbolic empty transaction.
      await database.db.transaction(async db => {
        expect((await db.query('SELECT id FROM sessions')).length).toBe(1)
        await db.query('DELETE FROM sessions')
        expect(await db.query('SELECT id FROM sessions')).toEqual([])
        expect(await db.query('SELECT * FROM principals ORDER BY id')).toEqual(principalSnapshot)
        expect(await db.query('SELECT * FROM audit_log ORDER BY id')).toEqual(auditSnapshot)
        expect(await db.query('PRAGMA foreign_key_check')).toEqual([])
      })
    } finally { await state.close() }
  }
}

const observation = (domain: Domain = addon, overrides: Partial<WebsiteAnalyticsSnapshot> = {}): WebsiteAnalyticsSnapshot => ({
  domain: domain.name, accountId: domain.accountId, at: '2026-10-29T18:00:00.000Z',
  totals: { requests: 12, bytes: 1200, uniqueVisitors: 3, cacheHitRatioPercent: 50, errorRatePercent: 0,
    avgRequestTimeMs: 10, p95RequestTimeMs: 20, avgUpstreamTimeMs: 5, status2xx: 12, status3xx: 0, status4xx: 0, status5xx: 0 },
  series: [{ at: '2026-10-29T18:00:00.000Z', requests: 12, bytes: 1200, status2xx: 12, status3xx: 0, status4xx: 0, status5xx: 0,
    cacheHit: 6, cacheMiss: 6, cacheBypass: 0, avgRequestTimeMs: 10, p95RequestTimeMs: 20, avgUpstreamTimeMs: 5 }],
  topPaths: [{ key: '/owned-addon', requests: 12, bytes: 1200, errors5xx: 0 }], topReferrers: [], topClientIps: [],
  ...overrides,
})

function apiApp(fixture: Fixture, calls: Request[], payload: unknown = observation(), status = 200) {
  return createApiApp({ db: database.db, store: fixture.state.store, serverSecret: SECRET,
    agentToken: AGENT_TOKEN,
    agentApp: { subscribe: () => () => {}, fetch: async request => {
      calls.push(request)
      if (!new URL(request.url).pathname.startsWith('/analytics/websites/')) return new Response(JSON.stringify({ error: 'unavailable' }), { status: 503 })
      return Response.json(payload, { status })
    } },
  })
}
const request = (fixture: Fixture, path: string) => new Request('http://localhost' + path, { headers: { cookie: fixture.cookie } })

describe('owned website traffic selection at the HTTP API boundary', () => {
  it.each(['7d', '30d'] as const)('selects the owned addon with the exact %s agent request', { tags: ['feature'] }, window => withFixture(async fixture => {
    const calls: Request[] = [], snapshot = observation()
    const app = apiApp(fixture, calls, snapshot)
    const response = await app.fetch(request(fixture, `/api/analytics/websites/${addon.id}?window=${window}`))
    expect(response.status).toBe(200)
    expect(calls).toHaveLength(1)
    expect(calls[0]!.url).toBe(`http://agent.local/analytics/websites/${addon.id}?window=${window}`)
    expect(calls[0]!.headers.get('x-xpanel-agent-token')).toBe(AGENT_TOKEN)
    expect(calls[0]!.headers.get('x-xpanel-principal-id')).toBe(principal.id)
    expect(await response.json()).toEqual(snapshot)
  }))

  it('reads web statistics with only the site, entry and month selectors and rejects extra selectors', { tags: ['feature'] }, () => withFixture(async fixture => {
    const calls: Request[] = []
    const app = apiApp(fixture, calls)
    expect((await app.fetch(request(fixture, `/api/account/web-stats?site=${ADDON_NAME}&scheme=https&month=2026-10&domain=${FOREIGN_NAME}&window=7d`))).status).toBe(422)
    expect(calls).toEqual([])
    const statsRes = await app.fetch(request(fixture, `/api/account/web-stats?site=${ADDON_NAME}&scheme=https&month=2026-10`))
    expect(statsRes.status).toBe(503)
    expect(calls.map(call => call.url)).toEqual([`http://agent.local/accounts/${account.username}/web-stats?site=${ADDON_NAME}&scheme=https&month=2026-10`])
    expect(calls[0]!.headers.get('x-xpanel-principal-id')).toBe(principal.id)
  }))

  it('refuses another account\'s real domain before any agent read or foreign-state disclosure', { tags: ['feature'] }, () => withFixture(async fixture => {
    const calls: Request[] = []
    const app = apiApp(fixture, calls)
    const response = await app.fetch(request(fixture, `/api/analytics/websites/${foreign.id}?window=24h`))
    expect(response.status).toBe(404)
    expect(calls).toEqual([])
    const text = await response.text()
    for (const value of [foreign.name, other.id]) expect(text).not.toContain(value)
    const { instance: _instance, ...problemWithoutInstance } = JSON.parse(text) as { instance?: unknown; [key: string]: unknown }
    const serialized = JSON.stringify(problemWithoutInstance)
    for (const value of [foreign.id, foreign.name, other.id]) expect(serialized).not.toContain(value)
  }))

  it('rejects missing or non-UUID domain ids before any agent read', { tags: ['feature'] }, () => withFixture(async fixture => {
    const calls: Request[] = []
    const app = apiApp(fixture, calls)
    expect((await app.fetch(request(fixture, `/api/analytics/websites/${randomUUID()}`))).status).toBe(404)
    expect((await app.fetch(request(fixture, '/api/analytics/websites/not-a-uuid'))).status).toBe(404)
    expect(calls).toEqual([])
  }))

  it('uses the owned primary and 24h default when no window is supplied', { tags: ['feature'] }, () => withFixture(async fixture => {
    const calls: Request[] = [], snapshot = observation(primary)
    const app = apiApp(fixture, calls, snapshot)
    const res = await app.fetch(request(fixture, `/api/analytics/websites/${primary.id}`))
    expect(res.status).toBe(200)
    expect(calls.map(call => call.url)).toEqual([`http://agent.local/analytics/websites/${primary.id}?window=24h`])
    expect(await res.json()).toEqual(snapshot)
  }))

  it('propagates 503 unavailability when the agent read fails', { tags: ['feature'] }, () => withFixture(async fixture => {
    const calls: Request[] = []
    const app = apiApp(fixture, calls, { error: 'synthetic observation unavailable' }, 503)
    const res = await app.fetch(request(fixture, `/api/analytics/websites/${addon.id}?window=7d`))
    expect(res.status).toBe(503)
    expect(calls.map(call => call.url)).toEqual([`http://agent.local/analytics/websites/${addon.id}?window=7d`])
  }))

  it.each(['domain', 'accountId'] as const)('drops a response with a foreign %s via parseWebsiteAnalyticsSnapshot', { tags: ['feature'] }, key => {
    const payload = observation(addon, key === 'domain' ? { domain: foreign.name } : { accountId: other.id })
    expect(parseWebsiteAnalyticsSnapshot(payload, { domain: addon.name, accountId: addon.accountId })).toBeNull()
  })
})
