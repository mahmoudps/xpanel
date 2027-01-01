import { describe, expect, it } from 'vitest'
import { allowing, byNeed, learned, type Found } from './site.ts'
import { exceptionFor, isField, levelNow, withLevel } from './waf.ts'

const DAY = 86_400_000
const found = (over: Partial<Found>): Found => ({
  id: '1', rule: 942100, field: null, message: '', kind: 'database', hits: 1, last: 0, paths: [], pathCount: 0, morePaths: false,
  visitors: 1, ordinary: 0, trusted: false, verdict: 'unclear', decided: false, open: false, exceptions: [], ...over,
})

describe('the level of a website', () => {
  it('is its own, then that of every website, then the mode of the server', () => {
    const own = { accountId: 'a', modsecurity: true, level: 'watch' } as const
    expect(levelNow(own, 'stop', true)).toBe('watch')
    expect(levelNow(undefined, 'stop', true)).toBe('adaptive')
    expect(levelNow(undefined, 'stop')).toBe('normal')
    expect(levelNow(undefined, 'watch')).toBe('watch')
    expect(levelNow(own, 'off', true)).toBe('off')
  })

  it('changes without losing the exceptions and the cookies of the website', () => {
    const sites = { 'a.example': { accountId: 'a', modsecurity: true, level: 'strict' as const, cookies: false, blockAiCrawlers: true, exceptions: [{ rule: 1 }] } }
    const site = [{ name: 'a.example', accountId: 'a' }]
    expect(withLevel(sites, site, 'adaptive')).toEqual({
      'a.example': { accountId: 'a', modsecurity: true, level: 'adaptive', cookies: false, blockAiCrawlers: true, exceptions: [{ rule: 1 }] },
    })
    expect(withLevel(sites, site, null)).toEqual({ 'a.example': { accountId: 'a', modsecurity: true, cookies: false, blockAiCrawlers: true, exceptions: [{ rule: 1 }] } })
    // Another account has the name now, so nothing of the entry counts.
    expect(withLevel(sites, [{ name: 'a.example', accountId: 'b' }], null)).toEqual({})
  })
})

describe('an exception', () => {
  it('holds for its page and its field only', () => {
    const sites = { revision: '', policy: { sites: { 'a.example': { accountId: 'a', modsecurity: true, exceptions: [{ rule: 5, path: '/cart', field: 'ARGS:note' }] } } } }
    const hit = { site: 'a.example', rule: 5, path: '/cart/add', field: 'ARGS:note' }
    expect(exceptionFor(sites, hit)).not.toBeNull()
    expect(exceptionFor(sites, { ...hit, field: 'ARGS:name' })).toBeNull()
    expect(exceptionFor(sites, { ...hit, path: '/' })).toBeNull()
  })

  it('names a part of the request in the form the server takes', () => {
    for (const good of ['ARGS:note', 'REQUEST_COOKIES:cart', 'ARGS:items[0].name', 'REQUEST_HEADERS:User-Agent']) expect(isField(good)).toBe(true)
    for (const wrong of ['note', 'ARGS:', 'ARGS:a b', 'ARGS:a"b', 'TX:1', 'ARGS:a|b']) expect(isField(wrong)).toBe(false)
  })

  it('lets through exactly what the sensor found', () => {
    expect(allowing(found({ field: 'ARGS:note', exceptions: [{ rule: 942100, path: '/a', field: 'ARGS:note' }, { rule: 942100, path: '/b', field: 'ARGS:note' }] })))
      .toEqual({ rule: 942100, field: 'ARGS:note', path: ['/a', '/b'] })
    expect(allowing(found({ exceptions: [{ rule: 942100 }] }))).toEqual({ rule: 942100 })
  })
})

describe('the sensor of a website', () => {
  it('has learned when it has both the days and the requests, or the longest time', () => {
    const learning = { requests: 1000, days: 3, daysMax: 7 }
    expect(learned({ started: 0, requests: 5000, learning }, 1.5 * DAY)).toBe(0.5)
    expect(learned({ started: 0, requests: 100, learning }, 3 * DAY)).toBeCloseTo(3 / 7)
    expect(learned({ started: 0, requests: 0, learning }, 9 * DAY)).toBe(1)
    expect(learned({ started: DAY, requests: 0, learning }, 0)).toBe(0)
  })

  it('shows what waits for a decision first and what is decided last', () => {
    const rows = [
      found({ id: 'decided', verdict: 'attack', decided: true, hits: 900 }), found({ id: 'attack', verdict: 'attack', hits: 800 }),
      found({ id: 'unclear', hits: 3 }), found({ id: 'few', verdict: 'harmless', hits: 2 }), found({ id: 'many', verdict: 'harmless', hits: 9 }),
    ]
    expect(byNeed(rows).map(row => row.id)).toEqual(['many', 'few', 'unclear', 'attack', 'decided'])
  })
})
