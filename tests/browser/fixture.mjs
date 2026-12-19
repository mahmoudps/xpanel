import { spawn } from 'node:child_process'
import { argon2Sync, createHash, randomBytes, randomUUID } from 'node:crypto'
import { existsSync, readdirSync, readFileSync, statSync } from 'node:fs'
import { chmod, mkdir, mkdtemp, readFile, rm, writeFile } from 'node:fs/promises'
import { createServer, request as httpRequest } from 'node:http'
import { connect as netConnect, createServer as createNetServer } from 'node:net'
import { tmpdir } from 'node:os'
import { extname, join, resolve, sep } from 'node:path'
import { DatabaseSync } from 'node:sqlite'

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

function isBackendPath(pathname, method = 'GET') {
  return (
    pathname === '/api' ||
    pathname.startsWith('/api/') ||
    pathname.startsWith('/branding/') ||
    (pathname === '/login/handoff' && method.toUpperCase() === 'POST') ||
    pathname.startsWith('/share/') ||
    pathname.startsWith('/hook/') ||
    pathname === '/nic/update' ||
    pathname === '/mail/unsubscribe'
  )
}

function resolveBinary(name) {
  const candidates = [
    resolve(ROOT, 'rust/bin', name),
    resolve(ROOT, 'target/release', name),
  ]
  const found = candidates.find(candidate => existsSync(candidate))
  if (!found) {
    throw new Error(`Compiled Rust binary ${name} not found in rust/bin/ or target/release/. Build with cargo build --release -p ${name}.`)
  }
  return found
}

function hashPasswordArgon2id(password) {
  const salt = randomBytes(16)
  const digest = argon2Sync('argon2id', {
    message: password,
    nonce: salt,
    parallelism: 4,
    tagLength: 32,
    memory: 65536,
    passes: 3,
  })
  const b64NoPad = buf => buf.toString('base64').replace(/=+$/, '')
  return `$argon2id$v=19$m=65536,t=3,p=4$${b64NoPad(salt)}$${b64NoPad(digest)}`
}

async function allocateFreePorts(count) {
  const servers = []
  try {
    const ports = []
    for (let i = 0; i < count; i++) {
      const srv = createNetServer()
      await new Promise((resolveListen, rejectListen) => {
        srv.once('error', rejectListen)
        srv.listen(0, '127.0.0.1', () => {
          srv.off('error', rejectListen)
          resolveListen()
        })
      })
      servers.push(srv)
      ports.push(srv.address().port)
    }
    return ports
  } finally {
    await Promise.all(
      servers.map(
        srv =>
          new Promise(resolveClose => {
            srv.close(() => resolveClose())
          }),
      ),
    )
  }
}

async function waitForChildCondition(child, label, predicate, timeoutMs = 15000) {
  let exitInfo = null
  const onExit = (code, signal) => {
    exitInfo = { code, signal }
  }
  child.once('exit', onExit)
  const deadline = Date.now() + timeoutMs
  try {
    while (Date.now() < deadline) {
      if (exitInfo) {
        throw new Error(`${label} exited prematurely (code=${exitInfo.code}, signal=${exitInfo.signal})`)
      }
      if (await predicate()) return
      await new Promise(r => setTimeout(r, 30))
    }
    throw new Error(`${label} did not become ready within ${timeoutMs}ms`)
  } finally {
    child.off('exit', onExit)
  }
}

function checkHealthPort(port) {
  return new Promise(resolveHealth => {
    const req = httpRequest(
      { hostname: '127.0.0.1', port, path: '/api/health', method: 'GET', timeout: 1000 },
      res => {
        res.resume()
        resolveHealth(res.statusCode === 200)
      },
    )
    req.on('error', () => resolveHealth(false))
    req.on('timeout', () => {
      req.destroy()
      resolveHealth(false)
    })
    req.end()
  })
}

async function terminateProcess(child) {
  if (!child || child.exitCode !== null || child.signalCode !== null) return
  await new Promise(resolveExit => {
    let settled = false
    const finish = () => {
      if (settled) return
      settled = true
      clearTimeout(killTimer)
      resolveExit()
    }
    child.once('exit', finish)
    const killTimer = setTimeout(() => {
      try {
        child.kill('SIGKILL')
      } catch {}
    }, 3000)
    try {
      child.kill('SIGTERM')
    } catch {
      finish()
    }
  })
}

export async function createSpaProxy(apiPort, distDir = DEFAULT_DIST_DIR) {
  const absDistDir = resolve(ROOT, distDir)
  const indexHtmlPath = join(absDistDir, 'index.html')
  if (!existsSync(indexHtmlPath)) {
    throw new Error(`Built SPA bundle not found at ${indexHtmlPath}. Run pnpm --filter @xpanel/ui build first.`)
  }
  const indexHtml = await readFile(indexHtmlPath)
  const openSockets = new Set()

  const server = createServer(async (req, res) => {
    try {
      const rawPathname = (req.url ?? '/').split('?')[0].split('#')[0]
      let rawDecoded
      try {
        rawDecoded = decodeURIComponent(rawPathname)
      } catch {
        res.writeHead(400, { 'content-type': 'text/plain; charset=utf-8', 'x-content-type-options': 'nosniff' })
        res.end('Bad Request')
        return
      }
      if (
        rawDecoded.includes('\0') ||
        rawDecoded.includes('\\') ||
        rawDecoded.split('/').some(segment => segment === '..')
      ) {
        res.writeHead(403, { 'content-type': 'text/plain; charset=utf-8', 'x-content-type-options': 'nosniff' })
        res.end('Forbidden')
        return
      }

      const url = new URL(req.url ?? '/', 'http://127.0.0.1')
      const pathname = url.pathname

      if (isBackendPath(pathname, req.method)) {
        const proxyReq = httpRequest(
          {
            hostname: '127.0.0.1',
            port: apiPort,
            path: `${pathname}${url.search}`,
            method: req.method,
            headers: req.headers,
          },
          proxyRes => {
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

/**
 * Disposable pure-Rust browser fixture: boots compiled `xpanel-agent` + `xpanel-api`
 * against temp `/tmp/xp-pw-*` state + SQLite behind SPA proxies serving `apps/ui/dist`.
 */
export async function createBrowserFixture(options = {}) {
  if (
    options === null ||
    typeof options !== 'object' ||
    Array.isArray(options) ||
    Object.keys(options).some(key => key !== 'credentialNonce' && key !== 'distDir' && key !== 'rootForcePasswordChange' && key !== 'stage') ||
    (options.stage !== undefined && typeof options.stage !== 'boolean')
  ) {
    throw new TypeError('invalid_browser_fixture_options')
  }
  const { credentialNonce, distDir, rootForcePasswordChange = true } = options
  if (credentialNonce !== undefined && (typeof credentialNonce !== 'string' || !/^[a-f0-9]{64}$/.test(credentialNonce))) {
    throw new TypeError('invalid_browser_fixture_credential_nonce')
  }
  const deriveFixtureCredential = (label, prefix) => `${prefix}!${createHash('sha256')
    .update(`xpanel-browser-fixture-credential-v1:${label}:${credentialNonce}`, 'utf8').digest('hex')}`

  const agentBin = resolveBinary('xpanel-agent')
  const apiBin = resolveBinary('xpanel-api')

  const directory = await mkdtemp(join(tmpdir(), 'xp-pw-'))
  const stateDir = join(directory, 'state')
  const dbPath = join(directory, 'control.db')
  const agentSocket = join(directory, 'agent.sock')
  const cliSocketDir = join(directory, 'cli-sock')
  const backupDir = join(directory, 'backups')
  const homeBaseDir = join(directory, 'host')
  const serverSecretFile = join(directory, 'server.secret')
  const agentTokenFile = join(directory, 'agent.token')

  let agentProc = null
  let apiProc = null
  let panelProxy = null
  let whmProxy = null
  let mailProxy = null

  const close = async () => {
    await Promise.allSettled([panelProxy?.close(), whmProxy?.close(), mailProxy?.close()])
    await terminateProcess(apiProc)
    await terminateProcess(agentProc)
    const target = resolve(directory)
    if (!target.startsWith(`${resolve(tmpdir())}${sep}`) || !target.split(sep).at(-1).startsWith('xp-pw-')) {
      throw new Error('Refusing cleanup outside the browser fixture directory')
    }
    await rm(target, { recursive: true, force: true })
  }

  try {
    await Promise.all([
      mkdir(join(stateDir, 'feature-lists'), { recursive: true }),
      mkdir(join(stateDir, 'plans'), { recursive: true }),
      mkdir(join(stateDir, 'accounts', 'browserowner', 'domains'), { recursive: true }),
      mkdir(join(stateDir, 'accounts', 'browserowner', 'users'), { recursive: true }),
      mkdir(cliSocketDir, { recursive: true }),
      mkdir(backupDir, { recursive: true }),
      mkdir(homeBaseDir, { recursive: true }),
    ])

    const serverSecret = randomBytes(32).toString('hex')
    const agentToken = randomBytes(32).toString('hex')
    await writeFile(serverSecretFile, `${serverSecret}\n`, 'utf8')
    await writeFile(agentTokenFile, `${agentToken}\n`, 'utf8')
    await chmod(serverSecretFile, 0o600)
    await chmod(agentTokenFile, 0o600)

    const rootPassword = credentialNonce === undefined
      ? `R!${randomBytes(18).toString('base64url')}`
      : deriveFixtureCredential('root', 'R')
    const replacementPassword = credentialNonce === undefined
      ? `N!${randomBytes(18).toString('base64url')}`
      : deriveFixtureCredential('root-replacement', 'N')
    const ownerPassword = credentialNonce === undefined
      ? `U!${randomBytes(18).toString('base64url')}`
      : deriveFixtureCredential('owner', 'U')

    const rootHash = hashPasswordArgon2id(rootPassword)
    const ownerHash = hashPasswordArgon2id(ownerPassword)

    const featureListId = randomUUID()
    const planId = randomUUID()
    const ipId = randomUUID()
    const accountId = randomUUID()
    const domainId = randomUUID()
    const serviceUserId = randomUUID()
    const rootPrincipalId = randomUUID()
    const ownerPrincipalId = randomUUID()
    const createdAt = '2026-12-01T00:00:00Z'

    await writeFile(
      join(stateDir, 'feature-lists', `${featureListId}.json`),
      JSON.stringify({ id: featureListId, name: 'Browser fixture', ownerId: null, disabled: [] }, null, 2),
      'utf8',
    )
    await writeFile(
      join(stateDir, 'plans', `${planId}.json`),
      JSON.stringify({
        id: planId,
        name: 'Browser fixture',
        ownerId: null,
        featureListId,
        resources: {
          diskMb: 10240,
          bandwidthMbMonth: 102400,
          ioReadBps: 52428800,
          ioWriteBps: 26214400,
          ioReadIops: 1000,
          ioWriteIops: 500,
          memoryMb: 1024,
          maxProcesses: 50,
          cpuPercent: 100,
        },
        caps: {
          addonDomains: 10,
          aliasDomains: 10,
          subdomains: 20,
          mailboxes: 25,
          forwarders: 25,
          mailingLists: 5,
          ftpAccounts: 10,
          databases: 10,
          phpWorkers: 4,
        },
        dedicatedIp: false,
        shell: 'none',
        defaultMailboxQuotaMb: 1024,
      }, null, 2),
      'utf8',
    )
    await writeFile(
      join(stateDir, 'ip-pool.json'),
      JSON.stringify([
        {
          id: ipId,
          address: '192.0.2.10',
          version: 4,
          prefixLength: 24,
          interfaceName: 'eth0',
          role: 'shared',
          ownerKind: 'root',
          ownerId: null,
          ptrHostname: null,
          isPrimary: true,
          notes: '',
        },
      ], null, 2),
      'utf8',
    )
    // Reindex validates every account against the same allocation ledger as account creation.
    const ownerUid = 20001
    await writeFile(
      join(stateDir, 'uid-allocator.json'),
      JSON.stringify({
        nextUid: ownerUid + 1,
        allocated: [{ uid: ownerUid, username: 'browserowner', allocatedAt: createdAt }],
      }),
      'utf8',
    )
    await writeFile(
      join(stateDir, 'accounts', 'browserowner', 'account.json'),
      JSON.stringify({
        id: accountId,
        username: 'browserowner',
        uid: ownerUid,
        gid: ownerUid,
        home: '/home/browserowner',
        primaryDomain: 'browserowner.test',
        planId,
        ownerId: null,
        status: 'active',
        suspendReason: null,
        suspendedAt: null,
        contactEmail: 'owner@browserowner.test',
        ipv4: '192.0.2.10',
        shell: 'none',
        createdAt,
      }, null, 2),
      'utf8',
    )
    await writeFile(
      join(stateDir, 'accounts', 'browserowner', 'domains', 'browserowner.test.json'),
      JSON.stringify({
        id: domainId,
        accountId,
        name: 'browserowner.test',
        kind: 'primary',
        parentId: null,
        docRoot: '/home/browserowner/public_html',
        siteType: 'php',
        upstream: null,
        redirect: null,
        php: {
          version: '8.3',
          handler: 'fpm',
          fpm: {
            mode: 'ondemand',
            maxChildren: 2,
            startServers: 1,
            minSpareServers: 1,
            maxSpareServers: 2,
            maxRequests: 100,
            processIdleTimeoutSec: 10,
          },
          ini: {},
        },
        wildcard: false,
        certificateId: null,
        suspended: false,
        expiresAt: null,
        pathQuotaMb: 'unlimited',
      }, null, 2),
      'utf8',
    )
    await writeFile(
      join(stateDir, 'accounts', 'browserowner', 'users', `${serviceUserId}.json`),
      JSON.stringify({
        id: serviceUserId,
        accountId,
        domainId,
        localPart: 'owner',
        login: 'owner@browserowner.test',
        passwordHash: `{ARGON2ID}${ownerHash}`,
        services: { email: true, ftp: false, webdisk: false },
        mailboxQuotaMb: 512,
        ftpDir: '',
      }, null, 2),
      'utf8',
    )

    const uid = typeof process.getuid === 'function' ? process.getuid() : 1000
    const gid = typeof process.getgid === 'function' ? process.getgid() : 1000

    agentProc = spawn(agentBin, [], {
      cwd: directory,
      stdio: 'ignore',
      env: {
        ...process.env,
        RUST_LOG: process.env.RUST_LOG ?? 'error',
        XPANEL_AGENT_SOCKET: agentSocket,
        XPANEL_STATE_DIR: stateDir,
        XPANEL_DB_PATH: dbPath,
        XPANEL_AGENT_TOKEN: agentToken,
        XPANEL_AGENT_PEER_UIDS: String(uid),
        XPANEL_AGENT_SOCKET_GID: String(gid),
        XPANEL_ALLOW_DEV_OS: '1',
        XPANEL_BACKUP_DIR: backupDir,
        XPANEL_QUOTA_FS: 'none',
        XPANEL_LIFECYCLE_UPGRADE_SOCK: join(directory, 'lifecycle-upgrade.sock'),
        XPANEL_LIFECYCLE_OPERATOR_SOCK: join(directory, 'lifecycle-operator.sock'),
        XPANEL_FILE_HELPER_BINARY: join(directory, 'no-file-helper'),
        XPANEL_TERMINAL_PTY_BINARY: join(directory, 'no-pty-helper'),
      },
    })

    await waitForChildCondition(agentProc, 'xpanel-agent', () => existsSync(agentSocket))

    const nowIso = new Date().toISOString()
    const db = new DatabaseSync(dbPath)
    try {
      db.exec('PRAGMA busy_timeout = 5000;')
      const insertPrincipal = db.prepare(`
        INSERT INTO principals (
          id, kind, username, password_hash, force_password_change,
          password_changed_at, account_id, disabled, created_at, updated_at
        ) VALUES (?, ?, ?, ?, ?, ?, ?, 0, ?, ?)
      `)
      insertPrincipal.run(
        rootPrincipalId,
        'root',
        'root',
        rootHash,
        rootForcePasswordChange ? 1 : 0,
        nowIso,
        null,
        nowIso,
        nowIso,
      )
      insertPrincipal.run(
        ownerPrincipalId,
        'user',
        'browserowner',
        ownerHash,
        0,
        nowIso,
        accountId,
        nowIso,
        nowIso,
      )
    } finally {
      db.close()
    }

    const [panelPort, whmPort, mailPort] = await allocateFreePorts(3)
    apiProc = spawn(apiBin, [], {
      cwd: directory,
      stdio: 'ignore',
      env: {
        ...process.env,
        RUST_LOG: process.env.RUST_LOG ?? 'error',
        XPANEL_ENV: options.stage ? 'stage' : 'development',
        ...(options.stage ? {
          XPANEL_PANEL_PUBLIC_ORIGIN: 'https://panel.stage.invalid:2083',
          XPANEL_WHM_PUBLIC_ORIGIN: 'https://whm.stage.invalid:2087',
          XPANEL_MAIL_PUBLIC_ORIGIN: 'https://mail.stage.invalid:2096',
        } : {}),
        XPANEL_HOST: '127.0.0.1',
        XPANEL_PANEL_PORT: String(panelPort),
        XPANEL_WHM_PORT: String(whmPort),
        XPANEL_MAIL_PORT: String(mailPort),
        XPANEL_DB_PATH: dbPath,
        XPANEL_STATE_DIR: stateDir,
        XPANEL_AGENT_SOCKET: agentSocket,
        XPANEL_CLI_SOCKET_DIR: cliSocketDir,
        XPANEL_HOME_BASE_DIR: homeBaseDir,
        XPANEL_SERVER_SECRET_FILE: serverSecretFile,
        XPANEL_AGENT_TOKEN_FILE: agentTokenFile,
        XPANEL_ALLOW_DEV_OS: '1',
        XPANEL_REQUIRE_INGRESS_SECRET: '0',
        XPANEL_SECURE_COOKIES: '0',
        XPANEL_REQUIRE_SECURE_COOKIES: '0',
        XPANEL_REQUIRE_ORIGIN_HEADER: '1',
      },
    })

    await waitForChildCondition(apiProc, 'xpanel-api', async () => {
      const checks = await Promise.all([
        checkHealthPort(panelPort),
        checkHealthPort(whmPort),
        checkHealthPort(mailPort),
      ])
      return checks.every(Boolean)
    })

    panelProxy = await createSpaProxy(panelPort, distDir)
    whmProxy = await createSpaProxy(whmPort, distDir)
    mailProxy = await createSpaProxy(mailPort, distDir)

    const store = {
      async listFeatureLists() {
        const dir = join(stateDir, 'feature-lists')
        if (!existsSync(dir)) return []
        return readdirSync(dir)
          .filter(name => name.endsWith('.json'))
          .sort()
          .map(name => JSON.parse(readFileSync(join(dir, name), 'utf8')))
      },
      async getAccountByUsername(username) {
        const path = join(stateDir, 'accounts', username, 'account.json')
        if (!existsSync(path)) return null
        return JSON.parse(readFileSync(path, 'utf8'))
      },
    }

    const rootState = async () => {
      const conn = new DatabaseSync(dbPath, { readOnly: true })
      try {
        const row = conn
          .prepare('SELECT force_password_change, totp_secret_enc FROM principals WHERE lower(username) = ?')
          .get('root')
        if (!row) return { exists: false, force_password_change: undefined, mfa_enabled: undefined }
        return {
          exists: true,
          force_password_change: Boolean(row.force_password_change),
          mfa_enabled: row.totp_secret_enc !== null,
        }
      } finally {
        conn.close()
      }
    }

    const disableRoot2fa = async () => {
      const conn = new DatabaseSync(dbPath)
      try {
        conn.exec('PRAGMA busy_timeout = 5000;')
        const res = conn
          .prepare(`
            UPDATE principals
            SET totp_secret_enc = NULL,
                totp_enabled_at = NULL,
                totp_recovery_hashes = '[]',
                totp_last_step = NULL,
                updated_at = ?
            WHERE lower(username) = 'root'
          `)
          .run(new Date().toISOString())
        if (res.changes !== 1) throw new Error('disable-2fa failed')
      } finally {
        conn.close()
      }
    }

    return {
      baseUrl: `http://127.0.0.1:${panelProxy.port}`,
      whmBaseUrl: `http://127.0.0.1:${whmProxy.port}`,
      mailBaseUrl: `http://127.0.0.1:${mailProxy.port}`,
      apiBaseUrl: `http://127.0.0.1:${panelPort}`,
      whmApiBaseUrl: `http://127.0.0.1:${whmPort}`,
      mailApiBaseUrl: `http://127.0.0.1:${mailPort}`,
      rootPassword,
      replacementPassword,
      ownerPassword,
      store,
      rootState,
      disableRoot2fa,
      close,
    }
  } catch (error) {
    await close()
    throw error
  }
}
