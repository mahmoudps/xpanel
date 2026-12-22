import { expect, it, vi } from 'vitest'
import { actOnHeld, boxTrapperConfig, linesOf, type BoxTrapperForm, type BoxTrapperView } from '../surfaces/BoxTrapper.tsx'

const notice = (name: string) => ({ subject: `${name} subject`, body: `${name} body` })
const defaults: BoxTrapperView['defaults'] = { verify: notice('verify'), released: notice('released'), failed: notice('failed'), deny: notice('deny') }
const form: BoxTrapperForm = {
  revision: 'r1',
  enabled: true,
  displayName: ' Sales ',
  retentionDays: '20',
  spamBypass: '-1.5',
  autoAllowSent: true,
  allowByAssociation: false,
  extraAddresses: 'orders@example.test\n\n help@example.test ',
  forward: '',
  templates: { ...defaults, deny: { subject: 'No', body: 'deny body' } },
}

it('saves only the notices the mailbox changed', () => {
  expect(boxTrapperConfig(form, defaults)).toEqual({
    enabled: true,
    displayName: 'Sales',
    retentionDays: 20,
    spamBypass: -1.5,
    autoAllowSent: true,
    allowByAssociation: false,
    extraAddresses: ['orders@example.test', 'help@example.test'],
    forward: [],
    templates: { verify: null, released: null, failed: null, deny: { subject: 'No', body: 'deny body' } },
  })
})

it('reads one rule per line', () => {
  expect(linesOf('from *@example.test\n \nsubject invoice*\n')).toEqual(['from *@example.test', 'subject invoice*'])
})

const held = Array.from({ length: 150 }, (_, i) => ({ id: `h${i}`, at: '2026-12-22T08:00:00.000Z', from: `sender${i}@example.org`, subject: '', size: 1 }))

it('acts on every chosen message in requests of 100 and adds them up', async () => {
  const send = vi.fn(async (ids: readonly string[]) => ({ done: ids.length - 1, failed: 1 }))
  expect(await actOnHeld(held, send)).toEqual({ done: 148, failed: 2, left: 0, error: undefined })
  expect(send.mock.calls.map(([ids]) => ids.length)).toEqual([100, 50])
  expect(send.mock.calls.flatMap(([ids]) => ids)).toEqual(held.map(row => row.id))
})

it('counts the messages of a failed later request as not confirmed', async () => {
  const lost = new Error('lost')
  const send = vi.fn(async (ids: readonly string[]) => {
    if (ids.includes('h100')) throw lost
    return { done: ids.length, failed: 0 }
  })
  expect(await actOnHeld(held, send)).toEqual({ done: 100, failed: 0, left: 50, error: lost })
})

it('reports nothing as done when the first request fails', async () => {
  await expect(actOnHeld(held, async () => { throw new Error('refused') })).rejects.toThrow('refused')
})
