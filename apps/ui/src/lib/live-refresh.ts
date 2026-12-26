import type { LiveEventMessage, WsConnectionStatus } from './ws-client.ts'

/**
 * What a live view refetches on:
 * - `state`: any saved-state change the caller may see (`state.changed`, `reconcile.applied`);
 * - `job`: a job's status or progress (`job.changed`);
 * - `host:<facet>`: a sampled host fact (`host.changed`), e.g. `host:metrics`, `host:services`,
 *   `host:ssh`, `host:mailQueue`;
 * - any other string: that exact event type (e.g. `mail.received`, `audit.entry`).
 * Every view refetches when the agent stops answering and when it answers again (`agent.changed`).
 */
export type LiveTopic = 'state' | 'job' | `host:${string}` | (string & {})

export const DEFAULT_LIVE_TOPICS: readonly LiveTopic[] = ['state', 'job']
export const LIVE_DEBOUNCE_MS = 400
export const LIVE_OFFLINE_INTERVAL_MS = 30_000

export function matchesLiveTopics(event: LiveEventMessage, topics: readonly LiveTopic[]): boolean {
  return event.type === 'agent.changed' || topics.some((topic) => {
    if (topic === 'state') return event.type === 'state.changed' || event.type === 'reconcile.applied'
    if (topic === 'job') return event.type === 'job.changed'
    if (topic.startsWith('host:')) {
      return event.type === 'host.changed' && event.payload?.facet === topic.slice('host:'.length)
    }
    return event.type === topic
  })
}

export interface LiveEventSource {
  connect(): void
  subscribe(listener: (event: LiveEventMessage) => void): () => void
  subscribeStatus(listener: (status: WsConnectionStatus) => void): () => void
}

export interface VisibilitySource {
  isVisible(): boolean
  subscribe(listener: () => void): () => void
}

export const documentVisibility: VisibilitySource = {
  isVisible: () => typeof document === 'undefined' || document.visibilityState !== 'hidden',
  subscribe: (listener) => {
    if (typeof document === 'undefined') return () => {}
    document.addEventListener('visibilitychange', listener)
    return () => document.removeEventListener('visibilitychange', listener)
  },
}

export interface LiveRefreshOptions {
  readonly refresh: () => Promise<unknown> | void
  readonly topics: readonly LiveTopic[]
  readonly source: LiveEventSource
  readonly visibility?: VisibilitySource
  readonly debounceMs?: number
  readonly offlineIntervalMs?: number
  /** Keep one visibility-aware interval for sources with changes outside the event stream. */
  readonly pollWhileConnected?: boolean
}

/**
 * Decides when a live view refetches: on matching events (debounced, coalesced while a refetch
 * runs, deferred while the tab is hidden), when the tab becomes visible again, when the event
 * socket reconnects, and on a modest interval while disconnected or explicitly opted in.
 */
export class LiveRefreshController {
  readonly #opts: LiveRefreshOptions
  readonly #visibility: VisibilitySource
  #debounceTimer: ReturnType<typeof setTimeout> | null = null
  #pollTimer: ReturnType<typeof setInterval> | null = null
  #inFlight = false
  #rerun = false
  #status: WsConnectionStatus | null = null
  #stopped = false

  constructor(opts: LiveRefreshOptions) {
    this.#opts = opts
    this.#visibility = opts.visibility ?? documentVisibility
  }

  start(): () => void {
    this.#opts.source.connect()
    const offEvents = this.#opts.source.subscribe((event) => {
      if (matchesLiveTopics(event, this.#opts.topics)) this.#onChange()
    })
    const offStatus = this.#opts.source.subscribeStatus((status) => this.#onStatus(status))
    const offVisibility = this.#visibility.subscribe(() => {
      if (!this.#visibility.isVisible()) return
      this.#schedule()
    })
    return () => {
      this.#stopped = true
      offEvents()
      offStatus()
      offVisibility()
      if (this.#debounceTimer !== null) clearTimeout(this.#debounceTimer)
      this.#stopPolling()
    }
  }

  #onChange(): void {
    // A hidden tab refetches when it becomes visible again.
    if (this.#visibility.isVisible()) this.#schedule()
  }

  #onStatus(status: WsConnectionStatus): void {
    const previous = this.#status
    this.#status = status
    if (status === 'connected') {
      // Events sent while the socket was down may be lost: catch up once. The first connection
      // starts from the session's own event number, so it has missed none.
      if (previous === 'reconnecting') this.#onChange()
      if (!this.#opts.pollWhileConnected) return this.#stopPolling()
    }
    if (this.#pollTimer === null) {
      this.#pollTimer = setInterval(() => void this.#run(), this.#opts.offlineIntervalMs ?? LIVE_OFFLINE_INTERVAL_MS)
    }
  }

  #stopPolling(): void {
    if (this.#pollTimer !== null) {
      clearInterval(this.#pollTimer)
      this.#pollTimer = null
    }
  }

  #schedule(): void {
    if (this.#stopped) return
    if (this.#debounceTimer !== null) clearTimeout(this.#debounceTimer)
    this.#debounceTimer = setTimeout(() => {
      this.#debounceTimer = null
      void this.#run()
    }, this.#opts.debounceMs ?? LIVE_DEBOUNCE_MS)
  }

  async #run(): Promise<void> {
    if (this.#stopped || !this.#visibility.isVisible()) return
    if (this.#inFlight) {
      this.#rerun = true
      return
    }
    this.#inFlight = true
    try {
      await this.#opts.refresh()
    } catch {
      // The view keeps its last data; the next change or interval tries again.
    } finally {
      this.#inFlight = false
    }
    if (this.#rerun && !this.#stopped) {
      this.#rerun = false
      void this.#run()
    }
  }
}
