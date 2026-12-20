import { describe, expect, it } from 'vitest'
import { policyForm, policyOf } from './PolicyCard.tsx'
import type { RecordField } from './RecordList.tsx'

const fields: readonly RecordField[] = [
  { id: 'enabled', kind: 'switch', initial: false, label: 'Run every night' },
  { id: 'names', kind: 'lines', initial: '', label: 'Programs' },
  { id: 'bindPort', kind: 'number', initial: 7000, label: 'Port' },
  { id: 'token', kind: 'technical', initial: '', label: 'Token' },
]

describe('A saved set of server settings', () => {
  it('shows the saved values, and the default only for what was never saved', () => {
    const saved = { enabled: true, names: ['xmrig', 'psybnc'], bindPort: 7001, tokenSet: true }
    expect(policyForm(saved, fields)).toEqual({ enabled: true, names: 'xmrig\npsybnc', bindPort: 7001, token: '' })
  })

  it('sends lists as lists and numbers as numbers', () => {
    const values = { enabled: true, names: 'xmrig\n\npsybnc\n', bindPort: '7002', token: '' }
    expect(policyOf({ names: [] }, fields, values)).toEqual({
      enabled: true, names: ['xmrig', 'psybnc'], bindPort: 7002, token: '',
    })
  })
})
