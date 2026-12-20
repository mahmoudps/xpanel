import { describe, expect, it } from 'vitest'
import { bulkConfirmation, bulkRequest } from '../surfaces/xwhm/accounts/BulkChangeDialog.tsx'
import { addressRequests } from '../surfaces/xwhm/server/AccountAddresses.tsx'

const account = (id: string) => ({ id, username: id, primaryDomain: `${id}.example`, ipv4: '192.0.2.1' })

describe('bulk account changes', () => {
  it('names the accounts and the new value the API expects', () => {
    const request = bulkRequest('owner', [account('a'), account('b')], 'root')
    expect(request).toMatchObject({ accounts: [{ id: 'a' }, { id: 'b' }], ownerId: null })
    expect(request.operationId).toMatch(/^[0-9a-f-]{36}$/)
    expect(bulkRequest('plan', [account('a')], 'p1')).toMatchObject({ planId: 'p1' })
    expect(bulkRequest('shell', [account('a')], 'jailed')).toMatchObject({ shell: 'jailed' })
    expect(bulkConfirmation('terminate', 3)).toBe('terminate 3')
  })
})

describe('account addresses', () => {
  it('sends one change for the selected accounts and one range request for each', () => {
    const accounts = [account('a'), account('b')]
    expect(addressRequests(accounts, 'keep', 'keep')).toEqual([])
    expect(addressRequests(accounts, '192.0.2.9', 'none')).toEqual([
      { path: '/api/ips/change-many', body: { changes: [{ accountId: 'a', ipv4: '192.0.2.9', ipv6: null }, { accountId: 'b', ipv4: '192.0.2.9', ipv6: null }] } },
    ])
    expect(addressRequests(accounts, 'keep', 'range:r1').map(request => request.path)).toEqual(['/api/accounts/a/ipv6', '/api/accounts/b/ipv6'])
  })
})
