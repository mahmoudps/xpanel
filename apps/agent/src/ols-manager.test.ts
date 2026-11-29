import { mkdtemp, rm } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import type { OsProfile, ServerSettings } from '@xpanel/core'
import { profileFor } from '@xpanel/os'
import { createTestStateStore } from '@xpanel/state'
import {
  handleOlsManagerRoute,
  mergeOlsConfigWithOverride,
  readDesiredOlsConfig,
  validateOlsConfigText,
  type OlsHostFs,
  type OlsRouteDeps,
} from './ols-manager.ts'
import { compileDesiredGeneration } from './reconciler.ts'

const osProfile: OsProfile = profileFor('ID=ubuntu\nVERSION_ID=24.04')
const readJson = async (res: Response | null): Promise<Record<string, any>> => res!.json() as Promise<Record<string, any>>

const baseSettings: ServerSettings = {
  hostname: 'host.example.test',
  nameservers: ['ns1.example.test'],
  adminEmail: 'root@example.test',
  engine: 'openlitespeed',
  apacheMpm: 'itk',
  panelPort: 2087,
  sshPort: 22,
  backendPort: 8080,
  backendTlsPort: 8443,
  nginx: { workerProcesses: 'auto', workerConnections: 2048, workerRlimitNofile: 8192, multiAccept: false, keepaliveTimeoutSec: 65 },
  apache: { startServers: 2, minSpareServers: 2, maxSpareServers: 6, maxRequestWorkers: 120, serverLimit: 120, maxConnectionsPerChild: 0 },
}

let stateRoot = ''
beforeEach(async () => { stateRoot = await mkdtemp(join(tmpdir(), 'xp-ols-mgr-')) })
afterEach(async () => { await rm(stateRoot, { recursive: true, force: true }) })

function setup(opts: { installed?: boolean; failRestartOnCandidate?: boolean } = {}) {
  const installed = opts.installed ?? true
  const files = new Map<string, string>()
  if (installed) {
    files.set('/usr/local/lsws/bin/lshttpd', 'binary')
    files.set('/usr/local/lsws/bin/lswsctrl', 'script')
    files.set('/usr/local/lsws/conf/httpd_config.conf', 'useIpInProxyHeader      2\nlistener xpanel-backend {\n  address                 127.0.0.1:8080\n  secure                  0\n}\n')
    files.set('/usr/local/lsws/logs/error.log', '2026-11-27 [INFO] lshttpd ready\n')
  }
  let active = installed ? 'active' : 'inactive'
  let enabled = installed ? 'enabled' : 'disabled'
  const fs: OlsHostFs = {
    readFile: async path => files.get(path) ?? null,
    writeFile: async file => { files.set(file.path, file.content) },
    stat: async path => (files.has(path) ? { uid: 0, gid: 0, mode: 0o644 } : null),
    tail: async path => files.get(path) ?? null,
  }
  const run = vi.fn(async (argv: readonly string[]) => {
    if (argv[0] === '/usr/bin/systemctl' && argv[1] === 'show') {
      return {
        ok: true,
        code: 0,
        stdout: installed
          ? `Id=lshttpd.service\nLoadState=loaded\nActiveState=${active}\nUnitFileState=${enabled}\n`
          : 'Id=lshttpd.service\nLoadState=not-found\nActiveState=inactive\nUnitFileState=\n',
        stderr: '',
      }
    }
    if (argv[0] === '/usr/bin/systemctl') {
      const verb = argv[1]
      if (verb === 'stop') active = 'inactive'
      if (verb === 'start') active = 'active'
      if (verb === 'restart') {
        if (opts.failRestartOnCandidate && files.get('/usr/local/lsws/conf/httpd_config.conf')?.includes('badDirective')) {
          return { ok: false, code: 1, stdout: '', stderr: 'restart failed' }
        }
        active = 'active'
      }
      if (verb === 'enable') enabled = 'enabled'
      if (verb === 'disable') enabled = 'disabled'
      return { ok: true, code: 0, stdout: '', stderr: '' }
    }
    if (argv[0] === '/usr/local/lsws/bin/lswsctrl' && argv[1] === 'configtest') {
      return { ok: true, code: 0, stdout: 'OK', stderr: '' }
    }
    return { ok: true, code: 0, stdout: '', stderr: '' }
  })
  const deps: OlsRouteDeps = {
    assertRoot: async () => ({ actor: 'root' }),
    os: osProfile,
    stateRoot,
    readServerSettings: async () => ({ ...baseSettings }),
    run,
    fs,
    now: () => new Date('2026-11-27T12:00:00.000Z'),
  }
  const call = (path: string, method = 'GET', body?: unknown) =>
    handleOlsManagerRoute(
      new Request('http://agent.local' + path, {
        method,
        ...(body === undefined ? {} : { body: JSON.stringify(body), headers: { 'content-type': 'application/json' } }),
      }),
      new URL('http://agent.local' + path),
      method,
      deps,
    )
  return { deps, files, call }
}

describe('agent ols-manager', () => {
  it('reports state not_installed truthfully when lshttpd binary and unit are absent', async () => {
    const h = setup({ installed: false })
    const res = await h.call('/host/services/openlitespeed')
    const view = await readJson(res)
    expect(view.installed).toBe(false)
    expect(view.state).toBe('not_installed')
    expect(view.active).toBeNull()
    expect(view.renderedReference).toContain('useIpInProxyHeader')
    await expect(h.call('/host/services/openlitespeed/action', 'POST', { action: 'restart' })).rejects.toMatchObject({
      code: 'PRECONDITION_FAILED',
      detail: { stateChanged: false, reason: 'openlitespeed_not_installed' },
    })
  })

  it('rejects shell metacharacters and unsafe include directives in httpd_config.conf', () => {
    expect(() => validateOlsConfigText('serverName $(whoami)\n')).toThrowError(
      expect.objectContaining({ code: 'VALIDATION', detail: expect.objectContaining({ reason: 'unsafe_ols_directive' }) }),
    )
    expect(() => validateOlsConfigText('serverName host; rm -rf /\n')).toThrowError(
      expect.objectContaining({ code: 'VALIDATION', detail: expect.objectContaining({ reason: 'unsafe_ols_directive' }) }),
    )
    expect(() => validateOlsConfigText('include /etc/passwd\n')).toThrowError(
      expect.objectContaining({ code: 'VALIDATION', detail: expect.objectContaining({ reason: 'unsafe_ols_include' }) }),
    )
    expect(() => validateOlsConfigText('include /usr/local/lsws/conf/../../etc/shadow.conf\n')).toThrowError(
      expect.objectContaining({ code: 'VALIDATION', detail: expect.objectContaining({ reason: 'unsafe_ols_include' }) }),
    )
    expect(validateOlsConfigText('include /usr/local/lsws/conf/vhosts/site.conf\nlistener xpanel-backend {\n  address 127.0.0.1:8080\n}\n').valid).toBe(true)
  })

  it('controls lshttpd service actions, applies config with backup, rolls back on restart failure, and supports explicit rollback', async () => {
    const h = setup({ failRestartOnCandidate: true })
    const initial = await readJson(await h.call('/host/services/openlitespeed'))
    expect(initial.state).toBe('active')

    const stopped = await readJson(await h.call('/host/services/openlitespeed/action', 'POST', { action: 'stop' }))
    expect(stopped.state).toBe('inactive')
    const started = await readJson(await h.call('/host/services/openlitespeed/action', 'POST', { action: 'start' }))
    expect(started.state).toBe('active')

    const preview = await readJson(await h.call('/host/services/openlitespeed/config/preview', 'POST', { generateBase: true }))
    expect(preview.valid).toBe(true)
    expect(preview.renderedText).toContain('listener xpanel-backend')

    const originalConf = h.files.get('/usr/local/lsws/conf/httpd_config.conf')!
    await expect(
      h.call('/host/services/openlitespeed/config/apply', 'POST', { text: 'badDirective 1\n', expectedRevision: initial.revision }),
    ).rejects.toMatchObject({
      code: 'CONFIG_TEST_FAILED',
      detail: { stateChanged: false, restored: true, reason: 'openlitespeed_config_rejected' },
    })
    expect(h.files.get('/usr/local/lsws/conf/httpd_config.conf')).toBe(originalConf)

    const validNext = `${originalConf}tuning {\n  maxConnections 500\n}\n`
    const applied = await readJson(await h.call('/host/services/openlitespeed/config/apply', 'POST', { text: validNext, expectedRevision: initial.revision }))
    expect(applied.applied).toBe(true)
    expect(h.files.get('/usr/local/lsws/conf/httpd_config.conf')).toBe(validNext)

    const rolled = await readJson(await h.call('/host/services/openlitespeed/config/rollback', 'POST', { backupId: applied.backupId, expectedRevision: applied.revision }))
    expect(rolled.rolledBack).toBe(true)
    expect(h.files.get('/usr/local/lsws/conf/httpd_config.conf')).toBe(originalConf)
  })

  it('persists OLS edits in desired state and preserves them across reconciler account compilations', async () => {
    const storeFixture = await createTestStateStore()
    try {
      await storeFixture.store.saveServerSettings(baseSettings)
      const features = await storeFixture.store.createFeatureList({ name: 'OLS fixture', ownerId: null, disabled: [] })
      const plan = await storeFixture.store.createPlan({
        name: 'ols-starter',
        ownerId: null,
        featureListId: features.id,
        shell: 'none',
        defaultMailboxQuotaMb: 100,
        dedicatedIp: false,
        resources: { diskMb: 2048, bandwidthMbMonth: 10240, ioReadBps: 1048576, ioWriteBps: 1048576, ioReadIops: 100, ioWriteIops: 100, memoryMb: 512, maxProcesses: 50, cpuPercent: 100 },
        caps: { addonDomains: 5, aliasDomains: 5, subdomains: 5, mailboxes: 5, forwarders: 5, mailingLists: 5, ftpAccounts: 5, databases: 5, phpWorkers: 4 },
      })
      await storeFixture.store.saveServerIp({ address: '192.0.2.10', version: 4, prefixLength: 24, interfaceName: 'test0', role: 'shared', ownerKind: 'root', ownerId: null, ptrHostname: null, isPrimary: true, notes: '' })
      const phpCfg = { version: '8.3', handler: 'lsphp' as const, fpm: { mode: 'ondemand' as const, maxChildren: 4, startServers: 1, minSpareServers: 1, maxSpareServers: 2, processIdleTimeoutSec: 10, maxRequests: 500 }, ini: {} }
      const account = await storeFixture.store.createAccount({
        username: 'olsacct',
        passwordHash: '$argon2id$v=19$m=65536,t=3,p=4$MIIRqgvgQbgj220jfp0MPA$YfwJSVjtjSU0zzV/P3S9nnQ/USre2wvJMjfCIjrTQbg',
        primaryDomain: 'olsacct.example',
        planId: plan.id,
        ownerId: null,
        contactEmail: 'owner@olsacct.example',
        ipv4: '192.0.2.10',
        shell: 'none',
        php: phpCfg,
      })

      const files = new Map<string, string>([
        ['/usr/local/lsws/bin/lshttpd', 'binary'],
        ['/usr/local/lsws/bin/lswsctrl', 'script'],
        ['/usr/local/lsws/conf/httpd_config.conf', 'useIpInProxyHeader      2\n'],
      ])
      const reconcileMock = vi.fn(async () => {
        const snapshot = await storeFixture.store.readSnapshot()
        const olsConfigOverride = await readDesiredOlsConfig(storeFixture.store.rootDir, osProfile.paths.olsRoot)
        const compiled = compileDesiredGeneration(snapshot, { os: osProfile, olsConfigOverride })
        const rendered = compiled.files.find(f => f.path === '/usr/local/lsws/conf/httpd_config.conf')
        if (rendered) files.set(rendered.path, rendered.content)
        return { status: 'applied' }
      })
      const deps: OlsRouteDeps = {
        assertRoot: async () => ({ actor: 'root' }),
        os: osProfile,
        stateRoot: storeFixture.store.rootDir,
        readServerSettings: () => storeFixture.store.getServerSettings(),
        reconcile: reconcileMock,
        run: async argv => {
          if (argv[0] === '/usr/bin/systemctl' && argv[1] === 'show') {
            return { ok: true, code: 0, stdout: 'Id=lshttpd.service\nLoadState=loaded\nActiveState=active\nUnitFileState=enabled\n', stderr: '' }
          }
          return { ok: true, code: 0, stdout: '', stderr: '' }
        },
        fs: {
          readFile: async path => files.get(path) ?? null,
          writeFile: async file => { files.set(file.path, file.content) },
          stat: async path => (files.has(path) ? { uid: 0, gid: 0, mode: 0o644 } : null),
          tail: async () => null,
        },
        now: () => new Date('2026-11-29T04:00:00.000Z'),
      }

      const edited = 'useIpInProxyHeader      2\ntuning {\n  maxConnections        500\n}\n'
      const applied = await readJson(await handleOlsManagerRoute(
        new Request('http://agent.local/host/services/openlitespeed/config/apply', {
          method: 'POST',
          headers: { 'content-type': 'application/json' },
          body: JSON.stringify({ text: edited }),
        }),
        new URL('http://agent.local/host/services/openlitespeed/config/apply'),
        'POST',
        deps,
      ))
      expect(applied.applied).toBe(true)
      expect(reconcileMock).toHaveBeenCalledTimes(1)
      expect(await readDesiredOlsConfig(storeFixture.store.rootDir, osProfile.paths.olsRoot)).toBe(edited)
      const afterReconcile = files.get('/usr/local/lsws/conf/httpd_config.conf')!
      expect(afterReconcile).toContain('tuning {\n  maxConnections        500\n}')
      expect(afterReconcile).toContain('virtualhost olsacct.example')

      // Adding an unrelated domain still keeps operator tuning and stays idempotent on repeated merges.
      await storeFixture.store.createDomain({
        accountId: account.id,
        name: 'second.olsacct.example',
        kind: 'addon',
        parentId: null,
        docRoot: '/home/olsacct/second',
        siteType: 'php',
        upstream: null,
        redirect: null,
        php: phpCfg,
        wildcard: false,
        certificateId: null,
        suspended: false,
        expiresAt: null,
        pathQuotaMb: 'unlimited',
      })
      const snapshot2 = await storeFixture.store.readSnapshot()
      const override2 = await readDesiredOlsConfig(storeFixture.store.rootDir, osProfile.paths.olsRoot)
      const compiled2 = compileDesiredGeneration(snapshot2, { os: osProfile, olsConfigOverride: override2 })
      const rendered2 = compiled2.files.find(f => f.path === '/usr/local/lsws/conf/httpd_config.conf')!.content
      expect(rendered2).toContain('tuning {\n  maxConnections        500\n}')
      expect(rendered2).toContain('virtualhost second.olsacct.example')

      const remerged = mergeOlsConfigWithOverride(rendered2, { listener: 'listener xpanel-backend {\n  address 127.0.0.1:8080\n}', accountServers: ['# Managed by xPanel: account x'] })
      expect(remerged.match(/# BEGIN xPanel managed OpenLiteSpeed/g)?.length).toBe(1)

      const rolled = await readJson(await handleOlsManagerRoute(
        new Request('http://agent.local/host/services/openlitespeed/config/rollback', {
          method: 'POST',
          headers: { 'content-type': 'application/json' },
          body: JSON.stringify({ backupId: applied.backupId, expectedRevision: applied.revision }),
        }),
        new URL('http://agent.local/host/services/openlitespeed/config/rollback'),
        'POST',
        deps,
      ))
      expect(rolled.rolledBack).toBe(true)
      expect(await readDesiredOlsConfig(storeFixture.store.rootDir, osProfile.paths.olsRoot)).toBe('useIpInProxyHeader      2\n')
      expect(files.get('/usr/local/lsws/conf/httpd_config.conf')).not.toContain('maxConnections        500')
    } finally {
      await storeFixture.close()
    }
  })
})
