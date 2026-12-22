import type { ReactNode } from 'react'
import { renderToStaticMarkup } from 'react-dom/server'
import { beforeEach, describe, expect, it, vi } from 'vitest'
import { ToastProvider } from '../components/Toast.tsx'
import { apiGet } from '../lib/api-client.ts'
import { I18nProvider } from '../lib/i18n.tsx'
import { findRouteMatch } from '../surfaces/manifests.ts'
import IntegrationsPage from '../surfaces/xwhm/server/IntegrationsPage.tsx'
import PanelSettingsPage from '../surfaces/xwhm/server/PanelSettingsPage.tsx'
import SetupServerPage from '../surfaces/xwhm/server/SetupServerPage.tsx'
import { renderLoaded } from './live-loaders.ts'

vi.mock('../lib/live-resource.ts', async original =>
  (await import('./live-loaders.ts')).withRecordedLoaders(await original()))
vi.mock('../lib/api-client.ts', async original => ({
  ...await original<typeof import('../lib/api-client.ts')>(),
  apiGet: vi.fn(),
}))
vi.mock('../lib/auth-context.tsx', () => ({ useAuth: () => ({ surface: 'xwhm' }) }))
// Every tab's content renders, so a section's read state shows without switching tabs.
vi.mock('@radix-ui/react-tabs', async original => ({
  ...await original<typeof import('@radix-ui/react-tabs')>(),
  Content: ({ children }: { readonly children: ReactNode }) => <>{children}</>,
}))

const payloads: Record<string, unknown> = {
  '/api/server/settings': {
    settings: {
      hostname: 'host.example.test', nameservers: ['ns1.example.test'], adminEmail: 'admin@example.test',
      engine: 'apache', apacheMpm: 'itk', panelPort: 2087, sshPort: 22,
    },
    setupComplete: true,
  },
  '/api/server/resolvers': { revision: 'r1', resolvers: null },
  '/api/setup/wizard': {
    setupComplete: true, settings: null, quotaInitialized: true,
    quotaInitialization: { status: 'ready', filesystem: '/home' },
  },
  '/api/server/server-observation/network': { resolvers: { state: 'read', value: ['192.0.2.53'] } },
  '/api/server/panel/settings': {
    state: 'read', updatedAt: null, revision: 'p1',
    settings: { offlineMode: false, offlineMessage: '', developerMode: false, reverseProxyAllowedHosts: [] },
  },
  '/api/server/panel-tls': { revision: 't1', saved: true, policy: { protocols: ['TLSv1.3'], ciphers: 'HIGH:!aNULL' } },
  '/api/server/tweak-settings': { state: 'read', revision: 'w1', values: { maxSessions: 7 } },
  '/api/server/integrations': {
    endpoints: [], events: [], signatureScheme: 'hmac-sha256', savedRevision: 's', activeRevision: 's',
    egress: { state: 'read', reason: null },
  },
  '/api/server/metrics-export': {
    config: { enabled: true, allow: ['198.51.100.7'] }, revision: 'm1', path: '/api/metrics', scope: 'metrics:read',
  },
  '/api/server/error-reporting': { config: { dsn: null, environment: 'staging-env', sampleRate: 0.5 }, revision: 'e1' },
}

function serve(failing: readonly string[] = []) {
  vi.mocked(apiGet).mockImplementation(async (path: string) => {
    if (failing.includes(path) || !(path in payloads)) throw new Error(`read failed: ${path}`)
    return payloads[path]
  })
}

function page(Page: typeof SetupServerPage, route: string) {
  return () => {
    const { section, page } = findRouteMatch('xwhm', route)!
    return renderToStaticMarkup(
      <I18nProvider>
        <ToastProvider><Page surface="xwhm" section={section} page={page} /></ToastProvider>
      </I18nProvider>,
    )
  }
}

const setup = page(SetupServerPage, '/whm/server/setup')
const panelSettings = page(PanelSettingsPage, '/whm/panel/settings')
const integrations = page(IntegrationsPage, '/whm/panel/integrations')

describe('server setup reads', () => {
  beforeEach(() => {
    vi.mocked(apiGet).mockReset()
  })

  it('shows the quota and setup state only from a wizard read', async () => {
    serve()
    const ok = await renderLoaded(setup)
    expect(ok).toContain('Quotas enforced')
    expect(ok).toContain('192.0.2.53')
    expect(ok).not.toContain('Some data is missing')

    serve(['/api/setup/wizard'])
    const html = await renderLoaded(setup)
    expect(html).toContain('read failed: /api/setup/wizard')
    expect(html).not.toContain('Quotas enforced')
    expect(html).not.toContain('Needs initialization')
    expect(html).not.toContain('Pending')
  })

  it('reports the host resolvers it could not read instead of an empty list', async () => {
    serve(['/api/server/server-observation/network'])
    const html = await renderLoaded(setup)
    expect(html).toContain('Some data is missing')
    expect(html).toContain('read failed: /api/server/server-observation/network')
  })

  it('fails the page when its settings cannot be read', async () => {
    serve(['/api/server/settings'])
    expect(await renderLoaded(setup)).toContain('read failed: /api/server/settings')
  })
})

describe('panel settings reads', () => {
  beforeEach(() => {
    vi.mocked(apiGet).mockReset()
  })

  it('shows a failed TLS or tweak read in its tab, never defaults or an empty list', async () => {
    serve()
    const ok = await renderLoaded(panelSettings)
    expect(ok).toContain('HIGH:!aNULL')
    expect(ok).not.toContain('Some data is missing')

    serve(['/api/server/panel-tls', '/api/server/tweak-settings'])
    const html = await renderLoaded(panelSettings)
    expect(html).toContain('read failed: /api/server/panel-tls')
    expect(html).toContain('read failed: /api/server/tweak-settings')
    expect(html).not.toContain('No adjustable tweak entries returned.')
    expect(html).not.toContain('OpenSSL cipher list')
  })
})

describe('integrations reads', () => {
  beforeEach(() => {
    vi.mocked(apiGet).mockReset()
  })

  it('shows a failed metrics or error-reporting read in its tab instead of blank settings', async () => {
    serve()
    const ok = await renderLoaded(integrations)
    expect(ok).toContain('198.51.100.7')
    expect(ok).toContain('staging-env')
    expect(ok).not.toContain('Some data is missing')

    serve(['/api/server/metrics-export', '/api/server/error-reporting'])
    const html = await renderLoaded(integrations)
    expect(html).toContain('read failed: /api/server/metrics-export')
    expect(html).toContain('read failed: /api/server/error-reporting')
    expect(html).not.toContain('Enable metrics export endpoint')
    expect(html).not.toContain('Sentry DSN')
  })
})
