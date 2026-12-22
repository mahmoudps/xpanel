import { renderToStaticMarkup } from 'react-dom/server'
import { MemoryRouter } from 'react-router'
import { describe, expect, it, vi } from 'vitest'
import { I18nProvider } from '../../../lib/i18n.tsx'
import { findRouteMatch } from '../../manifests.ts'
import ServerHealthPage, { HealthSummary } from './ServerHealthPage.tsx'

const view = vi.hoisted(() => ({ data: null as unknown }))
vi.mock('../../../lib/live-resource.ts', () => ({
  useLiveResource: () => ({ data: view.data, stale: false, loading: false, error: null, reload: vi.fn() }),
}))
vi.mock('../../../lib/auth-context.tsx', () => ({ useAuth: () => ({ surface: 'xwhm', me: null }) }))

const counts = { ok: 1, warning: 0, problem: 0, unavailable: 0 }
const read = { host: 'read', counts, checks: [{ state: 'ok' }] } as const

function render(report: Parameters<typeof HealthSummary>[0]['report'], stale = false) {
  return renderToStaticMarkup(<I18nProvider><HealthSummary report={report} stale={stale} /></I18nProvider>)
}

describe('Server health summary', () => {
  it('requires fresh readings with a matching healthy total', () => {
    expect(render(read)).toContain('All checks healthy')
    expect(render(read, true)).not.toContain('All checks healthy')
    expect(render({ ...read, host: 'unavailable' })).toContain('Unavailable')
    expect(render({ ...read, checks: [] })).toContain('Unavailable')
    expect(render({ ...read, checks: [{ state: 'unavailable' }] })).toContain('Some data is missing')
    expect(render({ ...read, counts: { ...counts, unavailable: 1 } })).toContain('Some data is missing')
    expect(render({ ...read, counts: { ...counts, ok: 0 } })).toContain('Some data is missing')
  })

  it('prioritizes observed problems and warnings even on a partially unavailable host', () => {
    const partial = { ...read, host: 'unavailable', counts: { ...counts, warning: 1 } } as const
    expect(render(partial)).toContain('Warnings present')
    expect(render({ ...partial, counts: { ...partial.counts, problem: 1 } })).toContain('Action needed')
  })
})

it('lists what needs attention before the healthy checks, each part in the order of the server', () => {
  const route = findRouteMatch('xwhm', '/whm/monitoring/health')
  if (!route) throw new Error('Missing test route')
  const check = (id: string, state: string, reason: string) => ({ id, state, reason, facts: {} })
  view.data = {
    host: 'read', observedAt: '2026-12-22T10:00:00Z', counts: { ok: 2, warning: 1, problem: 1, unavailable: 0 },
    checks: [
      check('load', 'ok', 'load_ok'), check('swap', 'problem', 'swap_full'), check('disk-space', 'ok', 'disk_ok'), check('reboot', 'warning', 'reboot_required'),
    ],
  }
  const html = renderToStaticMarkup(
    <MemoryRouter><I18nProvider><ServerHealthPage surface="xwhm" page={route.page} section={route.section} /></I18nProvider></MemoryRouter>,
  )
  const table = html.slice(html.indexOf('<tbody'))
  const places = ['Swap usage', 'Reboot requirement', 'CPU load average', 'Disk space'].map(label => table.indexOf(label))
  expect(places.every(place => place > 0)).toBe(true)
  expect(places).toEqual([...places].sort((a, b) => a - b))
})
