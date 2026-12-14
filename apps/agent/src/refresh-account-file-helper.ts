import { createHash } from 'node:crypto'
import { chmodSync, chownSync, existsSync, lstatSync, readFileSync, renameSync, rmSync, writeFileSync } from 'node:fs'
import { fileURLToPath } from 'node:url'
import { verifyHelperBinary } from './account-file-runner.ts'
import { readInstalledHelperDigest, type HelperDigestFiles } from './installed-helper-digest.ts'

export const DEFAULT_ACCOUNT_FILES_RELEASE_BINARY_PATH = fileURLToPath(
  new URL('../../../helpers/account-files/bin/xpanel-account-files', import.meta.url),
)
export const DEFAULT_TERMINAL_PTY_RELEASE_BINARY_PATH = fileURLToPath(
  new URL('../../../helpers/terminal-pty/bin/xpanel-terminal-pty', import.meta.url),
)

const ELF_MAGIC = Buffer.from([0x7f, 0x45, 0x4c, 0x46])
const sha256Hex = (bytes: Buffer): string => createHash('sha256').update(bytes).digest('hex')

export interface RefreshInstalledHelperOptions {
  readonly releaseBinaryPath?: string
  readonly digestFiles?: HelperDigestFiles
  readonly chownRoot?: boolean
  readonly verifyBinary?: (binaryPath: string, expectedSha256?: string) => Promise<string>
}

export type RefreshAccountFileHelperOptions = RefreshInstalledHelperOptions

/**
 * Atomically updates a root-owned helper binary (`/opt/xpanel/bin/xpanel-account-files` or
 * `/opt/xpanel/bin/xpanel-terminal-pty`) from the release's prebuilt Rust ELF binary whenever
 * the existing installed binary still matches its `<binaryPath>.sha256` receipt and the release
 * binary SHA-256 differs. Any tampered installed binary fails `verifyHelperBinary` first.
 */
export async function refreshInstalledHelperIfStale(
  binaryPath: string,
  options: RefreshInstalledHelperOptions = {},
): Promise<'unchanged' | 'refreshed' | 'skipped'> {
  if (!existsSync(binaryPath)) return 'skipped'
  const installedSha256 = await readInstalledHelperDigest(binaryPath, options.digestFiles)
  if (!installedSha256) return 'skipped'
  const verify = options.verifyBinary ?? verifyHelperBinary
  await verify(binaryPath, installedSha256)

  const releaseBinaryPath = options.releaseBinaryPath ?? DEFAULT_ACCOUNT_FILES_RELEASE_BINARY_PATH
  if (!existsSync(releaseBinaryPath)) return 'skipped'

  const suffix = `.${process.pid}.new`
  const nextBinary = binaryPath + suffix
  const nextDigest = binaryPath + '.sha256' + suffix
  const chownRoot = options.chownRoot ?? (process.getuid?.() === 0)
  try {
    const releaseStat = lstatSync(releaseBinaryPath)
    if (!releaseStat.isFile() || releaseStat.isSymbolicLink() || releaseStat.size < ELF_MAGIC.length) {
      throw new Error('release helper binary must be a non-symlink regular ELF file')
    }
    const releaseBytes = readFileSync(releaseBinaryPath)
    if (!releaseBytes.subarray(0, ELF_MAGIC.length).equals(ELF_MAGIC)) {
      throw new Error('release helper binary is not a valid ELF executable')
    }
    const releaseSha256 = sha256Hex(releaseBytes)
    const releaseSidecar = releaseBinaryPath + '.sha256'
    if (existsSync(releaseSidecar)) {
      const sidecarStat = lstatSync(releaseSidecar)
      if (!sidecarStat.isFile() || sidecarStat.isSymbolicLink()) {
        throw new Error('release helper digest sidecar must be a regular file')
      }
      const expectedSidecar = readFileSync(releaseSidecar, 'utf8').trim().toLowerCase()
      if (!/^[0-9a-f]{64}$/.test(expectedSidecar) || expectedSidecar !== releaseSha256) {
        throw new Error('release helper binary digest sidecar mismatch')
      }
    }

    if (releaseSha256 === installedSha256) return 'unchanged'

    writeFileSync(nextBinary, releaseBytes, { mode: 0o755 })
    chmodSync(nextBinary, 0o755)
    if (chownRoot) chownSync(nextBinary, 0, 0)
    writeFileSync(nextDigest, `${releaseSha256}\n`, { mode: 0o644 })
    chmodSync(nextDigest, 0o644)
    if (chownRoot) chownSync(nextDigest, 0, 0)

    renameSync(nextBinary, binaryPath)
    renameSync(nextDigest, binaryPath + '.sha256')
    rmSync(binaryPath + '.source.sha256', { force: true })
    return 'refreshed'
  } catch (error) {
    rmSync(nextBinary, { force: true })
    rmSync(nextDigest, { force: true })
    process.stderr.write(`xpanel-agent helper refresh skipped: ${error instanceof Error ? error.message : String(error)}\n`)
    return 'skipped'
  }
}

export async function refreshAccountFileHelperIfStale(
  binaryPath: string,
  options: RefreshAccountFileHelperOptions = {},
): Promise<'unchanged' | 'refreshed' | 'skipped'> {
  return refreshInstalledHelperIfStale(binaryPath, {
    ...options,
    releaseBinaryPath: options.releaseBinaryPath ?? DEFAULT_ACCOUNT_FILES_RELEASE_BINARY_PATH,
  })
}
