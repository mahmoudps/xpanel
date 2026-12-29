import { renderToStaticMarkup } from 'react-dom/server'
import { describe, expect, it } from 'vitest'
import { I18nProvider } from '../../../lib/i18n.tsx'
import { nextList, WebStatusSnapshot } from './WebStatusPage.tsx'

const observedAt = '2026-12-19T00:00:00Z'
const nginx = { active: 3, reading: 0, writing: 1, waiting: 2, accepted: 500, handled: 499, requests: 812 }
const apache = {
  version: '2.4.66', uptimeSeconds: 300, requestsPerSecond: 0.125, bytesPerSecond: null,
  idle: 2, busy: 1, scoreboard: '_W._', accesses: 52, bytes: 1900, activeRequests: 1, truncated: false,
  requests: [{ slot: 1, pid: 73, mode: 'W' as const, elapsedMs: 21, virtualHost: 'example.test', client: '192.0.2.1', request: 'GET /vb/' }],
  ended: [{ id: 900, elapsedMs: 7, virtualHost: 'ended.test', client: '192.0.2.2', request: 'POST /vb/login.php?do=login' }],
}

function render(snapshot: Parameters<typeof WebStatusSnapshot>[0]['snapshot']) {
  return renderToStaticMarkup(<I18nProvider><WebStatusSnapshot snapshot={snapshot} /></I18nProvider>)
}

describe('nextList', () => {
  const ended = (...ids: number[]) => ids.map(id => ({ ...apache.ended[0]!, id }))
  const after = (...readings: [number, Parameters<typeof nextList>[1]][]) =>
    readings.reduce<ReturnType<typeof nextList> | null>((shown, [at, reading]) => nextList(shown, reading, at), null)!.rows.map(row => row.id)

  it('lists the active requests, then the finished ones with the latest first', () => {
    expect(after(
      [0, { requests: apache.requests, ended: ended(20, 10) }],
      [2_000, { requests: apache.requests, ended: ended(30, 20) }],
    )).toEqual(['worker 1', 'log 30', 'log 20', 'log 10'])
  })

  it('keeps a finished request for three seconds, also while the server still answers it', () => {
    const both = { requests: [], ended: ended(20, 10) }
    expect(after([0, both], [2_999, both])).toEqual(['log 20', 'log 10'])
    expect(after([0, both], [2_000, both], [3_000, both])).toEqual([])
  })

  it('lists the active requests when the log could not be read', () => {
    expect(after([0, { requests: apache.requests, ended: null }])).toEqual(['worker 1'])
  })
})

describe('Web server activity', () => {
  it('displays the worker distribution, safe live requests and independent edge counts', () => {
    const html = render({ engine: 'apache', observedAt, state: 'read', apache, nginx })
    for (const value of ['2.4.66', '0.125', 'Busy 1 · Idle 2', 'Free slot', 'Ready', 'Sending reply',
      'example.test', 'GET /vb/', '192.0.2.1', 'PID 73', '21 ms', 'ended.test', 'POST /vb/login.php?do=login', 'Finished', '7 ms', '812', '499']) expect(html).toContain(value)
    expect(html).toMatch(/<bdi dir="ltr"[^>]*>example\.test<\/bdi>/)
    expect(html).not.toContain('null')
  })

  it('keeps the active total visible when the response is capped', () => {
    const html = render({ engine: 'apache', observedAt, state: 'partial',
      apache: { ...apache, activeRequests: 1200, truncated: true }, nginx: null })
    expect(html).toContain('1,200')
    expect(html).toContain('Requests shown 1')
    expect(html).toContain('Could not read nginx counters')
  })

  it('distinguishes no active requests from a missing scoreboard and an alternate backend', () => {
    const empty = render({ engine: 'apache', observedAt, state: 'read',
      apache: { ...apache, requests: [], ended: [], activeRequests: 0, busy: 0, scoreboard: '__..' }, nginx })
    expect(empty).toContain('No active requests')
    const missing = render({ engine: 'apache', observedAt, state: 'partial', apache: null, nginx })
    expect(missing).toContain('Could not read the Apache scoreboard')
    expect(missing).toContain('812')
    expect(missing).not.toContain('No active requests')
    const other = render({ engine: 'openlitespeed', observedAt, state: 'read', apache: null, nginx })
    expect(other).toContain('OpenLiteSpeed')
    expect(other).not.toContain('Busy 0')
  })
})
