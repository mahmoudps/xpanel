import { execFileSync } from 'node:child_process'
import { createHash } from 'node:crypto'
import { chmodSync, chownSync, existsSync, lstatSync, mkdirSync, readdirSync, readFileSync, renameSync, rmSync, writeFileSync } from 'node:fs'
import { homedir } from 'node:os'
import { delimiter, dirname, join, relative, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'

const __dirname = dirname(fileURLToPath(import.meta.url))
const WORKSPACE_ROOT = resolve(__dirname, '..', '..')

export const PEER_IDENTITY_SOURCE_DIR = resolve(WORKSPACE_ROOT, 'rust', 'crates', 'xpanel-peer-identity')
export const PEER_IDENTITY_MANIFEST_PATH = resolve(PEER_IDENTITY_SOURCE_DIR, 'Cargo.toml')
export const DEFAULT_PEER_IDENTITY_ADDON_PATH = resolve(__dirname, 'bin', 'xpanel-peer-identity.node')

const sha256File = (path) => createHash('sha256').update(readFileSync(path)).digest('hex')

const isElfBinary = (bytes) =>
  bytes.length >= 4 && bytes[0] === 0x7f && bytes[1] === 0x45 && bytes[2] === 0x4c && bytes[3] === 0x46

const collectCrateInputs = (workspaceRoot, crateDir) => {
  const files = []
  for (const rootFile of ['Cargo.toml', 'Cargo.lock']) {
    const abs = join(workspaceRoot, rootFile)
    if (existsSync(abs)) files.push(abs)
  }
  const walkDir = (absDir) => {
    if (!existsSync(absDir)) return
    for (const entry of readdirSync(absDir, { withFileTypes: true }).sort((a, b) => a.name.localeCompare(b.name))) {
      if (entry.name.startsWith('.')) continue
      const abs = join(absDir, entry.name)
      if (entry.isDirectory()) walkDir(abs)
      else if (entry.isFile()) files.push(abs)
    }
  }
  for (const dir of [join(workspaceRoot, 'rust', 'crates', 'xpanel-core'), crateDir]) {
    const manifest = join(dir, 'Cargo.toml')
    if (existsSync(manifest)) files.push(manifest)
    const buildRs = join(dir, 'build.rs')
    if (existsSync(buildRs)) files.push(buildRs)
    walkDir(join(dir, 'src'))
  }
  const unique = [...new Set(files)].sort((a, b) => relative(workspaceRoot, a).localeCompare(relative(workspaceRoot, b)))
  const hash = createHash('sha256')
  for (const abs of unique) {
    const rel = relative(workspaceRoot, abs).replaceAll('\\', '/')
    const bytes = readFileSync(abs)
    hash.update(`${rel}\0${bytes.length}\0`)
    hash.update(bytes)
  }
  return hash.digest('hex')
}

const findCargo = (explicitCargo) => {
  const candidates = [
    explicitCargo,
    process.env.CARGO,
    ...(process.env.PATH ? process.env.PATH.split(delimiter).map(dir => join(dir, 'cargo')) : []),
    join(homedir(), '.cargo', 'bin', 'cargo'),
    '/usr/bin/cargo',
    '/usr/local/bin/cargo',
  ].filter(Boolean)
  for (const candidate of candidates) {
    if (existsSync(candidate)) return candidate
  }
  throw new Error('cargo executable not found in PATH or ~/.cargo/bin/cargo and no prebuilt ELF binary is present')
}

const installAtomicElf = (bytes, binaryPath, chownRoot) => {
  if (!isElfBinary(bytes)) {
    throw new Error(`Invalid ELF binary payload for ${binaryPath}`)
  }
  const outDir = dirname(binaryPath)
  mkdirSync(outDir, { recursive: true, mode: 0o755 })
  if (process.getuid?.() === 0 && chownRoot) {
    chownSync(outDir, 0, 0)
    chmodSync(outDir, 0o755)
  }
  const tmpPath = `${binaryPath}.tmp.${process.pid}.${Date.now()}`
  try {
    writeFileSync(tmpPath, bytes, { mode: 0o755 })
    chmodSync(tmpPath, 0o755)
    if (process.getuid?.() === 0 && chownRoot) {
      chownSync(tmpPath, 0, 0)
    }
    renameSync(tmpPath, binaryPath)
  } catch (err) {
    rmSync(tmpPath, { force: true })
    throw err
  }
}

/** Same build contract as the other native helpers: Linux Rust ELF N-API addon, root-owned 0755 output when run as root. */
export function buildPeerIdentityAddon(options = {}) {
  if (process.platform !== 'linux') throw new Error('xpanel-peer-identity native addon build requires Linux')
  const cratePath = options.cratePath ? resolve(options.cratePath) : PEER_IDENTITY_SOURCE_DIR
  const workspaceRoot = options.workspaceRoot ? resolve(options.workspaceRoot) : WORKSPACE_ROOT
  const binaryPath = options.outputPath ? resolve(options.outputPath) : DEFAULT_PEER_IDENTITY_ADDON_PATH
  const prebuiltPath = options.prebuiltPath ? resolve(options.prebuiltPath) : DEFAULT_PEER_IDENTITY_ADDON_PATH
  const chownRoot = options.chownRoot !== false

  let binaryBytes = null
  if (options.rebuild !== true && existsSync(prebuiltPath)) {
    const st = lstatSync(prebuiltPath)
    if (st.isSymbolicLink() || !st.isFile()) {
      throw new Error(`Prebuilt addon must be a regular file: ${prebuiltPath}`)
    }
    const candidate = readFileSync(prebuiltPath)
    if (!isElfBinary(candidate)) {
      throw new Error(`Prebuilt addon is not a valid ELF binary: ${prebuiltPath}`)
    }
    binaryBytes = candidate
  } else {
    const cargo = findCargo(options.cargo)
    const targetDir = options.targetDir ? resolve(options.targetDir) : (process.env.CARGO_TARGET_DIR ? resolve(process.env.CARGO_TARGET_DIR) : resolve(workspaceRoot, 'target'))
    execFileSync(cargo, ['build', '--release', '-p', 'xpanel-peer-identity', '--features', 'napi', '--target-dir', targetDir], {
      cwd: workspaceRoot,
      stdio: 'pipe',
      timeout: 300_000,
      env: { ...process.env, CARGO_BUILD_JOBS: '2' },
    })
    const compiledPath = join(targetDir, 'release', 'libxpanel_peer_identity.so')
    binaryBytes = readFileSync(compiledPath)
  }

  if (resolve(binaryPath) === resolve(prebuiltPath) && options.rebuild !== true && existsSync(binaryPath)) {
    chmodSync(binaryPath, 0o755)
    if (process.getuid?.() === 0 && chownRoot) chownSync(binaryPath, 0, 0)
  } else {
    installAtomicElf(binaryBytes, binaryPath, chownRoot)
  }

  return {
    binaryPath,
    cratePath,
    sourceSha256: collectCrateInputs(workspaceRoot, cratePath),
    binarySha256: sha256File(binaryPath),
  }
}

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  const outIdx = process.argv.indexOf('--output')
  const outputPath = outIdx >= 0 ? process.argv[outIdx + 1] : undefined
  const rebuild = process.argv.includes('--rebuild')
  process.stdout.write(`${JSON.stringify(buildPeerIdentityAddon({ ...(outputPath ? { outputPath } : {}), ...(rebuild ? { rebuild: true } : {}) }), null, 2)}\n`)
}
