import { describe, expect, it } from 'vitest'
import { copyProgress } from '../surfaces/xwhm/server/TransferRunPanel.tsx'

describe('copyProgress', () => {
  const start = '2026-12-19T10:00:00Z'
  const now = Date.parse(start) + 60_000

  it('estimates the time left from the speed so far', () => {
    expect(copyProgress({ bytes: 400, copied: 100, phaseStartedAt: start }, now)).toEqual({ share: 0.25, secondsLeft: 180 })
  })

  it('names no time before the first byte arrives', () => {
    expect(copyProgress({ bytes: 400, copied: 0, phaseStartedAt: start }, now)).toEqual({ share: 0, secondsLeft: null })
  })

  it('shows nothing without a size or a count', () => {
    expect(copyProgress({ bytes: 400 }, now)).toBeNull()
    expect(copyProgress(null, now)).toBeNull()
  })
})
