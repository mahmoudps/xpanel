import { beforeEach, describe, expect, it, vi } from 'vitest'
import { apiPost } from '../lib/api-client.ts'
import { bulkRequest } from '../surfaces/xwhm/accounts/BulkChangeDialog.tsx'
import { planOptions, planOptionsHint, type PlanRecord } from '../surfaces/xwhm/accounts/shared.tsx'
import { changeAddresses } from '../surfaces/xwhm/server/AccountAddresses.tsx'

vi.mock('../lib/api-client.ts', async original => ({
  ...await original<typeof import('../lib/api-client.ts')>(),
  apiPost: vi.fn(),
}))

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
  const accounts = Array.from({ length: 300 }, (_, index) => account(`a${index}`))
  const calls = () => vi.mocked(apiPost).mock.calls
  beforeEach(() => { vi.mocked(apiPost).mockReset().mockResolvedValue({}) })

  it('sends fixed addresses within the limit of one change, and nothing when both are kept', async () => {
    expect(await changeAddresses(accounts, 'keep', 'keep')).toEqual({ left: [] })
    expect(calls()).toEqual([])
    expect((await changeAddresses(accounts, '192.0.2.9', 'none')).left).toEqual([])
    expect(calls().map(([path, body]) => [path, (body as { changes: unknown[] }).changes.length])).toEqual([['/api/ips/change-many', 256], ['/api/ips/change-many', 44]])
    expect((calls()[0]?.[1] as { changes: unknown[] }).changes[0]).toEqual({ accountId: 'a0', ipv4: '192.0.2.9', ipv6: null })
  })

  it('gives each account an address of the range and names those after the one that failed', async () => {
    const refused = new Error('no free address')
    vi.mocked(apiPost).mockResolvedValueOnce({}).mockRejectedValueOnce(refused)
    const three = accounts.slice(0, 3)
    expect(await changeAddresses(three, 'keep', 'range:r1')).toEqual({ replies: [undefined], left: three.slice(1), error: refused })
    expect(calls()).toEqual([['/api/accounts/a0/ipv6', { rangeId: 'r1' }], ['/api/accounts/a1/ipv6', { rangeId: 'r1' }]])
  })

  it('confirms no account whose range address was not reached, and throws when nothing changed', async () => {
    const refused = new Error('refused')
    vi.mocked(apiPost).mockResolvedValueOnce({}).mockRejectedValueOnce(refused)
    expect(await changeAddresses(accounts, '192.0.2.9', 'range:r1')).toEqual({ left: accounts, error: refused })
    vi.mocked(apiPost).mockReset().mockRejectedValue(refused)
    await expect(changeAddresses(accounts, 'keep', 'range:r1')).rejects.toBe(refused)
    await expect(changeAddresses(accounts, '192.0.2.9', 'range:r1')).rejects.toBe(refused)
  })
})
