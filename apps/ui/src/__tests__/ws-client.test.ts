import { afterEach, describe, expect, it, vi } from 'vitest'
import { LiveWsClient } from '../lib/ws-client.ts'

class RefusedSocket extends EventTarget {
  static OPEN = 1
  static CONNECTING = 0
  static made = 0
  readyState = 0
  constructor() {
    super()
    RefusedSocket.made += 1
    queueMicrotask(() => this.dispatchEvent(new Event('close')))
  }
  close(): void {}
}

afterEach(() => {
  vi.unstubAllGlobals()
  vi.useRealTimers()
})

describe('LiveWsClient', () => {
  it('stops retrying once the session check finds the session expired', async () => {
    vi.useFakeTimers()
    vi.stubGlobal('WebSocket', RefusedSocket)
    vi.stubGlobal('window', {
      location: { protocol: 'https:', host: 'panel.test' },
      setTimeout: (fn: () => void, ms: number) => setTimeout(fn, ms),
      clearTimeout: (id: number) => clearTimeout(id),
    })
    RefusedSocket.made = 0
    let client: LiveWsClient
    const verify = vi.fn(async () => {
      client.disconnect()
      throw new Error('401')
    })
    client = new LiveWsClient(verify)
    client.reset()
    await vi.runAllTimersAsync()
    expect(verify).toHaveBeenCalledTimes(1)
    expect(RefusedSocket.made).toBe(1)
    expect(client.status).toBe('offline')
  })

  it('starts its first connection after the event the session was read at', () => {
    const urls: string[] = []
    vi.stubGlobal('WebSocket', class extends EventTarget {
      static OPEN = 1
      static CONNECTING = 0
      readyState = 0
      constructor(url: string) {
        super()
        urls.push(url)
      }
      close(): void {}
    })
    vi.stubGlobal('window', { location: { protocol: 'https:', host: 'panel.test' } })
    const client = new LiveWsClient(async () => ({}))
    client.connect()
    expect(urls).toEqual([])
    client.reset(41)
    client.reset(57)
    expect(urls).toEqual(['wss://panel.test/api/ws?afterSeq=41'])
  })

  it('keeps retrying with backoff while the session is valid', async () => {
    vi.useFakeTimers()
    vi.stubGlobal('WebSocket', RefusedSocket)
    vi.stubGlobal('window', {
      location: { protocol: 'https:', host: 'panel.test' },
      setTimeout: (fn: () => void, ms: number) => setTimeout(fn, ms),
      clearTimeout: (id: number) => clearTimeout(id),
    })
    RefusedSocket.made = 0
    const client = new LiveWsClient(async () => ({}))
    client.reset()
    await vi.advanceTimersByTimeAsync(4_000)
    expect(RefusedSocket.made).toBeGreaterThan(1)
    expect(client.status).toBe('reconnecting')
    client.disconnect()
  })
})
