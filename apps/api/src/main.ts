import { spawnSync } from 'node:child_process'
import { readFileSync, realpathSync } from 'node:fs'
import { mkdir } from 'node:fs/promises'
import { dirname, join } from 'node:path'
import type { DavExchange } from './mail/dav-store.ts'
import type { Socket } from 'node:net'
import { fileURLToPath } from 'node:url'
import { loadAgentCredentialFile, loadInstalledPeerIdentityAddon } from '@xpanel/agent'
import type { AgentApp } from '@xpanel/agent'
import { captureMfaRuntimePolicy, fail, type OsProfile } from '@xpanel/core'
import { assertNoActiveDatabaseTransaction, createDb, hostOperationInFlight, initializeOperationalMetadata, migrate, syncAccountContactIndex } from '@xpanel/db'
import { detectOs } from '@xpanel/os'
import { StateStore } from '@xpanel/state'
import { protectInstalledStateParent } from '../../../packages/state/src/ownership.ts'
import { runCli } from './cli.ts'
import { CLI_COMMAND } from './cli-api/identity.ts'
import { listenCliApiSocket } from './cli-api/socket.ts'
import { createQualifiedCatalogProvider, type TrustedAcceptanceOptions } from './host-catalog.ts'
import { loadTrustedAcceptanceConfig } from '../../../scripts/evidence/runtime.mjs'
import { createApiApp, ensureRootPrincipal, listenApiServer } from './server.ts'
import { installSavedLanguages } from './panel-languages.ts'
import { installSavedThemePackages } from './theme-packages.ts'
import { createAgentClient } from './agent-client.ts'
import { startAlertScheduler } from './alert-runtime.ts'
import { startMailCertScheduler } from './mail-cert-scheduler.ts'
import { startDdnsScheduler } from './host-ddns.ts'
import { classifyCliInvocation, xpanelServiceUid } from './cli-privilege.ts'
import type { EntryPoint } from './entry-points.ts'
import { assertStateWritable } from './state-access.ts'
import { LiveEventHub, WS_AUTHORIZATION_UNAVAILABLE } from './ws.ts'
import type { ApiApp } from './server.ts'
import {
  awaitLifecycleWriterDrain,
  createLifecycleBackgroundResources,
  isLifecycleManaged,
  readLifecycleBarrier,
  readLifecyclePublicStatus,
  startLifecycleWriterParticipant,
  withLifecycleWriterAdmission,
} from '../../../scripts/lifecycle-admission.mjs'

type ApiLifecycleParticipant = Awaited<ReturnType<typeof startLifecycleWriterParticipant>>
const STARTUP_ADMISSION = { busyRetryMs: 1000 }

/** IPC is established before startup writers; an unsafe canonical namespace is quarantined. */
export const prepareApiLifecycleStartup = async (): Promise<{ managed: boolean; quarantined: boolean; participant?: ApiLifecycleParticipant }> => {
  let managed: boolean
  let quarantined = false
  try { managed = await isLifecycleManaged() }
  catch { managed = true; quarantined = true }
  try {
    if (await readLifecycleBarrier() !== null) { managed = true; quarantined = true }
  } catch { managed = true; quarantined = true }
  if (!managed) return { managed: false, quarantined: false }
  const participant = await createLifecycleBackgroundResources(() => startLifecycleWriterParticipant('api'))
  try {
    try { quarantined ||= await readLifecycleBarrier() !== null }
    catch { quarantined = true }
    return { managed: true, quarantined, participant }
  } catch (error) {
    await participant.close()
    throw error
  }
}

/** Frozen until restart: no database, state renderer, authentication or promotion callback exists. */
export const createQuarantinedApiApp = (): ApiApp => ({
  hub: createLifecycleBackgroundResources(() => new LiveEventHub()),
  fetch: async request => {
    const url = new URL(request.url)
    const health = request.method === 'GET' && url.pathname === '/api/health' && url.search === ''
    return new Response(JSON.stringify(health
      ? { ok: true, lifecycle: 'quarantined', writable: false }
      : { error: 'Lifecycle maintenance requires attention before this request can run.' }), {
      status: health ? 200 : 503,
      headers: {
        'content-type': health ? 'application/json' : 'application/problem+json',
        'cache-control': health ? 'no-store' : 'private, no-store',
        'x-content-type-options': 'nosniff',
        'referrer-policy': 'same-origin',
        ...(health ? {} : { 'retry-after': '5' }),
      },
    })
  },
  authenticateUpgrade: async () => WS_AUTHORIZATION_UNAVAILABLE,
  watchMailbox: () => {},
})

export const closeApiLifecycleParticipant = async (participant?: ApiLifecycleParticipant): Promise<void> => {
  if (!participant) return
  await awaitLifecycleWriterDrain()
  await participant.close()
}

export interface PanelServerOptions {
  /** A test's in-memory calendar store; production goes through the agent. */
  davExchange?: DavExchange
  /** Protected operator startup configuration; never taken from a request. */
  acceptance?: TrustedAcceptanceOptions
  port?: number
  host?: string
  dbPath?: string
  stateDir?: string
  homeBaseDir?: string
  rootPassword?: string
  serverSecret?: string
  agentApp?: AgentApp
  os?: OsProfile
  agentToken?: string
  agentTokenFile?: string
  agentSocket?: string
  serverSecretFile?: string
  allowedOrigins?: readonly string[]
  trustedProxyAddresses?: readonly string[]
}

export const detectHostOsProfile = async (): Promise<OsProfile> => {
  return detectOs((p) => readFileSync(p, 'utf8'))
}

export interface PanelEntryPointConfig {
  publicOrigin: string
  port: number
}

export interface PanelEntrypointsOptions extends Omit<PanelServerOptions, 'port' | 'allowedOrigins' | 'trustedProxyAddresses'> {
  entryPoints?: Readonly<Record<EntryPoint, PanelEntryPointConfig>>
  ingressSecret?: string
  ingressSecretFile?: string
  /** xuapi / xwhmapi sockets; production uses /run/xpanel-api and the installed SO_PEERCRED addon. */
  cliApi?: CliApiSockets
}

interface CliApiSockets { socketDir: string; peerUid: (socket: Socket) => number }

/** Missing or unverified kernel peer credentials leave the command-line API closed, never the panel. */
const installedCliApiSockets = async (): Promise<CliApiSockets | undefined> => {
  try {
    const addon = await loadInstalledPeerIdentityAddon()
    // SO_PEERCRED reads the descriptor that Node keeps on the accepted socket handle.
    return { socketDir: '/run/xpanel-api', peerUid: socket => addon.getSocketPeerCred((socket as unknown as { _handle?: { fd?: number } })._handle?.fd ?? -1).uid }
  } catch (error) {
    process.stderr.write(`xpanel-api: command-line API sockets are closed: ${error instanceof Error ? error.message : String(error)}\n`)
    return undefined
  }
}

const ENTRY_POINT_ORDER: readonly EntryPoint[] = ['xpanel', 'xwhm', 'xmail']
/** The only crossings: xWHM opens xPanel for an account, xPanel opens xMail for a mailbox. Never rendered. */
const HANDOFF_ROUTES: Readonly<Record<EntryPoint, (origins: Readonly<Record<EntryPoint, PanelEntryPointConfig>>) => { targetOrigin?: string; issuerOrigin?: string }>> = {
  xwhm: origins => ({ targetOrigin: origins.xpanel.publicOrigin }),
  xpanel: origins => ({ targetOrigin: origins.xmail.publicOrigin, issuerOrigin: origins.xwhm.publicOrigin }),
  xmail: origins => ({ issuerOrigin: origins.xpanel.publicOrigin }),
}
const ENTRY_POINT_ENV = {
  xpanel: { origin: 'XPANEL_PANEL_PUBLIC_ORIGIN', port: 'XPANEL_PANEL_PORT', defaultPort: 12083 },
  xwhm: { origin: 'XPANEL_WHM_PUBLIC_ORIGIN', port: 'XPANEL_WHM_PORT', defaultPort: 12087 },
  xmail: { origin: 'XPANEL_MAIL_PUBLIC_ORIGIN', port: 'XPANEL_MAIL_PORT', defaultPort: 12096 },
} as const

/** Validate the entire configuration before opening the database or binding any listener. */
export const resolvePanelEntrypoints = (
  options: Pick<PanelEntrypointsOptions, 'entryPoints' | 'host'> = {},
  env: NodeJS.ProcessEnv = process.env,
): { host: string; entryPoints: Readonly<Record<EntryPoint, PanelEntryPointConfig>> } => {
  const host = options.host ?? env.XPANEL_HOST ?? '127.0.0.1'
  if (host !== '127.0.0.1' && host !== '::1') fail('PRECONDITION_FAILED', 'entrypoint listeners must bind an explicit loopback address')
  const ports = new Set<number>()
  const entryPoints = {} as Record<EntryPoint, PanelEntryPointConfig>
  for (const entryPoint of ENTRY_POINT_ORDER) {
    const config = ENTRY_POINT_ENV[entryPoint]
    const explicit = options.entryPoints?.[entryPoint]
    const rawPort = env[config.port]
    if (!explicit && rawPort !== undefined && !/^[1-9][0-9]{0,4}$/.test(rawPort)) {
      fail('PRECONDITION_FAILED', `${config.port} must be an integer port`)
    }
    const port = explicit?.port ?? (rawPort === undefined ? config.defaultPort : Number(rawPort))
    if (!Number.isInteger(port) || port < 1 || port > 65535 || ports.has(port)) {
      fail('PRECONDITION_FAILED', 'entrypoint listener ports must be distinct integers in 1..65535')
    }
    ports.add(port)
    const publicOrigin = explicit?.publicOrigin ?? env[config.origin] ?? fail('PRECONDITION_FAILED', 'each entrypoint requires an exact HTTPS origin')
    let parsed: URL
    try { parsed = new URL(publicOrigin ?? '') } catch { return fail('PRECONDITION_FAILED', `${config.origin} must be an exact HTTPS origin`) }
    // Panel access may move a listener, so the port is whatever the management lifecycle wrote; it is always explicit.
    if (parsed.protocol !== 'https:' || parsed.origin !== publicOrigin || !parsed.port) {
      fail('PRECONDITION_FAILED', `${config.origin} must be an exact HTTPS origin with an explicit port`)
    }
    entryPoints[entryPoint] = Object.freeze({ publicOrigin, port })
  }
  // Browsers share cookies across the ports of one host; each panel needs its own hostname.
  if (new Set(ENTRY_POINT_ORDER.map(name => new URL(entryPoints[name].publicOrigin).hostname)).size !== ENTRY_POINT_ORDER.length) {
    fail('PRECONDITION_FAILED', 'the xPanel, xWHM and xMail origins must use three distinct hostnames')
  }
  return { host, entryPoints: Object.freeze(entryPoints) }
}

/**
 * One unprivileged process owns one SQLite handle, state store and agent client.
 * Three immutable applications listen privately behind independent HTTPS ingress servers.
 * Public TLS is terminated by the configured ingress, never by these HTTP listeners.
 */
export const startPanelEntrypoints = async (opts: PanelEntrypointsOptions = {}) => {
  const mfaRuntimePolicy = captureMfaRuntimePolicy()
  const catalogProvider = createQualifiedCatalogProvider(opts.acceptance)
  const { host, entryPoints } = resolvePanelEntrypoints(opts)
  if (!opts.agentApp && ENTRY_POINT_ORDER.some(name => entryPoints[name].port !== ENTRY_POINT_ENV[name].defaultPort)) {
    fail('PRECONDITION_FAILED', 'production entrypoint listeners must use reserved ports 12083, 12087 and 12096')
  }
  if (!opts.agentApp && (process.platform !== 'linux' || process.getuid?.() === 0)) {
    fail('PRECONDITION_FAILED', 'the API must run as an unprivileged Linux service with a separate agent')
  }
  const defaultBaseDir = process.platform === 'linux' ? '/var/lib/xpanel' : '.xpanel-data'
  const dbPath = opts.dbPath ?? process.env.XPANEL_DB_PATH ?? `${defaultBaseDir}/control.db`
  const stateDir = opts.stateDir ?? process.env.XPANEL_STATE_DIR ?? `${defaultBaseDir}/state`
  const lifecycle = await prepareApiLifecycleStartup()
  let dbHandle: ReturnType<typeof createDb> | undefined
  let client: ReturnType<typeof createAgentClient> | undefined
  let alerts: ReturnType<typeof startAlertScheduler> | undefined
  let mailCerts: ReturnType<typeof startMailCertScheduler> | undefined
  let ddns: ReturnType<typeof startDdnsScheduler> | undefined
  const listeners: Awaited<ReturnType<typeof listenApiServer>>[] = []
  const cliSockets: Awaited<ReturnType<typeof listenCliApiSocket>>[] = []
  const agentSubscriptions: (() => void)[] = []
  const sockets = new Set<Socket>()
  const apps = {} as Record<EntryPoint, ReturnType<typeof createApiApp>>
  let closePromise: Promise<void> | undefined
  const close = (): Promise<void> => {
    closePromise ??= (async () => {
      // HTTP closeAllConnections does not include upgraded WebSocket connections.
      for (const socket of sockets) socket.destroy()
      const alertResults = await Promise.allSettled([Promise.resolve().then(() => alerts?.stop()), Promise.resolve().then(() => mailCerts?.stop()), Promise.resolve().then(() => ddns?.stop())])
      const listenerResults = await Promise.allSettled([...listeners, ...cliSockets].map(listener => listener.close()))
      const subscriptionResults = await Promise.allSettled(agentSubscriptions.map(async unsubscribe => unsubscribe()))
      const clientResults = await Promise.allSettled([Promise.resolve().then(() => client?.close())])
      const errors: unknown[] = [...alertResults, ...listenerResults, ...subscriptionResults, ...clientResults].flatMap(result => result.status === 'rejected' ? [result.reason] : [])
      try { await awaitLifecycleWriterDrain() } catch (error) { errors.push(error) }
      try { await dbHandle?.close() } catch (error) { errors.push(error) }
      try { await closeApiLifecycleParticipant(lifecycle.participant) } catch (error) { errors.push(error) }
      if (errors.length) throw new AggregateError(errors, 'API entrypoint shutdown requires operational inspection')
    })()
    return closePromise
  }
  try {
    if (lifecycle.quarantined) {
      for (const entryPoint of ENTRY_POINT_ORDER) {
        const app = createQuarantinedApiApp()
        apps[entryPoint] = app
        const listener = await createLifecycleBackgroundResources(() => listenApiServer(app, { port: entryPoints[entryPoint].port, host }))
        listener.server.on('connection', socket => { sockets.add(socket); socket.once('close', () => sockets.delete(socket)) })
        listeners.push(listener)
      }
      return {
        quarantined: true as const, apps: Object.freeze(apps), host, entryPoints,
        listeners: Object.freeze(Object.fromEntries(ENTRY_POINT_ORDER.map((name, index) => [name, { port: listeners[index]!.port, publicOrigin: entryPoints[name].publicOrigin }])) as Record<EntryPoint, { port: number; publicOrigin: string }>),
        close,
      }
    }
    const serverSecret = opts.serverSecret ?? await loadAgentCredentialFile(opts.serverSecretFile ?? process.env.XPANEL_SERVER_SECRET_FILE ?? '/etc/xpanel/server.secret')
    const agentToken = opts.agentToken ?? await loadAgentCredentialFile(opts.agentTokenFile ?? process.env.XPANEL_AGENT_TOKEN_FILE ?? '/etc/xpanel/agent.token')
    const ingressSecret = opts.ingressSecret ?? await loadAgentCredentialFile(opts.ingressSecretFile ?? process.env.XPANEL_INGRESS_SECRET_FILE ?? '/etc/xpanel/ingress.secret')
    if (Buffer.byteLength(ingressSecret, 'utf8') < 32) fail('PRECONDITION_FAILED', 'a protected ingress credential of at least 32 bytes is required')
    const os = opts.os ?? await detectHostOsProfile()
    // An upgrade finishing or release retention can hold EX past one lock wait: startup waits for it, it does not exit.
    const handle = await withLifecycleWriterAdmission(async () => {
      if (!opts.agentApp) await protectInstalledStateParent({ dbPath, stateDir })
      if (dbPath !== ':memory:') await mkdir(dirname(dbPath), { recursive: true, mode: 0o750 })
      await mkdir(stateDir, { recursive: true, mode: 0o750 })
      await assertStateWritable(stateDir)
      const opened = createDb(dbPath, lifecycle.managed ? { durability: 'strict' } : {})
      dbHandle = opened
      await migrate(opened.runner)
      await initializeOperationalMetadata(opened.db)
      await ensureRootPrincipal(opened.db, { ...(opts.rootPassword ? { password: opts.rootPassword } : {}) })
      return opened
    }, STARTUP_ADMISSION)
    const store = new StateStore(stateDir)
    store.registerAccountContactIndexRecovery(account => syncAccountContactIndex(handle.db, account))
    store.registerHostOperationProbe(() => hostOperationInFlight(handle.db))
    await withLifecycleWriterAdmission(async () => {
      assertNoActiveDatabaseTransaction()
      await store.getWriterLock().waitForUnlocked()
    }, STARTUP_ADMISSION)
    // Saved locale policy and uploaded catalogs apply from panel start; invalid saved state keeps the release catalogs.
    const languages = await installSavedLanguages(store.rootDir)
    if (languages.policy === 'invalid' || languages.rejected.length) console.warn(`languages: saved policy ${languages.policy}; catalogs not applied: ${languages.rejected.join(', ') || 'none'}`)
    const themePackages = await installSavedThemePackages(store.rootDir)
    if (themePackages.rejected.length) console.warn(`theme packages not installed: ${themePackages.rejected.join(', ')}`)
    if (!opts.agentApp) client = createLifecycleBackgroundResources(() => createAgentClient({ socketPath: opts.agentSocket ?? process.env.XPANEL_AGENT_SOCKET ?? '/run/xpanel/agent.sock', token: agentToken }))
    const sharedAgent = opts.agentApp ?? client!
    const agentApp: AgentApp = {
      fetch: request => sharedAgent.fetch(request),
      subscribe: callback => {
        const unsubscribe = sharedAgent.subscribe(callback)
        agentSubscriptions.push(unsubscribe)
        return unsubscribe
      },
    }
    for (const entryPoint of ENTRY_POINT_ORDER) {
      const config = entryPoints[entryPoint]
      const app = createLifecycleBackgroundResources(() => createApiApp({
        db: handle.db, store, agentApp, agentToken, os, serverSecret, mfaRuntimePolicy, catalogProvider,
        entryPoint, publicOrigin: config.publicOrigin, allowedOrigins: [config.publicOrigin], handoff: HANDOFF_ROUTES[entryPoint](entryPoints),
        ingressSecret, requireSecureCookies: true, requireOriginHeader: true,
        ...(opts.homeBaseDir ? { homeBaseDir: opts.homeBaseDir } : {}),
      }))
      apps[entryPoint] = app
      const listener = await createLifecycleBackgroundResources(() => listenApiServer(app, { port: config.port, host }))
      listener.server.on('connection', socket => {
        sockets.add(socket)
        socket.once('close', () => sockets.delete(socket))
      })
      listeners.push(listener)
    }
    const cliApi = opts.cliApi ?? (opts.agentApp ? undefined : await installedCliApiSockets())
    for (const entryPoint of cliApi ? (['xpanel', 'xwhm'] as const) : []) {
      const socketPath = join(cliApi!.socketDir, `${CLI_COMMAND[entryPoint]}.sock`)
      try {
        cliSockets.push(await createLifecycleBackgroundResources(() => listenCliApiSocket(apps[entryPoint], { socketPath, origin: entryPoints[entryPoint].publicOrigin, peerUid: cliApi!.peerUid })))
      } catch (error) {
        process.stderr.write(`xpanel-api: ${socketPath} is closed: ${error instanceof Error ? error.message : String(error)}\n`)
      }
    }
    alerts = createLifecycleBackgroundResources(() => startAlertScheduler({ db: handle.db, store, agentApp, agentToken, admit: withLifecycleWriterAdmission,
      onError: () => process.stderr.write('xpanel-api: a scheduled alert check did not complete\n') }))
    mailCerts = createLifecycleBackgroundResources(() => startMailCertScheduler({ db: handle.db, store, agentApp, agentToken, publicOrigin: entryPoints.xpanel.publicOrigin, admit: withLifecycleWriterAdmission,
      onError: part => process.stderr.write(`xpanel-api: scheduled ${part} work did not complete\n`) }))
    ddns = createLifecycleBackgroundResources(() => startDdnsScheduler({ db: handle.db, store, agentApp, agentToken, admit: withLifecycleWriterAdmission }))
    return {
      quarantined: false as const, apps: Object.freeze(apps), host, entryPoints, db: handle.db, store,
      listeners: Object.freeze(Object.fromEntries(ENTRY_POINT_ORDER.map((name, index) => [name, {
        port: listeners[index]!.port, publicOrigin: entryPoints[name].publicOrigin,
      }])) as Record<EntryPoint, { port: number; publicOrigin: string }>),
      close,
    }
  } catch (error) {
    await close().catch(() => undefined)
    throw error
  }
}

const CLI_VERBS = new Set(['status', 'reconcile', 'rollback', 'reindex', 'init-root', 'reset-password', 'disable-2fa', 'recover-provisioning', 'init-quotas', 'panel-access', 'repair-state-ownership', 'help', '--help', '-h'])

const readPasswordInput = async (): Promise<string> => {
  if (process.stdin.isTTY) {
    process.stderr.write('Enter new password (min 8 characters) and press Enter: ')
  }
  const chunks: Buffer[] = []
  let bytes = 0
  for await (const chunk of process.stdin) {
    const buffer = Buffer.from(chunk)
    bytes += buffer.byteLength
    if (bytes > 4096) fail('VALIDATION', 'password input exceeds the maximum length')
    chunks.push(buffer)
    if (process.stdin.isTTY && (buffer.includes(0x0a) || buffer.includes(0x0d))) {
      break
    }
  }
  if (process.stdin.isTTY) {
    process.stdin.pause()
    const text = Buffer.concat(chunks).toString('utf8')
    const firstLine = text.split(/\r?\n/)[0] ?? ''
    return `${firstLine}\n`
  }
  return Buffer.concat(chunks).toString('utf8')
}

const isMainModule = (): boolean => {
  try {
    const entry = fileURLToPath(import.meta.url)
    const argv = process.argv[1]
    return argv === entry || (typeof argv === 'string' && argv.length > 0 && realpathSync(argv) === realpathSync(entry))
  } catch {
    return false
  }
}

const repairStateOwnership = (stateDir: string, dbPath: string): number => {
  const targets = [stateDir, dbPath, `${dbPath}-wal`, `${dbPath}-shm`, `${dbPath}-journal`]
  for (const target of targets) {
    const result = spawnSync('chown', target === stateDir ? ['-R', 'xpanel:xpanel', target] : ['xpanel:xpanel', target], { encoding: 'utf8' })
    if (result.status !== 0 && target === stateDir) {
      process.stderr.write(`state ownership repair failed: ${result.stderr || result.error?.message || 'chown failed'}\n`)
      return result.status ?? 1
    }
  }
  process.stdout.write(`state ownership repaired for ${stateDir}\n`)
  return 0
}

/** The canonical help renderer has no database or state capability to acquire. */
const runCliHelp = (args: readonly string[]) => runCli(args, {
  get db(): never { return fail('PRECONDITION_FAILED', 'help cannot access the control database') },
  get store(): never { return fail('PRECONDITION_FAILED', 'help cannot access desired state') },
  stdout: line => process.stdout.write(`${line}\n`),
  stderr: line => process.stderr.write(`${line}\n`),
})

const cliLifecycleQuarantined = async (): Promise<{ managed: boolean; quarantined: boolean }> => {
  try {
    const managed = await isLifecycleManaged()
    return { managed, quarantined: await readLifecycleBarrier() !== null }
  } catch { return { managed: true, quarantined: true } }
}

const printQuarantinedCliStatus = async (): Promise<number> => {
  let phase = 'unavailable'
  let reference: string | null = null
  try {
    const status = await readLifecyclePublicStatus()
    if (status.active && ['pending', 'retirement_pending', 'attention'].includes(String(status.phase))) phase = String(status.phase)
    if (typeof status.reference === 'string' && /^XP-JOB-(?:[0-9]{4}-)?[0-9]{6,16}$/.test(status.reference)) reference = status.reference
  } catch { /* Unsafe lifecycle evidence is attention, never normal panel status. */ }
  process.stdout.write(`Lifecycle status: ${phase}; reference=${reference ?? 'unissued'}. Normal panel startup requires a restart after the barrier is retired.\n`)
  return 6
}

const dropCliToXpanel = (args: readonly string[]): void => {
  const result = spawnSync('runuser', ['-u', 'xpanel', '--', process.execPath, process.argv[1] ?? '', ...args], {
    stdio: 'inherit',
    env: process.env,
  })
  if (result.error || result.status === null) {
    process.stderr.write(`refusing to write panel state as root: ${result.error?.message ?? 'runuser -u xpanel failed'}\n`)
    process.exit(1)
  }
  process.exit(result.status)
}

if (isMainModule()) {
  const args = process.argv.slice(2)
  const firstArg = args[0] === 'xpanel' ? args[1] : args[0]
  if (firstArg && CLI_VERBS.has(firstArg)) {
    const invocation = classifyCliInvocation({
      platform: process.platform,
      uid: process.getuid?.(),
      command: firstArg,
      serviceUid: xpanelServiceUid(),
    })
    if (invocation === 'refuse') {
      fail('FORBIDDEN', 'administrative commands must run as the xpanel service user. Root invocations are re-executed with runuser -u xpanel.')
    }
    const executeCli = async (): Promise<number> => {
      if (invocation === 'help') return (await runCliHelp(args)).code
      const defaultPaths = process.platform === 'linux' ? '/var/lib/xpanel' : '.xpanel-data'
      if (invocation === 'repair-as-root') {
        return withLifecycleWriterAdmission(() => repairStateOwnership(process.env.XPANEL_STATE_DIR ?? `${defaultPaths}/state`, process.env.XPANEL_DB_PATH ?? `${defaultPaths}/control.db`))
      }
      if (invocation === 'drop-to-xpanel') dropCliToXpanel(args)
      // Keep CLI-created SQLite sidecars private to the same trusted daemon group.
      process.umask(0o007)
      const dbPath = process.env.XPANEL_DB_PATH ?? `${defaultPaths}/control.db`
      const stateDir = process.env.XPANEL_STATE_DIR ?? `${defaultPaths}/state`
      const lifecycle = await cliLifecycleQuarantined()
      if (firstArg === 'status' && lifecycle.quarantined) return printQuarantinedCliStatus()
      return withLifecycleWriterAdmission(async () => {
        await protectInstalledStateParent({ dbPath, stateDir })
        const dbHandle = createDb(dbPath, lifecycle.managed ? { durability: 'strict' } : {})
        let client: ReturnType<typeof createAgentClient> | undefined
        try {
          await migrate(dbHandle.runner)
          await initializeOperationalMetadata(dbHandle.db)
          const store = new StateStore(stateDir)
          store.registerAccountContactIndexRecovery(account => syncAccountContactIndex(dbHandle.db, account))
          assertNoActiveDatabaseTransaction()
          await store.getWriterLock().waitForUnlocked()
          const requiresAgent = firstArg === 'reconcile' || firstArg === 'rollback' || firstArg === 'init-quotas'
          const agentToken = requiresAgent ? await loadAgentCredentialFile(process.env.XPANEL_AGENT_TOKEN_FILE ?? '/etc/xpanel/agent.token') : undefined
          if (agentToken) client = createAgentClient({ socketPath: process.env.XPANEL_AGENT_SOCKET ?? '/run/xpanel/agent.sock', token: agentToken })
          return (await runCli(args, {
            db: dbHandle.db,
            store,
            ...(client && agentToken ? { agentApp: client, agentToken } : {}),
            readPassword: readPasswordInput,
            stdout: line => process.stdout.write(`${line}\n`),
            stderr: line => process.stderr.write(`${line}\n`),
          })).code
        } finally {
          client?.close()
          await dbHandle.close()
        }
      })
    }
    executeCli()
      .then(code => { process.exitCode = code })
      .catch(error => {
        process.stderr.write(`${error instanceof Error ? error.message : String(error)}\n`)
        process.exitCode = 1
      })
  } else {
    // Operator-reviewed capability evidence; without the file no tool is accepted, and an untrusted or invalid one stops startup.
    Promise.resolve().then(() => { const acceptance = loadTrustedAcceptanceConfig(); return startPanelEntrypoints(acceptance ? { acceptance } : {}) })
      .then((srv) => {
        for (const entryPoint of ENTRY_POINT_ORDER) {
          const listener = srv.listeners[entryPoint]
          process.stdout.write(`${entryPoint}: private HTTP listener ${srv.host}:${listener.port}; public HTTPS ingress required at ${listener.publicOrigin}\n`)
        }
        const shutdown = () => {
          srv.close().finally(() => process.exit(0))
        }
        process.once('SIGINT', shutdown)
        process.once('SIGTERM', shutdown)
      })
      .catch((err) => {
        process.stderr.write(`xpanel-api fatal error: ${err instanceof Error ? err.message : String(err)}\n`)
        process.exit(1)
      })
  }
}
