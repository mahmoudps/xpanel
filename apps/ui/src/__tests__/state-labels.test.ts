import { describe, expect, it } from 'vitest'
import { stateLabel } from '../lib/state-labels.ts'

describe('stateLabel', () => {
  it('reads a known code in each language, whatever its separator', () => {
    expect(stateLabel('en', 'not_installed')).toBe('Not installed')
    expect(stateLabel('en', 'not-installed')).toBe('Not installed')
    expect(stateLabel('ar', 'saved_only')).toBe('محفوظ فقط')
    expect(stateLabel('ar', 'Rolled-Back')).toBe('تم التراجع')
  })

  it('never shows an unknown code raw', () => {
    expect(stateLabel('en', 'waiting_for_peer')).toBe('Waiting for peer')
    expect(stateLabel('ar', 'waiting-for-peer')).toBe('Waiting for peer')
  })
})
