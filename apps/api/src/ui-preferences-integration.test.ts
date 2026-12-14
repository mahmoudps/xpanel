import { randomUUID } from 'node:crypto'
import { existsSync } from 'node:fs'
import { mkdir, mkdtemp, readdir, readFile, rm, writeFile } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { dirname, join, relative, sep } from 'node:path'
import { afterAll, beforeAll, describe, expect, it, vi } from 'vitest'
import {
  createApiToken, createRootPrincipal, createResellerPrincipal, createSession, createTestDb, createUserPrincipal, saveMailboxSession, setTotpSecret,
} from '@xpanel/db'
import type { Db, PrincipalRecord, Row, TestDbHandle } from '@xpanel/db'
import { atomicWriteJson, createStateStore } from '@xpanel/state'
import type { TestStateStoreHandle } from '@xpanel/state'
import { captureMfaRuntimePolicy, type Account, type Reseller, type ServiceUser } from '@xpanel/core'
import { deriveCsrfToken } from './auth.ts'
import { sessionCookieName, sessionTokenHash, type EntryPoint } from './entry-points.ts'
import { createApiApp } from './server.ts'
import { mailboxPrincipalUsername } from './mail/inbox.ts'
import { createTeamSession } from './team-store.ts'
import { readSavedTeam } from './acct-team-workspace.ts'
import type { TeamMember } from './acct-team-workspace.ts'
import type { UiPreferencesView } from './ui-preferences.ts'
import * as personalPreferenceReads from './personal-preferences.ts'
import * as mailDocuments from './mail/document.ts'

// Every owner read takes a real writer lease with fsynced lock files. These cases test
// authorization and persistence, not durability, so state lives in RAM where the host has it.
const STATE_PARENT = existsSync('/dev/shm') ? '/dev/shm' : tmpdir()
async function createTestStateStore(): Promise<TestStateStoreHandle> {
  const rootDir = await mkdtemp(join(STATE_PARENT, 'xpanel-state-'))
  return { store: createStateStore(rootDir), rootDir, close: () => rm(rootDir, { recursive: true, force: true }) }
}

const HASH = '$argon2id$v=19$m=65536,t=3,p=4$MIIRqgvgQbgj220jfp0MPA$YfwJSVjtjSU0zzV/P3S9nnQ/USre2wvJMjfCIjrTQbg'
const SECRET = 'ui-preference-integration-fixture-secret'
const ROUTE = '/api/auth/ui-preferences'
const MEMBERS = ['11111111-1111-4111-8111-111111111111', '22222222-2222-4222-8222-222222222222'] as const
const ORIGIN = { xpanel: 'https://panel.example.test:2083', xwhm: 'https://whm.example.test:2087', xmail: 'https://mail.example.test:2096' } as const
let database: TestDbHandle, baseline: TestStateStoreHandle, account: Account, mailbox: ServiceUser
let root: PrincipalRecord, owner: PrincipalRecord, mailboxPrincipal: PrincipalRecord
let realmReseller: Reseller, realmResellerPrincipal: PrincipalRecord

// Parent-first insertion order; deletion reverses this list. The principal rows
// retain their identity and are restored in place, preserving audit attribution.
const MUTABLE_TABLES = ['principals', 'team_credentials', 'sessions', 'mailbox_sessions', 'handoff_mailbox_sessions',
  'totp_enrollments', 'api_tokens', 'team_sessions', 'panel_handoffs', 'login_attempts', 'lockouts', 'login_failure_counters'] as const
interface TableSnapshot { name: string; columns: string[]; rows: Row[] }
let mutableSnapshot: TableSnapshot[]
let loginSequence: Row[]
let auditGuards: Row[]
let auditRowExpr = ''
interface CachedStateFile { relPath: string; bytes: Buffer }
let baselineFiles: CachedStateFile[] = []
let baselineRelDirs: string[] = []
async function snapshotStateFiles(rootDir: string, mutexFilePath: string, lockDirPath: string): Promise<CachedStateFile[]> {
  const files: CachedStateFile[] = []
  const walk = async (dir: string): Promise<void> => {
    for (const entry of await readdir(dir, { withFileTypes: true })) {
      const full = join(dir, entry.name)
      if (full === mutexFilePath || full.startsWith(mutexFilePath + '-') || full === lockDirPath || full.startsWith(lockDirPath + sep)) continue
      if (entry.isDirectory()) await walk(full)
      else files.push({ relPath: relative(rootDir, full), bytes: await readFile(full) })
    }
  }
  await walk(rootDir)
  return files
}
async function restoreStateFiles(rootDir: string): Promise<void> {
  for (const relDir of baselineRelDirs) await mkdir(join(rootDir, relDir), { recursive: true, mode: 0o750 })
  await Promise.all(baselineFiles.map(file => writeFile(join(rootDir, file.relPath), file.bytes, { mode: 0o640 })))
}

beforeAll(async () => {
  database = await createTestDb()
  baseline = await createTestStateStore()
  root = await createRootPrincipal(database.db, { username: 'root', passwordHash: HASH, forcePasswordChange: false })
  await setTotpSecret(database.db, root.id, new Uint8Array(32))
  const feature = await baseline.store.createFeatureList({ name: 'Preference fixture', ownerId: null, disabled: [] })
  const plan = await baseline.store.createPlan({ name: 'Preference fixture', ownerId: null, featureListId: feature.id,
    resources: { diskMb: 1024, bandwidthMbMonth: 1024, ioReadBps: 1048576, ioWriteBps: 1048576, ioReadIops: 10, ioWriteIops: 10, memoryMb: 128, maxProcesses: 16, cpuPercent: 100 },
    caps: { addonDomains: 1, aliasDomains: 1, subdomains: 1, mailboxes: 2, forwarders: 1, mailingLists: 1, ftpAccounts: 1, databases: 1, phpWorkers: 1 },
    dedicatedIp: false, shell: 'none', defaultMailboxQuotaMb: 100 })
  await baseline.store.saveServerIp({ address: '192.0.2.10', version: 4, prefixLength: 24, interfaceName: 'test0', role: 'shared', ownerKind: 'root', ownerId: null, ptrHostname: null, isPrimary: true, notes: '' })
  account = await baseline.store.createAccount({ username: 'alice', passwordHash: HASH, primaryDomain: 'alice.example.test', planId: plan.id, ownerId: null,
    contactEmail: 'alice@example.test', ipv4: '192.0.2.10', shell: 'none',
    php: { version: '8.3', handler: 'fpm', fpm: { mode: 'ondemand', maxChildren: 1, startServers: 1, minSpareServers: 1, maxSpareServers: 1, maxRequests: 50, processIdleTimeoutSec: 10 }, ini: {} } })
  owner = await createUserPrincipal(database.db, { username: account.username, accountId: account.id, passwordHash: HASH })
  mailbox = await baseline.store.createServiceUser({ accountId: account.id, login: 'mail@alice.example.test', passwordHash: HASH,
    services: { email: true, ftp: false, webdisk: false }, mailboxQuotaMb: 100, ftpDir: 'public_html' })
  mailboxPrincipal = await createUserPrincipal(database.db, { username: mailboxPrincipalUsername(mailbox.login), accountId: account.id, passwordHash: HASH })
  realmReseller = await baseline.store.createReseller({ username: 'realmreader', passwordHash: HASH, acl: ['list-accounts', 'manage-feature-lists'],
    maxAccounts: 4, totalDiskMb: 8000, totalBandwidthMb: 20000, oversell: { disk: false, bandwidth: false }, nameservers: ['ns1.example.test'], delegatedIps: [] })
  realmResellerPrincipal = await createResellerPrincipal(database.db, { id: realmReseller.id, username: realmReseller.username, passwordHash: HASH, forcePasswordChange: false })
  const now = new Date().toISOString()
  const members: TeamMember[] = MEMBERS.map((id, index) => ({ id, username: `member${index + 1}`, roles: ['web'], contactEmail: `member${index + 1}@example.test`, notes: '',
    expiresAt: null, expiryReason: null, status: 'active', suspendReason: null, createdAt: now, createdBy: account.username, updatedAt: now, updatedBy: account.username }))
  expect(readSavedTeam(members)).toEqual(members)
  await atomicWriteJson(join(baseline.rootDir, 'extended', 'accounts', 'team', account.id + '.json'), members)
  for (const memberId of MEMBERS) await database.db.query(
    'INSERT INTO team_credentials (member_id,account_id,password_hash,password_set_at,created_at,updated_at) VALUES ($1,$2,$3,$4,$4,$4)',
    [memberId, account.id, HASH, now])
  mutableSnapshot = await Promise.all(MUTABLE_TABLES.map(async name => ({ name,
    columns: (await database.db.query<{ name: string }>(`PRAGMA table_info("${name}")`)).map(column => column.name),
    rows: await database.db.query(`SELECT * FROM "${name}" ORDER BY rowid`),
  })))
  loginSequence = await database.db.query("SELECT name,seq FROM sqlite_sequence WHERE name='login_attempts'")
  auditGuards = await database.db.query("SELECT name,sql FROM sqlite_master WHERE type='trigger' AND tbl_name='audit_log' ORDER BY name")
  const auditCols = (await database.db.query<{ name: string }>('PRAGMA table_info("audit_log")')).map(column => column.name)
  auditRowExpr = auditCols.map(name => 'quote("' + name.replaceAll('"', '""') + '")').join("||','||")
  const lock = baseline.store.getWriterLock()
  baselineFiles = await snapshotStateFiles(baseline.rootDir, lock.mutexFilePath, lock.lockDirPath)
  baselineRelDirs = [...new Set(baselineFiles.map(file => dirname(file.relPath)).filter(dir => dir !== '.'))]
})
afterAll(async () => {
  try { await database?.close() }
  finally { await baseline?.close() }
})

interface Fixture { db: Db; state: TestStateStoreHandle; close: () => Promise<void> }
async function openFixture(): Promise<Fixture> {
  const [auditBefore] = await database.db.query<{ max_id: number; dump: string }>(`SELECT coalesce(max(id),0) AS max_id, coalesce(group_concat(r, char(10)), '') AS dump FROM (SELECT id, ${auditRowExpr} AS r FROM audit_log ORDER BY id)`)
  const auditCursor = Number(auditBefore?.max_id ?? 0)
  const auditPrefixDump = auditBefore?.dump ?? ''
  const state = await createTestStateStore()
  const close = async () => {
    try {
      await database.db.transaction(async db => {
        const principals = mutableSnapshot[0]!
        expect(await db.query('SELECT id FROM principals ORDER BY id')).toEqual(principals.rows.map(row => ({ id: row.id })).sort((a, b) => String(a.id).localeCompare(String(b.id))))
        for (const table of [...mutableSnapshot.slice(1)].reverse()) await db.query(`DELETE FROM "${table.name}"`)
        for (const row of principals.rows) {
          const columns = principals.columns.filter(name => name !== 'id')
          const assignments = columns.map((name, index) => '"' + name.replaceAll('"', '""') + '"=$' + (index + 1)).join(',')
          await db.query(`UPDATE principals SET ${assignments} WHERE id=$${columns.length + 1}`, [...columns.map(name => row[name]), row.id])
        }
        for (const table of mutableSnapshot.slice(1)) {
          const columns = table.columns.map(name => '"' + name.replaceAll('"', '""') + '"').join(',')
          const placeholders = table.columns.map((_, index) => '$' + (index + 1)).join(',')
          for (const row of table.rows) await db.query(`INSERT INTO "${table.name}" (${columns}) VALUES (${placeholders})`, table.columns.map(name => row[name]))
        }
        await db.query("DELETE FROM sqlite_sequence WHERE name='login_attempts'")
        for (const row of loginSequence) await db.query('INSERT INTO sqlite_sequence(name,seq) VALUES ($1,$2)', [row.name, row.seq])
        for (const table of mutableSnapshot) expect(await db.query(`SELECT * FROM "${table.name}" ORDER BY rowid`), table.name).toEqual(table.rows)
        expect(await db.query('PRAGMA foreign_key_check')).toEqual([])
        const [auditAfter] = await db.query<{ dump: string }>(`SELECT coalesce(group_concat(r, char(10)), '') AS dump FROM (SELECT ${auditRowExpr} AS r FROM audit_log WHERE id<=$1 ORDER BY id)`, [auditCursor])
        expect(auditAfter?.dump ?? '').toBe(auditPrefixDump)
        expect(await db.query("SELECT name,sql FROM sqlite_master WHERE type='trigger' AND tbl_name='audit_log' ORDER BY name")).toEqual(auditGuards)
      })
    } finally { await state.close() }
  }
  try {
    await restoreStateFiles(state.rootDir)
  } catch (error) { await close(); throw error }
  return { db: database.db, state, close }
}
async function withFixture(run: (fixture: { db: Db; state: TestStateStoreHandle }) => Promise<void>): Promise<void> {
  const fixture = await openFixture()
  try { await run(fixture) } finally { await fixture.close() }
}

async function session(db: Db, principal: PrincipalRecord, surface?: EntryPoint, options: { mfaVerified?: boolean; mailbox?: ServiceUser; impersonated?: boolean } = {}) {
  const raw = `preference-${randomUUID()}`
  const saved = await createSession(db, { principalId: principal.id, tokenHash: sessionTokenHash(raw, surface), expiresAt: new Date(Date.now() + 600_000).toISOString(),
    mfaVerified: options.mfaVerified ?? true, ...(options.impersonated ? { impersonator: { principalId: root.id, login: root.username } } : {}) })
  if (options.mailbox) await saveMailboxSession(db, { sessionId: saved.id, mailbox: options.mailbox.login, accountId: account.id,
    serviceUserId: options.mailbox.id, sealedPassword: new Uint8Array(32) })
  return { cookie: `${surface ? sessionCookieName(surface, true) : 'xpanel_session'}=${raw}`, csrf: deriveCsrfToken(raw, SECRET, surface), raw }
}

const app = (db: Db, state: TestStateStoreHandle, surface?: EntryPoint, options: Pick<Parameters<typeof createApiApp>[0], 'mfaRuntimePolicy' | 'mailboxTransport'> = {}) =>
  createApiApp({
    db,
    store: state.store,
    serverSecret: SECRET,
    secureCookies: true,
    ...options,
    requireOriginHeader: true,
    ...(surface ? { entryPoint: surface, publicOrigin: ORIGIN[surface], allowedOrigins: [ORIGIN[surface]] } : {}),
  })
const request = (application: ReturnType<typeof app>, surface: EntryPoint, auth: { cookie: string; csrf: string } | null, options: {
  method?: string; body?: unknown; csrf?: string; origin?: string; path?: string; headers?: Record<string, string>
} = {}) => application.fetch(new Request(ORIGIN[surface] + (options.path ?? ROUTE), {
  method: options.method ?? 'GET', headers: { origin: options.origin ?? ORIGIN[surface], ...(auth ? { cookie: auth.cookie, 'x-csrf-token': options.csrf ?? auth.csrf } : {}),
    ...(options.body === undefined ? {} : { 'content-type': 'application/json' }), ...options.headers },
  ...(options.body === undefined ? {} : { body: JSON.stringify(options.body) }),
}))
const read = async (application: ReturnType<typeof app>, surface: EntryPoint, auth: { cookie: string; csrf: string }): Promise<UiPreferencesView> => {
  const response = await request(application, surface, auth)
  expect(response.status).toBe(200)
  return await response.json() as UiPreferencesView
}
const save = (application: ReturnType<typeof app>, surface: EntryPoint, auth: { cookie: string; csrf: string }, view: UiPreferencesView) =>
  request(application, surface, auth, { method: 'PUT', body: { uiTheme: 'v2', expectedRevision: view.revision } })

const mockMailboxTransport = {
  verify: async () => undefined,
  list: async () => [],
  read: async () => { throw new Error('unused') },
  remove: async () => undefined,
  counts: async () => [],
  quota: async () => ({ usedMb: 0, usedBytes: 0 }),
  send: async () => ({ messageId: '<1@alice.example.test>', savedToSent: true }),
}

describe('personal UI preference request integration', () => {
  it('uses only registered choices and the normal authenticated CSRF and Origin boundary', () => withFixture(async ({ db, state }) => {
    const application = app(db, state, 'xwhm'), auth = await session(db, root, 'xwhm')
    expect((await request(application, 'xwhm', null)).status).toBe(401)
    const view = await read(application, 'xwhm', auth)
    expect(view).toMatchObject({ state: 'default', uiTheme: 'v2', choices: ['v2'] })
    expect(view.choices).not.toContain('unregistered-test-theme')
    const body = { uiTheme: 'v2', expectedRevision: view.revision }
    expect((await request(application, 'xwhm', auth, { method: 'PUT', body, csrf: 'wrong' })).status).toBe(403)
    expect((await request(application, 'xwhm', auth, { method: 'PUT', body, origin: 'https://foreign.example.test' })).status).toBe(403)
    expect((await request(application, 'xwhm', auth, { method: 'PUT', body: { ...body, uiTheme: 'unregistered-test-theme' } })).status).toBe(422)
    expect((await request(application, 'xwhm', auth, { path: ROUTE + '?surface=xpanel' })).status).toBe(422)
    expect((await save(application, 'xwhm', auth, view)).status).toBe(200)
    const savedView = await read(application, 'xwhm', auth)
    expect(savedView).toMatchObject({ state: 'saved', uiTheme: 'v2', choices: ['v2'] })
  }))

  it('preserves optional MFA, forced-password and bearer restrictions', () => withFixture(async ({ db, state }) => {
    const application = app(db, state, 'xwhm'), pending = await session(db, root, 'xwhm', { mfaVerified: false })
    expect((await request(application, 'xwhm', pending)).status).toBe(403)
    const raw = `preference-api-${randomUUID()}`
    await createApiToken(db, { principalId: root.id, name: 'Preference fixture', tokenHash: sessionTokenHash(raw), scopes: ['*'], expiresAt: new Date(Date.now() + 60_000).toISOString() })
    // Interactive listeners reject bearer credentials before route authorization.
    expect((await request(application, 'xwhm', null, { headers: { authorization: `Bearer ${raw}` } })).status).toBe(401)
    // The legacy listener authenticates this token, but preferences still require a session.
    expect((await request(app(db, state), 'xwhm', null, { headers: { authorization: `Bearer ${raw}` } })).status).toBe(403)
    const auth = await session(db, root, 'xwhm')
    await db.query('UPDATE principals SET force_password_change=1 WHERE id=$1', [root.id])
    expect((await request(application, 'xwhm', auth)).status).toBe(403)
  }))

  it('keeps a member preference separate from its owner and other members', () => withFixture(async ({ db, state }) => {
    const application = app(db, state, 'xpanel'), ownerAuth = await session(db, owner, 'xpanel')
    const memberAuth = async (memberId: string, index: number) => {
      const raw = `preference-team-${index}-${randomUUID()}`, now = new Date()
      const saved = await createTeamSession(db, { memberId, accountId: account.id, ownerPrincipalId: owner.id, login: `member${index}@${account.primaryDomain}`,
        tokenHash: sessionTokenHash(raw, 'xpanel'), expectedPasswordHash: HASH, ip: null, userAgent: null, now, expiresAt: new Date(now.getTime() + 60_000) })
      expect(saved).not.toBeNull()
      return { cookie: `${sessionCookieName('xpanel', true)}=${raw}`, csrf: deriveCsrfToken(raw, SECRET, 'xpanel') }
    }
    const first = await memberAuth(MEMBERS[0], 1), second = await memberAuth(MEMBERS[1], 2)
    const view = await read(application, 'xpanel', first)
    expect((await save(application, 'xpanel', first, view)).status).toBe(200)
    expect(await read(application, 'xpanel', first)).toMatchObject({ state: 'saved' })
    expect(await read(application, 'xpanel', second)).toMatchObject({ state: 'default' })
    expect(await read(application, 'xpanel', ownerAuth)).toMatchObject({ state: 'default' })
    expect((await request(application, 'xpanel', first, { path: '/api/account/preferences' })).status).toBe(403)
    // Listener confinement rejects an unregistered suffix before session authorization.
    const unavailable = await request(application, 'xpanel', first, { path: '/api/auth/ui-preferences/other' })
    expect(unavailable.status).toBe(404)
    expect(await unavailable.json()).toMatchObject({ status: 404, code: 'NOT_FOUND', instance: '/api/auth/ui-preferences/other' })
    expect(await read(application, 'xpanel', first)).toMatchObject({ state: 'saved' })
    expect(await read(application, 'xpanel', second)).toMatchObject({ state: 'default' })
    expect(await read(application, 'xpanel', ownerAuth)).toMatchObject({ state: 'default' })
  }))

  it('binds mailbox preferences to the sealed service lifetime without opening its credential', () => withFixture(async ({ db, state }) => {
    const application = app(db, state, 'xmail'), auth = await session(db, mailboxPrincipal, 'xmail', { mailbox })
    const view = await read(application, 'xmail', auth)
    expect((await save(application, 'xmail', auth, view)).status).toBe(200)
    expect(await read(application, 'xmail', auth)).toMatchObject({ state: 'saved' })
    await state.store.deleteServiceUser(mailbox.id)
    const recreated = await state.store.createServiceUser({ accountId: account.id, login: mailbox.login, passwordHash: HASH,
      services: { email: true, ftp: false, webdisk: false }, mailboxQuotaMb: 100, ftpDir: 'public_html' })
    expect((await request(application, 'xmail', auth)).status).toBe(403)
    const next = await session(db, mailboxPrincipal, 'xmail', { mailbox: recreated })
    expect(await read(application, 'xmail', next)).toMatchObject({ state: 'default' })
  }))

  it('uses current mailbox classification on the legacy listener and confines listener cookies', () => withFixture(async ({ db, state }) => {
    const legacy = app(db, state), auth = await session(db, mailboxPrincipal, undefined, { mailbox })
    expect((await read(legacy, 'xmail', auth)).state).toBe('default')
    const panel = app(db, state, 'xpanel'), mailAuth = await session(db, mailboxPrincipal, 'xmail', { mailbox })
    expect((await request(panel, 'xpanel', mailAuth)).status).toBe(401)
    const mail = app(db, state, 'xmail'), ownerAuth = await session(db, owner, 'xpanel')
    expect((await request(mail, 'xmail', ownerAuth)).status).toBe(401)
  }))

  it('permits handed-off reads while refusing permanent writes through normal request guards', () => withFixture(async ({ db, state }) => {
    const application = app(db, state, 'xpanel'), auth = await session(db, owner, 'xpanel', { impersonated: true })
    const view = await read(application, 'xpanel', auth)
    expect((await save(application, 'xpanel', auth, view)).status).toBe(403)
    expect(await read(application, 'xpanel', auth)).toMatchObject({ state: 'default' })
  }))
})

describe('personal UI preference context and identity integration', () => {
  it('keeps saved preferences confined to their principal across /api/auth/me and rejects query authority', () => withFixture(async ({ db, state }) => {
    const whmApp = app(db, state, 'xwhm'), rootAuth = await session(db, root, 'xwhm')
    const current = await read(whmApp, 'xwhm', rootAuth)
    expect((await request(whmApp, 'xwhm', rootAuth, { method: 'PUT', body: { uiTheme: 'v2', expectedRevision: current.revision } })).status).toBe(200)
    expect(await read(whmApp, 'xwhm', rootAuth)).toMatchObject({ state: 'saved', uiTheme: 'v2' })
    const adminPrefs = await request(whmApp, 'xwhm', rootAuth, { path: '/api/admin/preferences' })
    expect(adminPrefs.status).toBe(200)
    const adminInit = await adminPrefs.json() as { revision: string }
    expect((await request(whmApp, 'xwhm', rootAuth, { path: '/api/admin/preferences', method: 'PUT', body: { language: 'ar', theme: 'dark', density: 'compact', expectedRevision: adminInit.revision } })).status).toBe(200)
    const me = await request(whmApp, 'xwhm', rootAuth, { path: '/api/auth/me' })
    expect(me.status).toBe(200)
    expect(await me.json()).toMatchObject({ surface: 'xwhm', adminPreferences: { language: 'ar', theme: 'dark', density: 'compact' } })
    expect((await request(whmApp, 'xwhm', rootAuth, { path: ROUTE + '?uiTheme=acme' })).status).toBe(422)
    expect((await request(whmApp, 'xwhm', null, { path: '/api/auth/me' })).status).toBe(401)
  }))

  it('does not load an owner preference into a member identity or accept query theme authority', () => withFixture(async ({ db, state }) => {
    const application = app(db, state, 'xpanel'), auth = await session(db, owner, 'xpanel')
    const personalInit = await (await request(application, 'xpanel', auth, { path: '/api/auth/personal-preferences' })).json() as { revision: string }
    expect((await request(application, 'xpanel', auth, {
      path: '/api/auth/personal-preferences',
      method: 'PUT',
      body: { locale: 'en', noticePosition: 'top-right', notifications: { disk: true, bandwidth: true, announcements: true }, onboardingDismissed: true, expectedRevision: personalInit.revision },
    })).status).toBe(200)
    const raw = `preference-html-team-${randomUUID()}`, now = new Date()
    await createTeamSession(db, { memberId: MEMBERS[0], accountId: account.id, ownerPrincipalId: owner.id, login: `member1@${account.primaryDomain}`,
      tokenHash: sessionTokenHash(raw, 'xpanel'), expectedPasswordHash: HASH, ip: null, userAgent: null, now, expiresAt: new Date(now.getTime() + 60_000) })
    const memberAuth = { cookie: `${sessionCookieName('xpanel', true)}=${raw}`, csrf: deriveCsrfToken(raw, SECRET, 'xpanel') }
    const memberMe = await request(application, 'xpanel', memberAuth, { path: '/api/auth/me?uiTheme=v2' })
    expect(memberMe.status).toBe(200)
    const memberMeBody = await memberMe.json() as { personalPreferences?: { noticePosition: string; onboardingDismissed: boolean } }
    expect(memberMeBody.personalPreferences).toMatchObject({ noticePosition: 'bottom-right', onboardingDismissed: false })
    expect((await request(application, 'xpanel', null, { path: '/api/account/home' })).status).toBe(401)
  }))
})

describe('normal saved V2 factor-only policy across surfaces', () => {
  it.each(['xpanel', 'xwhm', 'xmail'] as const)('keeps %s development MFA disabled across /api/auth/context, /api/auth/me, and 2FA mutations', { tags: ['feature'] }, surface => withFixture(async ({ db, state }) => {
    const previousEnvironment = process.env.NODE_ENV
    let policy: ReturnType<typeof captureMfaRuntimePolicy>
    try {
      process.env.NODE_ENV = 'development'
      policy = captureMfaRuntimePolicy()
    } finally {
      if (previousEnvironment === undefined) delete process.env.NODE_ENV
      else process.env.NODE_ENV = previousEnvironment
    }
    const application = app(db, state, surface, { mfaRuntimePolicy: policy, ...(surface === 'xmail' ? { mailboxTransport: mockMailboxTransport } : {}) })
    const actor = surface === 'xwhm' ? root : surface === 'xmail' ? mailboxPrincipal : owner
    const auth = await session(db, actor, surface, surface === 'xmail' ? { mailbox } : {})
    const current = await read(application, surface, auth)
    expect((await request(application, surface, auth, { method: 'PUT', body: { uiTheme: 'v2', expectedRevision: current.revision } })).status).toBe(200)
    expect(await read(application, surface, auth)).toMatchObject({ state: 'saved', uiTheme: 'v2' })

    const ctxRes = await request(application, surface, null, { path: '/api/auth/context' })
    expect(ctxRes.status).toBe(200)
    expect(await ctxRes.json()).toMatchObject({ surface, mfaMode: 'disabled' })
    const meRes = await request(application, surface, auth, { path: '/api/auth/me' })
    expect(meRes.status).toBe(200)
    expect(await meRes.json()).toMatchObject({ surface, mfaMode: 'disabled', mfaEnrollmentRequired: false })
    const denied = await request(application, surface, auth, { path: '/api/auth/2fa/setup', method: 'POST', body: { password: 'unused' } })
    expect(denied.status).toBe(403)
    expect((await denied.json() as { detail: string }).detail).toBe(
      surface === 'xmail'
        ? 'mailbox principals are confined to webmail and mailbox filter operations'
        : 'two-factor changes are disabled in development',
    )
  }))
})

describe('normal owner session identity, security summary, and resources API', () => {
  it('keeps the authenticated role on /api/auth/me and /api/account/home without accepting accountId', { tags: ['feature'] }, () => withFixture(async ({ db, state }) => {
    const application = app(db, state, 'xpanel')
    const auth = await session(db, owner, 'xpanel', { mfaVerified: false })
    const current = await read(application, 'xpanel', auth)
    expect((await request(application, 'xpanel', auth, { method: 'PUT', body: { uiTheme: 'v2', expectedRevision: current.revision } })).status).toBe(200)

    const meRes = await request(application, 'xpanel', auth, { path: '/api/auth/me' })
    expect(meRes.status).toBe(200)
    expect(await meRes.json()).toMatchObject({
      surface: 'xpanel',
      principal: { kind: 'user', id: owner.id, username: owner.username, accountId: account.id },
    })

    const homeRes = await request(application, 'xpanel', auth, { path: '/api/account/home' })
    expect(homeRes.status).toBe(200)
    const home = await homeRes.json() as { account: { id: string; planId: string; status: string }; plan: { id: string; resources: unknown; caps: unknown }; domains: Array<{ accountId: string }>; usage: unknown }
    expect(home).toMatchObject({
      account: { id: account.id, planId: account.planId, status: 'active' },
      plan: { id: account.planId, resources: { diskMb: 1024 }, caps: { mailboxes: 2 } },
      usage: null,
    })
    expect(home.domains.every(domain => domain.accountId === account.id)).toBe(true)

    expect((await request(application, 'xpanel', auth, { path: '/api/account/home?accountId=' + randomUUID() })).status).toBe(422)
  }))

  it('projects only self-auth flags from /api/account/security/summary for the real unenrolled owner', { tags: ['feature'] }, () => withFixture(async ({ db, state }) => {
    const application = app(db, state, 'xpanel')
    const auth = await session(db, owner, 'xpanel', { mfaVerified: false })
    const response = await request(application, 'xpanel', auth, { path: '/api/account/security/summary' })
    expect(response.status).toBe(200)
    const produced = await response.json() as { accountSecuritySummary: Record<string, unknown>; authPersonal: Record<string, unknown> }
    expect(produced.accountSecuritySummary).toMatchObject({ totpEnabled: false, activeSessions: 1, apiTokens: 0, sshKeys: null })
    expect(produced.authPersonal).toEqual({
      schemaVersion: 1,
      provenance: 'interactive-owner',
      surface: 'xpanel',
      route: '/security/account',
      principalId: owner.id,
      accountId: account.id,
      username: owner.username,
      state: 'ready',
      canChangePassword: true,
      canReadSessions: true,
      canRevokeSessions: true,
      canReadApiTokens: true,
      canManageApiTokens: true,
    })
  }))
})

describe('mailbox, reseller, and operator authorization boundaries', () => {
  const deniedMailbox = async (application: ReturnType<typeof app>, auth: Awaited<ReturnType<typeof session>>) => {
    const response = await request(application, 'xmail', auth, { path: '/api/webmail/context' })
    expect([401, 403]).toContain(response.status)
    expect(await response.text()).not.toContain(mailbox.login)
  }

  it.each(['missing', 'deleted', 'recreated', 'wrong-account', 'email-disabled', 'feature-disabled'] as const)('refuses /api/webmail/context with %s binding', { tags: ['feature'] }, mode => withFixture(async ({ db, state }) => {
    const application = app(db, state, 'xmail', { mailboxTransport: mockMailboxTransport })
    const auth = await session(db, mailboxPrincipal, 'xmail', mode === 'missing' ? { mfaVerified: false } : { mailbox, mfaVerified: false })
    if (mode === 'deleted' || mode === 'recreated') {
      await state.store.deleteServiceUser(mailbox.id)
      if (mode === 'recreated') {
        const replacement = await state.store.createServiceUser({ accountId: account.id, login: mailbox.login, passwordHash: HASH,
          services: { email: true, ftp: false, webdisk: false }, mailboxQuotaMb: 100, ftpDir: 'public_html' })
        expect(replacement.id).not.toBe(mailbox.id)
      }
    } else if (mode === 'wrong-account') {
      const saved = (await db.query<{ id: string }>('SELECT id FROM sessions WHERE token_hash=$1', [sessionTokenHash(auth.raw, 'xmail')]))[0]
      if (!saved) throw new Error('missing actual mailbox session fixture')
      await db.query('UPDATE mailbox_sessions SET account_id=$1 WHERE session_id=$2', [randomUUID(), saved.id])
    } else if (mode === 'email-disabled') {
      await state.store.updateServiceUser(mailbox.id, { services: { email: false, ftp: true, webdisk: false } })
    } else if (mode === 'feature-disabled') {
      const plan = await state.store.getPlan(account.planId)
      if (!plan) throw new Error('missing actual mailbox plan fixture')
      await state.store.updateFeatureList(plan.featureListId, { disabled: ['webmail-message-list'] })
    }
    await deniedMailbox(application, auth)
  }))

  it('retains a successfully revalidated mailbox on /api/auth/me when personal preferences cannot be read', { tags: ['feature'] }, () => withFixture(async ({ db, state }) => {
    const application = app(db, state, 'xmail', { mailboxTransport: mockMailboxTransport })
    const auth = await session(db, mailboxPrincipal, 'xmail', { mailbox, mfaVerified: false })
    const failedPreference = vi.spyOn(personalPreferenceReads, 'readPersonalPreferenceValues').mockRejectedValue(new Error('unreadable saved preference fixture'))
    const nativeMail = vi.spyOn(mailDocuments, 'loadMailDocument').mockImplementation(async () => { throw new Error('unexpected mail provider document load') })
    try {
      const meRes = await request(application, 'xmail', auth, { path: '/api/auth/me' })
      expect(meRes.status).toBe(200)
      expect(await meRes.json()).toMatchObject({ mailbox: mailbox.login, personalPreferences: null })
      expect(failedPreference).toHaveBeenCalledTimes(1)
      expect(nativeMail).not.toHaveBeenCalled()
    } finally { failedPreference.mockRestore(); nativeMail.mockRestore() }
  }))

  it('does not turn a swallowed binding failure into mailbox authority or a preference fallback grant', { tags: ['feature'] }, () => withFixture(async ({ db, state }) => {
    const application = app(db, state, 'xmail', { mailboxTransport: mockMailboxTransport })
    const auth = await session(db, mailboxPrincipal, 'xmail', { mfaVerified: false })
    const preference = vi.spyOn(personalPreferenceReads, 'readPersonalPreferenceValues').mockRejectedValue(new Error('unreadable saved preference fixture'))
    try {
      await deniedMailbox(application, auth)
      const me = await request(application, 'xmail', auth, { path: '/api/auth/me' })
      expect(me.status).toBe(200)
      expect(await me.json()).toMatchObject({ personalPreferences: null })
      expect(preference).not.toHaveBeenCalled()
    } finally { preference.mockRestore() }
  }))

  it('uses the validated mailbox record rather than URL mailbox or username hints', { tags: ['feature'] }, () => withFixture(async ({ db, state }) => {
    const application = app(db, state, 'xmail', { mailboxTransport: mockMailboxTransport })
    const auth = await session(db, mailboxPrincipal, 'xmail', { mailbox, mfaVerified: false })
    const me = await request(application, 'xmail', auth, { path: '/api/auth/me?mailbox=foreign%40example.test&username=foreign' })
    expect(me.status).toBe(200)
    expect(await me.json()).toMatchObject({ mailbox: mailbox.login })
    expect((await request(application, 'xmail', auth, { path: '/api/webmail/context?mailbox=foreign%40example.test' })).status).toBe(422)
  }))

  it.each([
    { surface: 'xwhm', actor: 'owner', path: '/api/server/overview' },
    { surface: 'xwhm', actor: 'mailbox', path: '/api/server/overview' },
    { surface: 'xmail', actor: 'root', path: '/api/webmail/context' },
    { surface: 'xmail', actor: 'owner', path: '/api/webmail/context' },
  ] as const)('keeps legacy authenticated $actor out of $surface route $path', { tags: ['feature'] }, ({ surface, actor, path }) => withFixture(async ({ db, state }) => {
    const application = app(db, state, undefined, { mailboxTransport: mockMailboxTransport })
    const identity = actor === 'root' ? root : actor === 'owner' ? owner : mailboxPrincipal
    const auth = await session(db, identity, undefined, actor === 'mailbox' ? { mailbox } : {})
    expect((await request(application, surface, auth, { path })).status).toBe(403)
  }))

  it.each(['xwhm', 'xmail'] as const)('keeps an unknown account selector denied in %s', { tags: ['feature'] }, surface => withFixture(async ({ db, state }) => {
    const application = app(db, state, surface, { mailboxTransport: mockMailboxTransport })
    const auth = await session(db, surface === 'xwhm' ? root : mailboxPrincipal, surface, surface === 'xmail' ? { mailbox, mfaVerified: false } : {})
    const path = (surface === 'xwhm' ? '/api/server/overview' : '/api/webmail/context') + '?accountId=' + randomUUID()
    expect((await request(application, surface, auth, { path })).status).toBe(422)
  }))

  it('supplies only exact matched reseller identity after ordinary ACL admission', { tags: ['feature'] }, () => withFixture(async ({ db, state }) => {
    const application = app(db, state, 'xwhm')
    const auth = await session(db, realmResellerPrincipal, 'xwhm', { mfaVerified: false })
    const resellersRes = await request(application, 'xwhm', auth, { path: '/api/resellers' })
    expect(resellersRes.status).toBe(200)
    expect(await resellersRes.json()).toMatchObject({ resellers: [{ id: realmReseller.id, username: realmReseller.username }] })
    expect((await request(application, 'xwhm', auth, { path: '/api/accounts' })).status).toBe(200)
  }))

  it('does not substitute mismatched reseller metadata for the authenticated principal', { tags: ['feature'] }, () => withFixture(async ({ db, state }) => {
    const application = app(db, state, 'xwhm')
    const auth = await session(db, realmResellerPrincipal, 'xwhm', { mfaVerified: false })
    await db.query('UPDATE principals SET username=$1 WHERE id=$2', ['realmchanged', realmResellerPrincipal.id])
    expect([401, 403]).toContain((await request(application, 'xwhm', auth, { path: '/api/accounts' })).status)
  }))

  it('keeps ordinary ACL denial and self-preference / session exceptions distinct', { tags: ['feature'] }, () => withFixture(async ({ db, state }) => {
    const application = app(db, state, 'xwhm')
    const auth = await session(db, realmResellerPrincipal, 'xwhm', { mfaVerified: false })
    await state.store.updateReseller(realmReseller.id, { acl: [] })
    expect((await request(application, 'xwhm', auth, { path: '/api/accounts' })).status).toBe(403)
    expect((await request(application, 'xwhm', auth, { path: ROUTE })).status).toBe(200)
    expect((await request(application, 'xwhm', auth, { path: '/api/auth/ui-preferences' })).status).toBe(200)
    expect((await request(application, 'xwhm', auth, { path: '/api/auth/me' })).status).toBe(200)
  }))

  it('does not supply operator facts after the reseller record disappears', { tags: ['feature'] }, () => withFixture(async ({ db, state }) => {
    const application = app(db, state, 'xwhm')
    const auth = await session(db, realmResellerPrincipal, 'xwhm', { mfaVerified: false })
    await state.store.deleteReseller(realmReseller.id)
    expect([401, 403]).toContain((await request(application, 'xwhm', auth, { path: '/api/accounts' })).status)
  }))

  it('preserves factor-only /api/auth/me recovery without inventing a mailbox binding', { tags: ['feature'] }, () => withFixture(async ({ db, state }) => {
    const application = app(db, state, 'xmail', { mailboxTransport: mockMailboxTransport })
    const auth = await session(db, mailboxPrincipal, 'xmail', { mfaVerified: false })
    const me = await request(application, 'xmail', auth, { path: '/api/auth/me' })
    expect(me.status).toBe(200)
    const body = await me.json() as Record<string, unknown>
    expect(body).not.toHaveProperty('mailbox')
    expect(body).toMatchObject({ surface: 'xmail', totpEnabled: false })
    await deniedMailbox(application, auth)
  }))

  it('does not turn a pending enrolled factor into operator authority', { tags: ['feature'] }, () => withFixture(async ({ db, state }) => {
    const application = app(db, state, 'xwhm')
    const auth = await session(db, root, 'xwhm', { mfaVerified: false })
    expect((await request(application, 'xwhm', auth, { path: '/api/accounts' })).status).toBe(403)
    expect((await request(application, 'xwhm', auth, { path: '/api/server/overview' })).status).toBe(403)
  }))

  it('fails closed on /api/account/home when plan mismatches or account is suspended while keeping /api/auth/me', { tags: ['feature'] }, () => withFixture(async ({ db, state }) => {
    const planPath = join(state.rootDir, 'plans', account.planId + '.json')
    const savedPlanJson = await readFile(planPath, 'utf8')
    const parsedPlan = JSON.parse(savedPlanJson) as Record<string, unknown>
    const splitApp = app(db, state, 'xpanel')
    const ownerAuth = await session(db, owner, 'xpanel')
    try {
      await writeFile(planPath, JSON.stringify({ ...parsedPlan, id: randomUUID() }))
      const mismatchRes = await request(splitApp, 'xpanel', ownerAuth, { path: '/api/account/home' })
      expect([403, 503]).toContain(mismatchRes.status)
    } finally { await writeFile(planPath, savedPlanJson) }

    await state.store.suspendAccount(account.id, 'Suspended fixture')
    expect((await request(splitApp, 'xpanel', ownerAuth, { path: '/api/account/home' })).status).toBe(403)
    expect((await request(splitApp, 'xpanel', ownerAuth, { path: '/api/auth/me' })).status).toBe(200)
  }))
})
