import { renderToStaticMarkup } from 'react-dom/server'
import { beforeEach, describe, expect, it, vi } from 'vitest'
import { ToastProvider } from '../components/Toast.tsx'
import { I18nProvider } from '../lib/i18n.tsx'
import { HeaderAlerts } from '../surfaces/alerting/HeaderAlerts.tsx'

type Read = { data: unknown; error: Error | null }
// The button reads the open alerts first, then the failed operations.
const reads = vi.hoisted(() => ({ list: [] as Read[], next: 0 }))
vi.mock('../lib/live-resource.ts', async original => ({
  ...await original<typeof import('../lib/live-resource.ts')>(),
  useLiveResource: () => ({ ...reads.list[reads.next++ % reads.list.length], loading: false, stale: false, reload: async () => {} }),
}))
const auth = vi.hoisted(() => ({ surface: 'xwhm', principal: { kind: 'root' } as { kind: string }, allowed: true }))
vi.mock('../lib/auth-context.tsx', () => ({
  useAuth: () => ({ surface: auth.surface, principal: auth.principal, canAccessPage: () => auth.allowed }),
}))

const alerts = (firing: number) => ({ alerts: [], counts: { firing, acknowledged: 0, resolved: 0 }, evaluatedAt: null })
const inbox = (unread: number) => ({ items: [], unread })

function render(list: Read[]) {
  reads.list = list
  reads.next = 0
  return renderToStaticMarkup(<I18nProvider><ToastProvider><HeaderAlerts className="tg-icon-button" /></ToastProvider></I18nProvider>)
}

describe('header alerts', () => {
  beforeEach(() => Object.assign(auth, { surface: 'xwhm', principal: { kind: 'root' }, allowed: true }))

  it('counts open alerts and unread failed operations together on one button', () => {
    const html = render([{ data: alerts(2), error: null }, { data: inbox(51), error: null }])
    expect(html).toContain('aria-label="Alerts needing attention: 53"')
    expect(html).toContain('>53</span>')
    expect(html).toContain('aria-haspopup="dialog"')
  })

  it('caps the badge and says nothing needs attention only when both lists were read', () => {
    expect(render([{ data: alerts(0), error: null }, { data: inbox(120), error: null }])).toContain('>99+</span>')
    const quiet = render([{ data: alerts(0), error: null }, { data: inbox(0), error: null }])
    expect(quiet).toContain('aria-label="Alerts: none need attention"')
    expect(quiet).not.toContain('</span></button>')
  })

  it('never reads an unread list as empty', () => {
    const html = render([{ data: null, error: new Error('down') }, { data: inbox(0), error: null }])
    expect(html).toContain('aria-label="Alerts: could not be read"')
  })

  it('shows an account its own alerts only, and nothing to a reader without an alerts page', () => {
    Object.assign(auth, { surface: 'xpanel', principal: { kind: 'user' } })
    expect(render([{ data: alerts(1), error: null }, { data: null, error: null }])).toContain('Alerts needing attention: 1')
    Object.assign(auth, { allowed: false })
    expect(render([{ data: null, error: null }])).not.toContain('<button')
  })
})
