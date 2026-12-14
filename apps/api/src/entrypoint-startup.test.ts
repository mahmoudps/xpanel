import { createServer, type Server } from 'node:net'
import { request as httpRequest } from 'node:http'
import { existsSync } from 'node:fs'
import { mkdtemp, rm, writeFile } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { afterEach, beforeAll, describe, expect, it, vi } from 'vitest'
import type { AgentApp } from '@xpanel/agent'
import { createDb, createRootPrincipal, createSession, findPrincipalByUsername, getTestDbTemplate, setTotpSecret } from '@xpanel/db'
import { profileFor } from '@xpanel/os'
import { ENTRY_POINTS, sessionCookieName, sessionTokenHash, type EntryPoint } from './entry-points.ts'
import { resolvePanelEntrypoints, startPanelEntrypoints, type PanelEntryPointConfig } from './main.ts'
import { setStateOwnershipDepsForTests } from '../../../packages/state/src/ownership.ts'
import { INGRESS_SECRET_HEADER } from './server.ts'

const names: EntryPoint[] = ['xpanel', 'xwhm', 'xmail']
const origins = {
  xpanel: 'https://panel.example.test:2083',
  xwhm: 'https://whm.panel.example.test:2087',
  xmail: 'https://mail.panel.example.test:2096',
}
const env = {
  XPANEL_PANEL_PUBLIC_ORIGIN: origins.xpanel,
  XPANEL_WHM_PUBLIC_ORIGIN: origins.xwhm,
  XPANEL_MAIL_PUBLIC_ORIGIN: origins.xmail,
}
const publicHash = '$argon2id$v=19$m=65536,t=3,p=4$MIIRqgvgQbgj220jfp0MPA$YfwJSVjtjSU0zzV/P3S9nnQ/USre2wvJMjfCIjrTQbg'
const ingressSecret = 'startup-ingress-fixture-only-credential-32-bytes'
const listen = async (port = 0): Promise<Server> => {
  const server = createServer()
  await new Promise<void>((resolve, reject) => { server.once('error', reject); server.listen(port, '127.0.0.1', resolve) })
  return server
}
const portOf = (server: Server): number => (server.address() as { port: number }).port
const close = (server: Server): Promise<void> => new Promise(resolve => server.close(() => resolve()))
const configs = async (): Promise<Record<EntryPoint, PanelEntryPointConfig>> => {
  const reservations: Server[] = []
  try {
    for (const _name of names) reservations.push(await listen())
    return Object.fromEntries(names.map((name, index) => [name, { port: portOf(reservations[index]!), publicOrigin: origins[name] }])) as Record<EntryPoint, PanelEntryPointConfig>
  } finally { await Promise.all(reservations.map(close)) }
}

const cleanups: (() => Promise<unknown>)[] = []
afterEach(async () => { for (const cleanup of cleanups.splice(0).reverse()) await cleanup() })

const STATE_PARENT = existsSync('/dev/shm') ? '/dev/shm' : tmpdir()
let startupDbBytes: Uint8Array
beforeAll(async () => {
  const tpl = await getTestDbTemplate()
  const seed = createDb(':memory:')
  try {
    seed.sqlite.deserialize(tpl.bytes)
    seed.sqlite.exec('PRAGMA foreign_keys = ON; PRAGMA busy_timeout = 5000;')
    const root = await createRootPrincipal(seed.db, { username: 'root', passwordHash: publicHash, forcePasswordChange: false })
    await setTotpSecret(seed.db, root.id, new Uint8Array(32))
    startupDbBytes = seed.sqlite.serialize()
  } finally {
    await seed.close()
  }
})

const fixture = async () => {
  const dir = await mkdtemp(join(STATE_PARENT, 'xpanel-entrypoints-'))
  cleanups.push(() => rm(dir, { recursive: true, force: true }))
  const dbPath = join(dir, 'control.db')
  await writeFile(dbPath, startupDbBytes, { mode: 0o600 })
  const subscriptions = { opened: 0, closed: 0 }
  const agentApp: AgentApp = {
    fetch: async () => new Response(null, { status: 503 }),
    subscribe: () => { subscriptions.opened++; return () => { subscriptions.closed++ } },
  }
  return {
    options: {
      dbPath, stateDir: join(dir, 'state'), agentApp,
      os: profileFor('ID=ubuntu\nVERSION_ID="24.04"\nVERSION_CODENAME=noble'),
      agentToken: 'a'.repeat(64), serverSecret: 'startup-fixture-server-secret-at-least-32-bytes', ingressSecret,
    },
    subscriptions,
  }
}

describe('three entrypoint production startup configuration', () => {
  it('requires all exact public HTTPS origins and reserves three distinct private loopback ports', () => {
    const result = resolvePanelEntrypoints({}, env)
    expect(result.host).toBe('127.0.0.1')
    expect(names.map(name => result.entryPoints[name].port)).toEqual([12083, 12087, 12096])
    expect(names.map(name => result.entryPoints[name].publicOrigin)).toEqual(names.map(name => origins[name]))
    expect(Object.isFrozen(result.entryPoints)).toBe(true)
    expect(Object.isFrozen(result.entryPoints.xpanel)).toBe(true)
    expect(() => resolvePanelEntrypoints({}, {})).toThrow(/exact HTTPS origin/)
  })

  it('accepts the port Panel access moved a listener to', () => {
    expect(resolvePanelEntrypoints({}, { ...env, XPANEL_WHM_PUBLIC_ORIGIN: 'https://whm.panel.example.test:18888' }).entryPoints.xwhm.publicOrigin).toBe('https://whm.panel.example.test:18888')
  })

  it.each(['http://panel.example.test:2083', 'https://panel.example.test', 'https://panel.example.test:443', 'https://panel.example.test:2083/', 'https://user@panel.example.test:2083', 'https://panel.example.test:2083/#x'])('rejects an ambiguous or wrong public origin %s', origin => {
    expect(() => resolvePanelEntrypoints({}, { ...env, XPANEL_PANEL_PUBLIC_ORIGIN: origin })).toThrow(/HTTPS origin/)
  })

  it.each([
    ['XPANEL_WHM_PUBLIC_ORIGIN', 'https://panel.example.test:2087'],
    ['XPANEL_MAIL_PUBLIC_ORIGIN', 'https://panel.example.test:2096'],
    ['XPANEL_MAIL_PUBLIC_ORIGIN', 'https://whm.panel.example.test:2096'],
  ])('requires three distinct hostnames: %s=%s', (name, origin) => {
    expect(() => resolvePanelEntrypoints({}, { ...env, [name]: origin })).toThrow(/three distinct hostnames/)
  })

  it.each(['0.0.0.0', '::', 'localhost', '192.0.2.10'])('rejects a non-explicit loopback bind %s', host => {
    expect(() => resolvePanelEntrypoints({ host }, env)).toThrow(/loopback/)
  })

  it.each(['0', '-1', '1.5', 'NaN', '65536', '12083'])('rejects invalid or colliding private ports %s', port => {
    expect(() => resolvePanelEntrypoints({}, { ...env, XPANEL_WHM_PORT: port })).toThrow(/port/)
  })

  it('fails before opening state when a production backend leaves the reserved port set', async () => {
    const entryPoints = await configs()
    await expect(startPanelEntrypoints({ entryPoints })).rejects.toThrow(/reserved ports/)
  })
})

describe('three real HTTP listeners with a fixture host agent, not public TLS qualification', () => {
  it('serves independent fixed login brands, confines HTML before snapshots, binds session audience and closes once', async () => {
    const { options, subscriptions } = await fixture()
    const entryPoints = await configs()
    const inspectInstalledParent = vi.fn(async (_path: string) => {
      throw new Error('private startup must not inspect an installed state parent')
    })
    setStateOwnershipDepsForTests({ inspectPath: inspectInstalledParent })
    const server = await startPanelEntrypoints({ ...options, entryPoints })
      .finally(() => setStateOwnershipDepsForTests(null))
    expect(inspectInstalledParent).not.toHaveBeenCalled()
    cleanups.push(() => server.close())
    if (server.quarantined) throw new Error('The ordinary startup fixture unexpectedly entered lifecycle quarantine')
    expect(subscriptions.opened).toBe(3)
    expect(new Set(names.map(name => server.listeners[name].port)).size).toBe(3)
    const readSnapshot = vi.spyOn(server.store, 'readSnapshot')
    const request = (name: EntryPoint, path: string, headers: Record<string, string> = {}): Promise<Response> => new Promise((resolve, reject) => {
      const outgoing = httpRequest({ hostname: '127.0.0.1', port: server.listeners[name].port, path,
        headers: { host: new URL(origins[name]).host, [INGRESS_SECRET_HEADER]: ingressSecret, 'x-forwarded-proto': 'https', 'x-forwarded-for': '192.0.2.20', ...headers },
      }, incoming => {
        const chunks: Buffer[] = []
        incoming.on('data', chunk => chunks.push(Buffer.from(chunk)))
        incoming.once('error', reject)
        incoming.once('end', () => {
          const responseHeaders = new Headers()
          for (const [key, value] of Object.entries(incoming.headers)) {
            if (value !== undefined) responseHeaders.set(key, Array.isArray(value) ? value.join(', ') : value)
          }
          resolve(new Response(Buffer.concat(chunks), { status: incoming.statusCode, headers: responseHeaders }))
        })
      })
      outgoing.once('error', reject)
      outgoing.end()
    })
    const crossedRoutes: Record<EntryPoint, string> = {
      xpanel: '/api/account/home',
      xwhm: '/api/server/overview',
      xmail: '/api/webmail/context',
    }
    for (const name of names) {
      const ctx = await request(name, '/api/auth/context?surface=xwhm&target=xwhm&audience=xwhm', { 'x-xpanel-entry-point': 'xwhm' })
      expect(ctx.status).toBe(200)
      const ctxJson = await ctx.json() as { surface: string; entryPoint: string; publicOrigin: string | null }
      expect(ctxJson.surface).toBe(name)
      expect(ctxJson.entryPoint).toBe(name)
      const ctxText = JSON.stringify(ctxJson)
      // A listener returns its own address only: no other panel's origin appears on any of its responses.
      expect(ctxText).toContain(new URL(origins[name]).host)
      for (const other of names.filter(candidate => candidate !== name)) expect(ctxText).not.toContain(new URL(origins[other]).host)
      expect((await request(name, '/')).status).toBe(404)
      for (const other of names.filter(candidate => candidate !== name)) {
        const crossed = await request(name, crossedRoutes[other])
        expect(crossed.status).toBe(404)
        const page = await crossed.text()
        for (const origin of Object.values(origins)) expect(page).not.toContain(new URL(origin).host)
      }
      expect((await request(name, '/api/auth/context', { host: 'attacker.example.test:2083' })).status).toBe(421)
      const misdirected = await request(name, '/api/auth/context?lang=ar', { host: '192.0.2.10' })
      expect(misdirected.status).toBe(421)
      expect(misdirected.headers.get('content-type')).toContain('application/problem+json')
      const misdirectedBody = await misdirected.text()
      expect(JSON.parse(misdirectedBody)).toMatchObject({ status: 421, detail: 'request host does not match this entry point' })
      for (const origin of Object.values(origins)) expect(misdirectedBody).not.toContain(new URL(origin).host)
    }
    expect(readSnapshot).not.toHaveBeenCalled()
    const root = await findPrincipalByUsername(server.db, 'root')
    expect(root).not.toBeNull()
    const token = 'startup-public-session-fixture'
    await createSession(server.db, { principalId: root!.id, tokenHash: sessionTokenHash(token, 'xwhm'), mfaVerified: true, expiresAt: new Date(Date.now() + 60_000).toISOString() })
    const cookie = `${sessionCookieName('xwhm', true)}=${token}`
    const me = await request('xwhm', '/api/auth/me?lang=ar&theme=dark&density=compact', { cookie })
    expect(me.status).toBe(200)
    expect(await me.json()).toMatchObject({ surface: 'xwhm', principal: { kind: 'root', username: 'root' } })
    for (const name of ['xpanel', 'xmail'] as const) {
      expect((await request(name, '/api/auth/me', { cookie: `${sessionCookieName(name, true)}=${token}` })).status).toBe(401)
    }
    expect(readSnapshot).not.toHaveBeenCalled()
    const overviewRes = await request('xwhm', '/api/server/overview', { cookie })
    expect(overviewRes.status).toBe(200)
    const signedIn = await overviewRes.text()
    expect(signedIn).toContain('panelHostname')
    for (const other of ['xpanel', 'xmail'] as const) expect(signedIn).not.toContain(new URL(origins[other]).host)
    await Promise.all([server.close(), server.close()])
    expect(subscriptions.closed).toBe(3)
    for (const name of names) {
      const rebound = await listen(server.listeners[name].port)
      await close(rebound)
    }
  })

  it('rolls back an already bound first listener and subscriptions if a later port is occupied', async () => {
    const { options, subscriptions } = await fixture()
    const entryPoints = await configs()
    const occupied = await listen(entryPoints.xwhm.port)
    cleanups.push(() => close(occupied))
    await expect(startPanelEntrypoints({ ...options, entryPoints })).rejects.toThrow(/EADDRINUSE/)
    expect(subscriptions.opened).toBe(2)
    expect(subscriptions.closed).toBe(2)
    const rebound = await listen(entryPoints.xpanel.port)
    await close(rebound)
    const reopened = createDb(options.dbPath)
    try { expect(await findPrincipalByUsername(reopened.db, 'root')).not.toBeNull() } finally { await reopened.close() }
  })
})
