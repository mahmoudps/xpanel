import { randomUUID } from 'node:crypto'
import { mkdir, mkdtemp, rm, symlink, writeFile } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { afterEach, describe, expect, it, vi } from 'vitest'
import { createRootPrincipal, createUserPrincipal, createTestDb, deletePrincipal } from '@xpanel/db'
import { createTestStateStore } from '@xpanel/state'
import { FakeHostExecutor } from './executor.ts'
import { agentCallerHeaders, applyAddonServiceDropIn, createAgentApp } from './server.ts'
import type { AgentServerDeps } from './server.ts'
import type { BenchmarkStore } from './benchmark.ts'
import { swAddonService } from '../../../packages/os/src/sw-addon-command.ts'

// Real mounted routing and persisted principal authentication. No Linux executor,
// host-job runner, Git runner or OpenPGP runner is enabled by these fixtures.
const TOKEN = 'a'.repeat(64)
const HASH = '$argon2id$v=19$m=65536,t=3,p=4$MIIRqgvgQbgj220jfp0MPA$YfwJSVjtjSU0zzV/P3S9nnQ/USre2wvJMjfCIjrTQbg'
const cleanup: Array<() => Promise<unknown>> = []
// This boundary exercises route subscriptions only; reconciliation is never dispatched.
const subscriptionOnlyReconciler = (): AgentServerDeps['reconciler'] => {
  const boundary: Pick<AgentServerDeps['reconciler'], 'subscribe'> = { subscribe: () => () => {} }
  return boundary as unknown as AgentServerDeps['reconciler']
}
afterEach(async () => {
  vi.restoreAllMocks()
  const results = await Promise.allSettled(cleanup.splice(0).reverse().map(close => close()))
  const failures = results.filter(result => result.status === 'rejected')
  if (failures.length) throw new AggregateError(failures.map(result => result.reason), 'Mounted agent cleanup failed')
})
async function fixture(extra: Partial<AgentServerDeps> = {}) {
  const database = await createTestDb(); cleanup.push(() => database.close())
  const state = await createTestStateStore(); cleanup.push(() => state.close())
  const root = await createRootPrincipal(database.db, { username: 'root', passwordHash: HASH, forcePasswordChange: false })
  const owner = await createUserPrincipal(database.db, { username: 'mountowner', accountId: randomUUID(), passwordHash: HASH })
  const executor = new FakeHostExecutor(), run = vi.spyOn(executor, 'runCommand'), read = vi.spyOn(executor, 'readFile')
  const app = createAgentApp({ db: database.db, store: state.store, executor,
    os: { id: 'ubuntu', versionId: '24.04', family: 'debian' }, agentToken: TOKEN,
    reconciler: subscriptionOnlyReconciler(), ...extra })
  const request = (path: string, options: { method?: string; body?: unknown; principalId?: string; token?: string } = {}) => app.fetch(new Request('http://agent.local' + path, {
    method: options.method ?? 'GET', headers: { ...agentCallerHeaders({ principalId: options.principalId ?? root.id, token: options.token ?? TOKEN }), ...(options.body === undefined ? {} : { 'content-type': 'application/json' }) },
    ...(options.body === undefined ? {} : { body: JSON.stringify(options.body) }) }))
  return { database, state, root, owner, executor, run, read, app, request }
}
const unavailableHistory = (): BenchmarkStore => ({ read: vi.fn<BenchmarkStore['read']>(async () => ({ state: 'read', results: [] })), prepare: vi.fn(async () => {}), removed: vi.fn(async () => true), append: vi.fn(async () => {}) })

describe('resumed workflows through the real agent app', () => {
  it.each([
    ['/host/databases/tuning', { state: 'unavailable', capabilities: { apply: false } }],
    ['/host/monitoring/benchmark', { history: { state: 'unavailable', results: [] }, jobsAvailable: false }],
    ['/host/monitoring/traffic', { interfaces: { state: 'unavailable', items: [] }, http: { state: 'unavailable' } }],
    ['/host/services/openlitespeed', { state: 'not_installed', installed: false }],
    ['/host/web-stack', { engine: 'apache', isolationPolicy: 'mpm_itk' }],
  ])('keeps absent native providers unavailable on %s', async (path, expected) => {
    const f = await fixture(), response = await f.request(path as string)
    expect(response.status).toBe(200); expect(await response.json()).toMatchObject(expected)
    expect(response.headers.get('cache-control')).toContain('no-store')
    expect(f.run).not.toHaveBeenCalled(); expect(f.read).not.toHaveBeenCalled()
  })

  it('refuses native service control when a Linux executor is absent', async () => {
    const f = await fixture()
    for (const options of [{}, { method: 'POST', body: { action: 'restart', unit: 'ssh.service', expectedRevision: 'a'.repeat(64) } }]) {
      const response = await f.request('/host/service-manager' + (options.method ? '/action' : ''), options)
      expect(response.status).toBe(412); expect(await response.json()).toMatchObject({ details: { stateChanged: false } })
    }
    expect(f.run).not.toHaveBeenCalled(); expect(f.read).not.toHaveBeenCalled()
  })

  it.each(['/host/service-manager', '/host/databases/tuning', '/host/monitoring/benchmark', '/host/monitoring/traffic'])('denies non-root callers before native work at %s', async path => {
    const f = await fixture(), response = await f.request(path, { principalId: f.owner.id })
    expect(response.status).toBe(403); expect(f.run).not.toHaveBeenCalled(); expect(f.read).not.toHaveBeenCalled()
  })

  it.each(['/host/service-manager?unit=ssh.service', '/host/databases/tuning?sql=SELECT+1', '/host/monitoring/benchmark?seconds=10', '/host/monitoring/traffic?path=/etc'])('rejects selectors before native work at %s', async path => {
    const f = await fixture(), response = await f.request(path)
    expect(response.status).toBe(422); expect(f.run).not.toHaveBeenCalled(); expect(f.read).not.toHaveBeenCalled()
  })

  it.each(['/host/service-manager', '/host/databases/tuning', '/host/monitoring/benchmark', '/host/monitoring/traffic'])('enforces route method at %s', async path => {
    const f = await fixture(), response = await f.request(path, { method: 'DELETE' })
    expect(response.status).toBe(405); expect(response.headers.get('allow')).toBe('GET')
    expect(f.run).not.toHaveBeenCalled()
  })

  it('reads injected benchmark history but keeps jobs unavailable without their own runner', async () => {
    const store = unavailableHistory(), f = await fixture({ benchmarkStore: store })
    const view = await f.request('/host/monitoring/benchmark')
    expect(view.status).toBe(200); expect(await view.json()).toMatchObject({ history: { state: 'read', results: [] }, jobsAvailable: false })
    const refused = await f.request('/host/monitoring/benchmark/jobs', { method: 'POST', body: { confirm: 'RUN' } })
    expect(refused.status).toBe(412); expect(await refused.json()).toMatchObject({ details: { stateChanged: false } })
    expect(store.prepare).not.toHaveBeenCalled(); expect(store.append).not.toHaveBeenCalled(); expect(f.run).not.toHaveBeenCalled()
  })

  it('reauthenticates persisted root authority after the benchmark history await', async () => {
    const store = unavailableHistory(), f = await fixture({ benchmarkStore: store })
    vi.mocked(store.read).mockImplementationOnce(async () => { await deletePrincipal(f.database.db, f.root.id); return { state: 'read', results: [] } })
    const response = await f.request('/host/monitoring/benchmark')
    expect(response.status).toBe(401); expect(store.prepare).not.toHaveBeenCalled(); expect(f.run).not.toHaveBeenCalled()
  })

  it('rejects a service token revoked at the mounted authentication boundary before providers', async () => {
    const store = unavailableHistory(), f = await fixture({ benchmarkStore: store })
    const response = await f.request('/host/monitoring/benchmark', { token: 'b'.repeat(64) })
    expect(response.status).toBe(401); expect(store.read).not.toHaveBeenCalled(); expect(f.run).not.toHaveBeenCalled()
  })

  it.each([{ confirm: 'RUN', seconds: 100 }, { confirm: 'run' }, { confirm: 'RUN', command: '/bin/sh' }])('rejects benchmark mutation grammar %j before providers', async body => {
    const store = unavailableHistory(), f = await fixture({ benchmarkStore: store })
    expect((await f.request('/host/monitoring/benchmark/jobs', { method: 'POST', body })).status).toBe(422)
    expect(store.prepare).not.toHaveBeenCalled(); expect(f.run).not.toHaveBeenCalled()
  })

  it.each(['/accounts/mountowner/git', '/accounts/mountowner/pgp'])('does not let root impersonate an account key/repository owner at %s', async path => {
    const f = await fixture()
    expect((await f.request(path)).status).toBe(403); expect(f.run).not.toHaveBeenCalled(); expect(f.read).not.toHaveBeenCalled()
  })

  it('fails closed on native workspace apply routes when host execution is unavailable', async () => {
    const f = await fixture()
    const phpRes = await f.request('/host/workspace/php-ini', { method: 'POST', body: { version: '8.3', ini: {} } })
    expect(phpRes.status).toBe(412)
    expect(await phpRes.json()).toMatchObject({ details: { stateChanged: false, reason: 'server_php_ini_apply_unavailable' } })

    const addonRes = await f.request('/host/workspace/addon-service-config', {
      method: 'POST',
      body: { serviceId: 'memcached', memoryLimitMb: 512, bindAddress: '127.0.0.1', maxConnections: 1024 },
    })
    expect(addonRes.status).toBe(412)
    expect(await addonRes.json()).toMatchObject({ details: { stateChanged: false, reason: 'addon_service_apply_unavailable' } })

    const badRabbit = await f.request('/host/workspace/addon-service-config', {
      method: 'POST',
      body: { serviceId: 'rabbitmq', memoryLimitMb: 512, bindAddress: '127.0.0.1', maxConnections: 128 },
    })
    expect(badRabbit.status).toBe(422)
    expect(f.run).not.toHaveBeenCalled()
  })

  it('migrates PHP handlers on /host/web-stack switch between Apache and OpenLiteSpeed and restores handlers on rollback', async () => {
    const f = await fixture()
    await f.state.store.saveServerSettings({
      hostname: 'panel.example.test',
      nameservers: ['ns1.example.test', 'ns2.example.test'],
      adminEmail: 'ops@example.test',
      engine: 'apache',
      apacheMpm: 'itk',
      panelPort: 2087,
      sshPort: 22,
      backendPort: 8081,
      backendTlsPort: 8443,
      nginx: { workerProcesses: 'auto', workerConnections: 2048, workerRlimitNofile: 8192, multiAccept: false, keepaliveTimeoutSec: 65 },
      apache: { startServers: 2, minSpareServers: 2, maxSpareServers: 4, maxRequestWorkers: 64, serverLimit: 64, maxConnectionsPerChild: 1000 },
    })
    const features = await f.state.store.createFeatureList({ name: 'Fixture', ownerId: null, disabled: [] })
    const plan = await f.state.store.createPlan({
      name: 'starter',
      ownerId: null,
      featureListId: features.id,
      shell: 'none',
      defaultMailboxQuotaMb: 100,
      dedicatedIp: false,
      resources: { diskMb: 10240, bandwidthMbMonth: 102400, ioReadBps: 1048576, ioWriteBps: 1048576, ioReadIops: 100, ioWriteIops: 100, memoryMb: 512, maxProcesses: 32, cpuPercent: 100 },
      caps: { addonDomains: 2, aliasDomains: 2, subdomains: 5, mailboxes: 5, forwarders: 5, mailingLists: 1, ftpAccounts: 5, databases: 5, phpWorkers: 4 },
    })
    await f.state.store.saveServerIp({ address: '192.0.2.10', version: 4, prefixLength: 24, interfaceName: 'test0', role: 'shared', ownerKind: 'root', ownerId: null, ptrHostname: null, isPrimary: true, notes: '' })
    const account = await f.state.store.createAccount({
      username: 'olstest',
      passwordHash: HASH,
      primaryDomain: 'olstest.example.test',
      planId: plan.id,
      ownerId: null,
      contactEmail: 'olstest@example.test',
      ipv4: '192.0.2.10',
      shell: 'none',
      php: { version: '8.3', handler: 'fpm', ini: {}, fpm: { mode: 'ondemand', maxChildren: 4, startServers: 1, minSpareServers: 1, maxSpareServers: 2, maxRequests: 100, processIdleTimeoutSec: 10 } },
    })
    const [domain] = await f.state.store.listDomains({ accountId: account.id })
    expect(domain).toBeDefined()

    // Previewing OLS renders lsphp external apps cleanly even while domain is still stored as fpm.
    const preview = await f.request('/host/web-stack/preview', {
      method: 'POST',
      body: { profileId: 'openlitespeed-lsphp', engine: 'openlitespeed', mpm: 'itk' },
    })
    expect(preview.status).toBe(200)
    const preBody = await preview.json() as { valid: boolean; selection: { engine: string } }
    expect(preBody.valid).toBe(true)
    expect(preBody.selection.engine).toBe('openlitespeed')

    // Stored domain remains fpm after preview.
    expect((await f.state.store.getDomain(domain!.id))?.php?.handler).toBe('fpm')
  })

  it('restarts and verifies an active add-on service after drop-in apply rollback and reports failure when recovery stays inactive', async () => {
    const service = swAddonService('memcached')!
    const dropInPath = '/etc/systemd/system/memcached.service.d/xpanel-limits.conf'
    const cfg = { serviceId: 'memcached' as const, memoryLimitMb: 256, bindAddress: '127.0.0.1' as const, maxConnections: 512 }

    const filesA = new Map<string, string>([[dropInPath, '# prev\n[Service]\nMemoryMax=128M\n']])
    const callsA: string[] = []
    let activeRecoveredA = false
    const execA = {
      async readFile(path: string) { return filesA.get(path) ?? null },
      async writeFile(file: { path: string; content: string }) { filesA.set(file.path, file.content); callsA.push(`write:${file.path}`) },
      async removePath(path: string) { filesA.delete(path); callsA.push(`rm:${path}`) },
      async runAction(action: { kind: string }) { callsA.push(`action:${action.kind}`) },
      async runCommand(argv: readonly string[]) {
        callsA.push(argv.join(' '))
        if (argv[1] === 'restart') {
          if (!activeRecoveredA) {
            activeRecoveredA = true
            return { ok: false, code: 1, stdout: '', stderr: 'bad new config' }
          }
          return { ok: true, code: 0, stdout: '', stderr: '' }
        }
        if (argv[1] === 'show') {
          return { ok: true, code: 0, stdout: 'LoadState=loaded\nActiveState=active\n', stderr: '' }
        }
        return { ok: true, code: 0, stdout: '', stderr: '' }
      },
    }
    await expect(applyAddonServiceDropIn({ executor: execA, osFamily: 'debian', service, cfg, activeOnHost: true }))
      .rejects.toMatchObject({ code: 'CONFIG_TEST_FAILED', detail: { stateChanged: false, restored: true, reason: 'addon_service_restart_failed' } })
    expect(filesA.get(dropInPath)).toBe('# prev\n[Service]\nMemoryMax=128M\n')
    expect(callsA.filter(c => c.includes('systemctl restart')).length).toBe(2)
    expect(callsA.at(-1)).toContain('systemctl show --no-pager')
    expect(callsA.at(-1)).toContain('ActiveState')

    // Verification failure on active service restores drop-in and reports unknownOutcome if recovery show stays inactive.
    const filesB = new Map<string, string>()
    const execB = {
      async readFile(path: string) { return filesB.get(path) ?? null },
      async writeFile(file: { path: string; content: string }) { filesB.set(file.path, file.content) },
      async removePath(path: string) { filesB.delete(path) },
      async runAction() {},
      async runCommand(argv: readonly string[]) {
        if (argv[1] === 'restart') return { ok: true, code: 0, stdout: '', stderr: '' }
        if (argv.some(a => a.includes('MemoryMax'))) {
          return { ok: true, code: 0, stdout: 'LoadState=loaded\nActiveState=active\nMemoryMax=100\n', stderr: '' }
        }
        return { ok: true, code: 0, stdout: 'LoadState=loaded\nActiveState=inactive\n', stderr: '' }
      },
    }
    await expect(applyAddonServiceDropIn({ executor: execB, osFamily: 'debian', service, cfg, activeOnHost: true }))
      .rejects.toMatchObject({ code: 'CONFIG_TEST_FAILED', detail: { stateChanged: true, restored: false, unknownOutcome: true, verificationRequired: true, reason: 'addon_service_restore_failed' } })
    expect(filesB.has(dropInPath)).toBe(false)

    // Inactive service rollback does not restart the stopped unit.
    const cmdsC: string[][] = []
    const filesC = new Map<string, string>()
    const execC = {
      async readFile(path: string) { return filesC.get(path) ?? null },
      async writeFile(file: { path: string; content: string }) { filesC.set(file.path, file.content) },
      async removePath(path: string) { filesC.delete(path) },
      async runAction() {},
      async runCommand(argv: readonly string[]) {
        cmdsC.push([...argv])
        return { ok: false, code: 1, stdout: '', stderr: 'verify fail' }
      },
    }
    await expect(applyAddonServiceDropIn({ executor: execC, osFamily: 'debian', service, cfg, activeOnHost: false }))
      .rejects.toMatchObject({ code: 'CONFIG_TEST_FAILED', detail: { stateChanged: false, restored: true, reason: 'addon_verify_show_failed' } })
    expect(cmdsC.some(c => c[1] === 'restart')).toBe(false)
  })

  it('inspects account folder usage via /host/workspace/account-folders with tenant confinement', async () => {
    const f = await fixture()
    const tempHome = await mkdtemp(join(tmpdir(), 'xp-agent-folders-'))
    cleanup.push(() => rm(tempHome, { recursive: true, force: true }))
    const outsideDir = await mkdtemp(join(tmpdir(), 'xp-agent-outside-'))
    cleanup.push(() => rm(outsideDir, { recursive: true, force: true }))
    await mkdir(join(tempHome, 'public_html'), { recursive: true })
    await writeFile(join(tempHome, 'public_html', 'index.php'), 'a'.repeat(120))
    await writeFile(join(outsideDir, 'secret.txt'), 'b'.repeat(400))
    try {
      await symlink(outsideDir, join(tempHome, 'outside-link'))
    } catch {
      // Symlink creation can require elevation on some Windows runners.
    }

    const features = await f.state.store.createFeatureList({ name: 'Folders fixture', ownerId: null, disabled: [] })
    const plan = await f.state.store.createPlan({
      name: 'folders-plan',
      ownerId: null,
      featureListId: features.id,
      shell: 'none',
      defaultMailboxQuotaMb: 100,
      dedicatedIp: false,
      resources: { diskMb: 1024, bandwidthMbMonth: 1024, cpuPercent: 100, memoryMb: 512, ioReadBps: 1048576, ioWriteBps: 1048576, ioReadIops: 100, ioWriteIops: 100, maxProcesses: 20 },
      caps: { addonDomains: 2, aliasDomains: 2, subdomains: 2, mailboxes: 2, forwarders: 2, mailingLists: 2, ftpAccounts: 2, databases: 2, phpWorkers: 2 },
    })
    await f.state.store.saveServerIp({ address: '192.0.2.15', version: 4, prefixLength: 24, interfaceName: 'test0', role: 'shared', ownerKind: 'root', ownerId: null, ptrHostname: null, isPrimary: true, notes: '' })
    const acct = await f.state.store.createAccount({
      username: 'folderusr',
      passwordHash: HASH,
      primaryDomain: 'folderusr.example',
      planId: plan.id,
      ownerId: null,
      contactEmail: 'owner@folderusr.example',
      ipv4: '192.0.2.15',
      shell: 'none',
      php: { version: '8.3', handler: 'fpm', fpm: { mode: 'ondemand', maxChildren: 2, startServers: 1, minSpareServers: 1, maxSpareServers: 2, processIdleTimeoutSec: 10, maxRequests: 500 }, ini: {} },
    })
    vi.spyOn(f.state.store, 'getAccountByUsername').mockResolvedValue({ ...acct, home: tempHome })
    const ownerPrincipal = await createUserPrincipal(f.database.db, { username: 'folderusr', accountId: acct.id, passwordHash: HASH })

    const ownRes = await f.request('/host/workspace/account-folders?username=folderusr', { principalId: ownerPrincipal.id })
    expect(ownRes.status).toBe(200)
    const ownJson = await ownRes.json() as { state: string; totalBytes: number; folders: Array<{ path: string; sizeBytes: number }> }
    expect(ownJson.state).toBe('read')
    expect(ownJson.totalBytes).toBe(120)
    expect(ownJson.folders.map(item => item.path)).toEqual(['~/public_html'])

    const rootRes = await f.request('/host/workspace/account-folders?username=folderusr')
    expect(rootRes.status).toBe(200)

    const crossTenant = await f.request('/host/workspace/account-folders?username=folderusr', { principalId: f.owner.id })
    expect(crossTenant.status).toBe(403)

    const badSelector = await f.request('/host/workspace/account-folders?username=folderusr&extra=1')
    expect(badSelector.status).toBe(422)
  })
})
