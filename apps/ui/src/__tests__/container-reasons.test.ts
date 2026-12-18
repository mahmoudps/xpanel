import { describe, expect, it } from 'vitest'
import { containerReasonLabel } from '../lib/container-reasons.ts'

describe('containerReasonLabel', () => {
  it('gives a known reason in words in both languages', () => {
    expect(containerReasonLabel('en', 'account-task-limit')).toMatch(/process limit/)
    expect(containerReasonLabel('ar', 'account-task-limit')).toMatch(/حد العمليات/)
  })

  it('keeps an unknown code and gives nothing for no reason', () => {
    expect(containerReasonLabel('en', 'new-code')).toBe('new-code')
    expect(containerReasonLabel('en', null)).toBeUndefined()
  })
})
