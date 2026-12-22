import { describe, expect, it, vi } from 'vitest'
import { endedEarly, sendEach } from './bulk.ts'

describe('sendEach', () => {
  it('sends one request for each item and leaves nothing when all are confirmed', async () => {
    const send = vi.fn(async (item: string) => ({ ok: true, item }))
    expect(await sendEach(['a', 'b', 'c'], send)).toEqual({ done: 3, left: [], unconfirmed: false, error: undefined })
    expect(send.mock.calls).toEqual([['a'], ['b'], ['c']])
  })

  it('ends at the first failure and names what is left', async () => {
    const error = new Error('mailbox is locked')
    const send = vi.fn(async (item: string) => { if (item === 'c') throw error })
    const run = await sendEach(['a', 'b', 'c', 'd'], send)
    expect(run).toEqual({ done: 2, left: ['c', 'd'], unconfirmed: false, error })
    expect(send).toHaveBeenCalledTimes(3)
    expect(endedEarly(run, 'Could not complete', 'Done: 2. Not done: 2.', 'en'))
      .toEqual({ title: 'Could not complete', description: 'Done: 2. Not done: 2. mailbox is locked', tone: 'warn' })
  })

  it('ends at an answer that does not confirm its change, and counts that item as open', async () => {
    const send = vi.fn(async (item: string) => (item === 'b' ? { ok: true, unknownOutcome: true } : { ok: true }))
    const run = await sendEach(['a', 'b', 'c'], send)
    expect(run).toEqual({ done: 1, left: ['b', 'c'], unconfirmed: true, error: undefined })
    expect(send).toHaveBeenCalledTimes(2)
    expect(endedEarly(run, 'Could not complete', '', 'en').title).toBe('Outcome unverified')
  })

  it('throws when nothing has changed yet', async () => {
    await expect(sendEach(['a', 'b'], async () => { throw new Error('refused') })).rejects.toThrow('refused')
  })
})
