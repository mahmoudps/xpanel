import { describe, expect, it } from 'vitest'
import { containerReasonLabel } from '../lib/container-reasons.ts'

describe('containerReasonLabel', () => {
  it('gives a known reason in words in both languages', () => {
    expect(containerReasonLabel('en', 'account-task-limit')).toMatch(/process limit/)
    expect(containerReasonLabel('ar', 'account-task-limit')).toMatch(/حد العمليات/)
  })

  it('names the engine that is missing', () => {
    expect(containerReasonLabel('en', 'engine-absent', 'docker')).toBe('Docker is not installed on this server')
    expect(containerReasonLabel('ar', 'engine-absent', 'podman')).toContain('Podman')
  })

  it('gives an unknown code its words and nothing for no reason', () => {
    expect(containerReasonLabel('en', 'new-code')).toBe('New code')
    expect(containerReasonLabel('en', null)).toBeUndefined()
  })
})
