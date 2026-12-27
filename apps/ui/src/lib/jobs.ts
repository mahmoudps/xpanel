import { useCallback, useEffect, useRef, useState } from 'react'
import { ApiError, apiGet, apiPost, readerLanguage } from './api-client.ts'
import { useAuth } from './auth-context.tsx'
import { translate } from './i18n.tsx'
import { useLiveResource } from './live-resource.ts'
import { isLimitedMember } from './member-role.ts'

/** A planned step of a job and how far it got. */
export interface MeterStep {
  readonly id: string
  readonly state: 'pending' | 'running' | 'done' | 'failed' | 'skipped'
  /** When a step that ran was done or failed; absent in a job of an earlier version. */
  readonly finishedAt?: string
}

/**
 * The live progress of a backup, restore or transfer, as the server measured it. A count, a
 * byte total, a rate or a time left that the server could not measure is absent, never guessed.
 */
export interface Meter {
  readonly steps: readonly MeterStep[]
  readonly phase?: string
  readonly item?: string
  readonly done?: number
  readonly total?: number
  readonly unit?: string
  readonly bytes?: number
  readonly bytesTotal?: number
  /** Bytes a second over the last seconds of the current phase. */
  readonly rate?: number
  readonly percent?: number
  readonly etaSeconds?: number
  readonly startedAt: string
  readonly updatedAt: string
}

export type JobStatus = 'queued' | 'running' | 'succeeded' | 'failed' | 'cancelled'

/** What a job's work would have answered as an error. */
export interface JobFailure {
  readonly status: number
  readonly code: string
  readonly message: string
  readonly detail?: Readonly<Record<string, unknown>>
}

export type JobStepState = 'pending' | 'running' | 'succeeded' | 'failed' | 'skipped' | 'unknown'

/** A step a host job ran, with its exit code. */
export interface JobStep {
  readonly id: string
  readonly title: string
  readonly titleValues?: Readonly<Record<string, string>>
  readonly state: JobStepState
  readonly exitCode: number | null
  readonly startedAt?: string | null
  readonly finishedAt?: string | null
  readonly durationMs?: number | null
}

/** A job as the server shows it: host work, a backup, a restore. */
export interface JobView {
  readonly id: string
  readonly referenceCode: string | null
  readonly kind: string
  readonly status: JobStatus
  readonly progress: number
  /** In the reader's language; `summaryValues` are the technical values in it. */
  readonly summary: string
  readonly summaryValues: readonly string[]
  readonly accountId: string | null
  readonly actor: string
  readonly createdAt: string
  readonly startedAt: string | null
  readonly finishedAt: string | null
  readonly updatedAt: string
  readonly steps: readonly JobStep[]
  readonly error: string | null
  readonly failureClass: 'retryable' | 'permanent' | 'unknown_outcome' | null
  readonly cancelRequested: boolean
  readonly cancellable: boolean
  readonly verification: { readonly ok: boolean; readonly detail: Record<string, unknown> } | null
  readonly logBytes: number
  /** The live progress of a backup or restore; null for host work. */
  readonly meter: Meter | null
  /** What the work answered once it succeeded. */
  readonly result: unknown
  readonly failure: JobFailure | null
}

/** The reply of a request whose work goes on as a job. */
export interface JobStarted {
  readonly job: JobView
}

export const isJobStarted = (reply: unknown): reply is JobStarted =>
  typeof reply === 'object' && reply !== null && typeof (reply as JobStarted).job?.id === 'string'
  && typeof (reply as JobStarted).job?.kind === 'string'

export const isFinished = (status: JobStatus): boolean =>
  status === 'succeeded' || status === 'failed' || status === 'cancelled'

/** Whether a job ended without anyone seeing how far its work got: neither done nor failed. */
export const isUnverified = (job: JobView): boolean => job.failureClass === 'unknown_outcome'

/** A failed or cancelled job as the error its request would have thrown. */
export function jobError(job: JobView): ApiError {
  const failure = job.failure
  const locale = readerLanguage()
  // The work may have been half done when its job was cut off.
  const outcome = isUnverified(job) ? { unknownOutcome: true } : {}
  if (failure) return new ApiError(failure.status, failure.message, { ...failure.detail, ...outcome, code: failure.code })
  if (job.status === 'cancelled') return new ApiError(409, job.error ?? translate(locale, 'progress.stoppedEarly'), { code: 'CANCELLED' })
  return new ApiError(500, job.error ?? translate(locale, 'progress.noReason'), { ...outcome, code: 'JOB_FAILED' })
}

// Every route is written out per surface: xWHM reads the server's jobs (a reseller those of
// its accounts), xPanel the account's own, and
// the contract reads each literal path.

/** One job, refetched whenever a job changes. */
export function useJob(id: string | null) {
  const { surface } = useAuth()
  const server = surface === 'xwhm'
  return useLiveResource(
    signal => {
      if (!id) return Promise.resolve(null)
      const job = encodeURIComponent(id)
      const read = server
        ? apiGet<{ job: JobView }>(`/api/jobs/${job}`, { signal })
        : apiGet<{ job: JobView }>(`/api/account/jobs/${job}`, { signal })
      return read.then(r => r.job)
    },
    { topics: ['job'], deps: [id, server] },
  )
}

/** The part of a job's log a read answered. */
export interface JobLog {
  readonly text?: string
  readonly totalBytes: number
  readonly truncated?: boolean
}

/** The last bytes of a log shown at once; the agent keeps a bounded tail of each job's output. */
export const JOB_LOG_TAIL_BYTES = 65_536

/** How often an open log of a running job is read again: its output lands between job saves. */
const LOG_REFRESH_MS = 2000

/**
 * A job's log while `open`, its newest part, read again as the job changes and, while it runs,
 * every two seconds with one read in flight at a time.
 */
export function useJobLog(id: string, open: boolean, logBytes: number, running: boolean) {
  const { surface } = useAuth()
  const server = surface === 'xwhm'
  const size = useRef(logBytes)
  size.current = logBytes
  const log = useLiveResource<JobLog | null>(
    signal => {
      if (!open) return Promise.resolve(null)
      const job = encodeURIComponent(id)
      // The size is the job's last save; the log can be longer, so the read starts no later.
      const query = `offset=${Math.max(0, size.current - JOB_LOG_TAIL_BYTES)}&limit=${JOB_LOG_TAIL_BYTES}`
      return server
        ? apiGet<JobLog>(`/api/jobs/${job}/log?${query}`, { signal })
        : apiGet<JobLog>(`/api/account/jobs/${job}/log?${query}`, { signal })
    },
    { topics: ['job'], deps: [id, open, server] },
  )
  const { reload } = log
  useEffect(() => {
    if (!open || !running) return
    let stopped = false
    let timer = 0
    const refresh = async () => {
      if (!document.hidden) await reload()
      if (!stopped) timer = window.setTimeout(refresh, LOG_REFRESH_MS)
    }
    timer = window.setTimeout(refresh, LOG_REFRESH_MS)
    return () => {
      stopped = true
      window.clearTimeout(timer)
    }
  }, [open, running, reload])
  return log
}

/** Asks a job to stop where it can stop safely; the job reports how it ended. */
export function stopJob(surface: string, id: string): Promise<unknown> {
  const job = encodeURIComponent(id)
  return surface === 'xwhm'
    ? apiPost(`/api/jobs/${job}/cancel`, {})
    : apiPost(`/api/account/jobs/${job}/cancel`, {})
}

/**
 * The jobs of a kind that run now, refetched whenever a job changes: how a page shows the work
 * it started before a reload or a lost connection.
 */
export function useRunningJobs(kindPrefix: string) {
  const { surface, principal } = useAuth()
  const server = surface === 'xwhm'
  const closed = isLimitedMember(principal)
  const query = `kindPrefix=${encodeURIComponent(kindPrefix)}&status=running&limit=20`
  const list = useLiveResource(
    async signal => closed ? [] : (server
      ? apiGet<{ jobs: JobView[] }>(`/api/jobs?${query}`, { signal })
      : apiGet<{ jobs: JobView[] }>(`/api/account/jobs?${query}`, { signal })).then(r => r.jobs),
    { topics: ['job'], deps: [query, server, closed] },
  )
  return list.data ?? []
}

interface Waiter {
  readonly reply: JobStarted
  readonly resolve: (result: unknown) => void
  readonly reject: (error: unknown) => void
}

const isRecord = (value: unknown): value is Record<string, unknown> =>
  typeof value === 'object' && value !== null && !Array.isArray(value)

/** `add` over `base`, object fields one by one; a missing value keeps what is there. */
function merge(base: unknown, add: unknown): unknown {
  if (add === null || add === undefined) return base
  if (!isRecord(base) || !isRecord(add)) return add
  const out: Record<string, unknown> = { ...base }
  for (const [key, value] of Object.entries(add)) out[key] = merge(out[key], value)
  return out
}

/**
 * What a followed job answers: the start reply's own fields (zones restored at once) with the
 * job's result over them, as the CLI prints it.
 */
export function jobOutcome(reply: JobStarted, result: unknown): unknown {
  const { job: _job, ...rest } = reply
  return merge(rest, result)
}

/**
 * Follows the job a request starts. `follow` resolves with the job's outcome (`jobOutcome`) or
 * the reply a request answered at once, or rejects with the job's error; `job` is the job while
 * it runs and after it ended, for the page's progress view.
 */
export function useJobRun() {
  const [started, setStarted] = useState<JobView | null>(null)
  const id = started?.id ?? null
  const live = useJob(id)
  const waiter = useRef<Waiter | null>(null)
  // The job as its request answered, until the first read of it arrives.
  const job = id && live.data?.id === id ? live.data : started

  useEffect(() => {
    const pending = waiter.current
    if (!job || !pending || pending.reply.job.id !== job.id || !isFinished(job.status)) return
    waiter.current = null
    if (job.status === 'succeeded') pending.resolve(jobOutcome(pending.reply, job.result))
    else pending.reject(jobError(job))
  }, [job])

  const follow = useCallback(async <T,>(request: Promise<unknown>): Promise<T> => {
    const reply = await request
    if (!isJobStarted(reply)) return reply as T
    return new Promise<T>((resolve, reject) => {
      waiter.current = { reply, resolve: resolve as (result: unknown) => void, reject }
      setStarted(reply.job)
    })
  }, [])

  const clear = useCallback(() => {
    waiter.current = null
    setStarted(null)
  }, [])

  return { job, follow, clear }
}
