import { renderToStaticMarkup } from 'react-dom/server'
import { describe, expect, it, vi } from 'vitest'
import { ToastProvider } from '../components/Toast.tsx'
import { I18nProvider } from '../lib/i18n.tsx'
import { engineInstalled, WebStatisticsSection } from '../surfaces/xwhm/monitoring/WebStatisticsSection.tsx'

const view = vi.hoisted(() => ({ data: null as unknown }))
vi.mock('../lib/live-resource.ts', async original => ({
  ...await original<typeof import('../lib/live-resource.ts')>(),
  useLiveResource: () => ({ data: view.data, loading: false, stale: false }),
}))

const on = { available: true, byDefault: true }
const policy = {
  engines: { awstats: on, webalizer: on, analog: on },
  allowInclude: false,
  reverseDns: false,
  users: 'listed',
  allowed: { alice: ['awstats', 'webalizer', 'analog'] },
  intervalHours: 24,
  bandwidthIntervalMinutes: 5,
  blackoutHours: [],
  avoidBackups: true,
}
const host = (webalizer: boolean) => ({ engines: { awstats: true, webalizer }, lastRunAt: null, nextRunAt: null, running: false, behind: [] })

function render() {
  return renderToStaticMarkup(<I18nProvider><ToastProvider><WebStatisticsSection /></ToastProvider></I18nProvider>)
}

describe('server web statistics', () => {
  it('offers only the engines the server reports as installed', () => {
    view.data = { policy, revision: 'r1', host: host(false) }
    const html = render()
    expect(html).toContain('Not installed on this server')
    expect(html.match(/Offer to accounts/g)).toHaveLength(2)
    expect(html).not.toMatch(/aria-pressed="[a-z]+"[^>]*>Webalizer</)
    expect(html).toMatch(/aria-pressed="[a-z]+"[^>]*>AWStats</)

    view.data = { policy, revision: 'r1', host: host(true) }
    const installed = render()
    expect(installed).not.toContain('Not installed on this server')
    expect(installed.match(/Offer to accounts/g)).toHaveLength(3)
  })

  it('keeps every engine while the host agent does not answer', () => {
    expect(['awstats', 'webalizer', 'analog'].every(engine => engineInstalled(null, engine as 'awstats'))).toBe(true)
    expect(engineInstalled(host(false), 'webalizer')).toBe(false)
    expect(engineInstalled(host(false), 'analog')).toBe(true)
  })
})
