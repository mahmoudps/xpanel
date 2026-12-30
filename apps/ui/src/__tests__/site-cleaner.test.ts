import { afterEach, describe, expect, it, vi } from 'vitest'
import { counted, inOrder, stopPrograms, type SiteSummary } from '../surfaces/xwhm/security/cleaner/cleaner.ts'
import * as api from '../lib/api-client.ts'

const site = (domain: string, state: SiteSummary['state'], count = 0) => ({ domain, account: domain.split('.')[0], state, count }) as SiteSummary

afterEach(() => vi.restoreAllMocks())

describe('the site cleaner', () => {
  const sites = [site('calm.example', 'clean'), site('b.example', 'infected', 1), site('a.example', 'look', 4), site('c.example', 'infected', 9)]

  it('puts the websites that need a hand first, and finds one by its name or its account', () => {
    expect(inOrder(sites).map(one => one.domain)).toEqual(['c.example', 'b.example', 'a.example', 'calm.example'])
    expect(inOrder(sites, ' CALM ').map(one => one.domain)).toEqual(['calm.example'])
    expect(counted(sites)).toEqual({ infected: 2, look: 1, cleaned: 0, unchecked: 0, clean: 1 })
  })

  it('stops programs in the folder of the pictures beside the rules and settings the website has', async () => {
    const rule = { name: 'no-programs', directory: '/cache', extensions: ['php'] }
    const read = vi.spyOn(api, 'apiGet').mockResolvedValue({ revision: 'r1', domains: [{ id: 'd1', site: { visitorLogOff: true, denyRules: [rule] } }] })
    const patch = vi.spyOn(api, 'apiPatch').mockResolvedValue({})
    await stopPrograms({ step: 'media', domainId: 'd1', accountId: 'a1', directory: '/uploads', extensions: ['php'], done: false })
    // Only the domains of one account come with the revision a change is made on.
    expect(read).toHaveBeenCalledWith('/api/domains?workspace=1&accountId=a1')
    expect(patch).toHaveBeenCalledWith('/api/domains/d1', {
      expectedRevision: 'r1',
      site: { visitorLogOff: true, denyRules: [rule, { name: 'no-programs-2', directory: '/uploads', extensions: ['php'] }] },
    })
  })
})
