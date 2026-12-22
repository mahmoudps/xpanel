import { describe, expect, it, vi } from 'vitest'
import { sendInBatches } from '../lib/batches.ts'

const items = Array.from({ length: 60 }, (_, index) => index)

describe('sendInBatches', () => {
  it('sends every item once, in order, never more than the limit in a request', async () => {
    const send = vi.fn(async (batch: readonly number[]) => batch.length)
    const run = await sendInBatches(items, 25, send)
    expect(run).toEqual({ replies: [25, 25, 10], left: [] })
    expect(send.mock.calls.flatMap(([batch]) => batch)).toEqual(items)
  })

  it('sends one request for a selection within the limit and none for an empty one', async () => {
    const send = vi.fn(async (batch: readonly number[]) => batch.length)
    expect((await sendInBatches(items.slice(0, 25), 25, send)).replies).toEqual([25])
    expect(await sendInBatches([], 25, send)).toEqual({ replies: [], left: [] })
    expect(send).toHaveBeenCalledTimes(1)
  })

  it('waits for a reply before it sends the next request', async () => {
    let open = 0
    await sendInBatches(items, 25, async () => {
      expect(++open).toBe(1)
      await Promise.resolve()
      open--
    })
  })

  it('stops at a reply that must not be followed and names the rest', async () => {
    const send = vi.fn(async (batch: readonly number[]) => ({ review: batch.includes(30) }))
    const run = await sendInBatches(items, 25, send, reply => !reply.review)
    expect(send).toHaveBeenCalledTimes(2)
    expect(run.left).toEqual(items.slice(50))
    expect(run.error).toBeUndefined()
  })

  it('keeps what was confirmed when a later request fails, and counts the failed one as left', async () => {
    const lost = new Error('lost')
    const run = await sendInBatches(items, 25, async (batch) => {
      if (batch.includes(25)) throw lost
      return batch.length
    })
    expect(run).toEqual({ replies: [25], left: items.slice(25), error: lost })
  })

  it('throws when the first request fails', async () => {
    await expect(sendInBatches(items, 25, async () => { throw new Error('refused') })).rejects.toThrow('refused')
  })
})
