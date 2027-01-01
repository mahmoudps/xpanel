import type { ComponentType, ReactNode } from 'react'
import { renderToStaticMarkup } from 'react-dom/server'
import { MemoryRouter } from 'react-router'
import { describe, expect, it, vi } from 'vitest'
import { ToastProvider } from '../components/Toast.tsx'
import { apiGet } from '../lib/api-client.ts'
import { I18nProvider } from '../lib/i18n.tsx'
import { findRouteMatch } from '../surfaces/manifests.ts'
import { WafPage as SiteWafPage } from '../surfaces/xpanel/ops/SecurityPages.tsx'
import { WafPage } from '../surfaces/xwhm/security/WafPage.tsx'
import { WebServerPage } from '../surfaces/xwhm/security/WebServerPage.tsx'
import type { WorkspacePageProps } from '../surfaces/xwhm/security/types.ts'
import { PhpPage } from '../surfaces/xwhm/software/php-page.tsx'
import { renderLoaded } from './live-loaders.ts'

vi.mock('../lib/live-resource.ts', async original =>
  (await import('./live-loaders.ts')).withRecordedLoaders(await original()))
vi.mock('../lib/api-client.ts', async original => ({
  ...await original<typeof import('../lib/api-client.ts')>(),
  apiGet: vi.fn(),
}))
vi.mock('../lib/auth-context.tsx', async original => ({
  ...await original<typeof import('../lib/auth-context.tsx')>(),
  useAuth: () => ({ principal: { kind: 'root', id: 'r', username: 'root' }, surface: 'xwhm', me: null }),
}))
// Every tab's content at once, so a second place for the setting would show.
vi.mock('@radix-ui/react-tabs', async original => ({
  ...await original<typeof import('@radix-ui/react-tabs')>(),
  Content: ({ children }: { readonly children: ReactNode }) => <>{children}</>,
}))

const web = {
  timeoutSec: 300, clientMaxBodyMb: 77, tlsProtocols: ['TLSv1.3'], tlsCiphers: 'HIGH', gzip: { enabled: true, level: 1 },
  directoryIndex: ['index.php'], rlimitMemMb: null, rlimitCpuSec: null,
  includes: { apachePreMain: '', apachePreVhost: '', apachePostVhost: '', nginxHttp: '' },
}
const policy = {
  requestsPerSecond: null, burst: null, deniedResponse: 403, denyIps: [], denyPaths: [], denyUserAgents: [], modsecurity: true,
}
const replies: Record<string, unknown> = {
  '/api/server/settings': {
    setupComplete: true,
    settings: {
      engine: 'apache', apacheMpm: 'itk', backendPort: 8080, backendTlsPort: 8443, web,
      nginx: { workerProcesses: 'auto', workerConnections: 1024, workerRlimitNofile: 4096, multiAccept: true, keepaliveTimeoutSec: 65 },
      apache: { startServers: 2, minSpareServers: 2, maxSpareServers: 5, maxRequestWorkers: 150, maxConnectionsPerChild: 0, serverLimit: 256 },
    },
  },
  '/api/server/sec/waf': { state: 'saved', revision: 'r', clientMaxBodyMb: 77, policy },
  '/api/account/sec/waf': { server: null, clientMaxBodyMb: 77, live: null, revision: 'r', domains: [], aiCrawlers: { blocked: [], robotsOnly: [] } },
  '/api/server/php/ini': { version: '8.3', ini: { max_input_vars: '5000' }, defaults: { memory_limit: '128M', max_input_vars: '1000', display_errors: 'Off' }, clientMaxBodyMb: 77, previewText: '', revision: 'i1', updatedAt: null },
  '/api/server/php/manage': {
    state: 'read', revision: 'r1', defaultVersion: '8.3', versions: [], installable: [], domains: [], exceptions: [], exceptionsRevision: 'e1',
  },
  '/api/server/php/inventory': { state: 'read', source: 'dpkg', observedAt: '2026-12-22T00:00:00Z', versions: [] },
}

async function show(Page: ComponentType<WorkspacePageProps>, surface: 'xpanel' | 'xwhm', route: string) {
  vi.mocked(apiGet).mockImplementation(async (path: string) => {
    if (path in replies) return replies[path]
    throw new Error(`not served: ${path}`)
  })
  const { section, page } = findRouteMatch(surface, route)!
  return renderLoaded(() => renderToStaticMarkup(
    <MemoryRouter initialEntries={[route]}>
      <I18nProvider>
        <ToastProvider><Page surface={surface} section={section} page={page} /></ToastProvider>
      </I18nProvider>
    </MemoryRouter>,
  ))
}

describe('the largest upload to a site', () => {
  it('is set in one field of the Web server page, which says what it drives', async () => {
    const html = await show(WebServerPage, 'xwhm', '/whm/services/web')
    expect(html.split('Largest upload to a site (MiB)')).toHaveLength(2)
    expect(html.match(/<input[^>]*value="77"[^>]*>/g)).toHaveLength(1)
    expect(html).toContain('Sets NGINX and PHP (upload_max_filesize, post_max_size) for every site.')
    // Beside the workers, before the tab of the HTTP and TLS directives.
    expect(html.indexOf('value="77"')).toBeLessThan(html.indexOf('Request timeout'))
  })

  it.each([
    ['the firewall page', WafPage, '/whm/security/waf'],
    ["the server's php.ini", PhpPage, '/whm/software/php'],
  ] as const)('is shown on %s with the way to its page and no field', async (_name, Page, route) => {
    const html = await show(Page as ComponentType<WorkspacePageProps>, 'xwhm', route)
    expect(html).toContain('77\u00a0MiB')
    expect(html).toContain('href="/whm/services/web"')
    expect(html).not.toMatch(/<input[^>]*value="77/)
    expect(html).not.toMatch(/<label[^>]*><span>(?:upload_max_filesize|post_max_size)</)
  })

  it("stands beside the values PHP runs with, shown where the server's php.ini saved none", async () => {
    const html = await show(PhpPage as ComponentType<WorkspacePageProps>, 'xwhm', '/whm/software/php')
    for (const value of ['128M', '5000', 'Off']) expect(html).toMatch(new RegExp(`<input[^>]* value="${value}"`))
    expect(html).not.toContain('value="1000"')
  })

  it('is shown to an account whose server saved no firewall policy', async () => {
    expect(await show(SiteWafPage as ComponentType<WorkspacePageProps>, 'xpanel', '/security/waf')).toContain('77\u00a0MiB')
  })
})
