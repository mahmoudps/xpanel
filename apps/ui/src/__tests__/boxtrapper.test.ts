import { expect, it } from 'vitest'
import { boxTrapperConfig, linesOf, type BoxTrapperForm, type BoxTrapperView } from '../surfaces/BoxTrapper.tsx'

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
