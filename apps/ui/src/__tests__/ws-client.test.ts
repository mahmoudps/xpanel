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
    client.connect()
    await vi.runAllTimersAsync()
    expect(verify).toHaveBeenCalledTimes(1)
    expect(RefusedSocket.made).toBe(1)
    expect(client.status).toBe('offline')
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
    client.connect()
    await vi.advanceTimersByTimeAsync(4_000)
    expect(RefusedSocket.made).toBeGreaterThan(1)
    expect(client.status).toBe('reconnecting')
    client.disconnect()
  })
})
