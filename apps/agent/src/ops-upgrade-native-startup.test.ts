import { afterEach, describe, expect, it, vi } from 'vitest'
import {
  COORDINATOR_STARTUP_ATTEMPTS,
  createCoordinatorIdleController,
  detectSystemdSocketActivation,
  verifyCoordinatorStartup,
} from './ops-upgrade-native.ts'
import {
  isCoordinatorServiceIdleState,
  isCoordinatorSocketListeningState,
  NATIVE_UPGRADE_SOCKET_UNIT,
  NATIVE_UPGRADE_UNIT,
  shouldWaitForCoordinatorWake,
  WAKE_TIMEOUT_MS,
} from './ops-upgrade-native-observation.ts'

// Pure retry, socket-activation, and idle-exit policy of the coordinator; no archive, socket or systemd is used.
const ancestryChanged = () => Object.assign(new Error('Archive callback failed or verified lifetime changed; staging must remain unpublished'),
  { code: 'ARCHIVE_USE_UNCERTAIN', cause: Object.assign(new Error('Protected ancestry changed'), { code: 'FILE_CHANGED' }) })
afterEach(() => { vi.useRealTimers(); vi.restoreAllMocks() })

describe('coordinator startup verification', () => {
  it('verifies again from scratch after an ancestor of the helper archive changed, then starts', async () => {
    vi.spyOn(process.stderr, 'write').mockImplementation(() => true)
    const sleep = vi.fn(async (_ms: number) => undefined)
    const verify = vi.fn().mockRejectedValueOnce(ancestryChanged()).mockResolvedValueOnce('verified')
    await expect(verifyCoordinatorStartup(verify, sleep)).resolves.toBe('verified')
    expect(verify).toHaveBeenCalledTimes(2)
    expect(sleep).toHaveBeenCalledWith(1000)
  })

  it('fails closed after the bounded attempts', async () => {
    const stderr = vi.spyOn(process.stderr, 'write').mockImplementation(() => true)
    const sleep = vi.fn(async (_ms: number) => undefined), verify = vi.fn(async () => { throw ancestryChanged() })
    await expect(verifyCoordinatorStartup(verify, sleep)).rejects.toMatchObject({ code: 'ARCHIVE_USE_UNCERTAIN' })
    expect(verify).toHaveBeenCalledTimes(COORDINATOR_STARTUP_ATTEMPTS)
    expect(sleep.mock.calls.map(call => call[0])).toEqual([1000, 2000])
    expect(stderr).toHaveBeenCalledTimes(COORDINATOR_STARTUP_ATTEMPTS - 1)
  })

  it('never retries another refusal such as a digest mismatch', async () => {
    const sleep = vi.fn(async (_ms: number) => undefined)
    const verify = vi.fn(async () => { throw Object.assign(new Error('External archive digest does not match'), { code: 'ARCHIVE_CHECKSUM_MISMATCH' }) })
    await expect(verifyCoordinatorStartup(verify, sleep)).rejects.toMatchObject({ code: 'ARCHIVE_CHECKSUM_MISMATCH' })
    expect(verify).toHaveBeenCalledTimes(1)
    expect(sleep).not.toHaveBeenCalled()
  })
})

describe('systemd socket activation detection (sd_listen_fds)', () => {
  it('adopts fd 3 when LISTEN_PID matches and LISTEN_FDS === 1', () => {
    expect(detectSystemdSocketActivation({ LISTEN_PID: '4242', LISTEN_FDS: '1' }, 4242)).toEqual({ activated: true, fd: 3 })
  })

  it('returns inactive when activation env vars are absent or belong to another PID', () => {
    expect(detectSystemdSocketActivation({}, 4242)).toEqual({ activated: false, fd: null })
    expect(detectSystemdSocketActivation({ LISTEN_PID: '9999', LISTEN_FDS: '1' }, 4242)).toEqual({ activated: false, fd: null })
  })

  it.each(['0', '2', 'abc', ''])('fails closed when LISTEN_PID matches and LISTEN_FDS=%j', fds => {
    expect(() => detectSystemdSocketActivation({ LISTEN_PID: '4242', LISTEN_FDS: fds }, 4242)).toThrow('UPGRADE_LAUNCHER_UNAVAILABLE')
  })
})

describe('coordinator idle exit controller', () => {
  it('exits after idle grace only when no connections or operations are active', () => {
    vi.useFakeTimers()
    let busy = false
    const onIdle = vi.fn()
    const idle = createCoordinatorIdleController({ idleGraceMs: 15_000, isBusy: () => busy, onIdle })

    idle.schedule()
    vi.advanceTimersByTime(14_999)
    expect(onIdle).not.toHaveBeenCalled()

    // Incoming connection cancels pending exit and keeps service alive until closed.
    idle.onConnectionOpened()
    expect(idle.activeConnections()).toBe(1)
    vi.advanceTimersByTime(20_000)
    expect(onIdle).not.toHaveBeenCalled()

    // Busy operation blocks idle exit even after connection closes.
    busy = true
    idle.onConnectionClosed()
    expect(idle.activeConnections()).toBe(0)
    vi.advanceTimersByTime(20_000)
    expect(onIdle).not.toHaveBeenCalled()

    // Once operation completes and idle grace elapses, onIdle fires once.
    busy = false
    idle.schedule()
    vi.advanceTimersByTime(15_000)
    expect(onIdle).toHaveBeenCalledTimes(1)

    idle.dispose()
  })
})

describe('socket-activated launcher state classification', () => {
  it('recognizes a clean idle service backed by an active listening socket', () => {
    expect(isCoordinatorServiceIdleState({
      Id: NATIVE_UPGRADE_UNIT, LoadState: 'loaded', ActiveState: 'inactive',
      MainPID: '0', ControlPID: '0', FragmentPath: `/etc/systemd/system/${NATIVE_UPGRADE_UNIT}`,
      DropInPaths: '', User: 'root',
    })).toBe(true)

    expect(isCoordinatorServiceIdleState({
      Id: NATIVE_UPGRADE_UNIT, LoadState: 'loaded', ActiveState: 'failed',
      MainPID: '0', ControlPID: '0', FragmentPath: `/etc/systemd/system/${NATIVE_UPGRADE_UNIT}`,
      DropInPaths: '', User: 'root',
    })).toBe(false)

    expect(isCoordinatorSocketListeningState({
      Id: NATIVE_UPGRADE_SOCKET_UNIT, LoadState: 'loaded', ActiveState: 'active',
      SubState: 'listening', FragmentPath: `/etc/systemd/system/${NATIVE_UPGRADE_SOCKET_UNIT}`,
      DropInPaths: '', Triggers: NATIVE_UPGRADE_UNIT,
    })).toBe(true)

    expect(isCoordinatorSocketListeningState({
      Id: NATIVE_UPGRADE_SOCKET_UNIT, LoadState: 'loaded', ActiveState: 'active',
      SubState: 'running', FragmentPath: `/etc/systemd/system/${NATIVE_UPGRADE_SOCKET_UNIT}`,
      DropInPaths: '', Triggers: NATIVE_UPGRADE_UNIT,
    })).toBe(false)

    expect(isCoordinatorSocketListeningState({
      Id: NATIVE_UPGRADE_SOCKET_UNIT, LoadState: 'loaded', ActiveState: 'active',
      SubState: 'running', FragmentPath: `/etc/systemd/system/${NATIVE_UPGRADE_SOCKET_UNIT}`,
      DropInPaths: '', Triggers: NATIVE_UPGRADE_UNIT,
    }, true)).toBe(true)

    expect(isCoordinatorSocketListeningState({
      Id: NATIVE_UPGRADE_SOCKET_UNIT, LoadState: 'loaded', ActiveState: 'inactive',
      SubState: 'dead', FragmentPath: `/etc/systemd/system/${NATIVE_UPGRADE_SOCKET_UNIT}`,
      DropInPaths: '', Triggers: NATIVE_UPGRADE_UNIT,
    })).toBe(false)
  })

  it('waits for operator.sock when active service is still verifying cold startup, unless self-observing', () => {
    expect(WAKE_TIMEOUT_MS).toBe(120_000)

    const activeService = {
      Id: NATIVE_UPGRADE_UNIT, LoadState: 'loaded', ActiveState: 'active',
      MainPID: '5555', ControlPID: '0', FragmentPath: `/etc/systemd/system/${NATIVE_UPGRADE_UNIT}`,
      DropInPaths: '', User: 'root',
    }
    expect(shouldWaitForCoordinatorWake(activeService, false, 9999)).toBe(true)
    expect(shouldWaitForCoordinatorWake(activeService, true, 9999)).toBe(false)
    expect(shouldWaitForCoordinatorWake(activeService, false, 5555)).toBe(false)
  })
})
