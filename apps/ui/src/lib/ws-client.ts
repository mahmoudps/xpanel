export type WsConnectionStatus = 'connected' | 'reconnecting' | 'offline'

export interface LiveEventMessage {
  readonly id?: string
  readonly seq?: number
  readonly type: string
  readonly scope?: string
  readonly accountId?: string
  readonly timestamp?: string
  readonly payload?: Record<string, unknown>
}

type EventListener = (event: LiveEventMessage) => void
type StatusListener = (status: WsConnectionStatus) => void

export class LiveWsClient {
  #socket: WebSocket | null = null
  #status: WsConnectionStatus = 'offline'
  #disposed = false
  #reconnectTimer: number | null = null
  #attempt = 0
  #lastSeq: number | null = null
  readonly #eventListeners = new Set<EventListener>()
  readonly #statusListeners = new Set<StatusListener>()

  get status(): WsConnectionStatus {
    return this.#status
  }

  connect(): void {
    if (this.#disposed) return
    if (this.#socket && (this.#socket.readyState === WebSocket.OPEN || this.#socket.readyState === WebSocket.CONNECTING)) {
      return
    }
    this.#openSocket()
  }

  disconnect(): void {
    this.#disposed = true
    if (this.#reconnectTimer !== null) {
      window.clearTimeout(this.#reconnectTimer)
      this.#reconnectTimer = null
    }
    if (this.#socket) {
      this.#socket.close()
      this.#socket = null
    }
    this.#setStatus('offline')
  }

  reset(): void {
    this.#disposed = false
    this.#attempt = 0
    this.connect()
  }

  subscribe(listener: EventListener): () => void {
    this.#eventListeners.add(listener)
    return () => {
      this.#eventListeners.delete(listener)
    }
  }

  subscribeStatus(listener: StatusListener): () => void {
    this.#statusListeners.add(listener)
    listener(this.#status)
    return () => {
      this.#statusListeners.delete(listener)
    }
  }

  #setStatus(next: WsConnectionStatus): void {
    if (this.#status === next) return
    this.#status = next
    for (const listener of this.#statusListeners) {
      listener(next)
    }
  }

  #openSocket(): void {
    if (this.#disposed || typeof window === 'undefined') return
    const protocol = window.location.protocol === 'https:' ? 'wss:' : 'ws:'
    const query = this.#lastSeq !== null ? `?afterSeq=${this.#lastSeq}` : '?replay=1'
    const url = `${protocol}//${window.location.host}/api/ws${query}`

    try {
      const ws = new WebSocket(url)
      this.#socket = ws

      ws.addEventListener('open', () => {
        if (this.#disposed) {
          ws.close()
          return
        }
        this.#attempt = 0
        this.#setStatus('connected')
      })

      ws.addEventListener('message', (msg) => {
        if (typeof msg.data !== 'string') return
        try {
          const parsed = JSON.parse(msg.data) as LiveEventMessage
          if (typeof parsed.seq === 'number' && Number.isSafeInteger(parsed.seq)) {
            this.#lastSeq = parsed.seq
          }
          for (const listener of this.#eventListeners) {
            listener(parsed)
          }
        } catch {
          // Ignore malformed event payloads cleanly.
        }
      })

      ws.addEventListener('close', () => {
        if (this.#socket === ws) this.#socket = null
        if (this.#disposed) {
          this.#setStatus('offline')
          return
        }
        this.#scheduleReconnect()
      })

      ws.addEventListener('error', () => {
        // Close event handles transition and backoff.
      })
    } catch {
      this.#scheduleReconnect()
    }
  }

  #scheduleReconnect(): void {
    if (this.#disposed || this.#reconnectTimer !== null) return
    this.#setStatus('reconnecting')
    const baseMs = Math.min(30_000, 1000 * 2 ** Math.min(this.#attempt, 5))
    const jitterMs = Math.floor(Math.random() * 500)
    this.#attempt += 1
    this.#reconnectTimer = window.setTimeout(() => {
      this.#reconnectTimer = null
      this.#openSocket()
    }, baseMs + jitterMs)
  }
}

export const liveWsClient = new LiveWsClient()
