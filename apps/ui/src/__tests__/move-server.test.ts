import { beforeEach, describe, expect, it, vi } from 'vitest'
import { ApiError, apiPost } from '../lib/api-client.ts'
import {
  DEFAULT_OPTIONS, completeReview, countRows, filterRows, knownSources, matchesRow, movable, moveRequest, moveRows, needsSite, offerOf, runningRows, startMove, stopMove,
  type MoveRecord, type MoveReview, type SourceAccount, type Standing,
} from '../surfaces/xwhm/server/move-server.ts'

vi.mock('../lib/api-client.ts', async original => ({
  ...await original<typeof import('../lib/api-client.ts')>(),
  apiPost: vi.fn(),
}))

const endpoint = { host: 'source.example.test', port: 2222, hostKeyFingerprint: 'verified-pin' }
const fetchOnly = { ...DEFAULT_OPTIONS, importNow: false }
const account = (user: string, more: Partial<SourceAccount> = {}): SourceAccount => ({ user, domains: [], diskBytes: 123, standing: null, ...more })
const standing = (state: Standing['state'], reason: string | null = null, importId: string | null = null): Standing => ({ state, reason, importId })
const record = (cpanelUser: string, state: MoveRecord['state'], more: Partial<MoveRecord> = {}): MoveRecord => ({
  id: `${cpanelUser}-${state}`, state, running: false, error: null, createdAt: '2026-12-27T10:00:00Z', ssh: { ...endpoint, cpanelUser },
  createdAccountId: ['imported', 'syncing'].includes(state) ? 'here' : null, ...more,
})
const review = (users: readonly string[], more: Partial<MoveReview> = {}): MoveReview => ({
  source: { importLimit: 1024 }, accounts: users.map(user => ({ user })), skipped: [], digest: 'review', parallelism: 1, stagingRequiredBytes: 2048,
  blocking: [], warnings: [], ...more,
})
const accounts = [account('bob'), account('dave', { diskBytes: null })]
const request = (rows: readonly SourceAccount[], target = '', sites = {}, panel: 'linux' | 'cpanel' = 'linux') =>
  moveRequest(endpoint, panel, rows, { ...fetchOnly, target }, sites)

describe('the request of a move', () => {
  it('can show an unknown size and a storage blocker but never takes a partial review', () => {
    const plan = review(['dave'], { blocking: ['stagingSpace'], warnings: ['size'] })
    expect(completeReview(plan, 1)).toBe(true)
    expect(completeReview(plan, 2)).toBe(false)
    expect(completeReview({ ...plan, stagingRequiredBytes: 0 }, 1)).toBe(false)
    expect(completeReview({ ...plan, stagingRequiredBytes: Number.NaN }, 1)).toBe(false)
    expect(completeReview({ ...plan, source: { importLimit: 0 } }, 1)).toBe(false)
    expect(completeReview({ ...plan, skipped: [{ user: 'bob', state: 'moved', reason: null }] }, 2)).toBe(true)
  })

  it('only overrides a single destination name', () => {
    expect(request(accounts.slice(0, 1), ' newname ', {}, 'cpanel')).toEqual({ ...endpoint, cpanelUser: 'bob', targetUsername: 'newname' })
    expect(request(accounts, 'newname', {}, 'cpanel')).toEqual({ ...endpoint, cpanelUsers: ['bob', 'dave'] })
  })

  it('requires an explicit domain even for account names shared with object properties', () => {
    expect(request([account('constructor')])).toMatchObject({ sites: { constructor: { domain: '', databases: [] } } })
  })

  it('asks no domain for a site whose web server names it, nor on a server with a panel', () => {
    const shop = account('shop', { sourceAccount: 'shop.example.test', domain: 'shop.example.test' })
    expect(needsSite('linux', shop)).toBe(false)
    expect(needsSite('cpanel', accounts[0]!)).toBe(false)
    expect(request([shop])).toEqual({ ...endpoint, cpanelUser: 'shop' })
    const sites = { bob: { domain: 'bob.example.test', databases: [] } }
    expect(request([shop, accounts[0]!], '', sites)).toEqual({ ...endpoint, cpanelUsers: ['shop', 'bob'], sites })
  })

  it('sends only explicitly selected sites and databases, without methods or paths', () => {
    const sites = {
      bob: { domain: ' bob.example.test ', databases: ['bob_wp'] },
      dave: { domain: 'dave.example.test', databases: ['dave_shop'] },
    }
    expect(request(accounts.slice(0, 1), '', sites)).toEqual({
      ...endpoint, cpanelUser: 'bob', sites: { bob: { domain: 'bob.example.test', databases: ['bob_wp'] } },
    })
  })

  it('says how to import at once, and nothing when the accounts are only fetched', () => {
    const importWith = (options: Partial<typeof DEFAULT_OPTIONS>) =>
      (moveRequest(endpoint, 'cpanel', accounts, { ...DEFAULT_OPTIONS, ...options }, {}) as { importWith?: unknown }).importWith
    expect(importWith({})).toEqual({ planFromSource: true, importMailRouting: true, cleanup: 'all' })
    expect(importWith({ plan: 'starter', mailRouting: false, cleanup: false })).toEqual({ planId: 'starter', importMailRouting: false, cleanup: 'none' })
    expect(importWith({ importNow: false })).toBeUndefined()
  })
})

describe('the state of an account', () => {
  const stateOf = (from: Standing | null, ...records: readonly MoveRecord[]) => {
    const [row] = moveRows(endpoint, [account('bob', { standing: from })], records)
    return [row!.state, row!.reason]
  }

  it('follows its live record', () => {
    expect(stateOf(null)).toEqual(['new', null])
    expect(stateOf(null, record('bob', 'queued'))).toEqual(['moving', null])
    expect(stateOf(null, record('bob', 'review', { running: true }))).toEqual(['moving', null])
    expect(stateOf(null, record('bob', 'review'))).toEqual(['fetched', null])
    expect(stateOf(null, record('bob', 'imported'))).toEqual(['moved', null])
    expect(stateOf(null, record('bob', 'syncing', { running: true }))).toEqual(['moved', null])
    expect(stateOf(null, record('bob', 'failed', { error: 'The disk is full.' }))).toEqual(['failed', 'The disk is full.'])
  })

  it('takes the record that came furthest, and the newest of equal ones', () => {
    const old = record('bob', 'failed', { id: 'old', error: 'old' })
    expect(stateOf(null, record('bob', 'imported'), record('bob', 'failed', { createdAt: '2026-12-27T12:00:00Z' }))[0]).toBe('moved')
    expect(stateOf(null, old, record('bob', 'fetching'))[0]).toBe('moving')
    expect(stateOf(null, record('bob', 'failed', { id: 'new', error: 'new', createdAt: '2026-12-27T12:00:00Z' }), old)).toEqual(['failed', 'new'])
  })

  it('reads the records of the same server and port only', () => {
    const other = (patch: Partial<typeof endpoint>) => record('bob', 'imported', { ssh: { ...endpoint, ...patch, cpanelUser: 'bob' } })
    expect(stateOf(null, other({ port: 22 }))[0]).toBe('new')
    expect(stateOf(null, other({ host: 'other.example.test' }))[0]).toBe('new')
    expect(stateOf(null, record('bob', 'imported', { ssh: null }))[0]).toBe('new')
    // The key changes when the source is installed anew, the server stays the same one.
    expect(stateOf(null, other({ host: 'SOURCE.example.test', hostKeyFingerprint: 'new-pin' }))[0]).toBe('moved')
  })

  it('keeps what only the server knows: a name in use, or an account deleted after its move', () => {
    expect(stateOf(standing('taken', 'In use.'))).toEqual(['taken', 'In use.'])
    expect(stateOf(standing('moved'))).toEqual(['moved', null])
    const gone = standing('removed', 'Deleted here.', 'bob-imported')
    const deleted = record('bob', 'imported', { createdAccountId: null })
    expect(stateOf(gone, deleted)).toEqual(['removed', 'Deleted here.'])
    expect(stateOf(gone)).toEqual(['removed', 'Deleted here.'])
    expect(stateOf(gone, deleted, record('bob', 'queued'))[0]).toBe('moving')
    expect(stateOf(gone, deleted, record('bob', 'imported', { id: 'again' }))[0]).toBe('moved')
    // The source was read while the account moved again, or before the account was deleted.
    expect(stateOf(standing('moving', null, 'bob-queued'), deleted, record('bob', 'queued'))[0]).toBe('moving')
    expect(stateOf(standing('failed', 'No room.', 'bob-failed'), deleted, record('bob', 'failed', { error: 'No room.' }))).toEqual(['failed', 'No room.'])
    expect(stateOf(standing('moved', null, 'bob-imported'), deleted)[0]).toBe('removed')
  })

  it('is new again when its record was taken out of the queue', () => {
    expect(stateOf(standing('moving', null, 'gone'))).toEqual(['new', null])
    expect(stateOf(standing('failed', 'old reason', 'gone'))).toEqual(['new', null])
  })

  it('shows a move that runs before the source was read again', () => {
    const rows = moveRows(endpoint, null, [record('zoe', 'queued'), record('amy', 'fetching'), record('amy', 'failed')])
    expect(rows.map(row => [row.user, row.state, row.account])).toEqual([['amy', 'moving', null], ['zoe', 'moving', null]])
  })
})

describe('the list', () => {
  const rows = moveRows(endpoint, [
    account('bob', { domain: 'bob.example.test', domains: ['shop.example.test', 'Blog.example.test'], plan: 'Gold' }),
    account('dave', { domain: 'dave.example.test', plan: 'Silver', sourceAccount: 'dave_login', standing: standing('taken') }),
    account('erin', { domain: 'erin.example.test', plan: 'Gold' }),
    account('finn', { domain: 'finn.example.test' }),
    account('gail', { standing: standing('removed', null, 'gail-imported') }),
  ], [record('erin', 'imported'), record('finn', 'failed'), record('gail', 'imported', { createdAccountId: null })])
  const users = (found: readonly { readonly user: string }[]) => found.map(row => row.user)

  it('counts what is left without the names that are in use here', () => {
    expect(countRows(rows)).toEqual({ all: 5, moved: 1, moving: 0, failed: 1, left: 1, taken: 1, removed: 1 })
  })

  it('counts in a running move only the accounts that were started with it', () => {
    const started = moveRows(endpoint, null, [
      record('amy', 'imported', { queue: 'now' }), record('bob', 'failed', { queue: 'now' }), record('cleo', 'fetching', { queue: 'now' }), record('dave', 'queued', { queue: 'now' }),
      record('erin', 'imported', { queue: 'earlier' }), record('finn', 'imported', { queue: null }), record('gail', 'fetching', { queue: null }),
    ])
    expect(countRows(runningRows(started))).toMatchObject({ all: 5, moved: 1, moving: 3, failed: 1 })
  })

  it('finds an account by any of its domains and by both of its names', () => {
    const search = (query: string) => users(rows.filter(row => matchesRow(row, query)))
    expect(search('blog.')).toEqual(['bob'])
    expect(search('www.blog.')).toEqual(['bob'])
    expect(search('')).toHaveLength(5)
    expect(search('dave_login')).toEqual(['dave'])
    expect(search('gail')).toEqual(['gail'])
    expect(search('example.test')).toEqual(['bob', 'dave', 'erin', 'finn'])
  })

  it('filters by status and by plan, an account without one included', () => {
    expect(users(filterRows(rows, '', null))).toHaveLength(5)
    expect(users(filterRows(rows, 'moved', null))).toEqual(['erin'])
    expect(users(filterRows(rows, '', 'Gold'))).toEqual(['bob', 'erin'])
    expect(users(filterRows(rows, 'new', 'Gold'))).toEqual(['bob'])
    expect(users(filterRows(rows, '', ''))).toEqual(['finn', 'gail'])
  })

  it('offers for all at once what is not here, and one that was deleted here only by itself', () => {
    const running = moveRows(endpoint, [account('bob')], [record('bob', 'queued')])
    const unread = moveRows(endpoint, null, [record('bob', 'failed')])
    expect(Object.fromEntries([...rows, ...running.map(row => ({ ...row, user: 'running' })), ...unread.map(row => ({ ...row, user: 'unread' }))].map(row => [row.user, offerOf(row)])))
      .toEqual({ bob: 'all', dave: 'never', erin: 'never', finn: 'all', gail: 'alone', running: 'never', unread: 'never' })
  })

  it('moves what is not here yet, and a name in use only under another one', () => {
    expect(users(movable(rows, DEFAULT_OPTIONS))).toEqual(['bob', 'finn', 'gail'])
    expect(users(movable(rows, { ...DEFAULT_OPTIONS, target: 'dave2' }))).toEqual(['bob', 'finn', 'gail'])
    expect(users(movable([rows[1]!], DEFAULT_OPTIONS))).toEqual([])
    expect(users(movable([rows[1]!], { ...DEFAULT_OPTIONS, target: 'dave2' }))).toEqual(['dave'])
    expect(users(movable(rows, fetchOnly))).toEqual(['bob', 'finn', 'gail'])
    expect(movable(moveRows(endpoint, [account('bob')], [record('bob', 'queued')]), fetchOnly)).toEqual([])
    expect(movable(moveRows(endpoint, null, [record('bob', 'failed')]), DEFAULT_OPTIONS)).toEqual([])
  })
})

it('offers the sources used before, the last one first, each with the key confirmed last', () => {
  const at = (createdAt: string, host: string, hostKeyFingerprint: string, state: MoveRecord['state'] = 'imported') =>
    record('bob', state, { createdAt, ssh: { host, port: 22, hostKeyFingerprint, cpanelUser: 'bob' } })
  expect(knownSources([
    at('2026-12-01T00:00:00Z', 'a.example.test', 'old', 'queued'),
    at('2026-12-02T00:00:00Z', 'b.example.test', 'b'),
    at('2026-12-03T00:00:00Z', 'a.example.test', 'new'),
    record('upload', 'imported', { ssh: undefined }),
  ])).toEqual([
    { host: 'a.example.test', port: 22, hostKeyFingerprint: 'new', usedAt: '2026-12-03T00:00:00Z', moving: true },
    { host: 'b.example.test', port: 22, hostKeyFingerprint: 'b', usedAt: '2026-12-02T00:00:00Z', moving: false },
  ])
})

describe('starting and stopping', () => {
  const body = moveRequest(endpoint, 'cpanel', accounts, DEFAULT_OPTIONS, {})
  const replies = (...answers: readonly unknown[]) => answers.forEach(answer => vi.mocked(apiPost).mockResolvedValueOnce(answer))
  beforeEach(() => { vi.mocked(apiPost).mockReset() })

  it('reviews and starts in one go when nothing blocks', async () => {
    replies(review(['bob', 'dave'], { warnings: ['suspended'] }), { cpanelImports: [{ id: '1' }, { id: '2' }] })
    await expect(startMove(body, 2)).resolves.toMatchObject({ started: 2, review: { warnings: ['suspended'] } })
    expect(vi.mocked(apiPost).mock.calls).toEqual([
      ['/api/transfers/cpanel-imports/ssh', body],
      ['/api/transfers/cpanel-imports/ssh', { ...body, reviewDigest: 'review' }],
    ])
  })

  it('starts nothing when a check blocks, when every account is left out or when the review is partial', async () => {
    for (const [answer, reviewed] of [
      [review(['bob', 'dave'], { blocking: ['homeSpace'] }), true],
      [review([], { skipped: [{ user: 'bob', state: 'moved', reason: null }, { user: 'dave', state: 'taken', reason: 'In use.' }] }), true],
      [review(['bob']), false],
    ] as const) {
      vi.mocked(apiPost).mockReset()
      replies(answer)
      const outcome = await startMove(body, 2)
      expect(outcome).toEqual({ started: 0, review: reviewed ? answer : null })
      expect(apiPost).toHaveBeenCalledTimes(1)
    }
  })

  it('reports an answer that does not match the review as unconfirmed', async () => {
    replies(review(['bob', 'dave']), { cpanelImports: [{ id: '1' }] })
    await expect(startMove(body, 2)).rejects.toBeInstanceOf(ApiError)
    replies(review(['bob', 'dave']), { cpanelImports: [{ id: '1' }, {}] })
    await expect(startMove(body, 2)).rejects.toBeInstanceOf(ApiError)
  })

  it('stops the queue of one server and answers how many it took out', async () => {
    replies({ stopped: 3 }, { stopped: 0 }, {})
    await expect(stopMove(endpoint)).resolves.toBe(3)
    expect(apiPost).toHaveBeenCalledWith('/api/transfers/cpanel-imports/ssh/stop', { host: endpoint.host, port: endpoint.port })
    await expect(stopMove(endpoint)).resolves.toBe(0)
    await expect(stopMove(endpoint)).rejects.toBeInstanceOf(ApiError)
  })
})
