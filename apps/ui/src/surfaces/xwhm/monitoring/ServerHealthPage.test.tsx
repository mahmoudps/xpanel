import { renderToStaticMarkup } from 'react-dom/server'
import { describe, expect, it } from 'vitest'
import { I18nProvider } from '../../../lib/i18n.tsx'
import { HealthSummary } from './ServerHealthPage.tsx'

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
