import { describe, expect, it } from 'vitest'
import { networkHolds } from '../../../../lib/form-rules.ts'
import { entrances, linesOf, type Firewall, type FirewallRule } from './firewall.ts'
import {
  arranged, before, historyUrl, isArrangement, isViews, scaleEnd, spanOf, stoppedBy, withFilter, type Filter, type HistoryColumn, type WafHit,
} from './history.ts'
import { decisions, exceptionFor, knownAddress, levelNow, modeOf, withLevel, type SiteEntry } from './waf.ts'

const only = (field: string, value: string): Filter => ({ field, value, not: false })
const without = (field: string, value: string): Filter => ({ field, value, not: true })

describe('the history a page asks for', () => {
  it('names the time, what is looked for and what is left out', () => {
    expect(historyUrl({ hours: 24, ago: 0 })).toBe('/api/firewall/history?hours=24')
    const url = new URL(historyUrl({ hours: 6, ago: 12 }, [only('kind', 'sql'), without('address', '2001:db8::1'), without('site', 'shop.example')]), 'http://x')
    expect(Object.fromEntries(url.searchParams)).toEqual({ hours: '6', ago: '12', kind: 'sql', without: 'address:2001:db8::1\nsite:shop.example' })
  })

  it('has a period before it only while the server keeps one', () => {
    expect(before({ hours: 24, ago: 0 })).toEqual({ hours: 24, ago: 24 })
    expect(before({ hours: 720, ago: 0 })).toBeNull()
  })

  it('looks for one value of a field and leaves out as many as were named', () => {
    const one = withFilter([only('port', '22')], only('port', '443'))
    expect(one).toEqual([only('port', '443')])
    const two = withFilter(withFilter(one, without('country', 'NL')), without('country', 'FR'))
    expect(two).toHaveLength(3)
    expect(withFilter(two, without('country', 'NL'))).toHaveLength(3)
    // What is looked for is not left out as well.
    expect(withFilter(two, only('country', 'NL'))).toEqual([only('port', '443'), only('country', 'NL')])
  })

  it('takes the time of the columns that were drawn over, in either direction', () => {
    const columns: readonly HistoryColumn[] = [6, 6, 6, 6].map((hours, i) => ({ at: `2026-12-${20 + i}T00:00:00Z`, hours, values: {} }))
    expect(spanOf(columns, { hours: 24, ago: 3 }, 1, 2)).toEqual({ hours: 12, ago: 9 })
    expect(spanOf(columns, { hours: 24, ago: 3 }, 2, 1)).toEqual({ hours: 12, ago: 9 })
    expect(spanOf(columns, { hours: 24, ago: 0 }, 3, 3)).toEqual({ hours: 6, ago: 0 })
  })

  it('ends its scale on an even round number over the highest column', () => {
    for (const [most, end] of [[0, 2], [1, 2], [3, 4], [7, 10], [11, 20], [350, 400], [401, 500], [999, 1000], [6500, 10_000]]) {
      expect(scaleEnd(most!)).toBe(end)
    }
  })

  it('adds up only the gates it was asked for', () => {
    expect(stoppedBy({ totals: { seen: 900, blocked: 4, flood: 3 } }, ['blocked', 'flood', 'country'])).toBe(7)
  })
})

describe('what one person arranged', () => {
  it('keeps the chosen order, drops a card that is gone and puts a new one at its own place', () => {
    expect(arranged(['a', 'b', 'c'], [])).toEqual(['a', 'b', 'c'])
    expect(arranged(['a', 'b', 'c'], ['c', 'gone', 'a'])).toEqual(['c', 'b', 'a'])
  })

  it('is read back only in its own form', () => {
    expect(isArrangement({ order: ['a'], hidden: [] })).toBe(true)
    for (const wrong of [null, [], { order: 'a', hidden: [] }, { order: [1], hidden: [] }]) expect(isArrangement(wrong)).toBe(false)
    expect(isViews([{ name: 'SSH', filters: [only('port', '22')] }])).toBe(true)
    for (const wrong of [null, [null], [{ name: 'SSH' }], [{ name: 'SSH', filters: [null] }]]) expect(isViews(wrong)).toBe(false)
  })
})

const rule = (change: Partial<FirewallRule>): FirewallRule => ({
  id: 'r', port: '8443', protocol: 'tcp', source: null, list: null, action: 'allow', enabled: true, ...change,
} as FirewallRule)

describe('who can come in', () => {
  const view = (change: object): Pick<Firewall, 'doors' | 'rules' | 'observation'> => ({ doors: {}, rules: [], observation: null, ...change })

  it('asks first about a port that is open to everybody while no program answers', () => {
    const rows = entrances(view({
      doors: { ssh: { mode: 'chosen', sources: ['203.0.113.0/24', '198.51.100.7'] }, ftp: { mode: 'closed', sources: [] } },
      rules: [rule({ id: 'dead' }), rule({ id: 'office', port: '9000', source: '203.0.113.7' })],
      observation: {
        doors: [
          { id: 'web', ports: ['80', '443'], fixed: true, answers: true }, { id: 'ssh', ports: ['22'], fixed: false, answers: true },
          { id: 'ftp', ports: ['21'], fixed: false, answers: false },
        ],
        opened: [{ rule: 'dead', answers: false }, { rule: 'office', answers: false }, { rule: 'removed', answers: true }],
        passages: [{ port: 3306, udp: false, reason: 'database', sources: 2, answers: true }],
      },
    }))
    expect(rows.map(row => [row.id, row.state, row.sources])).toEqual([
      ['dead', 'look', null], ['web', 'open', null], ['ssh', 'chosen', 2], ['office', 'chosen', 1],
      ['passage-3306-false-database', 'chosen', 2], ['ftp', 'closed', null],
    ])
  })

  it('claims nothing where the server could not tell whether a program answers', () => {
    expect(entrances(view({ rules: [rule({})], observation: { opened: [{ rule: 'r', answers: null }] } }))[0]!.state).toBe('open')
    expect(entrances(view({}))).toEqual([])
  })

  it('reads a list of addresses however it is separated, each once', () => {
    expect(linesOf(' 203.0.113.7,198.51.100.0/24\n\n203.0.113.7 ')).toEqual(['203.0.113.7', '198.51.100.0/24'])
  })
})

describe('a network', () => {
  it('holds its own addresses and no address of the other kind', () => {
    expect(networkHolds('203.0.113.0/24', '203.0.113.200')).toBe(true)
    expect(networkHolds('203.0.113.0/24', '203.0.114.1')).toBe(false)
    expect(networkHolds('203.0.113.7', '203.0.113.7')).toBe(true)
    expect(networkHolds('2001:db8::/64', '2001:db8::9:1')).toBe(true)
    expect(networkHolds('2001:db8::/64', '2001:db8:0:1::1')).toBe(false)
    expect(networkHolds('0.0.0.0/0', '2001:db8::1')).toBe(false)
    expect(networkHolds('not an address', '203.0.113.7')).toBe(false)
  })
})

describe('the level of a site', () => {
  const sites: Readonly<Record<string, SiteEntry>> = {
    'shop.example': { accountId: 'a1', modsecurity: true, exceptions: [{ rule: 942100 }] },
    'old.example': { accountId: 'a2', modsecurity: false },
  }

  it('is the mode of the server until the site has its own, and off wherever the rules are off', () => {
    expect([undefined, 'On', 'DetectionOnly', null].map(engine => modeOf(true, engine as 'On'))).toEqual(['watch', 'stop', 'watch', 'watch'])
    expect(modeOf(false, 'On')).toBe('off')
    expect(levelNow(undefined, 'stop')).toBe('normal')
    expect(levelNow(sites['shop.example'], 'watch')).toBe('watch')
    // Saved without a level by an earlier version: switched off for this site.
    expect(levelNow(sites['old.example'], 'stop')).toBe('off')
    expect(levelNow({ accountId: 'a1', modsecurity: true, level: 'strict' }, 'off')).toBe('off')
  })

  it('changes only the chosen sites and keeps their exceptions, but not those of an account before them', () => {
    const next = withLevel(sites, [{ name: 'shop.example', accountId: 'a1' }, { name: 'new.example', accountId: 'a3' }], 'strict')
    expect(next).toEqual({
      'shop.example': { accountId: 'a1', modsecurity: true, level: 'strict', exceptions: [{ rule: 942100 }] },
      'new.example': { accountId: 'a3', modsecurity: true, level: 'strict' },
      'old.example': sites['old.example'],
    })
    expect(withLevel(sites, [{ name: 'shop.example', accountId: 'other' }], 'watch')['shop.example']).toEqual({ accountId: 'other', modsecurity: true, level: 'watch' })
    expect(withLevel(sites, [{ name: 'old.example', accountId: 'a2' }], 'off')['old.example']!.modsecurity).toBe(false)
  })

  it('goes back to the server without losing an exception', () => {
    expect(withLevel(sites, [{ name: 'shop.example', accountId: 'a1' }, { name: 'old.example', accountId: 'a2' }], null))
      .toEqual({ 'shop.example': sites['shop.example'] })
  })
})

const hit = (change: Partial<WafHit>): WafHit => ({
  site: 'shop.example', path: '/admin/save', method: 'POST', address: '192.0.2.1', rule: 942100, message: 'm', kind: 'sql',
  stopped: true, hits: 1, last: '2026-12-30T08:00:00Z', ...change,
})
const ask = (rows: readonly WafHit[], change: Partial<Parameters<typeof decisions>[1]> = {}) =>
  decisions(rows, { known: () => false, blocked: () => false, settled: [], excepted: () => false, ...change })

describe('what needs a decision', () => {
  const several = ['192.0.2.1', '192.0.2.2', '192.0.2.3'].map(address => hit({ address }))

  it('is a rule that catches an address the operator knows', () => {
    const rows = [hit({ address: '192.0.2.9' }), hit({ address: '203.0.113.7', hits: 9 })]
    expect(ask(rows)).toEqual([])
    expect(ask(rows, { known: address => address === '203.0.113.7' })).toMatchObject([{ kind: 'visitor', known: true, hits: 10, hit: { address: '203.0.113.7' } }])
  })

  it('is a page several visitors save who do nothing else wrong', () => {
    expect(ask(several)).toMatchObject([{ kind: 'visitor', visitors: 3, known: false }])
    expect(ask(several.slice(1))).toEqual([])
    expect(ask(several.map(row => ({ ...row, method: 'GET' })))).toEqual([])
    // One of them tries other pages too.
    expect(ask([...several, hit({ path: '/other' })])).toEqual([])
    // While the rules only watch, the question comes before anybody is stopped.
    expect(ask(several.map(row => ({ ...row, stopped: false })))).toHaveLength(1)
  })

  it('is never a kind of attack nobody makes by mistake, nor one with an exception or an answer', () => {
    expect(ask(several.map(row => ({ ...row, kind: 'command' })))).toEqual([])
    expect(ask(several.map(row => ({ ...row, rule: 0, kind: 'other' })))).toEqual([])
    expect(ask(several, { excepted: () => true })).toEqual([])
    expect(ask(several, { settled: [ask(several)[0]!.id] })).toEqual([])
  })

  it('is an address that attacks several websites or goes on, and is not shut out yet', () => {
    const spread = ['a.example', 'b.example', 'c.example'].map((site, i) => hit({ site, kind: 'scanner', last: `2026-12-30T0${i}:00:00Z` }))
    expect(ask(spread)).toMatchObject([{ kind: 'attacker', address: '192.0.2.1', sites: 3, last: '2026-12-30T02:00:00Z' }])
    expect(ask(spread, { blocked: () => true })).toEqual([])
    expect(ask(spread, { known: () => true }).filter(one => one.kind === 'attacker')).toEqual([])
    expect(ask([hit({ kind: 'scanner', hits: 99 })])).toEqual([])
    expect(ask([hit({ kind: 'scanner', hits: 100 })])).toHaveLength(1)
    expect(ask([hit({ kind: 'scanner', hits: 500, stopped: false })])).toEqual([])
  })
})

describe('an address and a page the operator let through', () => {
  it('is known when trusted, at work in the panel, or allowed at a door that is closed to others', () => {
    const fw = {
      trusted: ['203.0.113.0/24'], session: { ip: '192.0.2.50' },
      doors: { ssh: { mode: 'chosen', sources: ['198.51.100.7'] }, ftp: { mode: 'open', sources: ['192.0.2.77'] } },
    } as const
    expect(['203.0.113.9', '192.0.2.50', '198.51.100.7'].every(address => knownAddress(fw, address))).toBe(true)
    expect(knownAddress(fw, '192.0.2.77')).toBe(false)
  })

  it('is covered by an exception for its page or for the whole site, of the same rule', () => {
    const sites = (path?: string) => ({
      revision: 'r', policy: { sites: { 'shop.example': { accountId: 'a', modsecurity: true, exceptions: [{ rule: 942100, ...(path && { path }) }] } } },
    })
    expect(exceptionFor(sites(), hit({}))).not.toBeNull()
    expect(exceptionFor(sites('/admin/'), hit({}))).not.toBeNull()
    expect(exceptionFor(sites('/other/'), hit({}))).toBeNull()
    expect(exceptionFor(sites(), hit({ rule: 941100 }))).toBeNull()
    expect(exceptionFor(null, hit({}))).toBeNull()
  })
})
