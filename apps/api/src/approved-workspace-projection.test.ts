import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import type { ResellerAcl, ServerSettings } from '@xpanel/core'
import { shownFeatureKeys } from '@xpanel/catalog'
import {
  appendAudit, createResellerPrincipal, createRootPrincipal, createSession, createTestDb, createUserPrincipal,
} from '@xpanel/db'
import type { TestDbHandle } from '@xpanel/db'
import { createTestStateStore } from '@xpanel/state'
import type { TestStateStoreHandle } from '@xpanel/state'
import { SESSION_COOKIE_NAME, sha256Hex } from './auth.ts'
import { createApiApp } from './server.ts'

// Qualification is supplied only to reach the production API boundary. No host executor is created.
// `qualified: false` is a real host before qualification: catalog tools remain unqualified.
const catalogMode = vi.hoisted(() => ({ qualified: true }))
vi.mock('./host-catalog.ts', async () => {
  const { buildDeliveryCatalog, tools } = await import('@xpanel/catalog')
  return {
    qualificationModeOn: () => false,
    loadQualifiedCatalog: async () => catalogMode.qualified ? tools.map(tool => ({
      ...tool, status: 'verified' as const, delivery: { ...tool.delivery, status: 'verified' as const },
    })) : buildDeliveryCatalog([], null),
  }
})

const PUBLIC_VECTOR = '$argon2id$v=19$m=65536,t=3,p=4$MIIRqgvgQbgj220jfp0MPA$YfwJSVjtjSU0zzV/P3S9nnQ/USre2wvJMjfCIjrTQbg'
const SERVER_SECRET = 'approved-projection-fixture-secret-only'
const settings: ServerSettings = {
  hostname: 'private-projection.example.test', nameservers: ['ns1.example.test'], adminEmail: 'private-ops@example.test',
  engine: 'apache', apacheMpm: 'itk', panelPort: 2087, sshPort: 22, backendPort: 8080, backendTlsPort: 8443,
  nginx: { workerProcesses: 'auto', workerConnections: 1024, workerRlimitNofile: 65535, multiAccept: false, keepaliveTimeoutSec: 65 },
  apache: { startServers: 2, minSpareServers: 2, maxSpareServers: 6, maxRequestWorkers: 100, maxConnectionsPerChild: 1000, serverLimit: 100 },
}

describe('approved workspace hydration projection', () => {
  let db: TestDbHandle
  let state: TestStateStoreHandle

  beforeEach(async () => {
    db = await createTestDb()
    state = await createTestStateStore()
    catalogMode.qualified = true
  })
  afterEach(async () => { await state.close(); await db.close(); vi.restoreAllMocks() })

  const cookie = async (principalId: string) => {
    const token = `projection-session-${principalId}`
    await createSession(db.db, { principalId, tokenHash: sha256Hex(token), expiresAt: new Date(Date.now() + 60_000).toISOString(), mfaVerified: true })
    return `${SESSION_COOKIE_NAME}=${token}`
  }
  const app = () => createApiApp({ store: state.store, db: db.db, serverSecret: SERVER_SECRET })
  const request = (api: ReturnType<typeof app>, path: string, session: string) =>
    api.fetch(new Request(`http://localhost${path}`, { headers: { cookie: session } }))
  const rootSession = async () => {
    const principal = await createRootPrincipal(db.db, { username: 'root', passwordHash: PUBLIC_VECTOR, forcePasswordChange: false })
    return cookie(principal.id)
  }
  const seedWorkspace = async (acl: ResellerAcl[] = ['list-accounts', 'manage-feature-lists']) => {
    await state.store.saveServerSettings(settings)
    const resellerInput = { passwordHash: PUBLIC_VECTOR, maxAccounts: 10, totalDiskMb: 100000, totalBandwidthMb: 100000, oversell: { disk: false, bandwidth: false }, nameservers: [], delegatedIps: [] }
    const owner = await state.store.createReseller({ ...resellerInput, username: 'projectionowner', acl })
    const foreign = await state.store.createReseller({ ...resellerInput, username: 'projectionother', acl: ['list-accounts'] })
    const defaultFeatures = await state.store.createFeatureList({ name: 'Default projection features', ownerId: null, disabled: ['terminal'] })
    const ownedFeatures = await state.store.createFeatureList({ name: 'Owned projection features', ownerId: owner.id, disabled: ['ssh-access'] })
    const foreignFeatures = await state.store.createFeatureList({ name: 'Foreign projection features', ownerId: foreign.id, disabled: [] })
    const planInput = {
      resources: { diskMb: 1000, bandwidthMbMonth: 1000, ioReadBps: 1048576, ioWriteBps: 1048576, ioReadIops: 10, ioWriteIops: 10, memoryMb: 128, maxProcesses: 16, cpuPercent: 100 },
      caps: { addonDomains: 1, aliasDomains: 1, subdomains: 1, mailboxes: 1, forwarders: 1, mailingLists: 1, ftpAccounts: 1, databases: 1, phpWorkers: 1 },
      dedicatedIp: false, shell: 'none' as const, defaultMailboxQuotaMb: 100,
    }
    const globalPlan = await state.store.createPlan({ ...planInput, name: 'Global projection plan', ownerId: null, featureListId: defaultFeatures.id })
    const ownPlan = await state.store.createPlan({ ...planInput, name: 'Own projection plan', ownerId: owner.id, featureListId: ownedFeatures.id })
    const foreignPlan = await state.store.createPlan({ ...planInput, name: 'Foreign projection plan', ownerId: foreign.id, featureListId: foreignFeatures.id })
    await state.store.saveServerIp({ address: '192.0.2.198', version: 4, prefixLength: 24, interfaceName: 'test0', role: 'shared', ownerKind: 'root', ownerId: null, ptrHostname: null, isPrimary: true, notes: '' })
    const accountInput = {
      passwordHash: PUBLIC_VECTOR, contactEmail: 'projection@example.test', ipv4: '192.0.2.198', shell: 'none' as const,
      php: { version: '8.3', handler: 'fpm' as const, fpm: { mode: 'ondemand' as const, maxChildren: 1, startServers: 1, minSpareServers: 1, maxSpareServers: 1, maxRequests: 50, processIdleTimeoutSec: 10 }, ini: {} },
    }
    const ownAccount = await state.store.createAccount({ ...accountInput, username: 'projectown', primaryDomain: 'own-projection.example.test', ownerId: owner.id, planId: ownPlan.id })
    const otherAccount = await state.store.createAccount({ ...accountInput, username: 'projectother', primaryDomain: 'foreign-projection.example.test', ownerId: foreign.id, planId: foreignPlan.id })
    const rootAccount = await state.store.createAccount({ ...accountInput, username: 'projectroot', primaryDomain: 'root-projection.example.test', ownerId: null, planId: globalPlan.id })
    const principal = await createResellerPrincipal(db.db, { id: owner.id, username: owner.username, passwordHash: PUBLIC_VECTOR })
    return { owner, principal, ownAccount, otherAccount, rootAccount, defaultFeatures, ownedFeatures, foreignFeatures }
  }
  it('gives an authorized root the actual server settings and all account domains', async () => {
    const fixture = await seedWorkspace(['list-accounts', 'manage-feature-lists', 'manage-dns'])
    const api = app(), session = await rootSession()
    const overviewRes = await request(api, '/api/server/overview', session)
    expect(overviewRes.status).toBe(200)
    const overview = await overviewRes.json() as { serverSettings: ServerSettings }
    expect(overview.serverSettings).toEqual(settings)
    const accounts = (await (await request(api, '/api/accounts', session)).json() as { accounts: Array<{ id: string }> }).accounts
    const domains = (await (await request(api, '/api/domains', session)).json() as { domains: Array<{ accountId: string; name: string }> }).domains
    const featureLists = (await (await request(api, '/api/feature-lists', session)).json() as { featureLists: Array<{ id: string }> }).featureLists
    expect(new Set(accounts.map(account => account.id))).toEqual(new Set([fixture.ownAccount.id, fixture.otherAccount.id, fixture.rootAccount.id]))
    expect(new Set(domains.map(domain => domain.accountId))).toEqual(new Set(accounts.map(account => account.id)))
    expect(domains.map(domain => domain.name).sort()).toEqual(['foreign-projection.example.test', 'own-projection.example.test', 'root-projection.example.test'])
    expect(new Set(featureLists.map(list => list.id))).toEqual(new Set([fixture.defaultFeatures.id, fixture.ownedFeatures.id, fixture.foreignFeatures.id]))
  })

  it('limits reseller domains to listed accounts and exposes complete default/owned feature-list records', async () => {
    const fixture = await seedWorkspace(['list-accounts', 'manage-feature-lists', 'manage-dns'])
    const api = app(), session = await cookie(fixture.principal.id)
    const accountsRes = await request(api, '/api/accounts', session)
    const domainsRes = await request(api, '/api/domains', session)
    const featureListsRes = await request(api, '/api/feature-lists', session)
    expect(accountsRes.status).toBe(200)
    expect(domainsRes.status).toBe(200)
    expect(featureListsRes.status).toBe(200)
    const accounts = (await accountsRes.json() as { accounts: Array<{ id: string }> }).accounts
    const domains = (await domainsRes.json() as { domains: Array<{ accountId: string; name: string }> }).domains
    const featureLists = (await featureListsRes.json() as { featureLists: Array<{ id: string }> }).featureLists
    expect(accounts.map(account => account.id)).toEqual([fixture.ownAccount.id])
    expect(domains).toHaveLength(1)
    expect(domains[0]).toMatchObject({ accountId: fixture.ownAccount.id, name: fixture.ownAccount.primaryDomain })
    expect(featureLists).toHaveLength(2)
    expect(featureLists).toEqual(expect.arrayContaining([
      fixture.defaultFeatures,
      { ...fixture.ownedFeatures, disabled: shownFeatureKeys(fixture.ownedFeatures.disabled) },
    ]))
    expect((await request(api, '/api/server/settings', session)).status).toBe(403)
    expect((await request(api, '/api/server/overview', session)).status).toBe(403)
    const combined = JSON.stringify({ accounts, domains, featureLists })
    expect(combined).not.toContain(fixture.foreignFeatures.id)
    expect(combined).not.toContain(fixture.otherAccount.primaryDomain)
    expect(combined).not.toContain(settings.adminEmail)
  })

  it('allows feature-list management without list-accounts while withholding domains and server settings', async () => {
    const fixture = await seedWorkspace(['manage-feature-lists'])
    const api = app(), session = await cookie(fixture.principal.id)
    const featureListsRes = await request(api, '/api/feature-lists', session)
    expect(featureListsRes.status).toBe(200)
    const { featureLists } = await featureListsRes.json() as { featureLists: Array<{ id: string }> }
    expect(featureLists).toEqual(expect.arrayContaining([
      fixture.defaultFeatures,
      { ...fixture.ownedFeatures, disabled: shownFeatureKeys(fixture.ownedFeatures.disabled) },
    ]))
    expect(featureLists).toHaveLength(2)
    const readSnapshot = vi.spyOn(state.store, 'readSnapshot')
    expect((await request(api, '/api/accounts', session)).status).toBe(403)
    expect((await request(api, '/api/domains', session)).status).toBe(403)
    expect((await request(api, '/api/server/settings', session)).status).toBe(403)
    expect((await request(api, '/api/server/overview', session)).status).toBe(403)
    expect(readSnapshot).not.toHaveBeenCalled()
  })

  it('gives unverified-catalog reads bounded saved state, so forms keep saved values', async () => {
    const fixture = await seedWorkspace(['list-accounts', 'manage-feature-lists', 'manage-dns'])
    const api = app()
    catalogMode.qualified = false
    const snapshot = vi.spyOn(state.store, 'readSnapshot')
    const root = await rootSession()
    const catalog = await (await request(api, '/api/catalog', root)).json() as { tools: Array<{ status: string; delivery?: { status: string } }> }
    expect(catalog.tools.some(tool => tool.status === 'verified' || tool.delivery?.status === 'verified')).toBe(false)
    const serverSettings = (await (await request(api, '/api/server/settings', root)).json() as { settings: ServerSettings }).settings
    expect(serverSettings).toEqual(settings)
    const rootAccounts = (await (await request(api, '/api/accounts', root)).json() as { accounts: Array<{ id: string }> }).accounts
    expect(new Set(rootAccounts.map(account => account.id))).toEqual(new Set([fixture.ownAccount.id, fixture.otherAccount.id, fixture.rootAccount.id]))

    const resellerSession = await cookie(fixture.principal.id)
    const resellerAccounts = (await (await request(api, '/api/accounts', resellerSession)).json() as { accounts: Array<{ id: string }> }).accounts
    const resellers = (await (await request(api, '/api/resellers', resellerSession)).json() as { resellers: Array<{ id: string }> }).resellers
    const featureLists = (await (await request(api, '/api/feature-lists', resellerSession)).json() as { featureLists: Array<{ id: string }> }).featureLists
    const dnsZonesRes = await request(api, '/api/dns/zones', resellerSession)
    expect(dnsZonesRes.status).toBe(200)
    const dnsZones = (await dnsZonesRes.json() as { zones: Array<{ accountId: string | null }> }).zones
    expect(resellerAccounts.map(account => account.id)).toEqual([fixture.ownAccount.id])
    expect(resellers.map(reseller => reseller.id)).toEqual([fixture.owner.id])
    expect(dnsZones.every(zone => zone.accountId === fixture.ownAccount.id)).toBe(true)
    const serializedReseller = JSON.stringify({ resellerAccounts, resellers, featureLists, dnsZones })
    expect(serializedReseller).not.toContain(fixture.otherAccount.primaryDomain)
    expect(serializedReseller).not.toContain(fixture.foreignFeatures.id)

    const user = await createUserPrincipal(db.db, { username: fixture.ownAccount.username, accountId: fixture.ownAccount.id, passwordHash: PUBLIC_VECTOR })
    const homeRes = await request(api, '/api/account/home', await cookie(user.id))
    expect(homeRes.status).toBe(200)
    const home = await homeRes.json() as { account: { id: string }; domains: Array<{ accountId: string; name: string }> }
    expect(home.account.id).toBe(fixture.ownAccount.id)
    expect(home.domains.map(domain => [domain.accountId, domain.name])).toEqual([[fixture.ownAccount.id, fixture.ownAccount.primaryDomain]])
    expect(snapshot).not.toHaveBeenCalled()
  })

  it('denies a user on WHM before reading a snapshot or projecting server data', async () => {
    await state.store.saveServerSettings(settings)
    const principal = await createUserPrincipal(db.db, { username: 'projectuser', passwordHash: PUBLIC_VECTOR, accountId: '10000000-0000-4000-8000-000000000001' })
    const api = app(), session = await cookie(principal.id)
    const readSnapshot = vi.spyOn(state.store, 'readSnapshot')
    expect((await request(api, '/api/server/overview', session)).status).toBe(403)
    expect((await request(api, '/api/server/settings', session)).status).toBe(403)
    expect(readSnapshot).not.toHaveBeenCalled()
  })

  it('rejects an invalid audit instant before reading the hosting snapshot', async () => {
    await state.store.saveServerSettings(settings)
    const api = app()
    const readSnapshot = vi.spyOn(state.store, 'readSnapshot')
    const response = await request(api, '/api/audit?from=invalid', await rootSession())
    expect(response.status).toBe(400)
    expect(readSnapshot).not.toHaveBeenCalled()
  })

  it('applies valid outcome and UTC instant bounds to /api/audit', async () => {
    vi.useFakeTimers({ toFake: ['Date'] })
    try {
      vi.setSystemTime(new Date('2026-10-25T10:00:00.000Z'))
      await appendAudit(db.db, { actor: 'root', action: 'projection.match', target: 'matched', outcome: 'ok' })
      await appendAudit(db.db, { actor: 'root', action: 'projection.denied', target: 'excluded-outcome', outcome: 'denied' })
      vi.setSystemTime(new Date('2026-10-25T08:00:00.000Z'))
      await appendAudit(db.db, { actor: 'root', action: 'projection.early', target: 'excluded-time', outcome: 'ok' })
    } finally { vi.useRealTimers() }
    const api = app()
    const response = await request(api, '/api/audit?outcome=ok&from=2026-10-25T09:00&to=2026-10-25T11:00', await rootSession())
    expect(response.status).toBe(200)
    const body = await response.json() as { entries: Array<{ action: string; outcome: string }> }
    expect(body.entries.map(row => row.action)).toEqual(['projection.match'])
    expect(body.entries[0]?.outcome).toBe('ok')
  })
})
