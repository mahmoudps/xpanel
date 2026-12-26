import { useEffect, useRef, useState } from 'react'
import type { JobView } from '../../../lib/jobs.ts'

export interface ArchiveIdentity {
  readonly file: string
  readonly bytes: number
}

export interface InspectedArchive extends ArchiveIdentity {
  readonly integrity: string
  readonly reason?: string | null
  /** The full archive a refused differential needs. */
  readonly base?: string | null
  readonly sha256: string
}

// Inspection is explicitly requested, unlike the automatic preview of the selected items.
export function useArchiveInspection<T extends { readonly archive: InspectedArchive }>(user: string, file: string) {
  const request = useRef<AbortController | null>(null)
  const [entry, setEntry] = useState<{ user: string; data: T } | null>(null)
  const [pending, setPending] = useState(false)
  const clear = () => {
    request.current?.abort()
    setEntry(null)
    setPending(false)
  }
  useEffect(() => {
    clear()
    return () => request.current?.abort()
  }, [user, file])
  const inspect = async (load: (signal: AbortSignal) => Promise<T>, onError: (error: unknown) => void) => {
    clear()
    const controller = new AbortController()
    request.current = controller
    setPending(true)
    try {
      const data = await load(controller.signal)
      if (!controller.signal.aborted) setEntry({ user, data })
    } catch (error) {
      if (!controller.signal.aborted) onError(error)
    } finally {
      if (!controller.signal.aborted) setPending(false)
    }
  }
  const data = entry?.user === user && entry.data.archive.file === file ? entry.data : null
  return { data, inspect, clear, pending }
}

export function inspected(archive: InspectedArchive, file: string) {
  return archive?.file === file && (archive.integrity === 'verified' || archive.integrity === 'unverified')
    && /^[a-f0-9]{64}$/.test(archive.sha256) && Number.isSafeInteger(archive.bytes) && archive.bytes > 0
}

export type RestoreDestination = 'new-folder' | 'in-place' | 'replace'

export interface PreviewRow {
  readonly path: string
  readonly destination: string
  readonly bytes: number
  readonly action: 'restore' | 'refuse'
  readonly exists: 'yes' | 'no' | 'unchecked'
}

interface RestorePreview {
  readonly archive: ArchiveIdentity
  readonly revision: string
  readonly writer: 'available' | 'unavailable'
  readonly quota: { readonly fits: boolean }
}

export interface FilePreview extends RestorePreview {
  readonly rows: readonly PreviewRow[]
  readonly destination: { readonly mode: RestoreDestination }
}

export interface MailPreview extends RestorePreview {
  readonly mailboxes: readonly string[]
  readonly counts: {
    readonly messages: number
    readonly present: number
    readonly batch: number
    readonly remaining: number
    readonly refused: number
  }
}

function sameNames(found: readonly string[], expected: readonly string[]) {
  if (!Array.isArray(found) || found.length !== expected.length) return false
  const names = new Set(found)
  return names.size === found.length && new Set(expected).size === expected.length && expected.every(name => names.has(name))
}

function ready(preview: RestorePreview, archive: ArchiveIdentity) {
  return preview.archive?.file === archive.file && preview.archive.bytes === archive.bytes
    && Boolean(preview.revision?.trim()) && preview.writer === 'available' && preview.quota?.fits === true
}

export function filesReady(preview: FilePreview, archive: ArchiveIdentity, paths: readonly string[], mode: RestoreDestination) {
  return ready(preview, archive) && preview.destination?.mode === mode && paths.length > 0
    && Array.isArray(preview.rows) && sameNames(preview.rows.map(row => row.path), paths)
    && preview.rows.every(row => row.action === 'restore' && Boolean(row.destination))
}

export function mailReady(preview: MailPreview, archive: ArchiveIdentity, mailboxes: readonly string[]) {
  if (!ready(preview, archive) || !mailboxes.length || !sameNames(preview.mailboxes, mailboxes) || !preview.counts) return false
  const { batch, messages, present, remaining, refused } = preview.counts
  return refused === 0 && [batch, messages, present, remaining].every(n => Number.isSafeInteger(n) && n >= 0)
    && batch > 0 && batch + present + remaining === messages
}

export function componentsReady(
  archive: InspectedArchive | undefined, file: string, preview: MailPreview | null,
  mailboxes: readonly string[], databases: readonly string[], zones: readonly string[],
) {
  if (!archive || !inspected(archive, file)) return false
  if (!mailboxes.length) return databases.length + zones.length > 0
  return preview !== null && mailReady(preview, archive, mailboxes)
}

export interface RestoreResult {
  readonly revision: string
  readonly archive: ArchiveIdentity
  readonly counts: { readonly restored: number; readonly 'skipped-exists': number; readonly failed: number; readonly 'not-attempted': number }
  readonly complete: boolean
  readonly verificationRequired: boolean
  readonly remaining?: number
}

export function restoreVerified(result: RestoreResult, preview: MailPreview | FilePreview) {
  if (!result?.counts || result.verificationRequired !== false || result.revision !== preview.revision
    || result.archive?.file !== preview.archive.file || result.archive.bytes !== preview.archive.bytes) return false
  const counts = result.counts
  if (counts.failed !== 0 || counts['not-attempted'] !== 0) return false
  if ('mailboxes' in preview) {
    return counts.restored === preview.counts.batch && counts['skipped-exists'] === 0
      && result.remaining === preview.counts.remaining && result.complete === (result.remaining === 0)
  }
  const kept = preview.destination.mode === 'replace' ? 0 : preview.rows.filter(row => row.exists === 'yes').length
  return result.complete === true && counts['skipped-exists'] === kept && counts.restored === preview.rows.length - kept
}

export interface PartsResult {
  readonly file: string
  readonly restored: { readonly databases: readonly string[]; readonly zones: readonly string[] }
}

/** What `parts` answers: the result at once, or the zones restored and the databases' job. */
export interface PartsReply {
  readonly file?: string
  readonly job?: JobView
  readonly restored: { readonly databases?: readonly string[]; readonly zones: readonly string[] }
}

export function partsVerified(result: PartsResult, file: string, databases: readonly string[], zones: readonly string[]) {
  return result?.file === file && Boolean(result.restored)
    && sameNames(result.restored.databases, databases) && sameNames(result.restored.zones, zones)
}
