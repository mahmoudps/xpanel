import { execFileSync, spawnSync } from 'node:child_process'
import { existsSync } from 'node:fs'
import { chmod, link, lstat, mkdir, mkdtemp, readFile, readdir, rm, stat, symlink, truncate, writeFile } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { dirname, join, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'
import { afterAll, beforeAll, beforeEach, describe, expect, it } from 'vitest'
// @ts-expect-error build.mjs is an untyped Node build script
import { buildAccountFileHelper } from '../../../helpers/account-files/build.mjs'

const resolveCargoExecutable = (): string | null => {
  const candidates = [
    process.env.CARGO,
    process.env.HOME ? join(process.env.HOME, '.cargo', 'bin', 'cargo') : undefined,
    '/usr/local/cargo/bin/cargo',
    '/usr/bin/cargo',
  ].filter((value): value is string => Boolean(value))
  for (const candidate of candidates) {
    if (existsSync(candidate)) return candidate
  }
  const which = spawnSync('which', ['cargo'], { encoding: 'utf8' })
  return which.status === 0 && which.stdout.trim() ? which.stdout.trim() : null
}

const workspaceRoot = resolve(dirname(fileURLToPath(import.meta.url)), '../../..')
const CARGO = resolveCargoExecutable()
// Unprivileged on purpose: the refusal cases rely on ordinary permission checks.
const compilable = process.platform === 'linux' && CARGO !== null && process.getuid?.() !== 0

const latestMtimeMs = async (target: string): Promise<number> => {
  const info = await lstat(target)
  if (!info.isDirectory()) return info.mtimeMs
  let latest = info.mtimeMs
  for (const entry of await readdir(target)) {
    const childMtime = await latestMtimeMs(join(target, entry))
    if (childMtime > latest) latest = childMtime
  }
  return latest
}

const isHarnessFresh = async (harnessBinary: string): Promise<boolean> => {
  if (!existsSync(harnessBinary)) return false
  const binaryMtime = (await stat(harnessBinary)).mtimeMs
  const inputs = [
    join(workspaceRoot, 'Cargo.toml'),
    join(workspaceRoot, 'rust', 'crates', 'xpanel-account-files', 'Cargo.toml'),
    join(workspaceRoot, 'rust', 'crates', 'xpanel-account-files', 'src'),
    join(workspaceRoot, 'rust', 'crates', 'xpanel-account-files', 'examples', 'unprivileged_ops_harness.rs'),
    join(workspaceRoot, 'rust', 'crates', 'xpanel-core', 'Cargo.toml'),
    join(workspaceRoot, 'rust', 'crates', 'xpanel-core', 'src'),
  ]
  const newestInput = Math.max(...await Promise.all(inputs.map(latestMtimeMs)))
  return binaryMtime >= newestInput
}

interface Envelope { protocolVersion: number; ok: boolean; op: string; result?: Record<string, unknown>; error?: { code: string; errnoName: string } }

describe.runIf(compilable)('account file helper move and copy operations', { tags: ['feature'] }, () => {
  let scratch = '', home = '', outside = '', harness = '', production = ''

  const run = (request: Record<string, unknown>, maxEntries = 10_000): Envelope => {
    const result = spawnSync(harness, [home, String(maxEntries)], { input: JSON.stringify(request), encoding: 'utf8', timeout: 10_000 })
    expect(result.status, result.stderr).toBe(0)
    const envelope = JSON.parse(result.stdout) as Envelope
    expect(envelope).toMatchObject({ protocolVersion: 2, op: request.op })
    return envelope
  }
  const refused = (request: Record<string, unknown>, code: string, errnoName?: string, maxEntries?: number): void => {
    const envelope = run(request, maxEntries)
    expect(envelope.ok).toBe(false)
    expect(envelope.error).toMatchObject({ code, ...(errnoName ? { errnoName } : {}) })
  }
  const names = async (directory: string): Promise<string[]> => (await readdir(directory)).sort()
  const modeOf = async (path: string): Promise<number> => (await stat(path)).mode & 0o7777

  beforeAll(async () => {
    scratch = await mkdtemp(join(tmpdir(), 'xpanel-helper-ops-'))
    harness = join(workspaceRoot, 'target', 'release', 'examples', 'unprivileged_ops_harness')
    if (!await isHarnessFresh(harness)) {
      execFileSync(CARGO!, ['build', '--release', '-p', 'xpanel-account-files', '--example', 'unprivileged_ops_harness'], {
        cwd: workspaceRoot,
        stdio: 'pipe',
        timeout: 120_000,
      })
    }
    production = buildAccountFileHelper({ outputPath: join(scratch, 'bin', 'xpanel-account-files'), chownRoot: false }).binaryPath
  }, 120_000)
  afterAll(async () => { if (scratch) await rm(scratch, { recursive: true, force: true }) })
  beforeEach(async () => {
    await rm(join(scratch, 'home'), { recursive: true, force: true })
    await rm(join(scratch, 'outside'), { recursive: true, force: true })
    home = join(scratch, 'home')
    outside = join(scratch, 'outside')
    await mkdir(join(home, 'public_html', 'theme', 'css'), { recursive: true })
    await mkdir(join(home, 'archive'))
    await mkdir(outside)
    await writeFile(join(home, 'public_html', 'index.php'), '<?php echo 1;')
    await chmod(join(home, 'public_html', 'index.php'), 0o644)
    await writeFile(join(home, 'public_html', 'theme', 'style.css'), 'body{}')
    await writeFile(join(home, 'public_html', 'theme', 'css', 'site.css'), 'a{}')
    await chmod(join(home, 'public_html', 'theme'), 0o755)
  })

  it('keeps the production supervisor root-only after the dispatch seam', () => {
    const request = { protocolVersion: 2, context: { username: 'alice', uid: 29101, gid: 29101, homeRoot: home }, request: { op: 'move', path: 'a', destination: 'b' } }
    const result = spawnSync(production, [], { input: JSON.stringify(request), encoding: 'utf8', timeout: 10_000 })
    expect(JSON.parse(result.stdout)).toMatchObject({ ok: false, op: 'move', error: { code: 'PRECONDITION_FAILED', errnoName: 'EPERM' } })
  })

  it('renames in place and moves across folders, keeping bytes and the entry own mode', async () => {
    expect(run({ op: 'move', path: 'public_html/index.php', destination: 'public_html/home.php' })).toMatchObject({
      ok: true, result: { name: 'home.php', path: 'public_html/home.php', kind: 'file', sizeBytes: 13, mode: 0o644 } })
    expect(run({ op: 'move', path: 'public_html/theme', destination: 'archive/theme-old' })).toMatchObject({
      ok: true, result: { name: 'theme-old', path: 'archive/theme-old', kind: 'directory', sizeBytes: 0, mode: 0o755 } })
    expect(await readFile(join(home, 'public_html', 'home.php'), 'utf8')).toBe('<?php echo 1;')
    expect(await readFile(join(home, 'archive', 'theme-old', 'css', 'site.css'), 'utf8')).toBe('a{}')
    expect(await names(join(home, 'public_html'))).toEqual(['home.php'])
  })

  it('never replaces an existing destination', async () => {
    await writeFile(join(home, 'archive', 'index.php'), 'keep')
    refused({ op: 'move', path: 'public_html/index.php', destination: 'archive/index.php' }, 'CONFLICT', 'EEXIST')
    expect(await readFile(join(home, 'archive', 'index.php'), 'utf8')).toBe('keep')
    expect(await readFile(join(home, 'public_html', 'index.php'), 'utf8')).toBe('<?php echo 1;')
  })

  it.each([
    ['../outside/x', 'FORBIDDEN'], ['/etc/x', 'FORBIDDEN'], ['public_html/../../outside/x', 'FORBIDDEN'], ['.trash/x', 'FORBIDDEN'],
    ['public_html/theme', 'VALIDATION'], ['public_html/theme/css/inner', 'VALIDATION'], ['a//b', 'FORBIDDEN'], ['', 'VALIDATION'],
  ])('refuses destination %j for both operations without writing', async (destination, code) => {
    for (const op of ['move', 'copy']) refused({ op, path: 'public_html/theme', destination }, code)
    expect(await names(outside)).toEqual([])
    expect(await names(join(home, 'public_html'))).toEqual(['index.php', 'theme'])
  })

  it('refuses symlink escapes in the destination parent and symlinked or hardlinked sources', async () => {
    await symlink(outside, join(home, 'escape'))
    await symlink(join(outside, 'secret'), join(home, 'public_html', 'link'))
    await writeFile(join(outside, 'secret'), 'outside')
    await link(join(home, 'public_html', 'index.php'), join(home, 'archive', 'hard.php'))
    for (const op of ['move', 'copy']) {
      refused({ op, path: 'public_html/theme', destination: 'escape/theme' }, 'FORBIDDEN', 'ELOOP')
      refused({ op, path: 'escape/secret', destination: 'archive/secret' }, 'FORBIDDEN', 'ELOOP')
      refused({ op, path: 'public_html/link', destination: 'archive/link' }, 'FORBIDDEN', 'ELOOP')
      refused({ op, path: 'archive/hard.php', destination: 'archive/other.php' }, 'FORBIDDEN', 'EMLINK')
    }
    expect(await names(outside)).toEqual(['secret'])
    expect(await names(join(home, 'archive'))).toEqual(['hard.php'])
  })

  it('copies a file and a tree within the permission ceilings and leaves the source untouched', async () => {
    await chmod(join(home, 'public_html', 'theme', 'style.css'), 0o600)
    await chmod(join(home, 'public_html', 'theme', 'css', 'site.css'), 0o400)
    expect(run({ op: 'copy', path: 'public_html/index.php', destination: 'archive/index.php' })).toMatchObject({
      ok: true, result: { path: 'archive/index.php', kind: 'file', sizeBytes: 13, mode: 0o640 } })
    expect(run({ op: 'copy', path: 'public_html/theme', destination: 'archive/theme' })).toMatchObject({
      ok: true, result: { path: 'archive/theme', kind: 'directory', sizeBytes: 0, mode: 0o750 } })
    expect(await readFile(join(home, 'archive', 'index.php'), 'utf8')).toBe('<?php echo 1;')
    expect(await readFile(join(home, 'archive', 'theme', 'style.css'), 'utf8')).toBe('body{}')
    expect(await modeOf(join(home, 'archive', 'theme', 'style.css'))).toBe(0o600)
    expect(await modeOf(join(home, 'archive', 'theme', 'css', 'site.css'))).toBe(0o400)
    expect(await modeOf(join(home, 'public_html', 'index.php'))).toBe(0o644)
    expect(await names(join(home, 'archive'))).toEqual(['index.php', 'theme'])
    expect(await names(join(home, 'public_html', 'theme'))).toEqual(['css', 'style.css'])
  })

  it('refuses an existing destination, a symlink inside the tree and an oversize tree before writing anything', async () => {
    await mkdir(join(home, 'archive', 'theme'))
    refused({ op: 'copy', path: 'public_html/theme', destination: 'archive/theme' }, 'CONFLICT', 'EEXIST')
    await rm(join(home, 'archive', 'theme'), { recursive: true })
    await symlink('/etc/passwd', join(home, 'public_html', 'theme', 'css', 'passwd'))
    refused({ op: 'copy', path: 'public_html/theme', destination: 'archive/theme' }, 'FORBIDDEN', 'ELOOP')
    await rm(join(home, 'public_html', 'theme', 'css', 'passwd'))
    refused({ op: 'copy', path: 'public_html/theme', destination: 'archive/theme' }, 'LIMIT_EXCEEDED', undefined, 3)
    await truncate(join(home, 'public_html', 'theme', 'style.css'), 128 * 1024 * 1024 + 1)
    refused({ op: 'copy', path: 'public_html/theme', destination: 'archive/theme' }, 'LIMIT_EXCEEDED')
    expect(await names(join(home, 'archive'))).toEqual([])
  })

  it('cleans its staging tree when the copy fails after writing started', async () => {
    // Metadata passes the scan; the unreadable file fails only once the staging tree exists.
    await chmod(join(home, 'public_html', 'theme', 'css', 'site.css'), 0o000)
    refused({ op: 'copy', path: 'public_html/theme', destination: 'archive/theme' }, 'FORBIDDEN', 'EACCES')
    expect(await names(join(home, 'archive'))).toEqual([])
    await expect(lstat(join(home, 'archive', 'theme'))).rejects.toMatchObject({ code: 'ENOENT' })
  })
})
