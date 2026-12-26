import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { applyAccountFeatures, watchAccountFeatures } from '../lib/account-features.ts'
import type { AuthMeResponse } from '../lib/types.ts'
import { LiveRefreshController, matchesLiveTopics, type LiveEventSource, type VisibilitySource } from '../lib/live-refresh.ts'
import { ApiError } from '../lib/api-client.ts'
import { formSyncDecision, readOrder, retryDelay } from '../lib/live-resource.ts'
import type { LiveEventMessage, WsConnectionStatus } from '../lib/ws-client.ts'

class FakeSource implements LiveEventSource {
  readonly events = new Set<(e: LiveEventMessage) => void>()
  readonly statuses = new Set<(s: WsConnectionStatus) => void>()
  status: WsConnectionStatus = 'connected'
  connect(): void {}
  subscribe(listener: (e: LiveEventMessage) => void) {
    this.events.add(listener)
    return () => this.events.delete(listener)
  }
  subscribeStatus(listener: (s: WsConnectionStatus) => void) {
    this.statuses.add(listener)
    listener(this.status)
    return () => this.statuses.delete(listener)
  }
  emit(event: LiveEventMessage): void {
    for (const l of this.events) l(event)
  }
  setStatus(status: WsConnectionStatus): void {
    this.status = status
    for (const l of this.statuses) l(status)
  }
}

class FakeVisibility implements VisibilitySource {
  visible = true
  readonly listeners = new Set<() => void>()
  isVisible(): boolean {
    return this.visible
  }
  subscribe(listener: () => void) {
    this.listeners.add(listener)
    return () => this.listeners.delete(listener)
  }
  set(visible: boolean): void {
    this.visible = visible
    for (const l of this.listeners) l()
  }
}

const stateChanged: LiveEventMessage = { type: 'state.changed', payload: { op: 'server.ssh.put' } }

function setup(topics: readonly string[] = ['state', 'job']) {
  const source = new FakeSource()
  const visibility = new FakeVisibility()
  const refresh = vi.fn(async () => {})
  const stop = new LiveRefreshController({ refresh, topics, source, visibility, debounceMs: 400, offlineIntervalMs: 30_000 }).start()
  return { source, visibility, refresh, stop }
}

describe('matchesLiveTopics', () => {
  it('matches state, job, host facets and exact event types', () => {
    expect(matchesLiveTopics(stateChanged, ['state'])).toBe(true)
    expect(matchesLiveTopics({ type: 'reconcile.applied' }, ['state'])).toBe(true)
    expect(matchesLiveTopics({ type: 'job.changed' }, ['state'])).toBe(false)
    expect(matchesLiveTopics({ type: 'job.changed' }, ['job'])).toBe(true)
    expect(matchesLiveTopics({ type: 'host.changed', payload: { facet: 'ssh' } }, ['host:ssh'])).toBe(true)
    expect(matchesLiveTopics({ type: 'host.changed', payload: { facet: 'metrics' } }, ['host:ssh'])).toBe(false)
    expect(matchesLiveTopics({ type: 'mail.received' }, ['mail.received'])).toBe(true)
    expect(matchesLiveTopics({ type: 'agent.changed' }, ['mail.received'])).toBe(true)
  })
})

describe('LiveRefreshController', () => {
  beforeEach(() => {
    vi.useFakeTimers()
  })
  afterEach(() => {
    vi.useRealTimers()
  })

  it('refreshes only the hosting account that received a policy hint and never polls the session', async () => {
    const source = new FakeSource()
    source.setStatus('offline')
    const visibility = new FakeVisibility()
    const hint = { type: 'state.changed', scope: 'account', accountId: 'owner', payload: { op: 'account.features.changed' } }
    const refresh = vi.fn(async () => {})
    const stop = watchAccountFeatures('owner', source, refresh, visibility)
    source.setStatus('connected')
    source.emit({ ...hint, accountId: 'other' })
    source.emit({ ...hint, scope: 'mailbox' })
    source.emit({ ...hint, payload: { op: 'account.domains.create' } })
    source.emit({ ...hint, type: 'job.changed' })
    await vi.advanceTimersByTimeAsync(30_000)
    expect(refresh).not.toHaveBeenCalled()
    source.emit(hint)
    source.emit(hint)
    await vi.advanceTimersByTimeAsync(400)
    expect(refresh).toHaveBeenCalledTimes(1)
    visibility.set(false)
    source.emit(hint)
    await vi.advanceTimersByTimeAsync(400)
    expect(refresh).toHaveBeenCalledTimes(1)
    visibility.set(true)
    await vi.advanceTimersByTimeAsync(400)
    expect(refresh).toHaveBeenCalledTimes(2)
    source.setStatus('reconnecting')
    await vi.advanceTimersByTimeAsync(60_000)
    expect(refresh).toHaveBeenCalledTimes(2)
    source.setStatus('connected')
    await vi.advanceTimersByTimeAsync(400)
    expect(refresh).toHaveBeenCalledTimes(3)
    stop()
    source.emit(hint)
    await vi.advanceTimersByTimeAsync(400)
    expect(refresh).toHaveBeenCalledTimes(3)
  })

  it('applies only the same xPanel principal’s feature changes, including revocation and restoration', () => {
    const active: AuthMeResponse = {
      principal: { kind: 'user', id: 'first', username: 'owner', accountId: 'owner' }, surface: 'xpanel',
      passwordChangeRequired: false, mfaMode: 'disabled', mfaEnrollmentRequired: false, totpEnabled: false,
      csrfToken: null, disabledPages: [], disabledFeatures: [],
    }
    const changed = { ...active, disabledPages: ['domains'], disabledFeatures: ['domains'] }
    expect(applyAccountFeatures(active, { ...changed, totpEnabled: true })).toEqual(changed)
    expect(applyAccountFeatures(changed, active)).toEqual(active)
    const missing = { ...changed, disabledFeatures: null }
    expect(applyAccountFeatures(active, missing)).toEqual(missing)
    for (const other of [
      { ...active, principal: { ...active.principal, accountId: 'other' } },
      { ...active, principal: { ...active.principal, id: 'second' } },
      { ...active, surface: 'xmail' as const }, { ...active, mailbox: 'other' },
      { ...active, disabledPages: undefined }, { ...active, disabledFeatures: undefined },
    ]) expect(applyAccountFeatures(changed, other)).toBe(changed)
  })

  it('refetches once per burst of matching events, after the debounce', async () => {
    const { source, refresh, stop } = setup()
    source.emit(stateChanged)
    source.emit(stateChanged)
    source.emit({ type: 'host.changed', payload: { facet: 'metrics' } })
    await vi.advanceTimersByTimeAsync(399)
    expect(refresh).not.toHaveBeenCalled()
    await vi.advanceTimersByTimeAsync(1)
    expect(refresh).toHaveBeenCalledTimes(1)
    stop()
  })

  it('ignores events outside its topics', async () => {
    const { source, refresh, stop } = setup(['host:ssh'])
    source.emit(stateChanged)
    source.emit({ type: 'host.changed', payload: { facet: 'services' } })
    await vi.advanceTimersByTimeAsync(1000)
    expect(refresh).not.toHaveBeenCalled()
    source.emit({ type: 'host.changed', payload: { facet: 'ssh' } })
    await vi.advanceTimersByTimeAsync(400)
    expect(refresh).toHaveBeenCalledTimes(1)
    stop()
  })

  it('runs one more refetch when an event arrives during a refetch', async () => {
    const source = new FakeSource()
    const visibility = new FakeVisibility()
    let release: () => void = () => {}
    const refresh = vi.fn(() => new Promise<void>((resolve) => { release = resolve }))
    const stop = new LiveRefreshController({ refresh, topics: ['state'], source, visibility, debounceMs: 400 }).start()
    source.emit(stateChanged)
    await vi.advanceTimersByTimeAsync(400)
    expect(refresh).toHaveBeenCalledTimes(1)
    source.emit(stateChanged)
    await vi.advanceTimersByTimeAsync(400)
    expect(refresh).toHaveBeenCalledTimes(1)
    release()
    await vi.advanceTimersByTimeAsync(0)
    expect(refresh).toHaveBeenCalledTimes(2)
    release()
    stop()
  })

  it('defers events while hidden and refetches when the tab is visible again', async () => {
    const { source, visibility, refresh, stop } = setup()
    visibility.set(false)
    source.emit(stateChanged)
    await vi.advanceTimersByTimeAsync(5000)
    expect(refresh).not.toHaveBeenCalled()
    visibility.set(true)
    await vi.advanceTimersByTimeAsync(400)
    expect(refresh).toHaveBeenCalledTimes(1)
    stop()
  })

  it('polls on a modest interval while offline and catches up on reconnect', async () => {
    const { source, refresh, stop } = setup()
    source.setStatus('reconnecting')
    await vi.advanceTimersByTimeAsync(29_999)
    expect(refresh).not.toHaveBeenCalled()
    await vi.advanceTimersByTimeAsync(1)
    expect(refresh).toHaveBeenCalledTimes(1)
    await vi.advanceTimersByTimeAsync(30_000)
    expect(refresh).toHaveBeenCalledTimes(2)
    source.setStatus('connected')
    await vi.advanceTimersByTimeAsync(400)
    expect(refresh).toHaveBeenCalledTimes(3)
    await vi.advanceTimersByTimeAsync(60_000)
    expect(refresh).toHaveBeenCalledTimes(3)
    stop()
  })

  it('does not read a page again because its first connection opened', async () => {
    const source = new FakeSource()
    source.status = 'offline'
    const refresh = vi.fn(async () => {})
    const stop = new LiveRefreshController({ source, visibility: new FakeVisibility(), refresh, topics: ['state'] }).start()
    source.setStatus('connected')
    await vi.advanceTimersByTimeAsync(60_000)
    expect(refresh).not.toHaveBeenCalled()
    source.setStatus('reconnecting')
    source.setStatus('connected')
    await vi.advanceTimersByTimeAsync(400)
    expect(refresh).toHaveBeenCalledTimes(1)
    stop()
  })

  it('checks a visible Inbox on silent connections and keeps one timer through reconnects', async () => {
    const source = new FakeSource()
    const visibility = new FakeVisibility()
    const refresh = vi.fn(async () => {})
    const stop = new LiveRefreshController({
      source, visibility, refresh, topics: ['mail.received'], pollWhileConnected: true,
    }).start()
    await vi.advanceTimersByTimeAsync(29_999)
    expect(refresh).not.toHaveBeenCalled()
    await vi.advanceTimersByTimeAsync(1)
    expect(refresh).toHaveBeenCalledTimes(1)
    source.emit({ type: 'mail.received' })
    visibility.set(false)
    await vi.advanceTimersByTimeAsync(60_000)
    expect(refresh).toHaveBeenCalledTimes(1)
    visibility.set(true)
    await vi.advanceTimersByTimeAsync(400)
    expect(refresh).toHaveBeenCalledTimes(2)
    source.setStatus('reconnecting')
    source.setStatus('connected')
    await vi.advanceTimersByTimeAsync(30_000)
    expect(refresh).toHaveBeenCalledTimes(4)
    stop()
    await vi.advanceTimersByTimeAsync(30_000)
    expect(refresh).toHaveBeenCalledTimes(4)
  })

  it('stops refetching once stopped', async () => {
    const { source, refresh, stop } = setup()
    stop()
    source.emit(stateChanged)
    source.setStatus('offline')
    await vi.advanceTimersByTimeAsync(60_000)
    expect(refresh).not.toHaveBeenCalled()
  })
})

describe('readOrder', () => {
  it('shows a first load that a refetch overtook, and never an older answer after a newer one', () => {
    const order = readOrder()
    const first = order.start()
    const second = order.start()
    expect(order.isLatest(first)).toBe(false)
    expect(order.accept(first)).toBe(true)
    expect(order.accept(second)).toBe(true)
    expect(order.accept(first)).toBe(false)
  })
})

describe('retryDelay', () => {
  it('tries a lost read again, later each time up to a minute, and never a refused one', () => {
    expect([0, 1, 4, 5, 40].map(failures => retryDelay(new TypeError('network'), failures))).toEqual([3_000, 6_000, 48_000, 60_000, 60_000])
    expect(retryDelay(new ApiError(503, 'away'), 0)).toBe(3_000)
    expect(retryDelay(new ApiError(403, 'refused'), 0)).toBeNull()
  })
})

describe('formSyncDecision', () => {
  const saved = { port: 22, revision: 'a' }
  it('applies new saved values while the user has not edited', () => {
    expect(formSyncDecision(null, saved, saved)).toBe('apply')
    expect(formSyncDecision(saved, saved, { port: 2222, revision: 'b' })).toBe('apply')
  })
  it('never overwrites edits and flags a change underneath them', () => {
    const edited = { port: 2200, revision: 'a' }
    expect(formSyncDecision(saved, edited, saved)).toBe('keep')
    expect(formSyncDecision(saved, edited, { port: 2222, revision: 'b' })).toBe('flag')
  })
  it('applies saved values that equal the edits', () => {
    expect(formSyncDecision(saved, { port: 2222, revision: 'b' }, { port: 2222, revision: 'b' })).toBe('apply')
  })
})
