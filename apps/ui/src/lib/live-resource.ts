import { useCallback, useContext, useEffect, useId, useRef, useState } from 'react'
import { ApiError } from './api-client.ts'
import { DEFAULT_LIVE_TOPICS, LiveRefreshController, type LiveTopic } from './live-refresh.ts'
import { PageReadsContext } from './page-reads.ts'
import { liveWsClient } from './ws-client.ts'

export interface LiveResourceOptions {
  /** What the view refetches on; defaults to saved-state changes and job changes. */
  readonly topics?: readonly LiveTopic[]
  /** Values that start a fresh first load when they change (route params, filters). */
  readonly deps?: readonly unknown[]
  /** Reads again at this interval too, for what changes without an event; `null` reads again only through `reload`. */
  readonly everyMs?: number | null
}

export interface LiveResource<T> {
  readonly data: T | null
  /** True while the first load for the current deps runs; background refetches never set it. */
  readonly loading: boolean
  /** The last load's error while there is no data to show. */
  readonly error: Error | null
  /** True when the last background refetch failed: `data` is the last good read. */
  readonly stale: boolean
  /** Refetches without a loading state; resolves once the result is applied. */
  readonly reload: () => Promise<void>
  /** Puts in what a change answered, so the view is right before the next read; no read that began earlier undoes it. */
  readonly apply: (change: (current: T) => T) => void
}

const isRefusal = (err: unknown) => err instanceof ApiError && err.status >= 400 && err.status < 500

const RETRY_MS = 3_000
const RETRY_MAX_MS = 60_000

/**
 * How long to wait before a failed read is tried again. A read lost to a restarting service heals by itself; a refused
 * one does not change by asking again.
 */
export const retryDelay = (err: unknown, failures: number): number | null =>
  isRefusal(err) ? null : Math.min(RETRY_MAX_MS, RETRY_MS * 2 ** failures)

/**
 * Which answers a view shows when its reads overlap: each one as it comes, also while a newer read
 * runs, and never one older than what it shows, such as a change applied meanwhile. A first load an
 * event overtook is still shown.
 */
export function readOrder() {
  let started = 0
  let shown = 0
  return {
    start: () => ++started,
    accept: (seq: number) => {
      if (seq < shown) return false
      shown = seq
      return true
    },
    /** A failure matters only when no newer read is on its way. */
    isLatest: (seq: number) => seq === started,
  }
}

/**
 * The one way a view loads server data: it loads once, then refetches when a matching live
 * event arrives, when the tab becomes visible again, when the event socket reconnects, and on a
 * modest interval while the socket is offline, or at the view's own (`everyMs`). Every refetch goes through the view's own loader,
 * so the server's authorization applies to each read.
 */
export function useLiveResource<T>(
  loader: (signal: AbortSignal) => Promise<T>,
  options: LiveResourceOptions = {},
): LiveResource<T> {
  const [data, setData] = useState<T | null>(null)
  const [loading, setLoading] = useState(true)
  const [error, setError] = useState<Error | null>(null)
  const [stale, setStale] = useState(false)
  const loaderRef = useRef(loader)
  loaderRef.current = loader
  const hasData = useRef(false)
  const [order] = useState(readOrder)
  const failures = useRef(0)
  const retry = useRef(0)
  const controllers = useRef(new Set<AbortController>())

  const fetchOnce = useCallback(async (first: boolean): Promise<void> => {
    window.clearTimeout(retry.current)
    const seq = order.start()
    const controller = new AbortController()
    controllers.current.add(controller)
    try {
      const result = await loaderRef.current(controller.signal)
      if (controller.signal.aborted || !order.accept(seq)) return
      failures.current = 0
      hasData.current = true
      setData(result)
      setError(null)
      setStale(false)
      setLoading(false)
    } catch (err) {
      if (controller.signal.aborted || !order.isLatest(seq)) return
      if (err instanceof DOMException && err.name === 'AbortError') return
      if (first || !hasData.current) {
        setError(err instanceof Error ? err : new Error(String(err)))
        setLoading(false)
      } else {
        setStale(true)
      }
      const delay = retryDelay(err, failures.current++)
      if (delay !== null) retry.current = window.setTimeout(() => void fetchOnce(false), delay)
    } finally {
      controllers.current.delete(controller)
    }
  }, [order])

  const deps = options.deps ?? []
  useEffect(() => {
    setLoading(true)
    setError(null)
    setStale(false)
    failures.current = 0
    void fetchOnce(true)
    const active = controllers.current
    return () => {
      window.clearTimeout(retry.current)
      for (const c of active) c.abort()
      active.clear()
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [fetchOnce, ...deps])

  const topicsKey = (options.topics ?? DEFAULT_LIVE_TOPICS).join('\n')
  const { everyMs } = options
  useEffect(() => {
    if (everyMs === null) return
    const controller = new LiveRefreshController({
      refresh: () => fetchOnce(false),
      topics: topicsKey.split('\n'),
      source: liveWsClient,
      ...(everyMs === undefined ? {} : { pollWhileConnected: true, offlineIntervalMs: everyMs }),
    })
    return controller.start()
  }, [fetchOnce, topicsKey, everyMs])

  const id = useId()
  const report = useContext(PageReadsContext)?.report
  const fails = stale || (error !== null && !isRefusal(error))
  useEffect(() => {
    report?.(id, fails)
    return () => report?.(id, false)
  }, [report, id, fails])

  const reload = useCallback(() => fetchOnce(false), [fetchOnce])
  const apply = useCallback((change: (current: T) => T) => {
    if (!hasData.current) return
    order.accept(order.start())
    setData(current => (current === null ? current : change(current)))
  }, [order])
  return { data, loading, error, stale, reload, apply }
}

export interface LiveForm<F> {
  /** The values the form shows and edits. */
  readonly values: F
  readonly set: <K extends keyof F>(key: K, value: F[K]) => void
  readonly setValues: (next: F | ((current: F) => F)) => void
  /** True when the values differ from the saved values they were based on. */
  readonly dirty: boolean
  /** True when the saved values changed on the server while the user was editing. */
  readonly changedUnderneath: boolean
  /** Replaces the edits with the latest saved values. */
  readonly discard: () => void
  /**
   * Records the shown values as saved (call after this form's own successful save). A save of some fields passes
   * them as the server answered, so the edits of the others stay.
   */
  readonly markSaved: (part?: Partial<F>) => void
}

/**
 * What a form does with new saved values: `apply` them when the user has not edited (or the
 * edits equal them), `flag` them when they differ from what the edits were based on, `keep`
 * otherwise.
 */
export function formSyncDecision<F>(baseline: F | null, values: F, saved: F): 'apply' | 'flag' | 'keep' {
  if (baseline === null) return 'apply'
  const valuesKey = JSON.stringify(values)
  const baseKey = JSON.stringify(baseline)
  const savedKey = JSON.stringify(saved)
  if (valuesKey === baseKey || valuesKey === savedKey) return 'apply'
  return savedKey === baseKey ? 'keep' : 'flag'
}

/**
 * Form values seeded from live saved values. While the user has not edited, a new saved value
 * replaces the shown one; once the user edits, a new saved value never overwrites the edits and
 * sets `changedUnderneath` instead. Keep the saved revision inside `F` so a save sends the
 * revision the edits were based on and a concurrent change is refused (409), never overwritten.
 */
export function useLiveForm<F>(saved: F | null, initial: F): LiveForm<F> {
  const [values, setValuesState] = useState<F>(saved ?? initial)
  const [changedUnderneath, setChangedUnderneath] = useState(false)
  const baseline = useRef<F | null>(null)
  const valuesRef = useRef(values)
  valuesRef.current = values
  const savedRef = useRef(saved)
  savedRef.current = saved
  const savedKey = saved === null ? null : JSON.stringify(saved)

  useEffect(() => {
    const next = savedRef.current
    if (next === null || savedKey === null) return
    const decision = formSyncDecision(baseline.current, valuesRef.current, next)
    if (decision === 'apply') {
      baseline.current = next
      setValuesState(next)
      setChangedUnderneath(false)
    } else if (decision === 'flag') {
      setChangedUnderneath(true)
    }
  }, [savedKey])

  const setValues = useCallback((next: F | ((current: F) => F)) => {
    setValuesState(current => (typeof next === 'function' ? (next as (c: F) => F)(current) : next))
  }, [])
  const set = useCallback(<K extends keyof F>(key: K, value: F[K]) => {
    setValuesState(current => ({ ...current, [key]: value }))
  }, [])
  const discard = useCallback(() => {
    const next = savedRef.current
    if (next === null) return
    baseline.current = next
    setValuesState(next)
    setChangedUnderneath(false)
  }, [])
  const markSaved = useCallback((part?: Partial<F>) => {
    if (part && baseline.current) {
      baseline.current = { ...baseline.current, ...part }
      setValuesState(current => ({ ...current, ...part }))
      return
    }
    baseline.current = valuesRef.current
    setChangedUnderneath(false)
  }, [])

  const dirty = baseline.current !== null && JSON.stringify(values) !== JSON.stringify(baseline.current)
  return { values, set, setValues, dirty, changedUnderneath, discard, markSaved }
}
