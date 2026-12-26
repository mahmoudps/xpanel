import { expect, it } from 'vitest'
import { partialResult } from '../lib/partial-result.ts'

const ltr = (name: string) => `\u2066${name}\u2069`

it('is green only when nothing was left out', () => {
  expect(partialResult('en', { title: 'Reseller suspended', failed: [] }))
    .toEqual({ title: 'Reseller suspended', description: undefined, tone: 'ok' })
})

it('counts and names what failed, in the reader\'s language', () => {
  expect(partialResult('en', { title: 'Sent', description: 'Sent: 3', failed: ['alice', 'bob'] }))
    .toEqual({ title: 'Sent', description: 'Sent: 3. Failed: 2 (alice, bob)', tone: 'warn' })
  expect(partialResult('ar', { title: 'أُرسلت', failed: ['alice', 'bob'] }).description)
    .toBe(`فشل: 2 (${ltr('alice')}، ${ltr('bob')})`)
})

it('names the first ten of many and counts them all', () => {
  const { description } = partialResult('en', { title: 'Done', failed: Array.from({ length: 300 }, (_, i) => `user${i}`) })
  expect(description).toBe('Failed: 300 (user0, user1, user2, user3, user4, user5, user6, user7, user8, user9, …)')
})
