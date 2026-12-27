import { describe, expect, it } from 'vitest'
import { completeTransferReview, transferRequest } from '../surfaces/xwhm/server/TransferSourcePlan.tsx'

const endpoint = { host: 'source.example.test', port: 2222, hostKeyFingerprint: 'verified-pin' }
const accounts = [{ user: 'bob', diskBytes: 123 }, { user: 'dave', diskBytes: null }]

describe('SSH source selection', () => {
  it('can show an unknown size and a storage blocker but never opens a partial estimate for approval', () => {
    const review = {
      source: { panel: 'cpanel', os: null, freeBytes: 123, stagingFreeBytes: 123, importLimit: 1024, tools: [], databasesRead: false },
      accounts: [{ user: 'dave', method: 'tar', diskBytes: null, databases: null }],
      targetUsername: null, digest: 'review', parallelism: 1, stagingRequiredBytes: 2048, blocking: ['stagingSpace'], warnings: ['size'],
    } as const
    expect(completeTransferReview(review, 1)).toBe(true)
    expect(completeTransferReview(review, 2)).toBe(false)
    expect(completeTransferReview({ ...review, stagingRequiredBytes: 0 }, 1)).toBe(false)
    expect(completeTransferReview({ ...review, stagingRequiredBytes: Number.NaN }, 1)).toBe(false)
    expect(completeTransferReview({ ...review, source: { ...review.source, importLimit: 0 } }, 1)).toBe(false)
  })

  it('only overrides a single destination name', () => {
    expect(transferRequest(endpoint, accounts.slice(0, 1), ' newname ')).toEqual({ ...endpoint, cpanelUser: 'bob', targetUsername: 'newname' })
    expect(transferRequest(endpoint, accounts, 'newname')).toEqual({ ...endpoint, cpanelUsers: ['bob', 'dave'] })
  })

  it('requires an explicit domain even for account names shared with object properties', () => {
    const row = { user: 'constructor', diskBytes: 123 }
    expect(transferRequest(endpoint, [row], '', {}).sites).toEqual({ constructor: { domain: '', databases: [] } })
  })

  it('asks no domain for a site whose web server names it', () => {
    const shop = { user: 'shop', sourceAccount: 'shop.example.test', domain: 'shop.example.test', diskBytes: 123 }
    expect(transferRequest(endpoint, [shop], '', {})).toEqual({ ...endpoint, cpanelUser: 'shop' })
    const sites = { bob: { domain: 'bob.example.test', databases: [] } }
    expect(transferRequest(endpoint, [shop, accounts[0]!], '', sites)).toEqual({ ...endpoint, cpanelUsers: ['shop', 'bob'], sites })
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
