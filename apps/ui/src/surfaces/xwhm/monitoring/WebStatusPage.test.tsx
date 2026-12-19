import { renderToStaticMarkup } from 'react-dom/server'
import { describe, expect, it } from 'vitest'
import { I18nProvider } from '../../../lib/i18n.tsx'
import { WebStatusSnapshot } from './WebStatusPage.tsx'

const observedAt = '2026-12-19T00:00:00Z'
const nginx = { active: 3, reading: 0, writing: 1, waiting: 2, accepted: 500, handled: 499, requests: 812 }
const apache = {
  version: '2.4.66', uptimeSeconds: 300, requestsPerSecond: 0.125, bytesPerSecond: null,
  idle: 2, busy: 1, scoreboard: '_W._', accesses: 52, bytes: 1900, activeRequests: 1, truncated: false,
  requests: [{ slot: 1, pid: 73, mode: 'W' as const, elapsedMs: 21, virtualHost: 'example.test', client: '192.0.2.1', request: 'GET /…' }],
}

function render(snapshot: Parameters<typeof WebStatusSnapshot>[0]['snapshot']) {
  return renderToStaticMarkup(<I18nProvider><WebStatusSnapshot snapshot={snapshot} /></I18nProvider>)
}

describe('Web server activity', () => {
  it('displays the worker distribution, safe live requests and independent edge counts', () => {
    const html = render({ engine: 'apache', observedAt, state: 'read', apache, nginx })
    for (const value of ['2.4.66', '0.125', 'Busy 1 · Idle 2', 'Free slot', 'Ready', 'Sending reply',
      'example.test', 'GET /…', '192.0.2.1', 'PID 73', '21 ms', '812', '499']) expect(html).toContain(value)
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
      apache: { ...apache, requests: [], activeRequests: 0, busy: 0, scoreboard: '__..' }, nginx })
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
