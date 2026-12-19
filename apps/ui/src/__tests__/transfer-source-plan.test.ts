import { describe, expect, it } from 'vitest'
import { transferRequest } from '../surfaces/xwhm/server/TransferSourcePlan.tsx'

const endpoint = { host: 'source.example.test', port: 2222, hostKeyFingerprint: 'verified-pin' }
const accounts = [{ user: 'bob', diskBytes: 123 }, { user: 'dave', diskBytes: null }]

describe('SSH source selection', () => {
  it('only overrides a single destination name', () => {
    expect(transferRequest(endpoint, accounts.slice(0, 1), ' newname ')).toEqual({ ...endpoint, cpanelUser: 'bob', targetUsername: 'newname' })
    expect(transferRequest(endpoint, accounts, 'newname')).toEqual({ ...endpoint, cpanelUsers: ['bob', 'dave'] })
  })

  it('requires an explicit domain even for account names shared with object properties', () => {
    const row = { user: 'constructor', diskBytes: 123 }
    expect(transferRequest(endpoint, [row], '', {}).sites).toEqual({ constructor: { domain: '', databases: [] } })
  })

  it('sends only explicitly selected sites and databases, without methods or paths', () => {
    const sites = {
      bob: { domain: ' bob.example.test ', databases: ['bob_wp'] },
      dave: { domain: 'dave.example.test', databases: ['dave_shop'] },
    }
    expect(transferRequest(endpoint, accounts.slice(0, 1), '', sites)).toEqual({
      ...endpoint, cpanelUser: 'bob', sites: { bob: { domain: 'bob.example.test', databases: ['bob_wp'] } },
    })
  })
})
