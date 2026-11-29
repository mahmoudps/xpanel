import { mkdtemp, rm } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import type { OsProfile, ServerSettings } from '@xpanel/core'
import { createRootPrincipal, createTestDb } from '@xpanel/db'
import { profileFor } from '@xpanel/os'
import { createTestStateStore } from '@xpanel/state'
import { FakeHostExecutor } from './executor.ts'
import { compileDesiredGeneration, HostReconciler } from './reconciler.ts'
import { migrateWebStackSettingsWithDomains, renderOlsServerConfigSnapshot } from './server.ts'
import { handleWebStackRoute, validateWebStackSelection, type WebStackHostFs, type WebStackRouteDeps } from './web-stack-builder.ts'

const osProfile: OsProfile = profileFor('ID=ubuntu\nVERSION_ID=24.04')
const readJson = async (res: Response | null): Promise<Record<string, any>> => res!.json() as Promise<Record<string, any>>

const baseSettings: ServerSettings = {
  hostname: 'host.example.test',
  nameservers: ['ns1.example.test'],
  adminEmail: 'root@example.test',
  engine: 'apache',
  apacheMpm: 'itk',
  panelPort: 2087,
  sshPort: 22,
  backendPort: 8080,
  backendTlsPort: 8443,
  nginx: { workerProcesses: 'auto', workerConnections: 2048, workerRlimitNofile: 8192, multiAccept: false, keepaliveTimeoutSec: 65 },
  apache: { startServers: 2, minSpareServers: 2, maxSpareServers: 6, maxRequestWorkers: 120, serverLimit: 120, maxConnectionsPerChild: 0 },
}

let stateRoot = ''
beforeEach(async () => { stateRoot = await mkdtemp(join(tmpdir(), 'xp-web-stack-')) })
afterEach(async () => { await rm(stateRoot, { recursive: true, force: true }) })

function setup(overrides: Partial<WebStackRouteDeps> = {}) {
  const files = new Map<string, string>([
    ['/etc/apache2/sites-enabled/000-xpanel-mpm.conf', '# old mpm\n'],
  ])
  const fs: WebStackHostFs = {
    readFile: async path => files.get(path) ?? null,
    writeFile: async file => { files.set(file.path, file.content) },
    removeFile: async path => { files.delete(path) },
    stat: async path => (files.has(path) ? { uid: 0, gid: 0, mode: 0o644 } : null),
  }
  const runCalls: string[][] = []
  const run = vi.fn(async (argv: readonly string[]) => {
    runCalls.push([...argv])
    if (argv[0] === '/usr/bin/systemctl' && argv[1] === 'show') {
      return { ok: true, code: 0, stdout: 'LoadState=loaded\nActiveState=active\n', stderr: '' }
    }
    if (argv[1] === '-M') {
      return { ok: true, code: 0, stdout: ' mpm_itk_module (shared)\n rewrite_module (shared)\n headers_module (shared)\n proxy_fcgi_module (shared)\n remoteip_module (shared)\n', stderr: '' }
    }
    if (argv[1] === '-m') {
      return { ok: true, code: 0, stdout: '[PHP Modules]\nCore\nmbstring\nintl\ngd\ncurl\nxml\nzip\npdo_mysql\nbcmath\nimagick\n[Zend Modules]\nZend OPcache\n', stderr: '' }
    }
    return { ok: true, code: 0, stdout: 'Syntax OK', stderr: '' }
  })
  const audits: unknown[] = []
  const deps: WebStackRouteDeps = {
    assertRoot: async () => ({ actor: 'root' }),
    os: osProfile,
    stateRoot,
    readServerSettings: async () => ({ ...baseSettings }),
    updateServerSettings: vi.fn(async () => undefined),
    run,
    fs,
    audit: async entry => { audits.push(entry) },
    now: () => new Date('2026-11-27T12:00:00.000Z'),
    ...overrides,
  }
  const call = (path: string, method = 'GET', body?: unknown) =>
    handleWebStackRoute(
      new Request('http://agent.local' + path, {
        method,
        ...(body === undefined ? {} : { body: JSON.stringify(body), headers: { 'content-type': 'application/json' } }),
      }),
      new URL('http://agent.local' + path),
      method,
      deps,
    )
  return { deps, files, runCalls, audits, call }
}

describe('agent web-stack-builder', () => {
  it('fails closed with 409 CONFLICT when two MPMs are selected simultaneously', async () => {
    expect(() => validateWebStackSelection({ engine: 'apache', mpms: ['itk', 'event'] })).toThrowError(
      expect.objectContaining({ code: 'CONFLICT', detail: expect.objectContaining({ stateChanged: false, reason: 'multiple_mpms_selected' }) }),
    )
    expect(() => validateWebStackSelection({ engine: 'apache', modules: ['mpm_prefork', 'mpm_worker'] })).toThrowError(
      expect.objectContaining({ code: 'CONFLICT', detail: expect.objectContaining({ stateChanged: false, reason: 'multiple_mpms_selected' }) }),
    )

    const h = setup()
    await expect(h.call('/host/web-stack/preview', 'POST', { engine: 'apache', mpms: ['itk', 'prefork'] })).rejects.toMatchObject({
      code: 'CONFLICT',
      detail: { stateChanged: false, reason: 'multiple_mpms_selected' },
    })
  })

  it('fails closed with 422 VALIDATION when prefork, event, or worker is selected without mpm_itk', async () => {
    for (const badMpm of ['prefork', 'event', 'worker', 'mpm_prefork', 'mpm_event', 'mpm_worker']) {
      expect(() => validateWebStackSelection({ engine: 'apache', mpm: badMpm })).toThrowError(
        expect.objectContaining({ code: 'VALIDATION', detail: expect.objectContaining({ stateChanged: false, reason: 'mpm_isolation_required' }) }),
      )
    }

    const h = setup()
    await expect(h.call('/host/web-stack/apply', 'POST', { engine: 'apache', mpm: 'event' })).rejects.toMatchObject({
      code: 'VALIDATION',
      detail: { stateChanged: false, reason: 'mpm_isolation_required' },
    })
    expect(h.files.get('/etc/apache2/sites-enabled/000-xpanel-mpm.conf')).toBe('# old mpm\n')
  })

  it('previews and applies an mpm_itk web-stack profile with config tests, generation backup, and audit', async () => {
    const h = setup()
    const readRes = await h.call('/host/web-stack')
    const view = await readJson(readRes)
    expect(view.isolationPolicy).toBe('mpm_itk')
    expect(view.mpmConfigPreview).toContain('mpm_itk_module')

    const previewRes = await h.call('/host/web-stack/preview', 'POST', {
      profileId: 'apache-itk-hardened',
      engine: 'apache',
      mpm: 'itk',
      modules: ['mod_rewrite', 'mod_ssl', 'mod_security2'],
      phpVersions: ['8.3', '8.4'],
    })
    const preview = await readJson(previewRes)
    expect(preview.valid).toBe(true)
    expect(preview.stateChanged).toBe(false)
    expect(preview.renderedFiles[0].content).toContain('mpm_itk_module')

    const applyRes = await h.call('/host/web-stack/apply', 'POST', {
      profileId: 'apache-itk-hardened',
      engine: 'apache',
      mpm: 'itk',
      modules: ['mod_rewrite', 'mod_ssl', 'mod_security2'],
      phpVersions: ['8.3', '8.4'],
      expectedRevision: view.revision,
    })
    const applied = await readJson(applyRes)
    expect(applied.applied).toBe(true)
    expect(applied.generationId).toBe(1)
    expect(applied.tests.nginx.ok).toBe(true)
    expect(applied.tests.apache.ok).toBe(true)
    expect(h.runCalls.some(argv => argv.includes('configtest'))).toBe(true)
    expect(h.runCalls.some(argv => argv[0] === '/usr/sbin/a2enmod' && argv[1] === 'ssl')).toBe(true)
    expect(h.runCalls.some(argv => argv[0] === '/usr/sbin/a2enmod' && argv[1] === 'security2')).toBe(true)
    expect(h.audits).toHaveLength(1)
  })

  it('fails closed when a selected PHP version or Apache module is unavailable and rolls back enabled modules on configtest failure', async () => {
    const missingPhp = setup({
      run: vi.fn(async (argv: readonly string[]) => {
        if (argv[0] === '/usr/bin/systemctl' && argv[1] === 'show') return { ok: true, code: 0, stdout: 'LoadState=loaded\nActiveState=active\n', stderr: '' }
        if (argv[1] === '-M') return { ok: true, code: 0, stdout: ' mpm_itk_module (shared)\n', stderr: '' }
        if (argv[1] === '-m') return { ok: false, code: 1, stdout: '', stderr: 'not installed' }
        return { ok: true, code: 0, stdout: 'OK', stderr: '' }
      }),
    })
    await expect(missingPhp.call('/host/web-stack/apply', 'POST', { profileId: 'apache-itk-fpm', phpVersions: ['8.3'] })).rejects.toMatchObject({
      code: 'PRECONDITION_FAILED',
      detail: { stateChanged: false, reason: 'web_stack_php_version_unavailable' },
    })

    const missingLsphp = setup({
      run: vi.fn(async (argv: readonly string[]) => {
        if (argv[0] === '/usr/bin/systemctl' && argv[1] === 'show') return { ok: true, code: 0, stdout: 'LoadState=loaded\nActiveState=active\n', stderr: '' }
        if (argv[0] === '/usr/bin/php8.3' && argv[1] === '-m') return { ok: true, code: 0, stdout: '[PHP Modules]\nmbstring\n', stderr: '' }
        if (argv[0]?.includes('lsphp83') && argv[1] === '-m') return { ok: false, code: 1, stdout: '', stderr: 'not installed' }
        return { ok: true, code: 0, stdout: 'OK', stderr: '' }
      }),
    })
    await expect(missingLsphp.call('/host/web-stack/apply', 'POST', {
      profileId: 'openlitespeed-lsphp',
      engine: 'openlitespeed',
      mpm: 'itk',
      phpVersions: ['8.3'],
    })).rejects.toMatchObject({
      code: 'PRECONDITION_FAILED',
      detail: { stateChanged: false, reason: 'web_stack_php_version_unavailable', runtime: 'lsphp' },
    })

    const missingLsphpExt = setup({
      run: vi.fn(async (argv: readonly string[]) => {
        if (argv[0] === '/usr/bin/systemctl' && argv[1] === 'show') return { ok: true, code: 0, stdout: 'LoadState=loaded\nActiveState=active\n', stderr: '' }
        if (argv[0]?.includes('lsphp83') && argv[1] === '-m') return { ok: true, code: 0, stdout: '[PHP Modules]\nmbstring\n', stderr: '' }
        return { ok: true, code: 0, stdout: 'OK', stderr: '' }
      }),
    })
    await expect(missingLsphpExt.call('/host/web-stack/apply', 'POST', {
      profileId: 'openlitespeed-lsphp',
      engine: 'openlitespeed',
      mpm: 'itk',
      phpVersions: ['8.3'],
      phpExtensions: ['mbstring', 'intl'],
    })).rejects.toMatchObject({
      code: 'PRECONDITION_FAILED',
      detail: { stateChanged: false, reason: 'web_stack_php_extension_unavailable', missingExtensions: ['intl'] },
    })

    const rollbackCalls: string[][] = []
    const badCfg = setup({
      run: vi.fn(async (argv: readonly string[]) => {
        rollbackCalls.push([...argv])
        if (argv[0] === '/usr/bin/systemctl' && argv[1] === 'show') return { ok: true, code: 0, stdout: 'LoadState=loaded\nActiveState=active\n', stderr: '' }
        if (argv[1] === '-M') return { ok: true, code: 0, stdout: ' mpm_itk_module (shared)\n', stderr: '' }
        if (argv[1] === '-m') return { ok: true, code: 0, stdout: '[PHP Modules]\nmbstring\nintl\ngd\ncurl\nxml\nzip\npdo_mysql\nopcache\n', stderr: '' }
        if (argv.includes('configtest')) return { ok: false, code: 1, stdout: '', stderr: 'AH00526: Syntax error' }
        return { ok: true, code: 0, stdout: 'OK', stderr: '' }
      }),
    })
    await expect(badCfg.call('/host/web-stack/apply', 'POST', { profileId: 'apache-itk-fpm', modules: ['mod_rewrite', 'mod_ssl'] })).rejects.toMatchObject({
      code: 'CONFIG_TEST_FAILED',
      detail: { stateChanged: false, restored: true },
    })
    expect(rollbackCalls.some(argv => argv[0] === '/usr/sbin/a2enmod' && argv[1] === 'ssl')).toBe(true)
    expect(rollbackCalls.some(argv => argv[0] === '/usr/sbin/a2dismod' && argv[1] === 'ssl')).toBe(true)
  })

  it('rolls back modified MPM configuration when apachectl configtest fails', async () => {
    const h = setup({
      run: vi.fn(async (argv: readonly string[]) => {
        if (argv[0] === '/usr/bin/systemctl' && argv[1] === 'show') {
          return { ok: true, code: 0, stdout: 'LoadState=loaded\nActiveState=active\n', stderr: '' }
        }
        if (argv[1] === '-M') {
          return { ok: true, code: 0, stdout: ' mpm_itk_module (shared)\n rewrite_module (shared)\n ssl_module (shared)\n headers_module (shared)\n proxy_fcgi_module (shared)\n remoteip_module (shared)\n', stderr: '' }
        }
        if (argv[1] === '-m') {
          return { ok: true, code: 0, stdout: '[PHP Modules]\nmbstring\nintl\ngd\ncurl\nxml\nzip\npdo_mysql\nopcache\n', stderr: '' }
        }
        if (argv.includes('configtest')) {
          return { ok: false, code: 1, stdout: '', stderr: 'AH00526: Syntax error' }
        }
        return { ok: true, code: 0, stdout: 'Syntax OK', stderr: '' }
      }),
    })
    await expect(h.call('/host/web-stack/apply', 'POST', { profileId: 'apache-itk-fpm', engine: 'apache', mpm: 'itk' })).rejects.toMatchObject({
      code: 'CONFIG_TEST_FAILED',
      detail: { stateChanged: false, restored: true, reason: 'web_stack_config_test_failed', failedTest: 'apache' },
    })
    expect(h.files.get('/etc/apache2/sites-enabled/000-xpanel-mpm.conf')).toBe('# old mpm\n')
  })

  it('preserves account virtualhosts when applying OLS, persists engine changes, and triggers reconcile', async () => {
    const olsConf = `${osProfile.paths.olsRoot}/conf/httpd_config.conf`
    const renderOlsConfig = vi.fn(async () => 'serverName host.example.test\nvirtualhost vh-alice {\n  vhRoot /home/alice\n}\n')
    const updateServerSettings = vi.fn(async () => {})
    const reconcile = vi.fn(async () => ({ status: 'applied' }))
    const h = setup({ renderOlsConfig, updateServerSettings, reconcile })
    h.files.set(olsConf, '# old ols\nvirtualhost vh-alice {\n  vhRoot /home/alice\n}\n')

    const applied = await readJson(await h.call('/host/web-stack/apply', 'POST', { profileId: 'openlitespeed-lsphp', engine: 'openlitespeed', mpm: 'itk' }))
    expect(applied.applied).toBe(true)
    expect(renderOlsConfig).toHaveBeenCalledTimes(1)
    expect(h.files.get(olsConf)).toContain('virtualhost vh-alice')
    expect(updateServerSettings).toHaveBeenCalledWith({ engine: 'openlitespeed', apacheMpm: 'itk' }, 'root')
    expect(reconcile).toHaveBeenCalledWith('root')

    const failing = setup({
      updateServerSettings,
      reconcile: vi.fn(async () => { throw new Error('reconcile_boom') }),
    })
    failing.files.set(olsConf, 'virtualhost vh-preserved {\n  vhRoot /home/bob\n}\n')
    await expect(failing.call('/host/web-stack/apply', 'POST', { profileId: 'openlitespeed-lsphp', engine: 'openlitespeed', mpm: 'itk' })).rejects.toThrow('reconcile_boom')
    expect(updateServerSettings).toHaveBeenLastCalledWith({ engine: 'apache', apacheMpm: 'itk' }, 'root')
    expect(failing.files.get(olsConf)).toContain('virtualhost vh-preserved')

    const rollbackClosure = vi.fn(async () => {})
    const rollbackOwner = setup({
      updateServerSettings: vi.fn(async () => rollbackClosure),
      reconcile: vi.fn(async () => { throw new Error('closure_rollback') }),
    })
    rollbackOwner.files.set(olsConf, 'virtualhost vh-closure {\n  vhRoot /home/alice\n}\n')
    await expect(rollbackOwner.call('/host/web-stack/apply', 'POST', { profileId: 'openlitespeed-lsphp', engine: 'openlitespeed', mpm: 'itk' })).rejects.toThrow('closure_rollback')
    expect(rollbackClosure).toHaveBeenCalledTimes(1)
  })

  it('migrates real PHP fpm domains when switching Apache <-> OLS and restores domain handlers on reconcile rollback', async () => {
    const state = await createTestStateStore()
    try {
      await state.store.saveServerSettings(baseSettings)
      const features = await state.store.createFeatureList({ name: 'Fixture', ownerId: null, disabled: [] })
      const plan = await state.store.createPlan({
        name: 'basic',
        ownerId: null,
        featureListId: features.id,
        shell: 'none',
        defaultMailboxQuotaMb: 100,
        dedicatedIp: false,
        resources: { diskMb: 5120, bandwidthMbMonth: 51200, ioReadBps: 1048576, ioWriteBps: 1048576, ioReadIops: 100, ioWriteIops: 100, memoryMb: 512, maxProcesses: 32, cpuPercent: 100 },
        caps: { addonDomains: 2, aliasDomains: 2, subdomains: 5, mailboxes: 5, forwarders: 5, mailingLists: 1, ftpAccounts: 5, databases: 5, phpWorkers: 4 },
      })
      await state.store.saveServerIp({ address: '192.0.2.10', version: 4, prefixLength: 24, interfaceName: 'test0', role: 'shared', ownerKind: 'root', ownerId: null, ptrHostname: null, isPrimary: true, notes: '' })
      const account = await state.store.createAccount({
        username: 'olsuser',
        passwordHash: '$argon2id$v=19$m=65536,t=3,p=4$c2FsdHNhbHRzYWx0$aGFzaGhhc2hoYXNoaGFzaGhhc2hoYXNo',
        primaryDomain: 'olsuser.example.test',
        planId: plan.id,
        ownerId: null,
        contactEmail: 'olsuser@example.test',
        ipv4: '192.0.2.10',
        shell: 'none',
        php: { version: '8.3', handler: 'fpm', ini: {}, fpm: { mode: 'ondemand', maxChildren: 4, startServers: 1, minSpareServers: 1, maxSpareServers: 2, maxRequests: 100, processIdleTimeoutSec: 10 } },
      })
      const [domain] = await state.store.listDomains({ accountId: account.id })
      expect(domain).toBeDefined()

      // Render OLS config directly even while stored domain is still fpm -> succeeds without ENGINE_UNAVAILABLE.
      const rendered = await renderOlsServerConfigSnapshot(state.store, osProfile, { ...baseSettings, engine: 'openlitespeed', apacheMpm: 'itk' })
      expect(rendered).toContain('extprocessor lsphp-olsuser-83')

      // Switching Apache -> OLS fails reconcile -> rollback restores BOTH engine AND domain php.handler === 'fpm'.
      const failingHarness = setup({
        readServerSettings: () => state.store.getServerSettings(),
        renderOlsConfig: next => renderOlsServerConfigSnapshot(state.store, osProfile, next),
        updateServerSettings: patch => migrateWebStackSettingsWithDomains(state.store, patch),
        reconcile: vi.fn(async () => { throw new Error('reconcile_failed_rollback') }),
      })
      failingHarness.files.set(`${osProfile.paths.olsRoot}/conf/httpd_config.conf`, '# old ols\n')
      await expect(failingHarness.call('/host/web-stack/apply', 'POST', { profileId: 'openlitespeed-lsphp', engine: 'openlitespeed', mpm: 'itk' })).rejects.toThrow('reconcile_failed_rollback')
      expect((await state.store.getServerSettings())?.engine).toBe('apache')
      expect((await state.store.getDomain(domain!.id))?.php?.handler).toBe('fpm')

      // Switching Apache -> OLS with resolved { status: 'failed' } also rolls back engine, domain handlers, and OLS config.
      const resolvedFailHarness = setup({
        readServerSettings: () => state.store.getServerSettings(),
        renderOlsConfig: next => renderOlsServerConfigSnapshot(state.store, osProfile, next),
        updateServerSettings: patch => migrateWebStackSettingsWithDomains(state.store, patch),
        reconcile: vi.fn(async () => ({ status: 'failed', failedTest: 'openlitespeed', error: 'lshttpd test failed' })),
      })
      resolvedFailHarness.files.set(`${osProfile.paths.olsRoot}/conf/httpd_config.conf`, '# old ols resolved\n')
      await expect(resolvedFailHarness.call('/host/web-stack/apply', 'POST', { profileId: 'openlitespeed-lsphp', engine: 'openlitespeed', mpm: 'itk' })).rejects.toMatchObject({
        code: 'CONFIG_TEST_FAILED',
        detail: { stateChanged: false, restored: true, reason: 'web_stack_reconcile_failed', failedTest: 'openlitespeed' },
      })
      expect((await state.store.getServerSettings())?.engine).toBe('apache')
      expect((await state.store.getDomain(domain!.id))?.php?.handler).toBe('fpm')
      expect(resolvedFailHarness.files.get(`${osProfile.paths.olsRoot}/conf/httpd_config.conf`)).toBe('# old ols resolved\n')

      // Successful apply migrates fpm -> lsphp and switches back lsphp -> fpm on revert to Apache.
      const successHarness = setup({
        readServerSettings: () => state.store.getServerSettings(),
        renderOlsConfig: next => renderOlsServerConfigSnapshot(state.store, osProfile, next),
        updateServerSettings: patch => migrateWebStackSettingsWithDomains(state.store, patch),
        reconcile: vi.fn(async () => ({ status: 'applied' })),
      })
      await expect(readJson(await successHarness.call('/host/web-stack/apply', 'POST', { profileId: 'openlitespeed-lsphp', engine: 'openlitespeed', mpm: 'itk' }))).resolves.toMatchObject({ applied: true })
      expect((await state.store.getServerSettings())?.engine).toBe('openlitespeed')
      expect((await state.store.getDomain(domain!.id))?.php?.handler).toBe('lsphp')

      // Version-matched global PHP INI overrides flow into OLS vhconf while domain overrides win.
      await state.store.updateDomain(domain!.id, {
        php: { version: '8.3', handler: 'lsphp', ini: { memory_limit: '256M' }, fpm: domain!.php!.fpm },
      })
      const olsCompiledMatch = compileDesiredGeneration(await state.store.readSnapshot(), {
        os: osProfile,
        serverPhpIni: { version: '8.3', ini: { memory_limit: '512M', upload_max_filesize: '64M' } },
      })
      const vhconf = olsCompiledMatch.files.find(file => file.path.endsWith('vhconf.conf'))?.content ?? ''
      expect(vhconf).toContain('php_value upload_max_filesize "64M"')
      expect(vhconf).toContain('php_value memory_limit "256M"')
      expect(vhconf).not.toContain('php_value memory_limit "512M"')

      const olsCompiledMismatch = compileDesiredGeneration(await state.store.readSnapshot(), {
        os: osProfile,
        serverPhpIni: { version: '8.2', ini: { upload_max_filesize: '64M' } },
      })
      const vhconfMismatch = olsCompiledMismatch.files.find(file => file.path.endsWith('vhconf.conf'))?.content ?? ''
      expect(vhconfMismatch).not.toContain('php_value upload_max_filesize "64M"')

      await expect(readJson(await successHarness.call('/host/web-stack/apply', 'POST', { profileId: 'apache-itk-fpm', engine: 'apache', mpm: 'itk' }))).resolves.toMatchObject({ applied: true })
      expect((await state.store.getServerSettings())?.engine).toBe('apache')
      expect((await state.store.getDomain(domain!.id))?.php?.handler).toBe('fpm')
    } finally {
      await state.close()
    }
  })

  it('removes newly created configuration files during rollback when no prior file existed', async () => {
    const h = setup({
      run: vi.fn(async (argv: readonly string[]) => {
        if (argv[0] === '/usr/bin/systemctl' && argv[1] === 'show') return { ok: true, code: 0, stdout: 'LoadState=loaded\nActiveState=active\n', stderr: '' }
        if (argv[1] === '-M') return { ok: true, code: 0, stdout: ' mpm_itk_module (shared)\n rewrite_module (shared)\n headers_module (shared)\n proxy_fcgi_module (shared)\n remoteip_module (shared)\n', stderr: '' }
        if (argv[1] === '-m') return { ok: true, code: 0, stdout: '[PHP Modules]\nCore\nmbstring\nintl\ngd\ncurl\nxml\nzip\npdo_mysql\nopcache\n', stderr: '' }
        if (argv.includes('configtest')) return { ok: false, code: 1, stdout: '', stderr: 'AH00526: Syntax error' }
        return { ok: true, code: 0, stdout: 'OK', stderr: '' }
      }),
    })
    h.files.delete('/etc/apache2/sites-enabled/000-xpanel-mpm.conf')
    await expect(h.call('/host/web-stack/apply', 'POST', { profileId: 'apache-itk-fpm', engine: 'apache', mpm: 'itk' })).rejects.toMatchObject({
      code: 'CONFIG_TEST_FAILED',
      detail: { stateChanged: false, restored: true, reason: 'web_stack_config_test_failed', failedTest: 'apache' },
    })
    expect(h.files.has('/etc/apache2/sites-enabled/000-xpanel-mpm.conf')).toBe(false)
  })

  it('writes per-domain PHP-FPM INI settings to each domain .user.ini without cross-domain pool leakage', async () => {
    const state = await createTestStateStore()
    try {
      await state.store.saveServerSettings({
        ...baseSettings,
        engine: 'apache',
        apacheMpm: 'itk',
      })
      const features = await state.store.createFeatureList({ name: 'Default', ownerId: null, disabled: [] })
      const plan = await state.store.createPlan({
        name: 'starter',
        ownerId: null,
        featureListId: features.id,
        shell: 'none',
        defaultMailboxQuotaMb: 100,
        dedicatedIp: false,
        resources: { diskMb: 10240, bandwidthMbMonth: 102400, ioReadBps: 1048576, ioWriteBps: 1048576, ioReadIops: 100, ioWriteIops: 100, memoryMb: 512, maxProcesses: 32, cpuPercent: 100 },
        caps: { addonDomains: 5, aliasDomains: 5, subdomains: 5, mailboxes: 5, forwarders: 5, mailingLists: 1, ftpAccounts: 5, databases: 5, phpWorkers: 4 },
      })
      await state.store.saveServerIp({ address: '192.0.2.10', version: 4, prefixLength: 24, interfaceName: 'test0', role: 'shared', ownerKind: 'root', ownerId: null, ptrHostname: null, isPrimary: true, notes: '' })
      const fpm = { mode: 'ondemand' as const, maxChildren: 4, startServers: 1, minSpareServers: 1, maxSpareServers: 2, maxRequests: 100, processIdleTimeoutSec: 10 }
      const account = await state.store.createAccount({
        username: 'multifpm',
        passwordHash: '$argon2id$v=19$m=65536,t=3,p=4$MIIRqgvgQbgj220jfp0MPA$YfwJSVjtjSU0zzV/P3S9nnQ/USre2wvJMjfCIjrTQbg',
        primaryDomain: 'one.example.test',
        planId: plan.id,
        ownerId: null,
        contactEmail: 'owner@one.example.test',
        ipv4: '192.0.2.10',
        shell: 'none',
        php: { version: '8.3', handler: 'fpm', ini: { memory_limit: '128M', allow_url_fopen: 'Off', short_open_tag: 'On' }, fpm },
      })
      const secondary = await state.store.createDomain({
        accountId: account.id,
        name: 'two.example.test',
        kind: 'addon',
        parentId: null,
        docRoot: '/home/multifpm/domains/two.example.test/public_html',
        siteType: 'php',
        upstream: null,
        redirect: null,
        site: { isolated: true },
        php: { version: '8.3', handler: 'fpm', ini: { memory_limit: '256M', display_errors: 'Off' }, fpm },
        wildcard: false,
        certificateId: null,
        suspended: false,
        expiresAt: null,
        pathQuotaMb: 'unlimited',
      })
      expect(secondary.docRoot).toContain('two.example.test')

      const compiled = compileDesiredGeneration(await state.store.readSnapshot(), {
        os: osProfile,
        serverPhpIni: { version: '8.3', ini: { upload_max_filesize: '32M', short_open_tag: 'On' } },
        svcHost: {
          tracerouteAllowed: null,
          smtpRestricted: false,
          forkBombUsers: null,
          webStatusToken: null,
          phpFpm: {
            pool: fpm,
            ini: {
              allow_url_fopen: null,
              short_open_tag: { value: 'Off', locked: true },
              log_errors: null,
              error_reporting: null,
            },
          },
          wafCustomRules: [],
          pearLibraries: {},
          webdiskTls: null,
        } as unknown as Parameters<typeof compileDesiredGeneration>[1]['svcHost'],
      })

      const pool = compiled.files.find(f => f.path.endsWith('/multifpm.pool.conf'))?.content ?? ''
      expect(pool).toContain('php_admin_flag[allow_url_fopen] = off')
      expect(pool).toContain('php_value[upload_max_filesize] = 32M')
      expect(pool).toContain('php_admin_flag[short_open_tag] = off')
      expect(pool).not.toContain('php_value[memory_limit]')
      expect(pool).not.toContain('php_value[display_errors]')

      const userIniOne = compiled.files.find(f => f.path === '/home/multifpm/public_html/.user.ini')?.content ?? ''
      expect(userIniOne).toContain('memory_limit = 128M')
      expect(userIniOne).not.toContain('allow_url_fopen')
      expect(userIniOne).not.toContain('short_open_tag')
      expect(userIniOne).not.toContain('display_errors')

      const userIniTwo = compiled.files.find(f => f.path === '/home/multifpm/domains/two.example.test/public_html/.user.ini')?.content ?? ''
      expect(userIniTwo).toContain('memory_limit = 256M')
      expect(userIniTwo).toContain('display_errors = Off')
      expect(userIniTwo).toContain('open_basedir = /home/multifpm/domains/two.example.test/public_html:/home/multifpm/tmp')
    } finally {
      await state.close()
    }
  })

  it('orders web-engine backend handoff before starting replacement and restores active previous backend on failure', async () => {
    const state = await createTestStateStore()
    const db = await createTestDb()
    try {
      await createRootPrincipal(db.db, {
        username: 'root',
        passwordHash: '$argon2id$v=19$m=65536,t=3,p=4$MIIRqgvgQbgj220jfp0MPA$YfwJSVjtjSU0zzV/P3S9nnQ/USre2wvJMjfCIjrTQbg',
      })
      await state.store.saveServerSettings({ ...baseSettings, engine: 'apache', apacheMpm: 'itk' })
      const snapApache = await state.store.readSnapshot()
      const genApache = compileDesiredGeneration(snapApache, { os: osProfile })
      const apacheIdx = (verb: string, unit: string) => genApache.postActions.findIndex(a => a.kind === 'systemd' && a.verb === verb && a.unit === unit)
      expect(apacheIdx('stop', 'lshttpd')).toBeGreaterThanOrEqual(0)
      expect(apacheIdx('disable', 'lshttpd')).toBeGreaterThan(apacheIdx('stop', 'lshttpd'))
      expect(apacheIdx('enable', 'apache2')).toBeGreaterThan(apacheIdx('disable', 'lshttpd'))
      expect(apacheIdx('start', 'apache2')).toBeGreaterThan(apacheIdx('enable', 'apache2'))

      await state.store.saveServerSettings({ ...baseSettings, engine: 'openlitespeed', apacheMpm: 'itk' })
      const genOls = compileDesiredGeneration(await state.store.readSnapshot(), { os: osProfile })
      const olsIdx = (verb: string, unit: string) => genOls.postActions.findIndex(a => a.kind === 'systemd' && a.verb === verb && a.unit === unit)
      expect(olsIdx('stop', 'apache2')).toBeGreaterThanOrEqual(0)
      expect(olsIdx('disable', 'apache2')).toBeGreaterThan(olsIdx('stop', 'apache2'))
      expect(olsIdx('enable', 'lshttpd')).toBeGreaterThan(olsIdx('disable', 'apache2'))
      expect(olsIdx('start', 'lshttpd')).toBeGreaterThan(olsIdx('enable', 'lshttpd'))

      // Real HostReconciler rollback when switching apache -> lshttpd and nginx fails after lshttpd starts:
      // lshttpd must be stopped before apache2 is restarted.
      await state.store.saveServerSettings({ ...baseSettings, engine: 'apache', apacheMpm: 'itk' })
      const executor = new FakeHostExecutor()
      const reconciler = new HostReconciler({ store: state.store, db: db.db, executor, os: osProfile })
      expect((await reconciler.reconcile({ actor: 'root' })).status).toBe('applied')

      await state.store.saveServerSettings({ ...baseSettings, engine: 'openlitespeed', apacheMpm: 'itk' })
      executor.executedActions.length = 0
      const origRunAction = executor.runAction.bind(executor)
      let failOnce = true
      executor.runAction = async (action) => {
        if (failOnce && action.kind === 'systemd' && action.unit === 'nginx' && action.verb === 'reload') {
          failOnce = false
          throw new Error('nginx reload failed after lshttpd start')
        }
        return origRunAction(action)
      }
      const rolled = await reconciler.reconcile({ actor: 'root' })
      expect(rolled.status).toBe('failed')
      const stopNewIdx = executor.executedActions.findIndex(a => a.kind === 'systemd' && a.verb === 'stop' && a.unit === 'lshttpd')
      const restartOldIdx = executor.executedActions.findIndex((a, i) => i > 0 && a.kind === 'systemd' && a.verb === 'restart' && a.unit === 'apache2')
      expect(stopNewIdx).toBeGreaterThan(0)
      expect(restartOldIdx).toBeGreaterThan(stopNewIdx)

      // web-stack-builder stops apache2 BEFORE reconcile, and fails closed if apache2 fails recovery.
      const events: string[] = []
      let failApacheRecovery = false
      const h = setup({
        run: vi.fn(async (argv: readonly string[]) => {
          events.push(argv.join(' '))
          if (argv[0] === '/usr/bin/systemctl' && argv[1] === 'show') {
            if (failApacheRecovery && argv.at(-1) === 'apache2' && events.some(e => e.includes('systemctl start -- apache2'))) {
              return { ok: true, code: 0, stdout: 'LoadState=loaded\nActiveState=inactive\n', stderr: '' }
            }
            return { ok: true, code: 0, stdout: 'LoadState=loaded\nActiveState=active\n', stderr: '' }
          }
          if (argv[1] === '-M') return { ok: true, code: 0, stdout: ' mpm_itk_module (shared)\n rewrite_module (shared)\n headers_module (shared)\n proxy_fcgi_module (shared)\n remoteip_module (shared)\n', stderr: '' }
          if (argv[1] === '-m') return { ok: true, code: 0, stdout: '[PHP Modules]\nCore\nmbstring\nintl\ngd\ncurl\nxml\nzip\npdo_mysql\nopcache\n', stderr: '' }
          return { ok: true, code: 0, stdout: 'OK', stderr: '' }
        }),
        reconcile: vi.fn(async () => {
          events.push('RECONCILE')
          return { status: 'failed', failedTest: 'openlitespeed', error: 'lshttpd bind conflict' }
        }),
      })
      h.files.set(`${osProfile.paths.olsRoot}/conf/httpd_config.conf`, '# old ols\n')
      await expect(h.call('/host/web-stack/apply', 'POST', { profileId: 'openlitespeed-lsphp', engine: 'openlitespeed', mpm: 'itk' })).rejects.toMatchObject({
        code: 'CONFIG_TEST_FAILED',
        detail: { stateChanged: false, restored: true, reason: 'web_stack_reconcile_failed' },
      })
      const stopIdx = events.findIndex(e => e.includes('systemctl stop -- apache2'))
      const recIdx = events.indexOf('RECONCILE')
      const stopNewWeb = events.findIndex((e, i) => i > recIdx && e.includes('systemctl stop -- lshttpd'))
      const startOldWeb = events.findIndex((e, i) => i > recIdx && e.includes('systemctl start -- apache2'))
      expect(stopIdx).toBeGreaterThanOrEqual(0)
      expect(recIdx).toBeGreaterThan(stopIdx)
      expect(stopNewWeb).toBeGreaterThan(recIdx)
      expect(startOldWeb).toBeGreaterThan(stopNewWeb)

      events.length = 0
      failApacheRecovery = true
      await expect(h.call('/host/web-stack/apply', 'POST', { profileId: 'openlitespeed-lsphp', engine: 'openlitespeed', mpm: 'itk' })).rejects.toMatchObject({
        code: 'CONFIG_TEST_FAILED',
        detail: { stateChanged: true, restored: false, unknownOutcome: true, verificationRequired: true, reason: 'web_stack_rollback_failed' },
      })
    } finally {
      await state.close()
      await db.close()
    }
  })
})
