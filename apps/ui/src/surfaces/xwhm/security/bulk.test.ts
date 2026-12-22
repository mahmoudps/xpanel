import { describe, expect, it, vi } from 'vitest'
import { runOnAll } from './bulk.ts'

const addresses = Array.from({ length: 150 }, (_, i) => `203.0.113.${i}`)
const run = (send: (batch: readonly string[]) => Promise<number>) => runOnAll(
  addresses, 64, send, address => address,
  replies => ({ tone: 'ok', title: String(replies.reduce((sum, done) => sum + done, 0)) }), 'Unban failed', 'en',
)

describe('an action on many rows', () => {
  it('reaches every chosen row in requests the server takes', async () => {
    const send = vi.fn(async (batch: readonly string[]) => batch.length)
    expect(await run(send)).toEqual({ tone: 'ok', title: '150' })
    expect(send.mock.calls.map(([batch]) => batch.length)).toEqual([64, 64, 22])
    expect(send.mock.calls.flatMap(([batch]) => batch)).toEqual(addresses)
  })

  it('names what is not confirmed when a later request fails, and stops there', async () => {
    const send = vi.fn(async (batch: readonly string[]) => {
      if (batch.includes('203.0.113.64')) throw new Error('Reload first.')
      return batch.length
    })
    expect(await run(send)).toEqual({
      tone: 'warn', title: 'Unban failed',
      description: `Done: 64 of 150. Not confirmed: ${addresses.slice(64).join(', ')}. Reload first.`,
    })
    expect(send).toHaveBeenCalledTimes(2)
  })

  it('throws when the first request fails, because nothing was done', async () => {
    await expect(run(async () => { throw new Error('Reload first.') })).rejects.toThrow('Reload first.')
  })
})
