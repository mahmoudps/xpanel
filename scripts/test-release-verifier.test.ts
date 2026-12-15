import { spawnSync } from 'node:child_process'
import { createHash, createHmac, randomBytes } from 'node:crypto'
import { chmodSync, existsSync, mkdtempSync, readFileSync, writeFileSync, rmSync, mkdirSync, statSync, symlinkSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join, resolve, dirname, basename } from 'node:path'
import { gunzipSync, gzipSync } from 'node:zlib'
import { Readable } from 'node:stream'
import { afterEach, beforeAll, describe, expect, it, vi } from 'vitest'
import { buildReleaseArtifact, createTarGzBuffer, parseTarGzBuffer, REQUIRED_DAEMON_BINARIES, REQUIRED_HELPER_BINARIES, REQUIRED_ROOT_FILES, REQUIRED_RELEASE_ENTRYPOINTS, REQUIRED_SYSTEMD_UNITS } from './package-release.mjs'
import { normalizeDependencyModes, offlineDependencyInstallArguments, RELEASE_VERIFICATION_LIMITS, REQUIRED_LIFECYCLE_CONTROL_FILES, serializeManifestPayload, signManifestPayload, stageAuthenticatedReleaseArchive, verifyAuthenticatedReleaseArchive, verifyAuthenticatedReleaseTree, withAuthenticatedReleaseArchive } from './release-verifier.mjs'

const roots: string[] = []
const temp = (): string => { const path = mkdtempSync(join(tmpdir(), 'xpanel-runtime-verifier-')); roots.push(path); return path }
afterEach(() => { for (const root of roots.splice(0)) {
  if (dirname(resolve(root)) !== resolve(tmpdir()) || !basename(root).startsWith('xpanel-runtime-verifier-')) throw new Error('Refusing unrelated fixture cleanup')
  rmSync(root, { recursive: true, force: true })
} })
const sha = (bytes: Buffer): string => createHash('sha256').update(bytes).digest('hex')
const key = 'diagnostic-release-key-not-a-production-credential'
const keyId = 'diagnostic-release-anchor'
const options = (bytes: Buffer) => ({ expectedArchiveSha256: sha(bytes), signingKey: key, keyId })
// Native lifecycle controls are presence-only inputs in this tiny verifier fixture.
// Their real import closure is exercised separately by the packager tests; no host code runs here.
const isolatedNativeControlFixtures = new Set([
  'scripts/coordinator-ownership.mjs', 'scripts/coordinator-install.mjs', 'scripts/coordinator-install-entry.mjs',
  'scripts/coordinator-rotation.mjs', 'scripts/coordinator-rotate-entry.mjs', 'scripts/root-operator.mjs',
  'scripts/root-operator-entry.mjs', 'scripts/lifecycle-managed-files.mjs', 'scripts/installation-transition.mjs',
  'scripts/install-transition-observation.mjs', 'scripts/prepared-release.mjs', 'scripts/acquire-lifecycle-release.mjs',
])
let original: Buffer
beforeAll(async () => {
  const sourceRoot = temp(), workspace = resolve(import.meta.dirname, '..')
  const write = (path: string, bytes: string | Buffer) => { mkdirSync(dirname(join(sourceRoot, path)), { recursive: true }); writeFileSync(join(sourceRoot, path), bytes) }
  const readFixture = (path: string): string | Buffer => {
    const exact = join(workspace, path)
    if (existsSync(exact)) return readFileSync(exact)
    if (path === 'apps/ui/dist/index.html') return '<!doctype html><html lang="en"><head><meta charset="UTF-8" /></head><body><div id="root"></div></body></html>\n'
    if (path.startsWith('apps/ui/dist/fonts/plex/')) return readFileSync(join(workspace, path.replace('apps/ui/dist/fonts/plex/', 'apps/ui/public/fonts/plex/')))
    return readFileSync(exact)
  }
  for (const path of [...REQUIRED_ROOT_FILES, ...REQUIRED_SYSTEMD_UNITS, 'scripts/management-tls-activation.mjs']) {
    write(path, isolatedNativeControlFixtures.has(path) ? 'export {}\n' : readFixture(path))
  }
  // Synthetic historical control inventory tests presence only. These stubs are never installed or run.
  for (const path of REQUIRED_LIFECYCLE_CONTROL_FILES.filter(path => !path.startsWith('scripts/install-bootstrap.'))) {
    if (!REQUIRED_ROOT_FILES.includes(path)) write(path, path.endsWith('.sh') || path === 'bin/xpanel-ctl' ? '#!/bin/sh\nexit 0\n' : 'export {}\n')
  }
  for (const path of REQUIRED_HELPER_BINARIES) write(path, Buffer.from('\x7fELF\x02\x01\x01\x00xpanel-fixture-elf'))
  for (const path of REQUIRED_DAEMON_BINARIES) write(path, Buffer.from('\x7fELF\x02\x01\x01\x00xpanel-fixture-elf'))
  for (const path of REQUIRED_RELEASE_ENTRYPOINTS) write(path, 'export {}\n')
  for (const name of ['api', 'agent']) {
    write(`apps/${name}/package.json`, JSON.stringify({ name: `@xpanel/${name}`, type: 'module', exports: { '.': './src/index.ts' } }))
    write(`apps/${name}/src/index.ts`, 'export {}\n')
  }
  write('apps/ui/package.json', JSON.stringify({ name: '@xpanel/ui', version: '0.1.0', private: true, type: 'module' }))
  write('packages/db/src/migrations/0001_init.sql', 'CREATE TABLE verifier_diagnostic_fixture (id INTEGER);\n')
  const built = await buildReleaseArtifact({ sourceRoot, outputDir: temp(), signingKey: key, keyId })
  original = readFileSync(built.archivePath!)
})
// Actual fixture bytes live outside the source tree and are never installed/executed.
const archiveFile = (bytes: Buffer): string => { const path = join(temp(), 'release.tar.gz'); writeFileSync(path, bytes); return path }
const verify = (bytes = original, overrides = {}) => verifyAuthenticatedReleaseArchive(archiveFile(bytes), { ...options(bytes), ...overrides })
const rewrite = (change: (entries: any[]) => void): Buffer => {
  const entries = parseTarGzBuffer(original); change(entries); return createTarGzBuffer(entries)
}
const rewriteManifest = (change: (manifest: any) => void): Buffer => rewrite(entries => {
  const entry = entries.find(entry => entry.name === 'release-manifest.json')
  const manifest = JSON.parse(entry.content.toString('utf8')); change(manifest)
  const { payloadSha256: _payload, signature: _signature, ...core } = manifest
  const payload = JSON.stringify(core), digest = sha(Buffer.from(payload))
  entry.content = Buffer.from(JSON.stringify({ ...core, payloadSha256: digest, signature: { algorithm: 'hmac-sha256', keyId, payloadSha256: digest, mac: createHmac('sha256', key).update(payload).digest('hex') } }, null, 2) + '\n')
})

describe('strict authenticated runtime release verifier, diagnostic archives only', () => {
  it('installs offline dependencies against the release-pinned Node without publish-age registry metadata', async () => {
    const report = await verify()
    expect(offlineDependencyInstallArguments(report.manifest)).toEqual(['install', '--offline', '--frozen-lockfile', '--prod', '--ignore-scripts', '--verify-store-integrity', `--config.node-version=${report.manifest.runtime.nodeVersion}`, '--config.minimum-release-age=0'])
    expect(report.manifest.runtime.nodeVersion).toMatch(/^\d+\.\d+\.\d+$/)
  })
  it.skipIf(process.platform === 'win32')('sets fixed modes on installed dependency trees only, whatever the umask, without following links', async () => {
    const root = temp(), outside = temp()
    const pkg = 'node_modules/.pnpm/fast-fifo@1.3.2/node_modules/fast-fifo'
    for (const dir of [pkg, 'packages/os/node_modules/@xpanel', 'apps/api/node_modules/@xpanel', 'apps/api/src']) mkdirSync(join(root, dir), { recursive: true })
    for (const file of [`${pkg}/index.js`, `${pkg}/cli.js`, `${pkg}/loose.js`, 'node_modules/.pnpm-workspace-state-v1.json', 'apps/api/src/main.ts']) writeFileSync(join(root, file), '')
    symlinkSync(outside, join(root, 'packages/os/node_modules/@xpanel/core'))
    // What pnpm leaves under umask 0077 (owner-only), plus its occasional 0777 directory and a 0666 file.
    for (const path of ['node_modules', 'apps/api/node_modules', 'apps/api/node_modules/@xpanel', pkg]) chmodSync(join(root, path), 0o700)
    chmodSync(join(root, 'packages/os/node_modules/@xpanel'), 0o777)
    chmodSync(join(root, `${pkg}/index.js`), 0o600)
    chmodSync(join(root, `${pkg}/cli.js`), 0o700)
    chmodSync(join(root, `${pkg}/loose.js`), 0o666)
    chmodSync(join(root, 'node_modules/.pnpm-workspace-state-v1.json'), 0o600)
    chmodSync(join(root, 'apps/api/src'), 0o777)
    chmodSync(outside, 0o700)
    await normalizeDependencyModes(root)
    const mode = (path: string) => statSync(join(root, path)).mode & 0o7777
    for (const path of ['node_modules', 'apps/api/node_modules', 'apps/api/node_modules/@xpanel', pkg, 'packages/os/node_modules/@xpanel', `${pkg}/cli.js`]) expect(mode(path)).toBe(0o755)
    for (const path of [`${pkg}/index.js`, `${pkg}/loose.js`, 'node_modules/.pnpm-workspace-state-v1.json']) expect(mode(path)).toBe(0o644)
    expect(mode('apps/api/src')).toBe(0o777)
    expect(statSync(outside).mode & 0o777).toBe(0o700)
  })
  it('keeps historical lifecycle control presence valid without optional fresh-install tooling', async () => {
    const report = await verify()
    expect(report.lifecycleControlsPresent).toBe(true)
    expect(report.manifest.files.some(file => file.path.startsWith('scripts/install-bootstrap.'))).toBe(false)
    expect(report.installReady).toBe(false)
  })
  it('authenticates existing packager bytes with a mandatory independent digest and shared HMAC representation', async () => {
    const report = await verify()
    expect(report.ok).toBe(true)
    expect(report.archiveBytes).toBe(original.length)
    expect(report.totalUnpackedBytes).toBe(report.manifest.files.reduce((sum: number, file: any) => sum + file.bytes, 0))
    expect(report.tarBytes).toBeGreaterThan(report.totalUnpackedBytes)
    expect(report.manifest.schemaVersion).toBe(1)
    expect(report.manifest.controlDbSchemaVersion).toBeGreaterThanOrEqual(1)
    expect(Object.isFrozen(report)).toBe(true); expect(Object.isFrozen(report.entries)).toBe(true)
    expect(report.entries.every((entry: any) => Object.isFrozen(entry) && !('content' in entry))).toBe(true)
    const core = { z: 1, a: { b: 2 } }, serialized = serializeManifestPayload(core)
    expect(serialized).toBe('{"z":1,"a":{"b":2}}')
    expect(signManifestPayload(serialized, key)).toBe(createHmac('sha256', key).update(serialized).digest('hex'))
    expect(report.sourceClosure).toEqual({ authenticatedBuilderDeclaration: true, runtimeImportsReparsed: false })
    expect(report.installReady).toBe(false); expect(report.runtimeDependenciesVerified).toBe(false)
  })

  it('rejects a corrupt tar header even when the actual compressed archive SHA and manifest HMAC match', async () => {
    const tar = gunzipSync(original)
    tar[148] = tar[148] === 48 ? 49 : 48
    await expect(verify(gzipSync(tar))).rejects.toMatchObject({ code: 'CORRUPT_ARCHIVE' })
  })

  it('rejects nonzero data after the tar end marker even when the compressed SHA and manifest HMAC match', async () => {
    const bytes = gzipSync(Buffer.concat([gunzipSync(original), Buffer.alloc(512, 65)]))
    await expect(verify(bytes)).rejects.toMatchObject({ code: 'CORRUPT_ARCHIVE' })
  })

  it.each(['expectedArchiveSha256', 'signingKey', 'keyId'])('refuses missing trusted %s before reading any archive', async field => {
    const opts: any = options(original); delete opts[field]
    await expect(verifyAuthenticatedReleaseArchive(join(temp(), 'does-not-exist'), opts)).rejects.toMatchObject({ code: 'TRUST_REQUIRED' })
  })
  it('does not accept an unsigned archive or another key/key ID/algorithm/payload', async () => {
    const unsigned = rewrite(entries => { const entry = entries.find(e => e.name === 'release-manifest.json'); const manifest = JSON.parse(entry.content); manifest.signature = null; entry.content = Buffer.from(JSON.stringify(manifest)) })
    await expect(verify(unsigned)).rejects.toMatchObject({ code: 'MANIFEST_INVALID' })
    await expect(verify(original, { signingKey: 'a-different-diagnostic-key-at-least-32-bytes' })).rejects.toMatchObject({ code: 'SIGNATURE_INVALID' })
    await expect(verify(original, { keyId: 'another-key' })).rejects.toMatchObject({ code: 'SIGNATURE_INVALID' })
    for (const [field, value] of [['algorithm', 'ed25519'], ['payloadSha256', '0'.repeat(64)], ['mac', 'AA'.repeat(32)]]) {
      const changed = rewrite(entries => { const e = entries.find(e => e.name === 'release-manifest.json'); const m = JSON.parse(e.content); m.signature[field] = value; e.content = Buffer.from(JSON.stringify(m)) })
      await expect(verify(changed)).rejects.toThrow()
    }
  })
  it('refuses a wrong external archive SHA before decompressing corrupt input', async () => {
    await expect(verify(Buffer.from('not gzip'), { expectedArchiveSha256: '0'.repeat(64) })).rejects.toMatchObject({ code: 'ARCHIVE_CHECKSUM_MISMATCH' })
  })
  it('rejects malformed gzip, truncated tar/header/body/end markers and nonzero padding', async () => {
    await expect(verify(Buffer.from('not gzip'))).rejects.toMatchObject({ code: 'CORRUPT_ARCHIVE' })
    const tar = gunzipSync(original)
    for (const cut of [17, 511, 520, tar.length - 513]) await expect(verify(gzipSync(tar.subarray(0, cut)))).rejects.toMatchObject({ code: 'CORRUPT_ARCHIVE' })
    const padding = Buffer.from(tar), size = Number.parseInt(padding.subarray(124, 136).toString().replace(/\0/g, ''), 8)
    if (size % 512) { padding[512 + size] = 1; await expect(verify(gzipSync(padding))).rejects.toMatchObject({ code: 'CORRUPT_ARCHIVE' }) }
  })
  it.each(['../escape', '/absolute', 'a//b', './VERSION', 'a/../b', 'C:/bad', 'a\\b', 'a\u0000b'])('refuses noncanonical member path %s', async path => {
    const bytes = rewrite(entries => { entries[0].name = path })
    await expect(verify(bytes)).rejects.toThrow()
  })
  it.each(['symlink', 'link', 'directory'])('refuses unsafe %s members and directory bodies', async type => {
    const bytes = rewrite(entries => { entries.push({ name: 'extra', type, linkname: type === 'directory' ? 'bad' : '/etc/passwd', content: Buffer.alloc(0), mode: 0o755 }) })
    await expect(verify(bytes)).rejects.toMatchObject({ code: 'UNSAFE_ENTRY' })
  })
  it.each([0o666, 0o4755, 0o2755, 0o1755, 0])('rejects unsafe mode %s', async mode => {
    await expect(verify(rewrite(entries => { entries[0].mode = mode }))).rejects.toMatchObject({ code: 'UNSAFE_MODE' })
  })
  it.each(['uid', 'gid'])('rejects non-root %s', async field => {
    await expect(verify(rewrite(entries => { entries[0][field] = 1000 }))).rejects.toMatchObject({ code: 'UNSAFE_OWNER' })
  })
  it('rejects duplicate paths, case aliases, implicit parent aliases and file/parent collisions', async () => {
    for (const extras of [
      [{ name: 'VERSION', content: Buffer.from('x') }],
      [{ name: 'version', content: Buffer.from('x') }],
      [{ name: 'Apps/other', content: Buffer.from('x') }],
      [{ name: 'VERSION/child', content: Buffer.from('x') }],
      [{ name: 'apps', content: Buffer.from('x') }],
    ]) await expect(verify(rewrite(entries => entries.push(...extras)))).rejects.toThrow()
  })
  it.each(['.secrets/password', '.env', 'cert.key', 'agent.token'])('rejects forbidden payload %s', async path => {
    await expect(verify(rewrite(entries => entries.push({ name: path, content: Buffer.from('x') })))).rejects.toMatchObject({ code: 'FORBIDDEN_FILE' })
  })
  it('refuses content, mode, missing-file and unexpected-file deviations from authenticated closure', async () => {
    for (const mutation of [
      (entries: any[]) => { entries[0].content = Buffer.from('modified') },
      (entries: any[]) => { entries[0].mode = entries[0].mode === 0o644 ? 0o755 : 0o644 },
      (entries: any[]) => { entries.splice(0, 1) },
      (entries: any[]) => { entries.push({ name: 'unlisted', content: Buffer.from('x') }) },
    ]) await expect(verify(rewrite(mutation))).rejects.toThrow()
  })
  it('rejects duplicate JSON keys even when JSON.parse would preserve signed values', async () => {
    const bytes = rewrite(entries => { const entry = entries.find(e => e.name === 'release-manifest.json'); entry.content = Buffer.from(entry.content.toString().replace('"schemaVersion": 1,', '"schemaVersion": 1, "schemaVersion": 1,')) })
    await expect(verify(bytes)).rejects.toMatchObject({ code: 'MANIFEST_INVALID' })
  })
  it('rejects signed but inconsistent manifest format/schema/files/units/runtime/source metadata', { tags: ['slow'] }, async () => {
    for (const mutation of [
      (m: any) => { m.schemaVersion = 2 },
      (m: any) => { m.controlDbSchemaVersion++ },
      (m: any) => { m.totalUnpackedBytes++ },
      (m: any) => { m.files.push({ ...m.files[0] }) },
      (m: any) => { m.files[0].mode = 0o755 },
      (m: any) => { m.runtime.nodeVersion = '99.1.2' },
      (m: any) => { m.sourcePolicy.sourceClosure.checkedSources++ },
      (m: any) => { m.systemdUnits[0].user = 'nobody' },
      (m: any) => { m.migrations[0].sha256 = '0'.repeat(64) },
      (m: any) => { m.webAssets.pop() },
      (m: any) => { m.lockfileSha256 = '0'.repeat(64) },
    ]) await expect(verify(rewriteManifest(mutation))).rejects.toThrow()
  })
  it('enforces compressed equality/overage before decompression and lower-only bounds', async () => {
    expect((await verify(original, { bounds: { compressedBytes: original.length } })).ok).toBe(true)
    await expect(verify(original, { bounds: { compressedBytes: original.length - 1 } })).rejects.toMatchObject({ code: 'LIMIT' })
    await expect(verify(original, { bounds: { compressedBytes: RELEASE_VERIFICATION_LIMITS.compressedBytes + 1 } })).rejects.toMatchObject({ code: 'OPTIONS' })
  })
  it('enforces tar, member, file, manifest and JSON-depth ceilings', async () => {
    for (const bounds of [{ tarBytes: 1024 }, { members: 1 }, { fileBytes: 1 }, { manifestBytes: 1 }, { jsonDepth: 1 }]) await expect(verify(original, { bounds })).rejects.toMatchObject({ code: 'LIMIT' })
    const bomb = gzipSync(Buffer.alloc(1024 * 1024))
    await expect(verify(bomb, { bounds: { tarBytes: 1024 } })).rejects.toMatchObject({ code: 'LIMIT' })
  })
  it('refuses copied archive reports and optional stat-provider ownership waivers', async () => {
    const report = await verify()
    await expect(verifyAuthenticatedReleaseTree('/opt/xpanel', { authenticatedArchive: { ...report }, signingKey: key, keyId })).rejects.toMatchObject({ code: 'TRUST_REQUIRED' })
    await expect(verifyAuthenticatedReleaseTree('/opt/xpanel', { authenticatedArchive: report, signingKey: key, keyId, statProvider: () => ({ uid: 0 }) })).rejects.toMatchObject({ code: 'OPTIONS' })
    if (process.platform !== 'linux' || process.geteuid?.() !== 0) await expect(verifyAuthenticatedReleaseTree('/opt/xpanel', { authenticatedArchive: report, signingKey: key, keyId })).rejects.toMatchObject({ code: 'LINUX_ROOT_REQUIRED' })
  })
  it('does not offer retained-FD extraction lifetime on non-Linux or non-root hosts', async () => {
    if (process.platform !== 'linux' || process.geteuid?.() !== 0) {
      let invoked = false
      await expect(withAuthenticatedReleaseArchive(archiveFile(original), options(original), () => { invoked = true })).rejects.toMatchObject({ code: 'LINUX_ROOT_REQUIRED' })
      expect(invoked).toBe(false)
    }
  })
  it('does not accept a copied report or caller FD as staging authority', async () => {
    const report = await verify()
    await expect(stageAuthenticatedReleaseArchive('/protected/staging', { authenticatedArchive: { ...report }, signingKey: key, keyId })).rejects.toMatchObject({ code: 'LIVE_ARCHIVE_REQUIRED' })
    await expect(stageAuthenticatedReleaseArchive('/protected/staging', { authenticatedArchive: report, signingKey: key, keyId, fd: 123 })).rejects.toMatchObject({ code: 'OPTIONS' })
    await expect(stageAuthenticatedReleaseArchive('/protected/staging', { authenticatedArchive: report, signingKey: key, keyId })).rejects.toMatchObject({ code: 'LIVE_ARCHIVE_REQUIRED' })
  })
  it('admits historical Node-only archives without rust/bin/* while rejecting partial or mismatched daemon binaries', async () => {
    const resignArchive = (mutateEntries: (entries: any[], manifest: any) => void) => rewrite(entries => {
      const manifestEntry = entries.find(entry => entry.name === 'release-manifest.json')
      const manifest = JSON.parse(manifestEntry.content.toString('utf8'))
      mutateEntries(entries, manifest)
      const { payloadSha256: _payload, signature: _signature, ...core } = manifest
      const payload = JSON.stringify(core), digest = sha(Buffer.from(payload))
      manifestEntry.content = Buffer.from(JSON.stringify({ ...core, payloadSha256: digest, signature: { algorithm: 'hmac-sha256', keyId, payloadSha256: digest, mac: createHmac('sha256', key).update(payload).digest('hex') } }, null, 2) + '\n')
    })
    const stripPaths = (entries: any[], manifest: any, paths: readonly string[]) => {
      const drop = new Set(paths)
      for (let i = entries.length - 1; i >= 0; i--) if (drop.has(entries[i].name)) entries.splice(i, 1)
      manifest.files = manifest.files.filter((file: any) => !drop.has(file.path))
      manifest.totalUnpackedBytes = manifest.files.reduce((sum: number, file: any) => sum + file.bytes, 0)
    }
    const setUnitExecStart = (entries: any[], manifest: any, role: 'agent' | 'api', execStart: string) => {
      const unitPath = `deploy/systemd/xpanel-${role}.service`
      const unitEntry = entries.find(entry => entry.name === unitPath)
      unitEntry.content = Buffer.from(unitEntry.content.toString('utf8').replace(/^ExecStart=.*$/m, `ExecStart=${execStart}`))
      const unitHash = sha(unitEntry.content)
      const fileMeta = manifest.files.find((file: any) => file.path === unitPath)
      fileMeta.sha256 = unitHash; fileMeta.bytes = unitEntry.content.byteLength
      const unitMeta = manifest.systemdUnits.find((unit: any) => unit.name === `xpanel-${role}.service`)
      unitMeta.execStart = execStart; unitMeta.sha256 = unitHash
      manifest.totalUnpackedBytes = manifest.files.reduce((sum: number, file: any) => sum + file.bytes, 0)
    }
    const historicalNodeOnly = resignArchive((entries, manifest) => {
      stripPaths(entries, manifest, REQUIRED_DAEMON_BINARIES)
      setUnitExecStart(entries, manifest, 'agent', '/usr/bin/node --max-old-space-size=48 --max-semi-space-size=1 /opt/xpanel/apps/agent/src/main.ts')
      setUnitExecStart(entries, manifest, 'api', '/usr/bin/node --max-old-space-size=80 --max-semi-space-size=1 /opt/xpanel/apps/api/src/main.ts')
    })
    expect((await verify(historicalNodeOnly)).ok).toBe(true)

    const partialDaemons = resignArchive((entries, manifest) => stripPaths(entries, manifest, ['rust/bin/xpanel-api']))
    await expect(verify(partialDaemons)).rejects.toMatchObject({ code: 'MANIFEST_INVALID' })

    const rustUnitWithoutDaemons = resignArchive((entries, manifest) => {
      stripPaths(entries, manifest, REQUIRED_DAEMON_BINARIES)
      setUnitExecStart(entries, manifest, 'api', '/opt/xpanel/rust/bin/xpanel-api')
    })
    await expect(verify(rustUnitWithoutDaemons)).rejects.toMatchObject({ code: 'MANIFEST_INVALID' })
  })
})

describe('buffered diagnostic rejection retires its archive descriptor', () => {
  const pendingHandles = new Set<any>()
  afterEach(async () => {
    // A failed regression still retires its own real temporary-file handle.
    for (const handle of pendingHandles) await handle.close()
    pendingHandles.clear()
    vi.doUnmock('node:fs/promises'); vi.resetModules()
  })
  it.each([
    { label: 'unsafe first-member metadata', bounds: undefined, code: 'UNSAFE_MODE' },
    { label: 'expanded byte ceiling', bounds: { tarBytes: 1024 }, code: 'LIMIT' },
  ])('settles $label after the compressed source has buffered beyond one chunk', async ({ bounds, code }) => {
    // This window leaves a second compressed chunk buffered in the meter while
    // zlib is backpressured. Payloads are diagnostic bytes, never extracted.
    const bytes = createTarGzBuffer([
      { name: 'VERSION', content: Buffer.from('buffered-verifier-fixture\n'), mode: bounds ? 0o644 : 0o666 },
      { name: 'README.md', content: randomBytes(68 * 1024) },
    ])
    expect(bytes.length).toBeGreaterThan(64 * 1024)
    expect(bytes.length).toBeLessThan(80 * 1024)
    const archive = archiveFile(bytes)
    const real = await vi.importActual<typeof import('node:fs/promises')>('node:fs/promises')
    let opened: any, openCalls = 0, closeEvents = 0
    vi.resetModules()
    vi.doMock('node:fs/promises', () => ({
      ...real,
      open: async (...args: Parameters<typeof real.open>) => {
        const handle = await real.open(...args)
        if (args[0] === archive) {
          opened = handle; openCalls++; pendingHandles.add(handle)
          handle.once('close', () => { closeEvents++; pendingHandles.delete(handle) })
        }
        return handle
      },
    }))
    const mod = await import('./release-verifier.mjs')
    await expect(mod.verifyAuthenticatedReleaseArchive(archive, { ...options(bytes), ...(bounds ? { bounds } : {}) })).rejects.toMatchObject({ code })
    expect(openCalls).toBe(1)
    expect(closeEvents).toBe(1)
    expect(opened.fd).toBe(-1)
    expect(pendingHandles.size).toBe(0)
  })
})

// The child owns its umask and uses genuine Linux file descriptors, kernel modes and production verifier entry points.
describe.skipIf(process.platform !== 'linux' || process.geteuid?.() !== 0)('authenticated Linux release staging modes', () => {
  it.each(['0077', '0022'])('restores exact authenticated modes under umask %s and keeps the stage private', mask => {
    const bytes = rewrite(entries => {
      entries.push({ name: 'packages/db', type: 'directory', mode: 0o750, content: Buffer.alloc(0) })
    })
    const run = spawnSync(process.execPath, ['--input-type=module', '-e', `
      import assert from 'node:assert/strict'
      import { spawnSync } from 'node:child_process'
      import { mkdtempSync, mkdirSync, rmSync, statSync, writeFileSync, chmodSync, readFileSync } from 'node:fs'
      import { join } from 'node:path'
      const { withAuthenticatedReleaseArchive, stageAuthenticatedReleaseArchive, verifyAuthenticatedReleaseTree } = await import(process.argv[1])
      const mask = Number.parseInt(process.argv[2], 8)
      process.umask(mask)
      const fixture = mkdtempSync('/var/lib/xpanel-release-staging-modes-')
      try {
        const { archive, sha256, key, keyId } = JSON.parse(readFileSync(0, 'utf8'))
        const source = join(fixture, 'input.tar.gz'), staging = join(fixture, 'staging')
        mkdirSync(staging, { mode: 0o700 })
        writeFileSync(source, Buffer.from(archive, 'base64'), { flag: 'wx', mode: 0o600 })
        chmodSync(fixture, 0o755); chmodSync(staging, 0o755)
        const probe = join(fixture, 'creation-mode')
        writeFileSync(probe, '', { flag: 'wx', mode: 0o755 })
        const mode = path => statSync(path).mode & 0o7777
        assert.equal(mode(probe), 0o755 & ~mask)
        const { value } = await withAuthenticatedReleaseArchive(source, { expectedArchiveSha256: sha256, signingKey: key, keyId }, async ({ report }) => {
          const trust = { authenticatedArchive: report, signingKey: key, keyId }
          const result = await stageAuthenticatedReleaseArchive(staging, trust)
          assert.equal(result.activated, false)
          assert.equal(mode(result.stagedAt), 0o700)
          for (const [path, bits] of [['release-manifest.json', 0o644], ['VERSION', 0o644], ['scripts/install.sh', 0o755],
            ['apps', 0o755], ['packages/db', 0o750], ['apps/api/src', 0o755]]) assert.equal(mode(join(result.stagedAt, path)), bits)
          assert.equal((await verifyAuthenticatedReleaseTree(result.stagedAt, trust)).ok, true)
          // Promotion changes only the wrapper; genuine non-root code must traverse its implicit directories.
          chmodSync(result.stagedAt, 0o755)
          const reader = spawnSync(process.execPath, ['--input-type=module', '-e',
            'import {readFileSync} from "node:fs"; readFileSync(process.argv[1])', join(result.stagedAt, 'apps/api/src/main.ts')], { uid: 65534, gid: 65534, encoding: 'utf8', timeout: 5000 })
          assert.equal(reader.status, 0); assert.equal(reader.stderr, '')
          chmodSync(join(result.stagedAt, 'VERSION'), 0o600)
          await assert.rejects(verifyAuthenticatedReleaseTree(result.stagedAt, trust), { code: 'CHECKSUM_MISMATCH' })
          return result.ok
        })
        assert.equal(value, true)
        assert.equal(process.umask(), mask)
      } finally {
        assert.equal(fixture.startsWith('/var/lib/xpanel-release-staging-modes-'), true)
        assert.equal(fixture.split('/').length, 4)
        rmSync(fixture, { recursive: true, force: true })
      }
    `, new URL('./release-verifier.mjs', import.meta.url).href, mask], {
      input: JSON.stringify({ archive: bytes.toString('base64'), sha256: sha(bytes), key, keyId }),
      encoding: 'utf8', timeout: 30_000, maxBuffer: 64 * 1024,
    })
    expect(run.error).toBeUndefined()
    expect(run.signal).toBeNull()
    expect(run.stderr).toBe('')
    expect(run.status).toBe(0)
  })
})

// Scoped Linux-identity diagnostics. Archive bytes/streams are real temporary files; root/proc
// ownership and directory identities are mocked ONLY here. This is not native Linux proof.
describe('retained archive FD lifetime diagnostics with explicit filesystem identity fixtures', () => {
  afterEach(() => { vi.doUnmock('node:fs'); vi.doUnmock('node:fs/promises'); vi.doUnmock('node:process'); vi.doUnmock('node:path'); vi.resetModules() })
  const fixture = async (creationMask = 0) => {
    const real = await vi.importActual<typeof import('node:fs/promises')>('node:fs/promises')
    const fs = await vi.importActual<typeof import('node:fs')>('node:fs')
    const pathModule = await vi.importActual<typeof import('node:path')>('node:path')
    let backing = archiveFile(original), nextFd = 10_000, openedFile: any, closed = false, fileCloses = 0, directoryMode = 0o755, treeEpoch = 0, changeTreeDuringRead = false, closeFailure = false, stagingWriteFailure = false
    let ownerRetiring = false, archiveClosedOutsideOwner = false, observedWriterFailure = false, readsAfterWriterFailure = 0, stagingChmodFailure = false
    const outputEvents: string[] = []
    let procFault = '', procEpoch = 0
    const procFilesystemCalls: string[] = []
    const dirs = new Map<number, string>()
    const tree = new Map<string, any>()
    for (const entry of parseTarGzBuffer(original)) {
      const path = `/protected/tree/${entry.name}`
      tree.set(path, { content: Buffer.from(entry.content), mode: entry.mode, uid: 0n, nlink: 1n })
      const parts = path.split('/'); for (let i = 2; i < parts.length; i++) if (!tree.has(parts.slice(0, i).join('/'))) tree.set(parts.slice(0, i).join('/'), { directory: true })
    }
    const canonical = (path: string): string => {
      const match = new RegExp(`^/proc/${process.pid}/fd/([0-9]+)(?:/(.*))?$`).exec(path)
      return match ? match[2] ? `${dirs.get(Number(match[1])) === '/' ? '' : dirs.get(Number(match[1]))}/${match[2]}` : dirs.get(Number(match[1]))! : path
    }
    const directory = (path: string) => ({ uid: 0n, gid: 0n, mode: BigInt(0o40000 | (tree.get(path)?.mode ?? directoryMode)), dev: 1n, ino: BigInt(`0x${sha(Buffer.from(path)).slice(0, 12)}`) + (path === '/protected/tree' ? BigInt(treeEpoch) : path === '/proc' ? BigInt(procEpoch) : 0n), nlink: 2n, size: 0n, mtimeNs: 1n, ctimeNs: 1n, isDirectory: () => true, isFile: () => false })
    const treeStat = (path: string) => {
      const node = tree.get(path)
      if (!node) throw Object.assign(new Error('diagnostic ENOENT'), { code: 'ENOENT' })
      return node.directory ? directory(path) : { ...directory(path), uid: node.uid, nlink: node.nlink, mode: BigInt((node.special ? 0o120000 : 0o100000) | node.mode), size: BigInt(node.content.length), isDirectory: () => false, isFile: () => !node.special }
    }
    const fileStat = (stat: any) => ({ ...stat, uid: 0n, gid: 0n, mode: 0o100644n, isDirectory: () => false, isFile: () => true })
    const stat = async (path: string) => canonical(path) === '/protected/release.tar.gz' ? fileStat(await real.lstat(backing, { bigint: true })) : tree.has(canonical(path)) || canonical(path).startsWith('/protected/tree') ? treeStat(canonical(path)) : directory(canonical(path))
    vi.resetModules()
    vi.doMock('node:process', () => ({ default: { platform: 'linux', geteuid: () => 0, pid: process.pid } }))
    vi.doMock('node:path', () => ({ dirname: pathModule.posix.dirname, join: pathModule.posix.join, isAbsolute: pathModule.posix.isAbsolute, resolve: pathModule.posix.resolve }))
    vi.doMock('node:fs', () => ({ constants: { ...fs.constants, O_NOFOLLOW: 0x20000, O_DIRECTORY: 0x10000, O_NONBLOCK: 0x800 } }))
    vi.doMock('node:fs/promises', () => ({
      ...real, lstat: stat,
      stat: async (path: string) => { const value = await stat(path); return procFault === 'identity' && /^\/proc\/[0-9]+\/fd\/[0-9]+$/.test(path) ? { ...value, ino: value.ino + 1n } : value },
      statfs: async (path: string) => {
        const match = new RegExp(`^/proc/${process.pid}/fd/([0-9]+)$`).exec(path)
        if (!match || !dirs.has(Number(match[1]))) throw new Error('statfs must observe a retained known descriptor path')
        procFilesystemCalls.push(path)
        if (procFault === 'ancestry') { procEpoch++; procFault = '' }
        return { type: procFault === 'filesystem' ? 0n : 0x9fa0n }
      },
      readlink: async (path: string) => path === '/proc/self' ? String(process.pid) : '',
      mkdir: async (path: string, opts: { recursive?: boolean; mode?: number }) => {
        const target = canonical(path), parts = target.split('/')
        for (let i = 2; i < parts.length; i++) if (!tree.has(parts.slice(0, i).join('/'))) tree.set(parts.slice(0, i).join('/'), { directory: true, mode: 0o755 & ~creationMask })
        if (!opts.recursive && tree.has(target)) throw Object.assign(new Error('diagnostic EEXIST'), { code: 'EEXIST' })
        if (!tree.has(target)) tree.set(target, { directory: true, mode: (opts.mode ?? 0o755) & ~creationMask })
      },
      opendir: async (path: string) => {
        const base = canonical(path), names = [...tree.keys()].filter(path => path.startsWith(`${base}/`) && !path.slice(base.length + 1).includes('/')).map(path => path.slice(base.length + 1))
        let index = 0
        return { read: async () => index < names.length ? { name: names[index++] } : null, close: async () => undefined }
      },
      open: async (path: string, flags = 0, mode = 0o644) => {
        if (canonical(path) === '/protected/release.tar.gz') {
          const actual = await real.open(backing, 'r'); closed = false
          actual.on('close', () => { if (!ownerRetiring) archiveClosedOutsideOwner = true })
          openedFile = { fd: actual.fd, stat: async () => fileStat(await actual.stat({ bigint: true })), read: async (buffer: Buffer, offset: number, length: number, position: number) => { if (observedWriterFailure) readsAfterWriterFailure++; return actual.read(buffer, offset, length, position) }, createReadStream: (opts: any) => actual.createReadStream(opts), close: async () => { fileCloses++; ownerRetiring = true; await actual.close(); closed = true; if (closeFailure) throw new Error('diagnostic uncertain close') } }
          return openedFile
        }
        if ((flags & fs.constants.O_CREAT) !== 0) {
          if (tree.has(canonical(path))) throw Object.assign(new Error('diagnostic EEXIST'), { code: 'EEXIST' })
          tree.set(canonical(path), { content: Buffer.alloc(0), mode: mode & ~creationMask, uid: 0n, nlink: 1n })
        }
        const node = tree.get(canonical(path))
        if (node && !node.directory) return { fd: nextFd++, stat: async () => treeStat(canonical(path)), write: async (bytes: Buffer, offset: number, length: number) => { if (stagingWriteFailure) { observedWriterFailure = true; throw new Error('diagnostic ENOSPC') } const chunk = bytes.subarray(offset, offset + length); node.content = Buffer.concat([node.content, chunk]); return { bytesWritten: chunk.length } }, chmod: async (value: number) => { outputEvents.push('chmod:' + canonical(path)); if (stagingChmodFailure) throw new Error('diagnostic EPERM'); node.mode = value }, sync: async () => { outputEvents.push('sync:' + canonical(path)) }, createReadStream: () => { if (changeTreeDuringRead) { treeEpoch++; changeTreeDuringRead = false } return Readable.from([node.content]) }, close: async () => { outputEvents.push('close:' + canonical(path)) } }
        const normalized = canonical(path), fd = nextFd++; dirs.set(fd, normalized)
        return { fd, stat: async () => directory(normalized), chmod: async (value: number) => { tree.get(normalized).mode = value }, sync: async () => undefined, close: async () => { dirs.delete(fd) } }
      },
    }))
    const mod = await import('./release-verifier.mjs')
    return { mod, path: '/protected/release.tar.gz', isClosed: () => closed, fileCloses: () => fileCloses,
      procFault: (kind: string) => { procFault = kind }, procFilesystemCalls: () => procFilesystemCalls,
      closeFile: async () => { await openedFile.close() }, replace: () => { backing = archiveFile(original) },
      mutate: () => { const bytes = Buffer.from(original); bytes[bytes.length - 1] ^= 1; writeFileSync(backing, bytes) }, insecure: () => { directoryMode = 0o777 },
      failClose: () => { closeFailure = true },
      failStageWrite: () => { stagingWriteFailure = true },
      failStageChmod: () => { stagingChmodFailure = true },
      outputEvents: () => outputEvents,
      mode: (path: string) => tree.get(path)?.mode,
      archiveClosedOutsideOwner: () => archiveClosedOutsideOwner,
      readsAfterWriterFailure: () => readsAfterWriterFailure,
      content: (path: string) => tree.get(path)?.content,
      paths: () => [...tree.keys()],
      treeFault: (kind: string) => {
        const leaf = tree.get('/protected/tree/VERSION')
        if (kind === 'content') leaf.content = Buffer.alloc(leaf.content.length, 88)
        if (kind === 'missing') tree.delete('/protected/tree/VERSION')
        if (kind === 'extra') tree.set('/protected/tree/unlisted', { ...leaf })
        if (kind === 'dependencies') tree.set('/protected/tree/node_modules', { directory: true })
        if (kind === 'owner') leaf.uid = 1000n
        if (kind === 'mode') leaf.mode = 0o666
        if (kind === 'hardlink') leaf.nlink = 2n
        if (kind === 'symlink') leaf.special = true
        if (kind === 'retired-root') changeTreeDuringRead = true
      },
    }
  }
  it('retains the actual read-only file handle through the callback and closes it before returning', async () => {
    const f = await fixture(); let during = false
    const result = await f.mod.withAuthenticatedReleaseArchive(f.path, options(original), async ({ report, fd }: any) => {
      expect(report.archiveSha256).toBe(sha(original)); expect(Number.isInteger(fd)).toBe(true)
      expect(f.isClosed()).toBe(false); during = true; return 'staged-only'
    })
    expect(f.procFilesystemCalls().length).toBeGreaterThanOrEqual(3); expect(during).toBe(true); expect(result.value).toBe('staged-only'); expect(f.isClosed()).toBe(true); expect(f.fileCloses()).toBe(1)
  })
  it.each(['replace', 'mutate', 'closeFile', 'throw'] as const)('refuses publication after callback %s and revokes its report', async action => {
    const f = await fixture(); let report: any
    await expect(f.mod.withAuthenticatedReleaseArchive(f.path, options(original), async (admitted: any) => {
      report = admitted.report
      if (action === 'throw') throw new Error('diagnostic staging failure')
      await f[action]()
    })).rejects.toMatchObject({ code: 'ARCHIVE_USE_UNCERTAIN', uncertain: true, archiveSha256: sha(original) })
    expect(f.isClosed()).toBe(true)
    await expect(f.mod.verifyAuthenticatedReleaseTree('/protected/tree', { authenticatedArchive: report, signingKey: key, keyId })).rejects.toMatchObject({ code: 'TRUST_REQUIRED' })
  })
  it.each([undefined, null, 0, ''])('refuses a falsy callback exception %s instead of returning a successful lifetime', async reason => {
    const f = await fixture(); let report: any
    await expect(f.mod.withAuthenticatedReleaseArchive(f.path, options(original), (admitted: any) => { report = admitted.report; throw reason })).rejects.toMatchObject({ code: 'ARCHIVE_USE_UNCERTAIN', uncertain: true })
    await expect(f.mod.verifyAuthenticatedReleaseTree('/protected/tree', { authenticatedArchive: report, signingKey: key, keyId })).rejects.toMatchObject({ code: 'TRUST_REQUIRED' })
  })
  it('rejects writable ancestry before opening the compressed file or calling the callback', async () => {
    const f = await fixture(); f.insecure(); let invoked = false
    await expect(f.mod.withAuthenticatedReleaseArchive(f.path, options(original), () => { invoked = true })).rejects.toMatchObject({ code: 'UNSAFE_MODE' })
    expect(invoked).toBe(false); expect(f.fileCloses()).toBe(0)
  })
  it.each([['filesystem', 'UNSAFE_TREE'], ['identity', 'FILE_CHANGED'], ['ancestry', 'FILE_CHANGED']])('rejects proc %s before archive admission', async (kind, code) => {
    const f = await fixture(); f.procFault(kind); let invoked = false
    await expect(f.mod.withAuthenticatedReleaseArchive(f.path, options(original), () => { invoked = true })).rejects.toMatchObject({ code })
    expect(invoked).toBe(false); expect(f.fileCloses()).toBe(0)
  })
  it.each([['filesystem', 'UNSAFE_TREE'], ['identity', 'FILE_CHANGED'], ['ancestry', 'FILE_CHANGED']])('rejects installed-tree proc %s using real module API observations', async (kind, code) => {
    const f = await fixture(); let treeFailure: any, treeSucceeded = false
    await expect(f.mod.withAuthenticatedReleaseArchive(f.path, options(original), async ({ report }: any) => {
      f.procFault(kind)
      try { await f.mod.verifyAuthenticatedReleaseTree('/protected/tree', { authenticatedArchive: report, signingKey: key, keyId }); treeSucceeded = true }
      catch (error) { treeFailure = error }
      throw new Error('diagnostic proc rejection')
    })).rejects.toMatchObject({ code: 'ARCHIVE_USE_UNCERTAIN' })
    expect(treeSucceeded).toBe(false); expect(treeFailure).toMatchObject({ code })
    expect(f.isClosed()).toBe(true)
  })
  it('retains uncertain retirement and refuses new verification without retrying the close', async () => {
    const f = await fixture(); f.failClose()
    await expect(f.mod.withAuthenticatedReleaseArchive(f.path, options(original), () => 'staged')).rejects.toMatchObject({ code: 'DESCRIPTOR_UNCERTAIN', uncertain: true })
    expect(f.fileCloses()).toBe(1)
    await expect(f.mod.verifyAuthenticatedReleaseArchive(f.path, options(original))).rejects.toMatchObject({ code: 'DESCRIPTOR_UNCERTAIN' })
    expect(f.fileCloses()).toBe(1)
  })
  it('admits verifications nested in one archive lifetime past the concurrency ceiling and bounds their depth', { tags: ['slow'] }, async () => {
    const f = await fixture()
    let innermost: any
    const nest = (levels: number): Promise<any> => levels === 0
      ? f.mod.verifyAuthenticatedReleaseArchive(f.path, options(original)).catch((error: any) => { innermost = error; throw error })
      : f.mod.withAuthenticatedReleaseArchive(f.path, options(original), () => nest(levels - 1))
    // An upgrade apply nests five admissions in one chain; the former flat ceiling of four refused it BUSY.
    await expect(nest(4)).resolves.toHaveProperty('value')
    await expect(nest(7)).resolves.toHaveProperty('value')
    expect(innermost).toBeUndefined()
    await expect(nest(8)).rejects.toMatchObject({ code: 'ARCHIVE_USE_UNCERTAIN' })
    expect(innermost).toMatchObject({ code: 'BUSY', message: 'Verification nesting ceiling reached' })
  })
  it('keeps the four-lifetime concurrency ceiling and admits work that outlives its parent afresh', async () => {
    const f = await fixture()
    let release!: () => void, later!: () => void, escaped!: Promise<unknown>
    const gate = new Promise<void>(resolve => { release = resolve }), after = new Promise<void>(resolve => { later = resolve })
    const lifetime = () => f.mod.withAuthenticatedReleaseArchive(f.path, options(original), () => gate)
    const held = [lifetime(), lifetime(), lifetime()]
    await f.mod.withAuthenticatedReleaseArchive(f.path, options(original), () => {
      escaped = after.then(() => f.mod.verifyAuthenticatedReleaseArchive(f.path, options(original)))
      return 'returned before its escaped work'
    })
    held.push(lifetime())
    await expect(f.mod.verifyAuthenticatedReleaseArchive(f.path, options(original))).rejects.toMatchObject({ code: 'BUSY', message: 'Verification concurrency ceiling reached' })
    later()
    await expect(escaped).rejects.toMatchObject({ code: 'BUSY', message: 'Verification concurrency ceiling reached' })
    release()
    await Promise.all(held)
    await expect(f.mod.verifyAuthenticatedReleaseArchive(f.path, options(original))).resolves.toBeDefined()
  })
  it('verifies complete actual source-byte closure through the strict tree branch in diagnostic identities', async () => {
    const f = await fixture()
    const { value } = await f.mod.withAuthenticatedReleaseArchive(f.path, options(original), ({ report }: any) => f.mod.verifyAuthenticatedReleaseTree('/protected/tree', { authenticatedArchive: report, signingKey: key, keyId }))
    expect(value.ok).toBe(true); expect(value.verifiedFiles).toBe(parseTarGzBuffer(original).filter(e => e.type === 'file').length)
  })
  it('streams authenticated retained bytes into a private stage and verifies its real modeled closure', async () => {
    const f = await fixture(); let report: any
    const { value } = await f.mod.withAuthenticatedReleaseArchive(f.path, options(original), async (held: any) => {
      report = held.report
      return f.mod.stageAuthenticatedReleaseArchive('/protected/staging', { authenticatedArchive: report, signingKey: key, keyId })
    })
    expect(value).toMatchObject({ ok: true, activated: false, installReady: false, runtimeDependenciesVerified: false })
    expect(f.content(`${value.stagedAt}/VERSION`).toString()).toBe('0.1.0\n')
    expect(f.isClosed()).toBe(true)
    await expect(f.mod.stageAuthenticatedReleaseArchive('/protected/staging', { authenticatedArchive: report, signingKey: key, keyId })).rejects.toMatchObject({ code: 'LIVE_ARCHIVE_REQUIRED' })
  })
  it('restores every authenticated file mode through its held output descriptor under creation mask 0077', async () => {
    const f = await fixture(0o077)
    const { value } = await f.mod.withAuthenticatedReleaseArchive(f.path, options(original), ({ report }: any) =>
      f.mod.stageAuthenticatedReleaseArchive('/protected/staging', { authenticatedArchive: report, signingKey: key, keyId }))
    const files = parseTarGzBuffer(original).filter(entry => entry.type === 'file')
    expect(new Set(files.map(entry => entry.mode))).toEqual(new Set([0o644, 0o755]))
    expect(f.mode(value.stagedAt)).toBe(0o700)
    expect(f.mode(`${value.stagedAt}/apps`)).toBe(0o755)
    expect(f.mode(`${value.stagedAt}/apps/api/src`)).toBe(0o755)
    for (const entry of files) {
      const path = `${value.stagedAt}/${entry.name}`
      expect(f.mode(path)).toBe(entry.mode)
      const operations = f.outputEvents().filter(event => event.endsWith(':' + path))
      expect(operations).toEqual(['chmod:' + path, 'sync:' + path, 'close:' + path, 'close:' + path])
    }
    expect(f.fileCloses()).toBe(1); expect(f.isClosed()).toBe(true)
  })
  it('retains the failed stage and revokes its report when output descriptor chmod fails', async () => {
    const f = await fixture(0o077); f.failStageChmod(); let report: any
    await expect(f.mod.withAuthenticatedReleaseArchive(f.path, options(original), async (held: any) => {
      report = held.report
      return f.mod.stageAuthenticatedReleaseArchive('/protected/staging', { authenticatedArchive: report, signingKey: key, keyId })
    })).rejects.toMatchObject({ code: 'ARCHIVE_USE_UNCERTAIN', stagingRetained: true })
    expect(f.outputEvents().some(event => event.startsWith('chmod:'))).toBe(true)
    expect(f.outputEvents().some(event => event.startsWith('sync:'))).toBe(false)
    expect(f.outputEvents().at(-1)?.startsWith('close:')).toBe(true)
    expect(f.fileCloses()).toBe(1); expect(f.isClosed()).toBe(true)
    await expect(f.mod.verifyAuthenticatedReleaseTree('/protected/tree', { authenticatedArchive: report, signingKey: key, keyId })).rejects.toMatchObject({ code: 'TRUST_REQUIRED' })
  })
  it.each(['resolve', 'reject'] as const)('restores the private process mask after the legacy extractor can %s', async outcome => {
    // Run the actual acquisition block with a legacy extractor that cannot restore file
    // modes itself. The process is modeled here; no worker-wide umask is changed.
    const source = readFileSync(new URL('./acquire-lifecycle-release.mjs', import.meta.url), 'utf8')
    const start = source.indexOf('              effectsStarted = true\n')
    const end = source.indexOf('              await sourcePin.verify();', start)
    expect(start).toBeGreaterThan(0); expect(end).toBeGreaterThan(start)
    const AsyncFunction = Object.getPrototypeOf(async () => {}).constructor
    const execute = new AsyncFunction('process', 'verifier', 'keyPin', 'trust', 'report',
      'let effectsStarted = false;\n' + source.slice(start, end) + '\nreturn staged')
    let mask = 0o077, observedMask = -1
    const maskWrites: number[] = [], report = {}, stage = { stagedAt: '/protected/staging/authenticated-fixture' }, failure = new Error('diagnostic legacy extraction failure')
    const processFixture = { umask(value: number) { const prior = mask; mask = value; maskWrites.push(value); return prior } }
    const verifier = { async stageAuthenticatedReleaseArchive(root: string, actual: any) {
      observedMask = mask
      expect(root).toBe('/opt/xpanel/staging'); expect(actual).toEqual({ signingKey: key, keyId, authenticatedArchive: report })
      await Promise.resolve()
      if (outcome === 'reject') throw failure
      return stage
    } }
    const pending = execute(processFixture, verifier, { bytes: key }, { keyId }, report)
    if (outcome === 'reject') await expect(pending).rejects.toBe(failure)
    else expect(await pending).toBe(stage)
    expect(observedMask).toBe(0o022); expect(mask).toBe(0o077)
    expect(maskWrites).toEqual([0o022, 0o077])
  })
  it.each([
    ['acquire-lifecycle-release.mjs', 'stageAuthenticatedReleaseArchive', 1],
    ['acquire-lifecycle-release.mjs', 'verifyAuthenticatedReleaseTree', 1],
    ['install-bootstrap.mjs', 'stageAuthenticatedReleaseArchive', 2],
  ] as const)('uses retained-report options at each %s %s call', async (filename, method, expectedCalls) => {
    // These installed and bootstrap entrypoints use distinct module lifetimes. Exercise their actual
    // option expressions with this verifier's branded report, without running the installer as root.
    const source = readFileSync(new URL('./' + filename, import.meta.url), 'utf8')
    const calls = [...source.matchAll(new RegExp('await (?:verifier\\.)?' + method + '\\([^,\\n]+, (\\{[^}\\n]+\\})\\)', 'g'))]
    expect(calls).toHaveLength(expectedCalls)
    for (const [, expression] of calls) {
      const f = await fixture(), archiveTrust = options(original)
      const callerOptions = new Function('keyPin', 'trust', 'archiveTrust', 'report', 'return (' + expression + ')')
      const { value } = await f.mod.withAuthenticatedReleaseArchive(f.path, archiveTrust, async ({ report }: any) => {
        const actual = callerOptions({ bytes: key }, { keyId }, archiveTrust, report)
        return method === 'stageAuthenticatedReleaseArchive'
          ? f.mod.stageAuthenticatedReleaseArchive('/protected/staging', actual)
          : f.mod.verifyAuthenticatedReleaseTree('/protected/tree', actual)
      })
      expect(value.ok).toBe(true)
      expect(f.isClosed()).toBe(true)
    }
  })
  it('retains an owned extracted stage when the archive path changes before lifetime retirement', async () => {
    const f = await fixture(); let stagedAt = ''
    await expect(f.mod.withAuthenticatedReleaseArchive(f.path, options(original), async ({ report }: any) => {
      const staged = await f.mod.stageAuthenticatedReleaseArchive('/protected/staging', { authenticatedArchive: report, signingKey: key, keyId })
      stagedAt = staged.stagedAt; f.replace()
    })).rejects.toMatchObject({ code: 'ARCHIVE_USE_UNCERTAIN', stagingRetained: true })
    expect(f.content(`${stagedAt}/VERSION`).toString()).toBe('0.1.0\n')
    expect(f.isClosed()).toBe(true)
  })
  it('awaits an unawaited actual extraction before retiring the archive descriptor', async () => {
    const f = await fixture()
    const result = await f.mod.withAuthenticatedReleaseArchive(f.path, options(original), ({ report }: any) => {
      void f.mod.stageAuthenticatedReleaseArchive('/protected/staging', { authenticatedArchive: report, signingKey: key, keyId })
      return 'callback-value-is-not-validation'
    })
    const version = f.paths().find((path: string) => path.startsWith('/protected/staging/authenticated-') && path.endsWith('/VERSION'))!
    expect(f.content(version).toString()).toBe('0.1.0\n')
    expect(result.value).toBe('callback-value-is-not-validation'); expect(f.isClosed()).toBe(true)
  })
  it('cannot turn an unawaited writer failure into callback-declared success', async () => {
    const f = await fixture(); f.failStageWrite()
    await expect(f.mod.withAuthenticatedReleaseArchive(f.path, options(original), ({ report }: any) => {
      void f.mod.stageAuthenticatedReleaseArchive('/protected/staging', { authenticatedArchive: report, signingKey: key, keyId })
      return { validation: 'claimed-ready' }
    })).rejects.toMatchObject({ code: 'ARCHIVE_USE_UNCERTAIN', stagingRetained: true })
    expect(f.paths().some((path: string) => path.startsWith('/protected/staging/authenticated-'))).toBe(true)
    expect(f.readsAfterWriterFailure()).toBeGreaterThan(0)
    expect(f.archiveClosedOutsideOwner()).toBe(false)
    expect(f.fileCloses()).toBe(1)
    expect(f.isClosed()).toBe(true)
  })
  it('binds extraction to the held signer and forbids another staging attempt', async () => {
    const f = await fixture()
    await expect(f.mod.withAuthenticatedReleaseArchive(f.path, options(original), ({ report }: any) =>
      f.mod.stageAuthenticatedReleaseArchive('/protected/staging', { authenticatedArchive: report, signingKey: key, keyId: 'other-key' })))
      .rejects.toMatchObject({ code: 'ARCHIVE_USE_UNCERTAIN' })
    const g = await fixture()
    await g.mod.withAuthenticatedReleaseArchive(g.path, options(original), async ({ report }: any) => {
      const staging = g.mod.stageAuthenticatedReleaseArchive('/protected/staging', { authenticatedArchive: report, signingKey: key, keyId })
      await expect(g.mod.stageAuthenticatedReleaseArchive('/protected/staging', { authenticatedArchive: report, signingKey: key, keyId })).rejects.toMatchObject({ code: 'STAGING_ALREADY_STARTED' })
      return staging
    })
    expect(g.isClosed()).toBe(true)
  })
  it.each(['content', 'missing', 'extra', 'dependencies', 'owner', 'mode', 'hardlink', 'symlink', 'retired-root'])('refuses tree %s without a stat-provider waiver', async kind => {
    const f = await fixture(); f.treeFault(kind)
    await expect(f.mod.withAuthenticatedReleaseArchive(f.path, options(original), ({ report }: any) => f.mod.verifyAuthenticatedReleaseTree('/protected/tree', { authenticatedArchive: report, signingKey: key, keyId }))).rejects.toMatchObject({ code: 'ARCHIVE_USE_UNCERTAIN' })
  })
})
