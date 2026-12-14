import { createHash } from 'node:crypto'
import { mkdtempSync, readFileSync, rmSync, statSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { afterEach, describe, expect, it } from 'vitest'
import type { HelperDigestFiles } from './installed-helper-digest.ts'
import { refreshAccountFileHelperIfStale, refreshInstalledHelperIfStale } from './refresh-account-file-helper.ts'

const dirs: string[] = []
afterEach(() => {
  for (const dir of dirs.splice(0)) rmSync(dir, { recursive: true, force: true })
})

const sha256 = (bytes: Buffer | string): string => createHash('sha256').update(bytes).digest('hex')
const elfBytes = (tag: string): Buffer => Buffer.concat([Buffer.from([0x7f, 0x45, 0x4c, 0x46]), Buffer.from(tag, 'utf8')])

const testDigestFiles: HelperDigestFiles = {
  async lstat(path) {
    try {
      const info = statSync(path)
      return { isFile: () => info.isFile(), isSymbolicLink: () => false, uid: 0, mode: 0o100644, size: info.size }
    } catch {
      return null
    }
  },
  async read(path) {
    return readFileSync(path)
  },
}

describe('refreshAccountFileHelperIfStale & refreshInstalledHelperIfStale', { tags: ['unit'] }, () => {
  it('installs an updated prebuilt ELF helper once and returns unchanged when SHA-256 already matches', async () => {
    const root = mkdtempSync(join(tmpdir(), 'xpanel-helper-refresh-'))
    dirs.push(root)
    const binaryPath = join(root, 'xpanel-account-files')
    const releaseBinaryPath = join(root, 'release-xpanel-account-files')
    const oldElf = elfBytes('old-binary-v1')
    const newElf = elfBytes('new-binary-v2')
    writeFileSync(binaryPath, oldElf, { mode: 0o755 })
    writeFileSync(binaryPath + '.sha256', `${sha256(oldElf)}\n`, { mode: 0o644 })
    writeFileSync(binaryPath + '.source.sha256', `${sha256('legacy-c-source')}\n`, { mode: 0o644 })
    writeFileSync(releaseBinaryPath, newElf, { mode: 0o755 })

    let verifications = 0
    const first = await refreshAccountFileHelperIfStale(binaryPath, {
      releaseBinaryPath,
      digestFiles: testDigestFiles,
      chownRoot: false,
      verifyBinary: async (_path, expected) => { verifications += 1; return expected! },
    })
    expect(first).toBe('refreshed')
    expect(verifications).toBe(1)
    expect(readFileSync(binaryPath).equals(newElf)).toBe(true)
    expect(readFileSync(binaryPath + '.sha256', 'utf8').trim()).toBe(sha256(newElf))
    expect(() => statSync(binaryPath + '.source.sha256')).toThrow()

    const second = await refreshAccountFileHelperIfStale(binaryPath, {
      releaseBinaryPath,
      digestFiles: testDigestFiles,
      chownRoot: false,
      verifyBinary: async (_path, expected) => { verifications += 1; return expected! },
    })
    expect(second).toBe('unchanged')
    expect(verifications).toBe(2)
  })

  it('refuses to overwrite when installed binary verification fails', async () => {
    const root = mkdtempSync(join(tmpdir(), 'xpanel-helper-refresh-'))
    dirs.push(root)
    const binaryPath = join(root, 'xpanel-account-files')
    const releaseBinaryPath = join(root, 'release-xpanel-account-files')
    const newElf = elfBytes('new-binary-v2')
    writeFileSync(binaryPath, 'tampered-binary', { mode: 0o755 })
    writeFileSync(binaryPath + '.sha256', `${sha256('authentic-binary')}\n`, { mode: 0o644 })
    writeFileSync(releaseBinaryPath, newElf, { mode: 0o755 })

    await expect(refreshAccountFileHelperIfStale(binaryPath, {
      releaseBinaryPath,
      digestFiles: testDigestFiles,
      chownRoot: false,
      verifyBinary: async () => { throw new Error('digest mismatch') },
    })).rejects.toThrow('digest mismatch')
    expect(readFileSync(binaryPath, 'utf8')).toBe('tampered-binary')
  })

  it('supports generic helper binaries (xpanel-terminal-pty) and skips non-ELF release artifacts', async () => {
    const root = mkdtempSync(join(tmpdir(), 'xpanel-helper-refresh-'))
    dirs.push(root)
    const binaryPath = join(root, 'xpanel-terminal-pty')
    const releaseBinaryPath = join(root, 'release-xpanel-terminal-pty')
    const oldElf = elfBytes('pty-v1')
    const newElf = elfBytes('pty-v2')
    writeFileSync(binaryPath, oldElf, { mode: 0o755 })
    writeFileSync(binaryPath + '.sha256', `${sha256(oldElf)}\n`, { mode: 0o644 })
    writeFileSync(releaseBinaryPath, 'not-an-elf-binary', { mode: 0o755 })

    const invalid = await refreshInstalledHelperIfStale(binaryPath, {
      releaseBinaryPath,
      digestFiles: testDigestFiles,
      chownRoot: false,
      verifyBinary: async (_path, expected) => expected!,
    })
    expect(invalid).toBe('skipped')
    expect(readFileSync(binaryPath).equals(oldElf)).toBe(true)

    writeFileSync(releaseBinaryPath, newElf, { mode: 0o755 })
    writeFileSync(releaseBinaryPath + '.sha256', `${sha256(newElf)}\n`, { mode: 0o644 })
    const valid = await refreshInstalledHelperIfStale(binaryPath, {
      releaseBinaryPath,
      digestFiles: testDigestFiles,
      chownRoot: false,
      verifyBinary: async (_path, expected) => expected!,
    })
    expect(valid).toBe('refreshed')
    expect(readFileSync(binaryPath).equals(newElf)).toBe(true)
    expect(readFileSync(binaryPath + '.sha256', 'utf8').trim()).toBe(sha256(newElf))
  })
})
