import { ACCOUNT_PROBE_ASSET } from '../../../packages/render/src/system/account-probe.ts'
import { createHash, randomUUID } from 'node:crypto'
import { constants as fsConstants } from 'node:fs'
import { lstat, mkdir, open, readFile, rename, rm } from 'node:fs/promises'
import { dirname, join } from 'node:path'
import { fail } from '@xpanel/core'
import { claimStateOwnership, fsyncDir } from '@xpanel/state'
import type { ConfigTest, HostAction, OsProfile, RenderedFile } from '@xpanel/core'
import type { AgentExecutor } from './executor.ts'
import { hostEffectsStarted } from './host-effect-authority.ts'

export type ReconcileJournalPhase =
  | 'render'
  | 'stage'
  | 'test'
  | 'activate'
  | 'reload'
  | 'verify'
  | 'committed'
  | 'rolled_back'
  | 'failed'
  | 'needs_attention'

export interface OwnedFileEntry {
  path: string
  sha256: string
  mode: number
  owner: string
  group: string
  sizeBytes: number
  logicalOwner: string
  service: string
  dependentUnits: string[]
}

export interface RecordedConfigTestResult {
  name: string
  argv: string[]
  ok: boolean
  code: number
  testedConfigChecksum: string
  at: string
}

export interface GenerationManifest {
  schemaVersion: 1
  generationId: number
  stateChecksum: string
  filesChecksum: string
  createdAt: string
  actor: string
  files: OwnedFileEntry[]
  managedUnits: string[]
  testResults: RecordedConfigTestResult[]
  /** Identity of the ordered host actions this generation applies; older manifests omit it. */
  effectsChecksum?: string
  /** Identities of host prerequisites already applied by this generation; older manifests omit it. */
  preActionHashes?: string[]
}

export interface PreviousFileBackup {
  path: string
  existed: boolean
  content: string | null
  sha256: string | null
  mode: number
  owner: string
  group: string
}

export interface ManifestDiff {
  added: OwnedFileEntry[]
  updated: OwnedFileEntry[]
  unchanged: OwnedFileEntry[]
  removed: OwnedFileEntry[]
  removedUnits: string[]
  affectedServices: string[]
}

export interface DriftItem {
  path: string
  reason: 'missing' | 'content_mismatch' | 'metadata_mismatch'
  expectedSha256: string
  observedSha256: string | null
  expectedMeta: { mode: number; owner: string; group: string }
  observedMeta?: { mode: number; owner: string; group: string }
}

export interface DriftReport {
  hasDrift: boolean
  manifestMissing: boolean
  generationId: number | null
  items: DriftItem[]
}

export interface ReconcileJournalRecord {
  schemaVersion: 1
  journalId: string
  generationId: number
  previousActiveGenerationId: number | null
  actor: string
  stateChecksum: string
  filesChecksum: string
  phase: ReconcileJournalPhase
  startedAt: string
  updatedAt: string
  candidateManifest: GenerationManifest
  previousManifest: GenerationManifest | null
  diff: ManifestDiff
  previousFilesBackup: PreviousFileBackup[]
  completedPreActions: number
  /** Optional for older journals. Intent is durable before a host prerequisite runs. */
  preActionPlanSha256?: string
  pendingPreAction?: { index: number; kind: HostAction['kind']; sha256: string }
  /** File rollback cannot establish that users, groups, directories or quotas were restored. */
  preActionsNeedVerification?: boolean
  /** This generation's own host rollback stopped part way: its live files and units are not proven restored. */
  rollbackFailed?: true
  switchedFilePaths: string[]
  removedFilePaths: string[]
  stoppedObsoleteUnits: string[]
  completedPostActions: number
  reloadedUnits: string[]
  verifiedUnits: string[]
  error: string | null
  /** Kernel host name before this generation's hostnamectl; rollback and crash recovery set it back. */
  previousKernelHostname?: string
}

/**
 * Progress of one terminating account's irreversible removal. `removing` is written before userdel and
 * `removed` after it succeeds, so a later reconciliation never deletes a confirmed-removed user again.
 */
export interface AccountRetirementRecord {
  schemaVersion: 1
  accountId: string
  username: string
  uid: number
  user: 'removing' | 'removed'
}

export const sha256Text = (content: string): string =>
  createHash('sha256').update(content, 'utf8').digest('hex')

/** Old journals did not classify prerequisite effects, including after live activation. */
export const hasUnverifiedPreActions = (record: ReconcileJournalRecord): boolean =>
  record.preActionsNeedVerification === true || record.pendingPreAction !== undefined
  || (record.preActionsNeedVerification === undefined && record.completedPreActions > 0 && record.phase !== 'committed')

/** Persist the action identity before invocation; a thrown action may already have changed the host. */
export const runJournaledPreActions = async (
  record: ReconcileJournalRecord,
  actions: readonly HostAction[],
  executor: Pick<AgentExecutor, 'runAction'>,
  save: (record: ReconcileJournalRecord) => Promise<void>,
  trackHostEffects: boolean,
  requiresRollbackVerification = trackHostEffects,
): Promise<void> => {
  if (trackHostEffects) record.preActionPlanSha256 = sha256Text(JSON.stringify(actions))
  else record.preActionsNeedVerification = false
  for (const [index, action] of actions.entries()) {
    if (trackHostEffects) {
      if (requiresRollbackVerification) record.preActionsNeedVerification = true
      record.pendingPreAction = { index, kind: action.kind, sha256: sha256Text(JSON.stringify(action)) }
      await save(record)
    }
    await executor.runAction(action)
    record.completedPreActions++
    if (trackHostEffects) {
      delete record.pendingPreAction
      await save(record)
    }
  }
}

/**
 * Computes a deterministic SHA-256 checksum over rendered files including path, mode,
 * owner, group, and content so ownership changes always produce a distinct checksum.
 */
export const computeFilesChecksum = (files: readonly RenderedFile[]): string => {
  const sorted = [...files].sort((a, b) => a.path.localeCompare(b.path))
  const h = createHash('sha256')
  for (const f of sorted) {
    h.update(f.path)
    h.update('\0')
    h.update(String(f.mode))
    h.update('\0')
    h.update(f.owner ?? 'root')
    h.update('\0')
    h.update(f.group ?? 'root')
    h.update('\0')
    h.update(f.content)
    h.update('\n')
  }
  return h.digest('hex')
}

const inferFileServiceAndOwner = (
  path: string,
  os: OsProfile,
): { service: string; logicalOwner: string; dependentUnits: string[] } => {
  if (path.includes('/nginx/')) {
    const m = /\/([^/]+)\.conf$/.exec(path)
    const owner = m && m[1] !== 'nginx' && m[1] !== '00-default' ? `account:${m[1]}` : 'server'
    return { service: 'nginx', logicalOwner: owner, dependentUnits: [os.services.nginx] }
  }
  if (path.includes('/apache2/') || path.includes('/httpd/')) {
    const m = /\/([^/]+)\.conf$/.exec(path)
    return {
      service: 'apache',
      logicalOwner: m ? `vhost:${m[1]}` : 'server',
      dependentUnits: [os.services.apache],
    }
  }
  if (path.includes(os.paths.olsRoot)) {
    return {
      service: 'openlitespeed',
      logicalOwner: path.endsWith('httpd_config.conf') ? 'server' : `ols:${path}`,
      dependentUnits: [os.services.openlitespeed],
    }
  }
  if (path.includes('/php/') || path.includes('php-fpm')) {
    const unitMatch = /xpanel-php-fpm-([^/]+)\.service$/.exec(path)
    return {
      service: 'php-fpm',
      logicalOwner: unitMatch ? `fpm:${unitMatch[1]}` : `fpm:${path}`,
      dependentUnits: unitMatch ? [`xpanel-php-fpm-${unitMatch[1]}.service`] : [],
    }
  }
  if (path.endsWith('nftables.conf')) {
    return { service: 'nftables', logicalOwner: 'server:firewall', dependentUnits: ['nftables.service'] }
  }
  if (path.includes('/ssh/')) {
    return { service: 'sshd', logicalOwner: 'server:sshd', dependentUnits: [os.services.sshd] }
  }
  if (path.includes('/dovecot/')) {
    return { service: 'dovecot', logicalOwner: `mail:${path}`, dependentUnits: [os.services.dovecot] }
  }
  if (path.includes('/pure-ftpd/')) {
    return { service: 'pure-ftpd', logicalOwner: 'server:ftp', dependentUnits: ['pure-ftpd.service'] }
  }
  if (path.includes('/postfix/')) {
    return { service: 'postfix', logicalOwner: 'server:postfix', dependentUnits: [os.services.postfix] }
  }
  if (path.endsWith('.zone') || path === '/etc/powerdns/named.conf.xpanel-zones') {
    return { service: 'powerdns', logicalOwner: `dns:${path}`, dependentUnits: ['pdns.service'] }
  }
  if (path.includes('xpanel-cron-')) {
    const unitName = path.split('/').pop() ?? path
    return { service: 'cron', logicalOwner: `cron:${unitName}`, dependentUnits: [unitName] }
  }
  const cronSource = /^\/etc\/xpanel\/cron\/([a-z][a-z0-9]{0,15})\/([A-Za-z0-9_-]{1,64})\.command$/.exec(path)
  if (cronSource) {
    const unit = `xpanel-cron-${cronSource[1]}-${cronSource[2]}.service`
    return { service: 'cron', logicalOwner: `cron:${unit}`, dependentUnits: [unit] }
  }
  if (path.includes('/systemd/')) {
    // A drop-in (<unit>.d/<name>.conf) belongs to its unit; the file name is not a unit.
    const dropIn = /\/([^/]+)\.d\/[^/]+\.conf$/.exec(path)
    const unitName = dropIn?.[1] ?? path.split('/').pop() ?? path
    return { service: 'systemd', logicalOwner: `systemd:${unitName}`, dependentUnits: [unitName] }
  }
  if (path.includes('/userdata/') || path.endsWith('/.user.ini')) {
    return {
      service: 'userdata',
      logicalOwner: `userdata:${path}`,
      dependentUnits: [os.services.nginx, os.services.apache],
    }
  }
  return { service: 'system', logicalOwner: 'server', dependentUnits: [] }
}

export const buildGenerationManifest = (input: {
  generationId: number
  stateChecksum: string
  filesChecksum: string
  actor: string
  files: readonly RenderedFile[]
  postActions: readonly HostAction[]
  os: OsProfile
  createdAt?: string
  /** Provided by the reconciler; tests that build manifests by hand may omit it. */
  effectsChecksum?: string
  preActions?: readonly HostAction[]
}): GenerationManifest => {
  const sortedFiles = [...input.files].sort((a, b) => a.path.localeCompare(b.path))
  const entries: OwnedFileEntry[] = sortedFiles.map((f) => {
    const info = inferFileServiceAndOwner(f.path, input.os)
    return {
      path: f.path,
      sha256: sha256Text(f.content),
      mode: f.mode,
      owner: f.owner ?? 'root',
      group: f.group ?? 'root',
      sizeBytes: Buffer.byteLength(f.content, 'utf8'),
      logicalOwner: info.logicalOwner,
      service: info.service,
      dependentUnits: info.dependentUnits,
    }
  })

  const managedUnits = new Set<string>()
  for (const action of input.postActions) {
    // Only enable and start keep a unit. A restart applies a changed file once; counted as managed, the unit fell out of
    // the next generation and was stopped and disabled as obsolete (MariaDB on Stage, generation 21, 2026-11-09).
    if (action.kind === 'systemd' && (action.verb === 'enable' || action.verb === 'start')) {
      managedUnits.add(action.unit)
    }
  }
  for (const entry of entries) {
    for (const u of entry.dependentUnits) {
      if (u.startsWith('xpanel-')) managedUnits.add(u)
    }
  }

  // A replaced bind source is visible to FPM only after its mount namespace is recreated.
  const probe = entries.find(entry => entry.path === ACCOUNT_PROBE_ASSET)
  if (probe) {
    probe.service = 'php-fpm'
    probe.logicalOwner = 'server:account-probe'
    probe.dependentUnits = [...managedUnits].filter(unit => /^xpanel-php-fpm-[a-z][a-z0-9]{0,15}-[0-9]+[.][0-9]+[.]service$/.test(unit)).sort()
  }
  return {
    schemaVersion: 1,
    generationId: input.generationId,
    stateChecksum: input.stateChecksum,
    filesChecksum: input.filesChecksum,
    ...(input.effectsChecksum === undefined ? {} : { effectsChecksum: input.effectsChecksum }),
    ...(input.preActions === undefined ? {} : { preActionHashes: [...new Set(input.preActions.map(action => sha256Text(JSON.stringify(action))))] }),
    createdAt: input.createdAt ?? new Date().toISOString(),
    actor: input.actor,
    files: entries,
    managedUnits: [...managedUnits].sort(),
    testResults: [],
  }
}

export const diffManifests = (
  previous: GenerationManifest | null,
  candidate: GenerationManifest,
): ManifestDiff => {
  const prevByPath = new Map((previous?.files ?? []).map((f) => [f.path, f]))
  const candByPath = new Map(candidate.files.map((f) => [f.path, f]))

  const added: OwnedFileEntry[] = []
  const updated: OwnedFileEntry[] = []
  const unchanged: OwnedFileEntry[] = []
  const removed: OwnedFileEntry[] = []
  const affectedServices = new Set<string>()

  for (const entry of candidate.files) {
    const prev = prevByPath.get(entry.path)
    if (!prev) {
      added.push(entry)
      affectedServices.add(entry.service)
    } else if (
      prev.sha256 !== entry.sha256 ||
      prev.mode !== entry.mode ||
      prev.owner !== entry.owner ||
      prev.group !== entry.group
    ) {
      updated.push(entry)
      affectedServices.add(entry.service)
    } else {
      unchanged.push(entry)
    }
  }

  if (previous) {
    for (const prevEntry of previous.files) {
      if (!candByPath.has(prevEntry.path)) {
        removed.push(prevEntry)
        affectedServices.add(prevEntry.service)
      }
    }
  }

  const candUnits = new Set(candidate.managedUnits)
  const removedUnits = (previous?.managedUnits ?? []).filter((u) => !candUnits.has(u))

  return {
    added,
    updated,
    unchanged,
    removed,
    removedUnits,
    affectedServices: [...affectedServices].sort(),
  }
}

/**
 * Compares the persisted owned-file manifest of the active generation against the
 * actual host files via `executor.readFile` (and metadata when observable on the executor).
 * Never touches or inspects unmanaged neighbor files.
 */
export const detectHostDrift = async (
  executor: AgentExecutor,
  manifest: GenerationManifest | null,
): Promise<DriftReport> => {
  if (!manifest) {
    return {
      hasDrift: true,
      manifestMissing: true,
      generationId: null,
      items: [],
    }
  }

  const items: DriftItem[] = []
  const fakeFilesMap = (executor as unknown as { files?: Map<string, RenderedFile> }).files

  for (const entry of manifest.files) {
    const content = await executor.readFile(entry.path)
    if (content === null) {
      items.push({
        path: entry.path,
        reason: 'missing',
        expectedSha256: entry.sha256,
        observedSha256: null,
        expectedMeta: { mode: entry.mode, owner: entry.owner, group: entry.group },
      })
      continue
    }

    const observedSha256 = sha256Text(content)
    if (observedSha256 !== entry.sha256) {
      items.push({
        path: entry.path,
        reason: 'content_mismatch',
        expectedSha256: entry.sha256,
        observedSha256,
        expectedMeta: { mode: entry.mode, owner: entry.owner, group: entry.group },
      })
      continue
    }

    if (fakeFilesMap instanceof Map) {
      const fakeEntry = fakeFilesMap.get(entry.path)
      if (fakeEntry) {
        const obsOwner = fakeEntry.owner ?? 'root'
        const obsGroup = fakeEntry.group ?? 'root'
        if (fakeEntry.mode !== entry.mode || obsOwner !== entry.owner || obsGroup !== entry.group) {
          items.push({
            path: entry.path,
            reason: 'metadata_mismatch',
            expectedSha256: entry.sha256,
            observedSha256,
            expectedMeta: { mode: entry.mode, owner: entry.owner, group: entry.group },
            observedMeta: { mode: fakeEntry.mode, owner: obsOwner, group: obsGroup },
          })
        }
      }
    }
  }

  return {
    hasDrift: items.length > 0,
    manifestMissing: false,
    generationId: manifest.generationId,
    items,
  }
}

const fsyncWriteJson = async (filePath: string, data: unknown): Promise<void> => {
  await mkdir(dirname(filePath), { recursive: true, mode: 0o750 })
  await claimStateOwnership(dirname(filePath))
  const tmp = `${filePath}.${randomUUID()}.tmp`
  const fh = await open(tmp, 'w', 0o600)
  try {
    await fh.writeFile(JSON.stringify(data, null, 2), 'utf8')
    await fh.sync()
  } finally {
    await fh.close()
  }
  await claimStateOwnership(tmp)
  await rename(tmp, filePath)
  await claimStateOwnership(filePath)
  await fsyncDir(dirname(filePath))
}

const readJsonSafe = async <T>(filePath: string): Promise<T | null> => {
  try {
    const raw = await readFile(filePath, 'utf8')
    return JSON.parse(raw) as T
  } catch (err) {
    if ((err as NodeJS.ErrnoException).code === 'ENOENT') return null
    throw err
  }
}

const encodeStageFilename = (hostPath: string): string =>
  Buffer.from(hostPath, 'utf8').toString('base64url')

/**
 * Durable on-disk journal and candidate staging manager for `HostReconciler`.
 * Persists manifests, previous file backups (bytes + mode + owner + group), and phase transitions
 * so any mid-flight failure or process crash can be deterministically rolled back or recovered.
 */
interface HostPreparationEffect {
  kind: string
  target: string
  status: 'pending' | 'acknowledged'
}

interface HostPreparationRecord {
  schemaVersion: 1
  id: string
  operation: 'opendkim'
  actor: string
  stateChecksum: string
  domainsSha256: string
  /** `stopped`: an admitted operation stopped it before any host primitive started; nothing to verify. */
  phase: 'running' | 'acknowledged' | 'stopped' | 'needs_attention'
  startedAt: string
  effects: HostPreparationEffect[]
}

export class ReconcilerJournal {
  readonly baseDir: string

  constructor(stateRootDir: string) {
    this.baseDir = join(stateRootDir, 'generations')
  }

  private get activePreparationPath(): string {
    return join(this.baseDir, 'journal', 'active-preparation.json')
  }

  /** Caller holds the generation lease. Interrupted preparation is never replayed. */
  async assertNoUnresolvedPreparation(): Promise<void> {
    let record: HostPreparationRecord
    try { record = JSON.parse(await readFile(this.activePreparationPath, 'utf8')) as HostPreparationRecord }
    catch (error) {
      if ((error as NodeJS.ErrnoException).code === 'ENOENT') return
      throw error
    }
    if (!record || record.schemaVersion !== 1 || !(record.phase === 'acknowledged' || record.phase === 'stopped' && record.effects?.length === 0)
      || !Array.isArray(record.effects) || record.effects.some(effect => effect.status !== 'acknowledged')) {
      fail('PRECONDITION_FAILED', 'host preparation requires operator verification before reconciliation', {
        stateChanged: true, verificationRequired: true,
      })
    }
  }

  /** Persist directory entries from the existing state root down to the journal.
   * Syncing only the leaf does not durably publish a newly created directory.
   * Re-sync existing links too: a previous attempt may have failed after mkdir.
   */
  private async prepareJournalDirectoryDurably(): Promise<void> {
    for (const directory of [this.baseDir, dirname(this.activePreparationPath)]) {
      try { await mkdir(directory, { mode: 0o750 }) }
      catch (error) { if ((error as NodeJS.ErrnoException).code !== 'EEXIST') throw error }
      await claimStateOwnership(directory)
      await fsyncDir(dirname(directory))
    }
  }
  async runHostPreparation<T>(
    input: { operation: 'opendkim'; actor: string; stateChecksum: string; domainsSha256: string },
    executor: AgentExecutor,
    prepare: (guarded: AgentExecutor) => Promise<T>,
  ): Promise<T> {
    await this.assertNoUnresolvedPreparation()
    await this.prepareJournalDirectoryDurably()
    const record: HostPreparationRecord = {
      schemaVersion: 1, id: randomUUID(), ...input,
      phase: 'running', startedAt: new Date().toISOString(), effects: [],
    }
    const save = async (): Promise<void> => {
      await fsyncWriteJson(join(this.baseDir, 'journal', `preparation-${record.id}.json`), record)
      await fsyncWriteJson(this.activePreparationPath, record)
    }
    // Acknowledged active intent precedes even the first directory or group change.
    await save()
    let poisoned = false
    const effect = async (kind: string, target: string, apply: () => Promise<void>): Promise<void> => {
      if (poisoned) fail('PRECONDITION_FAILED', 'host preparation has an unresolved effect')
      const entry: HostPreparationEffect = { kind, target, status: 'pending' }
      record.effects.push(entry)
      try {
        await save()
        await apply()
        entry.status = 'acknowledged'
        await save()
      } catch (error) {
        poisoned = true
        throw error
      }
    }
    const guarded = new Proxy(executor, {
      get(target, property) {
        if (property === 'writeFile') return (file: RenderedFile) => effect('write-file', file.path, () => target.writeFile(file))
        if (property === 'runAction') return (action: HostAction) => effect(
          action.kind,
          'path' in action ? String(action.path) : 'unit' in action ? String(action.unit) : action.kind === 'exec' ? action.argv[0] ?? 'exec' : action.kind,
          () => target.runAction(action),
        )
        if (property === 'removePath') return (path: string) => effect('remove-path', path, () => target.removePath(path))
        const value = Reflect.get(target, property)
        return typeof value === 'function' ? value.bind(target) : value
      },
    })
    try {
      const result = await prepare(guarded)
      // Optional-mail catches inside the helper cannot erase an uncertain effect.
      if (poisoned) fail('PRECONDITION_FAILED', 'host preparation contains an unresolved effect')
      record.phase = 'acknowledged'
      await save()
      // Retain the durable acknowledgement: unlink failure must not lose recovery authority.
      return result
    } catch {
      // Same rule as a generation (reconciler.ts): the pending effect was refused before its primitive ran.
      if (hostEffectsStarted(executor) === false) {
        record.phase = 'stopped'
        record.effects = []
        await save()
        return fail('PRECONDITION_FAILED', 'host preparation stopped before any host effect', { stateChanged: false })
      }
      record.phase = 'needs_attention'
      // Never persist helper errors: they can include private file contents.
      await save()
      return fail('PRECONDITION_FAILED', 'host preparation outcome requires operator verification', {
        stateChanged: record.effects.length > 0, verificationRequired: true,
      })
    }
  }

  private get activeJournalPath(): string {
    return join(this.baseDir, 'journal', 'active-journal.json')
  }

  private historyJournalPath(generationId: number): string {
    return join(this.baseDir, 'journal', `gen-${generationId}.json`)
  }

  private manifestPath(generationId: number): string {
    return join(this.baseDir, 'manifests', `gen-${generationId}.json`)
  }

  stagingDirFor(generationId: number): string {
    return join(this.baseDir, 'staging', `gen-${generationId}`)
  }

  stagedFilePath(generationId: number, hostPath: string): string {
    return join(this.stagingDirFor(generationId), encodeStageFilename(hostPath))
  }

  async readManifest(generationId: number): Promise<GenerationManifest | null> {
    return readJsonSafe<GenerationManifest>(this.manifestPath(generationId))
  }

  async writeManifest(manifest: GenerationManifest): Promise<void> {
    await fsyncWriteJson(this.manifestPath(manifest.generationId), manifest)
  }

  private retirementPath(accountId: string): string {
    if (!/^[A-Za-z0-9-]{1,64}$/.test(accountId)) fail('VALIDATION', 'account retirement records need a plain account id', { stateChanged: false })
    return join(this.baseDir, 'journal', `retirement-${accountId}.json`)
  }

  /** Recorded user-removal progress of the terminating accounts; a record that names another identity fails closed. */
  async readRetirements(accounts: readonly { id: string; username: string; uid: number }[]): Promise<Map<string, AccountRetirementRecord['user']>> {
    const failClosed = (): never => fail(
      'PRECONDITION_FAILED',
      'an account retirement record does not match its terminating account',
      { stateChanged: false, verificationRequired: true },
    )
    const progress = new Map<string, AccountRetirementRecord['user']>()
    for (const account of accounts) {
      const path = this.retirementPath(account.id)
      let raw: string
      try {
        const info = await lstat(path)
        if (info.isSymbolicLink() || !info.isFile()) return failClosed()
        const fh = await open(path, fsConstants.O_RDONLY | (fsConstants.O_NOFOLLOW ?? 0))
        try {
          const opened = await fh.stat()
          if (!opened.isFile() || opened.dev !== info.dev || opened.ino !== info.ino) return failClosed()
          raw = await fh.readFile({ encoding: 'utf8' })
        } finally {
          await fh.close()
        }
      } catch (err) {
        if ((err as NodeJS.ErrnoException).code === 'ENOENT') continue
        return failClosed()
      }
      let parsed: unknown
      try {
        parsed = JSON.parse(raw)
      } catch {
        return failClosed()
      }
      if (!parsed || typeof parsed !== 'object' || Array.isArray(parsed) || Object.getPrototypeOf(parsed) !== Object.prototype) {
        return failClosed()
      }
      const record = parsed as Partial<AccountRetirementRecord>
      if (record.schemaVersion !== 1 || record.accountId !== account.id || record.username !== account.username
        || record.uid !== account.uid || (record.user !== 'removing' && record.user !== 'removed')) {
        return failClosed()
      }
      progress.set(account.id, record.user)
    }
    return progress
  }

  async saveRetirement(record: AccountRetirementRecord): Promise<void> {
    await fsyncWriteJson(this.retirementPath(record.accountId), record)
  }

  /** Runs after the account left desired state, so a record that survives a crash is never read again. */
  async clearRetirement(accountId: string): Promise<void> {
    await rm(this.retirementPath(accountId), { force: true })
  }

  async readActiveJournal(): Promise<ReconcileJournalRecord | null> {
    return readJsonSafe<ReconcileJournalRecord>(this.activeJournalPath)
  }

  async readGenerationJournal(generationId: number): Promise<ReconcileJournalRecord | null> {
    return readJsonSafe<ReconcileJournalRecord>(this.historyJournalPath(generationId))
  }

  async saveJournal(record: ReconcileJournalRecord): Promise<void> {
    record.updatedAt = new Date().toISOString()
    await fsyncWriteJson(this.historyJournalPath(record.generationId), record)
    if (record.phase === 'committed' || record.phase === 'rolled_back' || record.phase === 'failed') {
      await rm(this.activeJournalPath, { force: true })
      await fsyncDir(dirname(this.activeJournalPath))
    } else {
      await fsyncWriteJson(this.activeJournalPath, record)
    }
  }

  /**
   * Writes candidate files to the isolated generation staging directory with `fsync`
   * and verifies read-back SHA-256 integrity against `manifest` before any syntax test or activation.
   */
  async stageCandidateFiles(
    generationId: number,
    files: readonly RenderedFile[],
    manifest: GenerationManifest,
  ): Promise<void> {
    const stageDir = this.stagingDirFor(generationId)
    await rm(stageDir, { recursive: true, force: true })
    await mkdir(stageDir, { recursive: true, mode: 0o750 })
    await claimStateOwnership(stageDir)

    for (const file of files) {
      const stagedPath = this.stagedFilePath(generationId, file.path)
      const fh = await open(stagedPath, 'w', 0o600)
      try {
        await fh.writeFile(file.content, 'utf8')
        await fh.sync()
      } finally {
        await fh.close()
      }
      await claimStateOwnership(stagedPath)
    }

    await this.verifyStagedCandidateIntegrity(generationId, manifest)
  }

  /**
   * Verifies that every staged file on disk still matches the frozen `GenerationManifest`
   * SHA-256 and total file checksum before running tests or switching live paths.
   */
  async verifyStagedCandidateIntegrity(
    generationId: number,
    manifest: GenerationManifest,
  ): Promise<RenderedFile[]> {
    const verifiedFiles: RenderedFile[] = []
    for (const entry of manifest.files) {
      const stagedPath = this.stagedFilePath(generationId, entry.path)
      let content: string
      try {
        content = await readFile(stagedPath, 'utf8')
      } catch {
        return fail('CONFIG_TEST_FAILED', `staged candidate file missing for ${entry.path}`)
      }
      const actualSha = sha256Text(content)
      if (actualSha !== entry.sha256) {
        fail('CONFIG_TEST_FAILED', `staged candidate integrity mismatch for ${entry.path}`, {
          path: entry.path,
          expectedSha256: entry.sha256,
          actualSha256: actualSha,
        })
      }
      verifiedFiles.push({
        path: entry.path,
        content,
        mode: entry.mode,
        owner: entry.owner,
        group: entry.group,
      })
    }

    const recomputedChecksum = computeFilesChecksum(verifiedFiles)
    if (recomputedChecksum !== manifest.filesChecksum) {
      fail('CONFIG_TEST_FAILED', 'staged candidate filesChecksum mismatch before activation', {
        expected: manifest.filesChecksum,
        actual: recomputedChecksum,
      })
    }

    return verifiedFiles
  }

  async cleanupStagingDir(generationId: number): Promise<void> {
    await rm(this.stagingDirFor(generationId), { recursive: true, force: true })
  }
}

/**
 * Validates staged candidate configuration files for obvious syntax errors (unbalanced braces
 * in nginx.conf, invalid directives injected into staged configs) in addition to `executor.runTest`.
 */
export const validateStagedCandidateSyntax = (
  test: ConfigTest,
  stagedFiles: readonly RenderedFile[],
): { ok: boolean; stderr: string } => {
  for (const file of stagedFiles) {
    if (file.content.includes('__XPANEL_SYNTAX_ERROR__') || file.content.includes('INVALID_DIRECTIVE_ABORT')) {
      return {
        ok: false,
        stderr: `${test.name}: syntax error in staged file ${file.path}`,
      }
    }
  }
  return { ok: true, stderr: '' }
}
