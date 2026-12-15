import { afterEach, describe, expect, it, vi } from 'vitest'
import { claimCoordinatorRequest, coordinatorRequestActive } from './ops-upgrade-coordinator-gate.ts'
import { createCoordinatorIdleController } from './ops-upgrade-native.ts'

describe('coordinator idle settlement', () => {
  afterEach(() => {
    vi.useRealTimers()
  })

  it('schedules idle shutdown after claim release when the socket closed while the claim was still held', async () => {
    vi.useFakeTimers()
    const onIdle = vi.fn()
    const idle = createCoordinatorIdleController({
      idleGraceMs: 15_000,
      isBusy: () => coordinatorRequestActive(),
      onIdle,
    })

    idle.onConnectionOpened()
    const claim = claimCoordinatorRequest()
    try {
      // Peer disconnects before trailing descriptor verification/release settles.
      idle.onConnectionClosed()
      expect(idle.activeConnections()).toBe(0)
      expect(coordinatorRequestActive()).toBe(true)

      await vi.advanceTimersByTimeAsync(20_000)
      expect(onIdle).not.toHaveBeenCalled()

      claim.release()
      idle.schedule()
      expect(coordinatorRequestActive()).toBe(false)

      await vi.advanceTimersByTimeAsync(14_999)
      expect(onIdle).not.toHaveBeenCalled()

      await vi.advanceTimersByTimeAsync(1)
      expect(onIdle).toHaveBeenCalledTimes(1)
    } finally {
      claim.release()
      idle.dispose()
    }
  })

  it('releases retained dispatch claims before operation settlement reschedules idle shutdown', async () => {
    vi.useFakeTimers()
    const onIdle = vi.fn()
    let operationActive = true
    const idle = createCoordinatorIdleController({
      idleGraceMs: 15_000,
      isBusy: () => operationActive || coordinatorRequestActive(),
      onIdle,
    })

    idle.onConnectionOpened()
    const claim = claimCoordinatorRequest()
    let finish!: () => void
    const work = new Promise<void>(resolve => { finish = resolve })
    claim.retainUntil(work)
    const operation = work.finally(() => {
      operationActive = false
      idle.schedule()
    })
    claim.release()
    idle.onConnectionClosed()

    try {
      await vi.advanceTimersByTimeAsync(20_000)
      expect(onIdle).not.toHaveBeenCalled()

      finish()
      await operation
      expect(coordinatorRequestActive()).toBe(false)

      await vi.advanceTimersByTimeAsync(15_000)
      expect(onIdle).toHaveBeenCalledTimes(1)
    } finally {
      idle.dispose()
    }
  })
})
