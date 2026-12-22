import { describe, expect, it } from 'vitest'
import { bulkRequest } from '../surfaces/xwhm/accounts/BulkChangeDialog.tsx'
import { planOptions, planOptionsHint, type PlanRecord } from '../surfaces/xwhm/accounts/shared.tsx'
import { addressRequests } from '../surfaces/xwhm/server/AccountAddresses.tsx'

const account = (id: string) => ({ id, username: id, primaryDomain: `${id}.example`, ipv4: '192.0.2.1' })

describe('bulk account changes', () => {
  it('names the accounts and the new value the API expects', () => {
    const request = bulkRequest('owner', [account('a'), account('b')], 'root')
    expect(request).toMatchObject({ accounts: [{ id: 'a' }, { id: 'b' }], ownerId: null })
    expect(request.operationId).toMatch(/^[0-9a-f-]{36}$/)
    expect(bulkRequest('plan', [account('a')], 'p1')).toMatchObject({ planId: 'p1' })
    expect(bulkRequest('shell', [account('a')], 'jailed')).toMatchObject({ shell: 'jailed' })
  })
})

describe('the plans a reseller may choose', () => {
  it('shows an unlimited plan it cannot choose, says why, and leaves I/O speed out of it', () => {
    const plan = (id: string, resources: object, caps = {}) => ({ id, name: id, resources, caps }) as PlanRecord
    const plans = [
      plan('bounded', { diskMb: 100, ioReadBps: 'unlimited' }),
      plan('disk', { diskMb: 'unlimited' }),
      plan('mail', { diskMb: 100 }, { mailboxes: 'unlimited' }),
    ]
    const closed = (canUnlimited: boolean, kept?: string) =>
      planOptions(plans, canUnlimited, 'en', kept).filter(option => option.disabled).map(option => option.value)
    expect(closed(false)).toEqual(['disk', 'mail'])
    expect(closed(false, 'mail')).toEqual(['disk'])
    expect(closed(true)).toEqual([])
    expect(planOptions(plans, false, 'en')[1]?.label).toBe('disk (Unlimited)')
    expect(planOptionsHint(planOptions(plans, false, 'en'), 'en')).toContain('Allow unlimited plans')
    expect(planOptionsHint(planOptions(plans, true, 'en'), 'en')).toBeUndefined()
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
