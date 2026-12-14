import { createHash } from 'node:crypto'
import { constants } from 'node:fs'
import { lstat, open, realpath, readlink } from 'node:fs/promises'
import { dirname, posix } from 'node:path'
import { ACTIVATION_KIND, ACTIVATION_PATH } from './management-tls-activation.mjs'

export const INSTALLATION_RECEIPT = '/var/lib/xpanel-lifecycle/installation.json'
export const OWNED_PANEL_UNITS = Object.freeze(['xpanel-api.service', 'xpanel-agent.service', 'xpanel-management-tls.service', 'xpanel-management-tls.timer'])
const SHA = /^[a-f0-9]{64}$/
const DECIMAL = /^(0|[1-9][0-9]{0,19})$/
const VERSION = /^(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)$/
const safe = (condition, code) => { if (!condition) throw Object.assign(new Error(code), { code }) }
const canonical = path => typeof path === 'string' && path.length <= 4096 && posix.isAbsolute(path) && posix.normalize(path) === path && !/[\0\r\n]/.test(path)
const object = (value, keys, code) => {
  safe(value && typeof value === 'object' && !Array.isArray(value) && [Object.prototype, null].includes(Object.getPrototypeOf(value)), code)
  safe(Reflect.ownKeys(value).length === keys.length && Reflect.ownKeys(value).every(key => keys.includes(key) && Object.hasOwn(Object.getOwnPropertyDescriptor(value, key) ?? {}, 'value')), code)
}
const freeze = value => { if (value && typeof value === 'object') { Object.values(value).forEach(freeze); Object.freeze(value) } return value }
const CLI_API_PATHS = Object.freeze(['/usr/local/bin/xuapi', '/opt/xpanel/bin/xuapi', '/usr/local/bin/xwhmapi', '/opt/xpanel/bin/xwhmapi'])
const CORE_REMOVABLE = Object.freeze([
  '/usr/local/bin/xpanel-ctl', '/opt/xpanel/bin/xpanel-ctl',
  ...OWNED_PANEL_UNITS.map(unit => `/etc/systemd/system/${unit}`),
  '/etc/systemd/system/multi-user.target.wants/xpanel-api.service', '/etc/systemd/system/multi-user.target.wants/xpanel-agent.service',
  '/etc/systemd/system/timers.target.wants/xpanel-management-tls.timer',
  '/etc/nginx/conf.d/xpanel-management.conf', '/etc/nginx/conf.d/xpanel-management-challenge.conf', '/etc/nginx/xpanel-management/ingress-secret.conf',
])
const REMOVABLE = new Set([...CORE_REMOVABLE, ...CLI_API_PATHS])
// The agent rewrites it when WHM saves a TLS policy, so the receipt cannot pin it; uninstall removes it by path.
const UNPINNED_REMOVABLE = Object.freeze(['/etc/nginx/xpanel-management/tls-policy.conf', '/etc/xpanel/management-access.json'])
export const isRemovableControlPlanePath = path => typeof path === 'string' && REMOVABLE.has(path)
// management-tls rewrites these on renewal, rebind, ingress repair and rollback. Its activation record names their bytes;
// the receipt's inode, size and hash stay install-time observations.
const TLS_REWRITTEN = Object.freeze({ '/etc/nginx/conf.d/xpanel-management.conf': 'ingressSha256', '/etc/nginx/xpanel-management/ingress-secret.conf': 'includeSha256', '/etc/nginx/conf.d/xpanel-management-challenge.conf': 'challengeSha256' })
const tlsRewritten = entry => Object.hasOwn(TLS_REWRITTEN, entry.path) && entry.kind === 'file'

const expectedLinkTarget = path => ['/usr/local/bin/xpanel-ctl', '/usr/local/bin/xuapi', '/usr/local/bin/xwhmapi'].includes(path)
  ? `/opt/xpanel/bin/${posix.basename(path)}`
  : path.startsWith('/etc/systemd/system/') && path.includes('.wants/')
    ? `/etc/systemd/system/${posix.basename(path)}`
    : null

/** Syntax only. A copied receipt is neither ownership proof nor authority to mutate the host. */
export function parseInstallationReceipt(value) {
  object(value, ['schemaVersion', 'product', 'status', 'officialReference', 'lastLifecycleReference', 'createdAt', 'source', 'runtime', 'writerProtocol', 'units', 'files'], 'INSTALLATION_RECEIPT_INVALID')
  safe(value.schemaVersion === 1 && value.product === 'xpanel' && ['bootstrap_pending', 'active', 'uninstalled'].includes(value.status) && value.officialReference === null, 'INSTALLATION_RECEIPT_INVALID')
  safe(value.lastLifecycleReference === null || typeof value.lastLifecycleReference === 'string' && /^XP-(?:JOB|LC)-[0-9]{4}-[0-9]{6,16}$/.test(value.lastLifecycleReference), 'INSTALLATION_REFERENCE_INVALID')
  safe(typeof value.createdAt === 'string' && /^\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d\.\d{3}Z$/.test(value.createdAt) && Number.isFinite(Date.parse(value.createdAt)), 'INSTALLATION_RECEIPT_INVALID')
  object(value.source, ['root', 'version', 'archiveSha256', 'manifestSha256', 'dependencyReceiptSha256', 'controlDbSchemaVersion'], 'INSTALLATION_SOURCE_INVALID')
  safe(value.source.root === '/opt/xpanel' && typeof value.source.version === 'string' && VERSION.test(value.source.version) && [value.source.archiveSha256, value.source.manifestSha256, value.source.dependencyReceiptSha256].every(v => typeof v === 'string' && SHA.test(v)) && Number.isSafeInteger(value.source.controlDbSchemaVersion) && value.source.controlDbSchemaVersion >= 1, 'INSTALLATION_SOURCE_INVALID')
  // systemctlSha256 and nginxSha256 are install-time observations. Package updates replace those files, so nothing compares them.
  object(value.runtime, ['nodePath', 'nodeVersion', 'nodeSha256', 'systemctlSha256', 'nginxSha256'], 'INSTALLATION_RUNTIME_INVALID')
  safe(canonical(value.runtime.nodePath) && !/^\/(?:home(?:\d+)?|tmp|var\/tmp)(?:\/|$)/.test(value.runtime.nodePath) && value.runtime.nodeVersion === '26.12.1' && [value.runtime.nodeSha256, value.runtime.systemctlSha256, value.runtime.nginxSha256].every(hash => typeof hash === 'string' && SHA.test(hash)), 'INSTALLATION_RUNTIME_INVALID')
  safe(value.writerProtocol === 'lifecycle-admission-v1', 'INSTALLATION_WRITERS_UNQUALIFIED')
  safe(Array.isArray(value.units) && value.units.length === OWNED_PANEL_UNITS.length && new Set(value.units).size === OWNED_PANEL_UNITS.length && value.units.every(unit => OWNED_PANEL_UNITS.includes(unit)), 'INSTALLATION_UNITS_INVALID')
  safe(Array.isArray(value.files) && (value.files.length === CORE_REMOVABLE.length || value.files.length === REMOVABLE.size), 'INSTALLATION_FILES_INVALID')
  const paths = new Set()
  for (const entry of value.files) {
    object(entry, ['path', 'kind', 'device', 'inode', 'size', 'mode', 'sha256', 'target'], 'INSTALLATION_FILE_INVALID')
    safe(isRemovableControlPlanePath(entry.path) && !paths.has(entry.path), 'INSTALLATION_FILE_NOT_REMOVABLE'); paths.add(entry.path)
    safe(['file', 'symlink'].includes(entry.kind) && typeof entry.device === 'string' && DECIMAL.test(entry.device) && typeof entry.inode === 'string' && DECIMAL.test(entry.inode) && Number.isSafeInteger(entry.size) && entry.size >= 0 && entry.size <= 1024 * 1024 && Number.isInteger(entry.mode) && entry.mode >= 0 && entry.mode <= 0o7777, 'INSTALLATION_FILE_INVALID')
    const expected = expectedLinkTarget(entry.path)
    if (entry.kind === 'file') {
      safe(expected === null, 'INSTALLATION_LINK_INVALID')
      safe(typeof entry.sha256 === 'string' && SHA.test(entry.sha256) && entry.target === null && (entry.mode & 0o6022) === 0, 'INSTALLATION_FILE_INVALID')
    } else {
      safe(expected !== null && entry.sha256 === null && entry.target === expected && entry.path !== expected, 'INSTALLATION_LINK_INVALID')
    }
  }
  for (const path of CORE_REMOVABLE) safe(paths.has(path), 'INSTALLATION_FILES_INCOMPLETE')
  if (CLI_API_PATHS.some(path => paths.has(path))) {
    for (const path of CLI_API_PATHS) safe(paths.has(path), 'INSTALLATION_FILES_INCOMPLETE')
  }
  return freeze(structuredClone(value))
}

export function requireLinuxRoot() {
  safe(process.platform === 'linux' && process.getuid?.() === 0 && process.geteuid?.() === 0, 'LINUX_ROOT_REQUIRED')
}

/** Retain and revalidate every actual root-owned ancestor FD across the callback. */
export async function withTrustedDirectory(path, callback) {
  safe(canonical(path) && typeof callback === 'function', 'TRUSTED_PATH_REQUIRED')
  const pins = []
  const verify = async () => {
    for (const pin of pins) {
      const [named, opened] = await Promise.all([lstat(pin.path, { bigint: true }), pin.handle.stat({ bigint: true })])
      safe(opened.isDirectory() && named.isDirectory() && !named.isSymbolicLink() && opened.uid === 0n && (opened.mode & 0o022n) === 0n && opened.dev === pin.device && opened.ino === pin.inode && named.dev === pin.device && named.ino === pin.inode, 'TRUSTED_PARENT_DRIFT')
    }
  }
  try {
    const paths = []; for (let current = path; ; current = dirname(current)) { paths.unshift(current); if (current === '/') break }
    for (const current of paths) {
      const handle = await open(current, constants.O_RDONLY | constants.O_DIRECTORY | constants.O_NOFOLLOW)
      const initial = await handle.stat({ bigint: true }); pins.push({ path: current, handle, device: initial.dev, inode: initial.ino })
      await verify()
    }
    const value = await callback(Object.freeze({ verify }))
    await verify()
    return value
  } finally {
    const errors = []
    for (const pin of pins.reverse()) try { await pin.handle.close() } catch (error) { errors.push(error) }
    if (errors.length) throw new AggregateError(errors, 'trusted directory descriptor retirement requires inspection')
  }
}

export async function assertTrustedDirectory(path) { return withTrustedDirectory(path, async () => {}) }

/** Read and retain a root-owned regular inode; no stat providers or caller receipts can replace native checks. */
export async function withTrustedFile(path, { maxBytes = 1024 * 1024, exactMode, sha256 } = {}, callback) {
  safe(canonical(path) && Number.isSafeInteger(maxBytes) && maxBytes >= 0 && maxBytes <= 256 * 1024 * 1024 && typeof callback === 'function', 'TRUSTED_FILE_OPTIONS_INVALID')
  return withTrustedDirectory(dirname(path), async ancestry => {
    const handle = await open(path, constants.O_RDONLY | constants.O_NOFOLLOW)
    try {
      const before = await handle.stat({ bigint: true })
      safe(before.isFile() && before.uid === 0n && before.gid === 0n && before.nlink === 1n && (before.mode & 0o6022n) === 0n && before.size >= 0n && before.size <= BigInt(maxBytes), 'TRUSTED_FILE_REQUIRED')
      if (exactMode !== undefined) safe(Number(before.mode & 0o7777n) === exactMode, 'TRUSTED_FILE_MODE')
      const bytes = Buffer.alloc(Number(before.size)); let offset = 0
      while (offset < bytes.length) { const actual = await handle.read(bytes, offset, bytes.length - offset, offset); safe(actual.bytesRead > 0, 'TRUSTED_FILE_CHANGED'); offset += actual.bytesRead }
      const digest = createHash('sha256').update(bytes).digest('hex')
      if (sha256 !== undefined) safe(digest === sha256, 'TRUSTED_FILE_HASH_DRIFT')
      const verify = async () => {
        await ancestry.verify()
        const [after, named] = await Promise.all([handle.stat({ bigint: true }), lstat(path, { bigint: true })])
        safe(after.isFile() && after.uid === before.uid && after.gid === before.gid && after.mode === before.mode && after.nlink === 1n && before.dev === after.dev && before.ino === after.ino && before.size === after.size && before.mtimeNs === after.mtimeNs && before.ctimeNs === after.ctimeNs && named.dev === before.dev && named.ino === before.ino && !named.isSymbolicLink(), 'TRUSTED_FILE_CHANGED')
      }
      await verify()
      const value = await callback(Object.freeze({ bytes, fd: handle.fd, sha256: digest, info: before, verify }))
      await verify()
      return value
    } finally { await handle.close() }
  })
}

export async function readTrustedFile(path, options) { return withTrustedFile(path, options, async ({ bytes, sha256, info }) => Object.freeze({ bytes, sha256, info })) }

export async function readInstallationReceipt() {
  requireLinuxRoot()
  return withTrustedFile(INSTALLATION_RECEIPT, { maxBytes: 64 * 1024, exactMode: 0o600 }, async actual => Object.freeze({ receipt: parseInstallationReceipt(JSON.parse(actual.bytes.toString('utf8'))), sha256: actual.sha256 }))
}

/** Pure: the first recorded identity field that the named inode no longer matches, or null. */
export function ownedFileDriftField(entry, named) {
  if (String(named.dev) !== entry.device) return 'device'
  if (!tlsRewritten(entry) && String(named.ino) !== entry.inode) return 'inode'
  if (!tlsRewritten(entry) && Number(named.size) !== entry.size) return 'size'
  if (Number(named.mode & 0o7777n) !== entry.mode) return 'mode'
  if (named.uid !== 0n || named.gid !== 0n) return 'owner'
  if (entry.kind !== 'symlink' && (!named.isFile() || named.isSymbolicLink() || named.nlink !== 1n)) return 'kind'
  return null
}
// The owned path is product-defined, never a secret; root-only diagnostics name it so a drift is inspectable.
const ownedFileDrift = (entry, field) => Object.assign(new Error('OWNED_FILE_DRIFT'), { code: 'OWNED_FILE_DRIFT', entryPath: entry.path, field })

export async function assertOwnedFile(entry) {
  await assertTrustedDirectory(dirname(entry.path))
  const named = await lstat(entry.path, { bigint: true })
  const field = ownedFileDriftField(entry, named)
  if (field) throw ownedFileDrift(entry, field)
  if (entry.kind === 'symlink') safe(named.isSymbolicLink() && await readlink(entry.path) === entry.target && await realpath(entry.path) === await realpath(entry.target), 'OWNED_LINK_DRIFT')
  else if (tlsRewritten(entry)) await readTrustedFile(entry.path, { maxBytes: 1024 * 1024, exactMode: entry.mode, sha256: await activationSha256(entry) })
  else {
    const opened = await readTrustedFile(entry.path, { maxBytes: 1024 * 1024, sha256: entry.sha256 })
    if (String(opened.info.dev) !== entry.device || String(opened.info.ino) !== entry.inode) throw ownedFileDrift(entry, 'inode')
  }
}

/** The bytes the last settled management TLS lifecycle served at this path. */
async function activationSha256(entry) {
  let record = null
  try { record = JSON.parse((await readTrustedFile(ACTIVATION_PATH, { maxBytes: 1024 * 1024, exactMode: 0o600 })).bytes.toString('utf8')) } catch { /* refused below */ }
  safe(record?.schemaVersion === 1 && record.kind === ACTIVATION_KIND && record.files && typeof record.files === 'object', 'OWNED_ACTIVATION_RECORD_INVALID')
  // Records written before challengeSha256 existed leave the challenge bound to its install-time bytes.
  const sha256 = Object.hasOwn(record.files, TLS_REWRITTEN[entry.path]) ? record.files[TLS_REWRITTEN[entry.path]] : entry.sha256
  safe(typeof sha256 === 'string' && SHA.test(sha256), 'OWNED_ACTIVATION_RECORD_INVALID')
  return sha256
}

/** A finite preservation plan, not uninstall authorization or TLS handoff proof. */
export function preservingUninstallPlan(receipt) {
  const parsed = parseInstallationReceipt(receipt); safe(parsed.status !== 'uninstalled', 'ALREADY_UNINSTALLED')
  const pinned = parsed.files.map(entry => entry.path)
  const missingCliApi = CLI_API_PATHS.filter(path => !pinned.includes(path))
  return freeze({ kind: 'uninstall', removal: [...pinned, ...missingCliApi, ...UNPINNED_REMOVABLE], stopUnits: [...OWNED_PANEL_UNITS], retain: ['/opt/xpanel', '/etc/xpanel', '/var/lib/xpanel', '/var/lib/xpanel-agent', '/var/lib/xpanel-lifecycle', '/var/lib/xpanel-management-tls', '/var/log/xpanel', '/etc/letsencrypt', '/home', '/var/mail', '/var/vmail', '/var/lib/mysql', '/var/lib/mariadb'], purge: false, restoreHistoricalAuthority: false })
}
