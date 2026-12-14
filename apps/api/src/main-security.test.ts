import { afterEach, beforeEach, describe, expect, it } from 'vitest'
import { createResellerPrincipal, createRootPrincipal, createSession, createTestDb, setTotpSecret } from '@xpanel/db'
import type { TestDbHandle } from '@xpanel/db'
import { createTestStateStore } from '@xpanel/state'
import type { TestStateStoreHandle } from '@xpanel/state'
import { SESSION_COOKIE_NAME, sha256Hex } from './auth.ts'
import { createApiApp } from './server.ts'

const PUBLIC_VECTOR = '$argon2id$v=19$m=65536,t=3,p=4$MIIRqgvgQbgj220jfp0MPA$YfwJSVjtjSU0zzV/P3S9nnQ/USre2wvJMjfCIjrTQbg'
const SERVER_SECRET = 'main-security-fixture-secret-for-tests-only'

describe('API authentication boundary', () => {
  let handle: TestDbHandle
  let state: TestStateStoreHandle

  beforeEach(async () => {
    handle = await createTestDb()
    state = await createTestStateStore()
  })

  afterEach(async () => {
    await handle.close()
    await state.close()
  })

  it.each(['/api/server/overview', '/api/account/home', '/api/webmail/context', '/api/auth/me', '/api/auth/context'])('does not read hosting state for anonymous %s', async (path) => {
    let reads = 0
    const original = state.store.readSnapshot.bind(state.store)
    state.store.readSnapshot = async () => { reads++; return original() }
    const app = createApiApp({ store: state.store, db: handle.db, serverSecret: SERVER_SECRET })
    const response = await app.fetch(new Request(`http://localhost${path}`))
    expect(reads).toBe(0)
    expect(response.status).toBe(path === '/api/auth/context' ? 200 : 401)
  })

  it('serves the authenticated root overview and refuses a revoked session', async () => {
    const root = await createRootPrincipal(handle.db, { username: 'root', passwordHash: PUBLIC_VECTOR, forcePasswordChange: false })
    await setTotpSecret(handle.db, root.id, new Uint8Array(32))
    const rawToken = 'html-session-fixture'
    const session = await createSession(handle.db, { principalId: root.id, tokenHash: sha256Hex(rawToken), expiresAt: new Date(Date.now() + 60_000).toISOString(), mfaVerified: true })
    const app = createApiApp({ store: state.store, db: handle.db, serverSecret: SERVER_SECRET })
    const request = () => new Request('http://localhost/api/server/overview', { headers: { cookie: `${SESSION_COOKIE_NAME}=${rawToken}` } })
    const response = await app.fetch(request())
    expect(response.status).toBe(200)
    await handle.db.query('UPDATE sessions SET revoked_at = $1 WHERE id = $2', [new Date().toISOString(), session.id])
    expect((await app.fetch(request())).status).toBe(401)
  })

  it('refuses a forced password change before reading hosting state', async () => {
    const root = await createRootPrincipal(handle.db, { username: 'root', passwordHash: PUBLIC_VECTOR })
    await setTotpSecret(handle.db, root.id, new Uint8Array(32))
    const token = 'forced-change-html-session'
    await createSession(handle.db, { principalId: root.id, tokenHash: sha256Hex(token), expiresAt: new Date(Date.now() + 60_000).toISOString(), mfaVerified: true })
    let reads = 0
    const original = state.store.readSnapshot.bind(state.store)
    state.store.readSnapshot = async () => { reads++; return original() }
    const app = createApiApp({ store: state.store, db: handle.db, serverSecret: SERVER_SECRET })
    const response = await app.fetch(new Request('http://localhost/api/server/overview', { headers: { cookie: `${SESSION_COOKIE_NAME}=${token}` } }))
    expect(response.status).toBe(403)
    expect(reads).toBe(0)
  })

  it('checks reseller privileges before reading a hosting snapshot', async () => {
    const principal = await createResellerPrincipal(handle.db, { username: 'reseller', passwordHash: PUBLIC_VECTOR })
    const token = 'unprivileged-reseller-html-session'
    await createSession(handle.db, { principalId: principal.id, tokenHash: sha256Hex(token), expiresAt: new Date(Date.now() + 60_000).toISOString(), mfaVerified: true })
    state.store.getReseller = async () => ({ id: principal.id, username: 'reseller', acl: [], maxAccounts: 'unlimited', totalDiskMb: 'unlimited', totalBandwidthMb: 'unlimited', oversell: { disk: false, bandwidth: false }, nameservers: [], delegatedIps: [] })
    let reads = 0
    const original = state.store.readSnapshot.bind(state.store)
    state.store.readSnapshot = async () => { reads++; return original() }
    const app = createApiApp({ store: state.store, db: handle.db, serverSecret: SERVER_SECRET })
    expect((await app.fetch(new Request('http://localhost/api/server/overview', { headers: { cookie: `${SESSION_COOKIE_NAME}=${token}` } }))).status).toBe(403)
    expect((await app.fetch(new Request('http://localhost/api/accounts', { headers: { cookie: `${SESSION_COOKIE_NAME}=${token}` } }))).status).toBe(403)
    expect(reads).toBe(0)
  })
})
