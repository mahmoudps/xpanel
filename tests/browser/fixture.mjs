import { createHash, randomBytes } from 'node:crypto'
import { existsSync, statSync } from 'node:fs'
import { mkdtemp, mkdir, readFile, rm } from 'node:fs/promises'
import { createServer, request as httpRequest } from 'node:http'
import { connect as netConnect } from 'node:net'
import { tmpdir } from 'node:os'
import { extname, join, resolve, sep } from 'node:path'
import { createAgentApp, FakeHostExecutor, HostReconciler } from '../../apps/agent/src/index.ts'
import { runCli } from '../../apps/api/src/cli.ts'
import { startPanelServer } from '../../apps/api/src/test-panel-server.ts'
import { hashPasswordArgon2id } from '../../apps/api/src/auth.ts'
import { createDb, createUserPrincipal, findPrincipalByUsername, migrate } from '../../packages/db/src/index.ts'
import { profileFor } from '../../packages/os/src/index.ts'
import { defaultPlan } from '../../packages/core/src/index.ts'
import { StateStore } from '../../packages/state/src/index.ts'

const ROOT = resolve(import.meta.dirname, '../..')
const DEFAULT_DIST_DIR = resolve(ROOT, 'apps/ui/dist')
const SPA_CSP_HEADER =
  "default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; font-src 'self'; img-src 'self' data: blob:; connect-src 'self' ws: wss:; object-src 'none'; base-uri 'none'; frame-ancestors 'self'; form-action 'self' https:;"

const CONTENT_TYPES = {
  '.html': 'text/html; charset=utf-8',
  '.js': 'text/javascript; charset=utf-8',
  '.css': 'text/css; charset=utf-8',
  '.json': 'application/json; charset=utf-8',
  '.woff2': 'font/woff2',
  '.svg': 'image/svg+xml',
  '.png': 'image/png',
  '.ico': 'image/x-icon',
}

function isBackendPath(pathname) {
  return (
    pathname === '/api' ||
    pathname.startsWith('/api/') ||
    pathname.startsWith('/branding/') ||
    pathname === '/login/handoff' ||
    pathname.startsWith('/share/') ||
    pathname.startsWith('/hook/') ||
    pathname === '/nic/update' ||
    pathname === '/mail/unsubscribe'
  )
}

async function createSpaProxy(apiPort, distDir = DEFAULT_DIST_DIR) {
  const absDistDir = resolve(ROOT, distDir)
  const indexHtmlPath = join(absDistDir, 'index.html')
  if (!existsSync(indexHtmlPath)) {
    throw new Error(`Built SPA bundle not found at ${indexHtmlPath}. Run pnpm --filter @xpanel/ui build first.`)
  }
  const indexHtml = await readFile(indexHtmlPath)
  const openSockets = new Set()

  const server = createServer(async (req, res) => {
    try {
      const url = new URL(req.url ?? '/', 'http://127.0.0.1')
      const pathname = url.pathname

      if (isBackendPath(pathname)) {
        const proxyReq = httpRequest(
          {
            hostname: '127.0.0.1',
            port: apiPort,
            path: `${pathname}${url.search}`,
            method: req.method,
            headers: req.headers,
          },
          (proxyRes) => {
            res.writeHead(proxyRes.statusCode ?? 502, proxyRes.headers)
            proxyRes.pipe(res)
          },
        )
        proxyReq.on('error', () => {
          if (!res.headersSent) res.writeHead(502, { 'content-type': 'text/plain; charset=utf-8' })
          res.end('Upstream API unavailable')
        })
        req.pipe(proxyReq)
        return
      }

      if (req.method !== 'GET' && req.method !== 'HEAD') {
        res.writeHead(405, { allow: 'GET, HEAD', 'content-type': 'text/plain; charset=utf-8' })
        res.end('Method not allowed')
        return
      }

      let decodedPath
      try {
        decodedPath = decodeURIComponent(pathname)
      } catch {
        res.writeHead(400, { 'content-type': 'text/plain; charset=utf-8' })
        res.end('Bad Request')
        return
      }
      if (decodedPath.split('/').some(segment => segment === '..')) {
        res.writeHead(403, { 'content-type': 'text/plain; charset=utf-8', 'x-content-type-options': 'nosniff' })
        res.end('Forbidden')
        return
      }

      const relPath = decodedPath.replace(/^\/+/, '')
      if (relPath) {
        const candidate = resolve(absDistDir, relPath)
        if (candidate.startsWith(`${absDistDir}${sep}`) && existsSync(candidate) && statSync(candidate).isFile()) {
          const ext = extname(candidate).toLowerCase()
          const isImmutable = pathname.startsWith('/assets/') || pathname.startsWith('/fonts/')
          res.writeHead(200, {
            'content-type': CONTENT_TYPES[ext] ?? 'application/octet-stream',
            'cache-control': isImmutable ? 'public, max-age=31536000, immutable' : 'no-store',
            'x-content-type-options': 'nosniff',
            ...(ext === '.html' ? { 'content-security-policy': SPA_CSP_HEADER, 'x-frame-options': 'SAMEORIGIN' } : {}),
          })
          res.end(req.method === 'HEAD' ? undefined : await readFile(candidate))
          return
        }
        if (pathname.startsWith('/assets/') || pathname.startsWith('/fonts/')) {
          res.writeHead(404, { 'content-type': 'text/plain; charset=utf-8', 'cache-control': 'no-store', 'x-content-type-options': 'nosniff' })
          res.end('Not found')
          return
        }
      }

      res.writeHead(200, {
        'content-type': 'text/html; charset=utf-8',
        'cache-control': 'no-store',
        'x-content-type-options': 'nosniff',
        'x-frame-options': 'SAMEORIGIN',
        'referrer-policy': 'strict-origin-when-cross-origin',
        'content-security-policy': SPA_CSP_HEADER,
      })
      res.end(req.method === 'HEAD' ? undefined : indexHtml)
    } catch {
      if (!res.headersSent) res.writeHead(500, { 'content-type': 'text/plain; charset=utf-8' })
      res.end('Fixture proxy error')
    }
  })

  server.on('connection', socket => {
    openSockets.add(socket)
    socket.on('close', () => openSockets.delete(socket))
  })

  server.on('upgrade', (req, clientSocket, head) => {
    openSockets.add(clientSocket)
    clientSocket.on('close', () => openSockets.delete(clientSocket))
    const upstream = netConnect(apiPort, '127.0.0.1', () => {
      const headerLines = Object.entries(req.headers)
        .filter(([, value]) => value !== undefined)
        .map(([key, value]) => `${key}: ${Array.isArray(value) ? value.join(', ') : value}`)
      upstream.write(`${req.method} ${req.url} HTTP/${req.httpVersion}\r\n${headerLines.join('\r\n')}\r\n\r\n`)
      if (head?.length) upstream.write(head)
      clientSocket.pipe(upstream)
      upstream.pipe(clientSocket)
    })
    upstream.on('error', () => clientSocket.destroy())
    clientSocket.on('error', () => upstream.destroy())
  })

  await new Promise((resolveListen, rejectListen) => {
    server.once('error', rejectListen)
    server.listen(0, '127.0.0.1', () => {
      server.off('error', rejectListen)
      resolveListen()
    })
  })

  const address = server.address()
  return {
    port: address.port,
    close: async () => {
      for (const socket of openSockets) socket.destroy()
      openSockets.clear()
      if (!server.listening) return
      server.closeAllConnections?.()
      await new Promise((resolveClose, rejectClose) => {
        server.close(err => (err ? rejectClose(err) : resolveClose()))
      })
    },
  }
}

/** Disposable application fixture. Host services are fake; the browser, SPA bundle, and HTTP server are real. */
export async function createBrowserFixture(options = {}) {
  if (options === null || typeof options !== 'object' || Array.isArray(options)
    || Object.keys(options).some(key => key !== 'credentialNonce' && key !== 'distDir')) {
    throw new TypeError('invalid_browser_fixture_options')
  }
  const { credentialNonce, distDir } = options
  if (credentialNonce !== undefined && (typeof credentialNonce !== 'string' || !/^[a-f0-9]{64}$/.test(credentialNonce))) {
    throw new TypeError('invalid_browser_fixture_credential_nonce')
  }
  // Optional synthetic test data only. Real API login, root bootstrap and MFA remain unchanged.
  const deriveFixtureCredential = (label, prefix) => `${prefix}!${createHash('sha256')
    .update(`xpanel-browser-fixture-credential-v1:${label}:${credentialNonce}`, 'utf8').digest('hex')}`
  const directory = await mkdtemp(join(tmpdir(), 'xpanel-browser-'))
  const db = createDb(join(directory, 'control.db'))
  let server
  let proxy
  const close = async () => {
    await proxy?.close()
    await server?.close()
    await db.close()
    const target = resolve(directory)
    if (!target.startsWith(`${resolve(tmpdir())}${sep}`) || !target.split(sep).at(-1).startsWith('xpanel-browser-')) {
      throw new Error('Refusing cleanup outside the browser fixture directory')
    }
    await rm(target, { recursive: true, force: true })
  }
  try {
    await migrate(db.runner)
    const stateDir = join(directory, 'state')
    await mkdir(stateDir, { recursive: true })
    const store = new StateStore(stateDir)
    const rootPassword = credentialNonce === undefined
      ? `R!${randomBytes(18).toString('base64url')}` : deriveFixtureCredential('root', 'R')
    const replacementPassword = credentialNonce === undefined
      ? `N!${randomBytes(18).toString('base64url')}` : deriveFixtureCredential('root-replacement', 'N')
    const ownerPassword = credentialNonce === undefined
      ? `U!${randomBytes(18).toString('base64url')}` : deriveFixtureCredential('owner', 'U')
    const features = await store.createFeatureList({ name: 'Browser fixture', ownerId: null, disabled: [] })
    const { id: fixturePlanId, ...planInput } = defaultPlan({ name: 'Browser fixture', featureListId: features.id })
    const plan = await store.createPlan(planInput)
    const ownerHash = await hashPasswordArgon2id(ownerPassword)
    await store.saveServerIp({ address: '192.0.2.10', version: 4, prefixLength: 24, interfaceName: 'eth0', role: 'shared', ownerKind: 'root', ownerId: null, ptrHostname: null, isPrimary: true, notes: '' })
    const owner = await store.createAccount({
      username: 'browserowner', passwordHash: ownerHash, primaryDomain: 'browserowner.test',
      planId: plan.id, ownerId: null, contactEmail: 'owner@browserowner.test', ipv4: '192.0.2.10', shell: 'none',
      php: { version: '8.3', handler: 'fpm', fpm: { mode: 'ondemand', maxChildren: 2, startServers: 1, minSpareServers: 1, maxSpareServers: 2, maxRequests: 100, processIdleTimeoutSec: 10 }, ini: {} },
    })
    await createUserPrincipal(db.db, { username: owner.username, accountId: owner.id, passwordHash: ownerHash, forcePasswordChange: false })
    const os = profileFor('ID=ubuntu\nVERSION_ID="24.04"\nVERSION_CODENAME=noble')
    const executor = new FakeHostExecutor()
    const reconciler = new HostReconciler({ db: db.db, store, executor, os })
    const agentToken = randomBytes(32).toString('hex')
    const agentApp = createAgentApp({ db: db.db, store, executor, reconciler, agentToken, os: { id: os.id, versionId: os.versionId, family: os.family }, homeBaseDir: join(directory, 'host') })
    server = await startPanelServer({
      // Let the actual bootstrap factory create root; do not seed its forced-change flag in the test.
      host: '127.0.0.1', port: 0, rootPassword, dbPath: join(directory, 'control.db'), stateDir,
      os, agentApp, agentToken, serverSecret: randomBytes(32).toString('hex'), homeBaseDir: join(directory, 'host'),
    })
    proxy = await createSpaProxy(server.port, distDir)
    const rootState = async () => {
      const principal = await findPrincipalByUsername(db.db, 'root')
      return { exists: principal !== null, force_password_change: principal?.forcePasswordChange, mfa_enabled: principal?.totpEnabled }
    }
    const disableRoot2fa = async () => {
      const result = await runCli(['disable-2fa', 'root', '--confirm'], { db: db.db, store })
      if (result.code !== 0) throw new Error('disable-2fa failed')
    }
    return { baseUrl: `http://127.0.0.1:${proxy.port}`, apiBaseUrl: `http://127.0.0.1:${server.port}`, rootPassword, replacementPassword, ownerPassword, store: server.store, rootState, disableRoot2fa, close }
  } catch (error) {
    await close()
    throw error
  }
}
