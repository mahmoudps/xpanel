import { useCallback, useEffect, useRef, useState } from 'react'
import { ApiError, apiGet, apiPost } from './api-client.ts'
import { useAuth } from './auth-context.tsx'
import { useLiveResource } from './live-resource.ts'

/** A planned step of a job and how far it got. */
export interface MeterStep {
  readonly id: string
  readonly state: 'pending' | 'running' | 'done' | 'failed' | 'skipped'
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

/** A failed or cancelled job as the error its request would have thrown. */
export function jobError(job: JobView): ApiError {
  const failure = job.failure
  if (failure) return new ApiError(failure.status, failure.message, { ...failure.detail, code: failure.code })
  if (job.status === 'cancelled') return new ApiError(409, job.error ?? 'Stopped before it finished', { code: 'CANCELLED' })
  return new ApiError(500, job.error ?? 'The job failed', { code: 'JOB_FAILED' })
}

/** One job, refetched whenever a job changes: xWHM reads every job, xPanel the account's own. */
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

/**
 * The jobs of a kind that run now, refetched whenever a job changes: how a page shows the work
 * it started before a reload or a lost connection.
 */
export function useRunningJobs(kindPrefix: string) {
  const { surface } = useAuth()
  const server = surface === 'xwhm'
  const query = `kindPrefix=${encodeURIComponent(kindPrefix)}&status=running&limit=20`
  const list = useLiveResource(
    signal => (server
      ? apiGet<{ jobs: JobView[] }>(`/api/jobs?${query}`, { signal })
      : apiGet<{ jobs: JobView[] }>(`/api/account/jobs?${query}`, { signal })).then(r => r.jobs),
    { topics: ['job'], deps: [query, server] },
  )
  return list.data ?? []
}

export function cancelJob(id: string): Promise<unknown> {
  return apiPost(`/api/jobs/${encodeURIComponent(id)}/cancel`, {})
}

interface Waiter {
  readonly id: string
  readonly resolve: (result: unknown) => void
  readonly reject: (error: unknown) => void
}

/**
 * Follows the job a request starts. `follow` resolves with the job's result, the reply the
 * request answered before the work ran as a job, or rejects with its error; `job` is the job
 * while it runs and after it ended, for the page's progress view.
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
    if (!job || !pending || pending.id !== job.id || !isFinished(job.status)) return
    waiter.current = null
    if (job.status === 'succeeded') pending.resolve(job.result)
    else pending.reject(jobError(job))
  }, [job])

  const follow = useCallback(async <T,>(request: Promise<unknown>): Promise<T> => {
    const reply = await request
    if (!isJobStarted(reply)) return reply as T
    return new Promise<T>((resolve, reject) => {
      waiter.current = { id: reply.job.id, resolve: resolve as (result: unknown) => void, reject }
      setStarted(reply.job)
    })
  }, [])

  const clear = useCallback(() => {
    waiter.current = null
    setStarted(null)
  }, [])

  return { job, follow, clear }
}
