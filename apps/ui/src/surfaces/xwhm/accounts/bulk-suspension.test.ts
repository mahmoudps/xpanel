import { describe, expect, it, vi } from 'vitest'
import { ApiError } from '../../../lib/api-client.ts'
import type { BulkResult } from './BulkChangeDialog.tsx'
import { changeSuspension, type BulkTargets } from './bulk-suspension.ts'

const chosen = Array.from({ length: 60 }, (_, i) => ({ id: `id-${i}`, username: `user${i}` }))
const titles = { finished: 'Finished', failed: 'Failed' }
const names = (from: number, to: number) => chosen.slice(from, to).map(({ username }) => username).join(', ')

type Outcome = BulkResult['results'][number]['outcome']
/** The server's answer: every account is done unless `outcomes` says otherwise. */
function answer({ accounts }: BulkTargets, outcomes: Record<string, Outcome> = {}): BulkResult {
  const results = accounts.map(({ id }) => ({
    accountId: id, outcome: outcomes[id] ?? 'applied' as const, code: null, reason: null, message: outcomes[id] ? 'No access' : null,
  }))
  const count = (outcome: Outcome) => results.filter(row => row.outcome === outcome).length
  return {
    status: count('review-required') ? 'stopped' : 'completed', results,
    summary: { applied: count('applied'), refused: count('refused'), reviewRequired: count('review-required'), notAttempted: count('not-attempted') },
  }
}

describe('suspending many accounts', () => {
  it('covers all 60 in requests of at most 25, each its own operation, and adds up the counts', async () => {
    const send = vi.fn(async (targets: BulkTargets) => answer(targets))
    const toast = await changeSuspension(chosen, send, titles, 'en')
    const sent = send.mock.calls.map(([targets]) => targets)
    expect(sent.map(({ accounts }) => accounts.length)).toEqual([25, 25, 10])
    expect(sent.flatMap(({ accounts }) => accounts)).toEqual(chosen.map(({ id }) => ({ id })))
    expect(new Set(sent.map(({ operationId }) => operationId)).size).toBe(3)
    expect(toast).toEqual({ title: 'Finished', description: '60 applied, 0 not applied', tone: 'ok' })
  })

  it('goes on after a refusal and names the refused accounts with the reason', async () => {
    const send = vi.fn(async (targets: BulkTargets) => answer(targets, { 'id-3': 'refused', 'id-55': 'refused' }))
    const toast = await changeSuspension(chosen, send, titles, 'en')
    expect(send).toHaveBeenCalledTimes(3)
    expect(toast).toEqual({ title: 'Finished', description: '58 applied, 2 not applied: user3, user55. No access', tone: 'warn' })
  })

  it('stops at an account that needs review and names it apart from those never tried', async () => {
    const send = vi.fn(async (targets: BulkTargets) => answer(targets, { 'id-48': 'review-required', 'id-49': 'not-attempted' }))
    const toast = await changeSuspension(chosen, send, titles, 'en')
    expect(send).toHaveBeenCalledTimes(2)
    expect(toast).toEqual({
      title: 'Finished', description: `48 applied, 11 not applied: ${names(49, 60)}. Needs review: user48. No access`, tone: 'warn',
    })
  })

  it('does not call the accounts of a lost answer unchanged', async () => {
    const toast = await changeSuspension(chosen, async (targets) => {
      if (targets.accounts[0]?.id === 'id-25') throw new ApiError(0, 'No answer', { unknownOutcome: true })
      return answer(targets)
    }, titles, 'en')
    expect(toast).toEqual({
      title: 'Outcome unverified', description: `25 applied, 10 not applied: ${names(50, 60)}. Needs review: ${names(25, 50)}. No answer`, tone: 'warn',
    })
  })

  it('throws when the first request fails, so the page keeps its dialog open', async () => {
    await expect(changeSuspension(chosen, async () => { throw new Error('refused') }, titles, 'en')).rejects.toThrow('refused')
  })
})
