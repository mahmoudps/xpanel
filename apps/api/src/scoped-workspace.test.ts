import { randomUUID } from 'node:crypto'
import { request as httpRequest } from 'node:http'
import { existsSync } from 'node:fs'
import { mkdir, mkdtemp, readdir, readFile, writeFile, rm } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { dirname, join, relative, sep } from 'node:path'
import { afterEach, beforeAll, beforeEach, describe, expect, it, vi } from 'vitest'
import * as catalog from '@xpanel/catalog'
import type { Account, FeatureList, Plan, Reseller } from '@xpanel/core'
import type { CatalogTool } from '@xpanel/catalog'
import { createTestDb, createRootPrincipal, createUserPrincipal, createResellerPrincipal, createSession, revokeSession, setTotpSecret, type PrincipalRecord } from '@xpanel/db'
import { createStateStore, type TestStateStoreHandle } from '@xpanel/state'
import { establishMailboxSession, mailboxPrincipalUsername, type MailboxTransport } from './mail/inbox.ts'
import { createApiApp, INGRESS_SECRET_HEADER, listenApiServer } from './server.ts'
import { sessionCookieName, sessionTokenHash, type EntryPoint } from './entry-points.ts'

const HASH = '$argon2id$v=19$m=65536,t=3,p=4$MIIRqgvgQbgj220jfp0MPA$YfwJSVjtjSU0zzV/P3S9nnQ/USre2wvJMjfCIjrTQbg'
const SECRET = 'synthetic-scoped-renderer-' + 'fixture-value-at-least-32-bytes'
const INGRESS = 'synthetic-scoped-renderer-ingress-at-least-32-bytes'
const profiles: EntryPoint[] = ['xpanel', 'xwhm', 'xmail']
const origins = { xpanel: 'https://panel.example.test:2083', xwhm: 'https://whm.example.test:2087', xmail: 'https://mail.example.test:2096' }
const cleanup: (() => Promise<unknown>)[] = []
afterEach(async () => { vi.restoreAllMocks(); for (const close of cleanup.splice(0).reverse()) await close() })

const STATE_PARENT = existsSync('/dev/shm') ? '/dev/shm' : tmpdir()
interface SeedSnapshot {
  dbBytes: Uint8Array
  relDirs: string[]
  files: { relPath: string; bytes: Buffer }[]
  feature: FeatureList
  plan: Plan
  account: Account
  other: Account
  owner: PrincipalRecord
  inboxLogin: string
  mailbox: PrincipalRecord
  root: PrincipalRecord
  reseller: Reseller
  resellerPrincipal: PrincipalRecord
}
let seedSnapshot: SeedSnapshot

beforeAll(async () => {
  const database = await createTestDb()
  const rootDir = await mkdtemp(join(STATE_PARENT, 'xpanel-scoped-seed-'))
  const store = createStateStore(rootDir)
  try {
    const feature = await store.createFeatureList({ name: 'Scoped features', ownerId: null, disabled: [] })
    const plan = await store.createPlan({ name: 'Scoped plan', ownerId: null, featureListId: feature.id,
      resources: { diskMb: 1000, bandwidthMbMonth: 'unlimited', ioReadBps: 1048576, ioWriteBps: 1048576, ioReadIops: 10, ioWriteIops: 10, memoryMb: 128, maxProcesses: 16, cpuPercent: 100 },
      caps: { addonDomains: 1, aliasDomains: 1, subdomains: 1, mailboxes: 1, forwarders: 1, mailingLists: 1, ftpAccounts: 1, databases: 1, phpWorkers: 1 }, dedicatedIp: false, shell: 'none', defaultMailboxQuotaMb: 100,
    })
    const input = { passwordHash: HASH, planId: plan.id, ownerId: null, contactEmail: 'private-scoped-contact@example.test', ipv4: '192.0.2.10', shell: 'none' as const,
      php: { version: '8.3', handler: 'fpm' as const, fpm: { mode: 'ondemand' as const, maxChildren: 1, startServers: 1, minSpareServers: 1, maxSpareServers: 1, maxRequests: 50, processIdleTimeoutSec: 10 }, ini: {} },
    }
    await store.saveServerIp({ address: '192.0.2.10', version: 4, prefixLength: 24, interfaceName: 'test0', role: 'shared', ownerKind: 'root', ownerId: null, ptrHostname: null, isPrimary: true, notes: '' })
    const account = await store.createAccount({ ...input, username: 'owner7', primaryDomain: 'owner7.example.test' })
    const other = await store.createAccount({ ...input, username: 'other7', primaryDomain: 'private-other-scoped.example.test' })
    const owner = await createUserPrincipal(database.db, { username: account.username, accountId: account.id, passwordHash: HASH })
    const inbox = await store.createServiceUser({ accountId: account.id, login: 'inbox@owner7.example.test', services: { email: true, ftp: false, webdisk: false }, mailboxQuotaMb: 100, ftpDir: 'public_html', passwordHash: HASH })
    const mailbox = await createUserPrincipal(database.db, { username: mailboxPrincipalUsername(inbox.login), accountId: account.id, passwordHash: HASH })
    const root = await createRootPrincipal(database.db, { username: 'root', passwordHash: HASH, forcePasswordChange: false })
    await setTotpSecret(database.db, root.id, new Uint8Array(32))
    const reseller = await store.createReseller({ username: 'reseller7', passwordHash: HASH, acl: ['list-accounts'], maxAccounts: 10, totalDiskMb: 10000, totalBandwidthMb: 'unlimited', oversell: { disk: false, bandwidth: false }, nameservers: [], delegatedIps: [] })
    const resellerPrincipal = await createResellerPrincipal(database.db, { id: reseller.id, username: reseller.username, passwordHash: HASH })
    const lock = store.getWriterLock()
    const files: { relPath: string; bytes: Buffer }[] = []
    const walk = async (dir: string): Promise<void> => {
      for (const entry of await readdir(dir, { withFileTypes: true })) {
        const full = join(dir, entry.name)
        if (full === lock.mutexFilePath || full.startsWith(lock.mutexFilePath + '-') || full === lock.lockDirPath || full.startsWith(lock.lockDirPath + sep)) continue
        if (entry.isDirectory()) await walk(full)
        else files.push({ relPath: relative(rootDir, full), bytes: await readFile(full) })
      }
    }
    await walk(rootDir)
    const relDirs = [...new Set(files.map(file => dirname(file.relPath)).filter(dir => dir !== '.'))]
    seedSnapshot = { dbBytes: database.sqlite.serialize(), relDirs, files, feature, plan, account, other, owner, inboxLogin: inbox.login, mailbox, root, reseller, resellerPrincipal }
  } finally {
    await database.close()
    await rm(rootDir, { recursive: true, force: true })
  }
})

const fixture = async () => {
  const database = await createTestDb()
  database.sqlite.deserialize(seedSnapshot.dbBytes)
  database.sqlite.exec('PRAGMA foreign_keys = ON; PRAGMA busy_timeout = 5000;')
  const rootDir = await mkdtemp(join(STATE_PARENT, 'xpanel-scoped-'))
  for (const relDir of seedSnapshot.relDirs) await mkdir(join(rootDir, relDir), { recursive: true, mode: 0o750 })
  await Promise.all(seedSnapshot.files.map(file => writeFile(join(rootDir, file.relPath), file.bytes, { mode: 0o640 })))
  const state: TestStateStoreHandle = { store: createStateStore(rootDir), rootDir, close: () => rm(rootDir, { recursive: true, force: true }) }
  cleanup.push(() => database.close(), () => state.close())
  const { feature, plan, account, other, owner, inboxLogin, mailbox, root, reseller, resellerPrincipal } = seedSnapshot
  const sessions = new Map<EntryPoint, { cookie: string; id: string }>()
  const servers = new Map<EntryPoint, Awaited<ReturnType<typeof listenApiServer>>>()
  const session = async (profile: EntryPoint, principalId: string) => {
    const token = randomUUID()
    const record = await createSession(database.db, { principalId, tokenHash: sessionTokenHash(token, profile), mfaVerified: true, expiresAt: new Date(Date.now() + 60_000).toISOString() })
    return { cookie: sessionCookieName(profile, true) + '=' + token, id: record.id }
  }
  const mailboxPassword = randomUUID()
  const mailboxTransport: MailboxTransport = {
    async verify(login, password) {
      expect(login).toBe(inboxLogin)
      expect(password).toBe(mailboxPassword)
    },
    async list() { return [] },
    async read() { throw new Error('Unexpected message read in workspace fixture') },
    async remove() { throw new Error('Unexpected message mutation in workspace fixture') },
    async send() { throw new Error('Unexpected message send in workspace fixture') },
  }
  for (const profile of profiles) {
    if (profile === 'xmail') {
      const issued = await establishMailboxSession({ db: database.db, store: state.store, serverSecret: SECRET, transport: mailboxTransport,
        entryPoint: profile, mailbox: inboxLogin, password: mailboxPassword, ip: '192.0.2.20', userAgent: '' })
      expect(issued.principal.id).toBe(mailbox.id)
      sessions.set(profile, { cookie: sessionCookieName(profile, true) + '=' + issued.rawToken, id: issued.session.id })
    } else sessions.set(profile, await session(profile, profile === 'xwhm' ? root.id : owner.id))
    const app = createApiApp({ db: database.db, store: state.store, ...(profile === 'xmail' ? { mailboxTransport } : {}), serverSecret: SECRET, entryPoint: profile, publicOrigin: origins[profile], allowedOrigins: [origins[profile]], ingressSecret: INGRESS, requireSecureCookies: true, requireOriginHeader: true })
    const server = await listenApiServer(app, { host: '127.0.0.1', port: 0 })
    servers.set(profile, server)
    cleanup.push(() => { server.server.closeAllConnections(); return server.close() })
  }
  const request = (profile: EntryPoint, path: string, cookie = sessions.get(profile)!.cookie, method = 'GET', body?: unknown): Promise<Response> => new Promise((resolve, reject) => {
    const outgoing = httpRequest({ hostname: '127.0.0.1', port: servers.get(profile)!.port, path, method,
      headers: { host: new URL(origins[profile]).host, origin: origins[profile], ...(body !== undefined ? { 'content-type': 'application/json' } : {}), [INGRESS_SECRET_HEADER]: INGRESS, 'x-forwarded-proto': 'https', 'x-forwarded-for': '192.0.2.20', ...(cookie ? { cookie } : {}) },
    }, incoming => {
      const chunks: Buffer[] = []
      incoming.on('data', chunk => chunks.push(Buffer.from(chunk)))
      incoming.once('error', reject)
      incoming.once('end', () => resolve(new Response(Buffer.concat(chunks), { status: incoming.statusCode, headers: incoming.headers as Record<string, string> })))
    })
    outgoing.once('error', reject)
    outgoing.end(body !== undefined ? JSON.stringify(body) : undefined)
  })
  return { database, state, feature, plan, account, other, owner, root, reseller, resellerPrincipal, sessions, session, request }
}

describe('authenticated bounded workspace HTTP reads', () => {
  let f: Awaited<ReturnType<typeof fixture>>
  beforeEach(async () => { f = await fixture() })

  it('serves actual owner summary and root identity without a full state snapshot', async () => {
    const snapshot = vi.spyOn(f.state.store, 'readSnapshot').mockRejectedValue(new Error('Unexpected global read'))
    const homeRes = await f.request('xpanel', '/api/account/home')
    expect(homeRes.status).toBe(200)
    const homeText = await homeRes.text()
    for (const value of [f.account.username, f.account.primaryDomain, f.plan.name, f.account.home, f.account.ipv4]) expect(homeText).toContain(value)
    for (const value of [f.other.id, f.owner.id, f.other.primaryDomain, HASH]) expect(homeText).not.toContain(value)
    const meWhm = await f.request('xwhm', '/api/auth/me')
    expect(meWhm.status).toBe(200)
    expect(await meWhm.text()).not.toContain(f.account.primaryDomain)
    expect(snapshot).not.toHaveBeenCalled()
    snapshot.mockRestore()
    expect((await f.request('xmail', '/api/webmail/context')).status).toBe(200)
  })

  it('does not scan unrelated account files for normal identity and workspace requests', async () => {
    const path = join(f.state.store.rootDir, 'accounts', 'unrelated7')
    await mkdir(path)
    await writeFile(join(path, 'account.json'), '{corrupt unrelated synthetic state')
    expect((await f.request('xpanel', '/api/auth/me')).status).toBe(200)
    expect((await f.request('xpanel', '/api/account/home')).status).toBe(200)
    expect((await f.request('xwhm', '/api/auth/me')).status).toBe(200)
  })

  it.each(['alias7', 'other7'])('retains accountId authority during real password login with trusted hint %s', async username => {
    await createUserPrincipal(f.database.db, { username, accountId: f.account.id, passwordHash: HASH })
    const login = await f.request('xpanel', '/api/auth/login', '', 'POST', { username, password: 'correct horse battery staple' })
    expect(login.status).toBe(200)
    const cookie = login.headers.get('set-cookie')!.split(';')[0]!
    expect((await f.request('xpanel', '/api/auth/me', cookie)).status).toBe(200)
    const response = await f.request('xpanel', '/api/account/home', cookie)
    expect(response.status).toBe(200)
    const body = await response.text()
    expect(body).toContain(f.account.primaryDomain)
    expect(body).not.toContain(f.other.primaryDomain)
  })

  it('never selects another account from query parameters or a misleading username hint', async () => {
    expect((await f.request('xpanel', '/api/account/home?accountId=' + f.other.id + '&username=' + f.other.username)).status).toBe(422)
    expect((await f.request('xpanel', '/api/account/home?accountId=' + randomUUID())).status).toBe(422)
    const meRes = await f.request('xpanel', '/api/auth/me?username=../../outside')
    expect(meRes.status).toBe(200)
    expect(await meRes.json()).toMatchObject({ principal: { username: 'owner7', accountId: f.account.id } })
    const misleading = await createUserPrincipal(f.database.db, { username: 'different7', accountId: f.other.id, passwordHash: HASH })
    const session = await f.session('xpanel', misleading.id)
    const response = await f.request('xpanel', '/api/account/home', session.cookie)
    const body = await response.text()
    expect(response.status).toBe(200)
    expect(body).toContain(f.other.primaryDomain)
    expect(body).not.toContain(f.account.primaryDomain)
  })

  it('observes suspension immediately while preserving me and logout recovery policy', async () => {
    expect((await f.request('xpanel', '/api/account/home')).status).toBe(200)
    await f.state.store.suspendAccount(f.account.id, 'Scoped fixture suspension')
    expect((await f.request('xpanel', '/api/account/home')).status).toBe(403)
    expect((await f.request('xmail', '/api/webmail/context')).status).toBe(403)
    expect((await f.request('xpanel', '/api/auth/me')).status).toBe(200)
    await f.state.store.unsuspendAccount(f.account.id)
    expect((await f.request('xpanel', '/api/account/home')).status).toBe(200)
  })

  it('does not cache sessions after revocation', async () => {
    expect((await f.request('xpanel', '/api/account/home')).status).toBe(200)
    await revokeSession(f.database.db, f.sessions.get('xpanel')!.id)
    const snapshot = vi.spyOn(f.state.store, 'readAccountWorkspace')
    expect((await f.request('xpanel', '/api/account/home')).status).toBe(401)
    expect((await f.request('xpanel', '/api/auth/me')).status).toBe(401)
    expect(snapshot).not.toHaveBeenCalled()
  })

  it.each(['missing-plan', 'wrong-plan-id', 'missing-features', 'wrong-feature-id'] as const)('fails closed on %s', async condition => {
    const path = condition.includes('plan') ? join(f.state.store.rootDir, 'plans', f.plan.id + '.json') : join(f.state.store.rootDir, 'feature-lists', f.feature.id + '.json')
    if (condition.startsWith('missing')) await rm(path)
    else { const value = JSON.parse(await readFile(path, 'utf8')) as Record<string, unknown>; await writeFile(path, JSON.stringify({ ...value, id: randomUUID() })) }
    expect((await f.request('xpanel', '/api/account/home')).status).toBe(403)
    expect((await f.request('xmail', '/api/webmail/context')).status).toBe(403)
  })

  it('rechecks reseller ACLs before a workspace read', async () => {
    const session = await f.session('xwhm', f.resellerPrincipal.id)
    expect((await f.request('xwhm', '/api/accounts', session.cookie)).status).toBe(200)
    await f.state.store.updateReseller(f.reseller.id, { acl: [] })
    expect((await f.request('xwhm', '/api/accounts', session.cookie)).status).toBe(403)
  })

  it('rechecks changed feature visibility on account workspace routes', async () => {
    const page = catalog.navigation.find(surface => surface.surface === 'xpanel')!.sections.flatMap(section => section.pages).find(page => page.route === '/files/manager')!
    const featureKey = catalog.tools.find(tool => tool.id === page.tools[0])!.featureKey!
    expect(featureKey).toBeTruthy()
    expect((await f.request('xpanel', '/api/account/web-disk')).status).toBe(200)
    await f.state.store.updateFeatureList(f.feature.id, { disabled: ['web-disk', featureKey] })
    expect((await f.request('xpanel', '/api/account/web-disk')).status).toBe(403)
  })

  it('rechecks account status during workspace read after initial admission', async () => {
    const originalWorkspace = f.state.store.readAccountWorkspace.bind(f.state.store)
    vi.spyOn(f.state.store, 'readAccountWorkspace').mockImplementationOnce(async (...args) => {
      await f.state.store.suspendAccount(f.account.id, 'Intervening state mutation')
      return originalWorkspace(...args)
    })
    expect((await f.request('xpanel', '/api/account/home')).status).toBe(403)
  })
})
