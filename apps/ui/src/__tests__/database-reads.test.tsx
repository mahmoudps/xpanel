import type { ReactNode } from 'react'
import { renderToStaticMarkup } from 'react-dom/server'
import { beforeEach, describe, expect, it, vi } from 'vitest'
import { ToastProvider } from '../components/Toast.tsx'
import { apiGet } from '../lib/api-client.ts'
import { I18nProvider } from '../lib/i18n.tsx'
import { findRouteMatch } from '../surfaces/manifests.ts'
import { DatabasesPage, DatabaseUsersPage } from '../surfaces/xwhm/software/db-overview-pages.tsx'
import { renderLoaded } from './live-loaders.ts'

vi.mock('../lib/live-resource.ts', async original =>
  (await import('./live-loaders.ts')).withRecordedLoaders(await original()))
vi.mock('../lib/api-client.ts', async original => ({
  ...await original<typeof import('../lib/api-client.ts')>(),
  apiGet: vi.fn(),
}))
// Every tab's content renders, so a section's read state shows without switching tabs.
vi.mock('@radix-ui/react-tabs', async original => ({
  ...await original<typeof import('@radix-ui/react-tabs')>(),
  Content: ({ children }: { readonly children: ReactNode }) => <>{children}</>,
}))

const payloads: Record<string, unknown> = {
  '/api/server/databases/overview': {
    observed: { state: 'read', observedAt: null, version: null, status: null, schemaCount: 1, totalSizeBytes: null },
    saved: { accounts: [], totals: { accounts: 0, databases: 1, trashedDatabases: 0, users: 0, grants: 0 } },
    databases: [],
    drift: null,
  },
  '/api/server/databases/quota': {
    revision: 'q1',
    rows: [{ database: 'al_shop', account: 'al', sizeBytes: null, limitMb: 10, locked: false }],
  },
  '/api/server/databases/users': { observed: { state: 'read', observedAt: null }, users: [] },
  '/api/server/databases/access-hosts': { revision: 'h1', hosts: [{ host: '192.0.2.10', comment: '' }] },
}

function serve(failing: readonly string[] = []) {
  vi.mocked(apiGet).mockImplementation(async (path: string) => {
    if (failing.includes(path)) throw new Error(`read failed: ${path}`)
    return payloads[path]
  })
}

function render(Page: typeof DatabasesPage, route: string) {
  const { section, page } = findRouteMatch('xwhm', route)!
  return () => renderToStaticMarkup(
    <I18nProvider>
      <ToastProvider><Page surface="xwhm" section={section} page={page} /></ToastProvider>
    </I18nProvider>,
  )
}

describe('database page reads', () => {
  beforeEach(() => {
    vi.mocked(apiGet).mockReset()
  })

  it('shows an unmeasured database size as not measured, never within its limit', async () => {
    serve()
    const html = await renderLoaded(render(DatabasesPage, '/whm/databases'))
    expect(html).toContain('al_shop')
    expect(html).toContain('Not measured')
    expect(html).not.toContain('Within limit')
  })

  it('shows a failed quota read in place of an empty quota table', async () => {
    serve(['/api/server/databases/quota'])
    const html = await renderLoaded(render(DatabasesPage, '/whm/databases'))
    expect(html).toContain('Some data is missing')
    expect(html).toContain('read failed: /api/server/databases/quota')
    expect(html).not.toContain('Save limit')
  })

  it('shows a failed access host read in place of an empty host list', async () => {
    serve(['/api/server/databases/access-hosts'])
    const html = await renderLoaded(render(DatabaseUsersPage, '/whm/databases/users'))
    expect(html).toContain('read failed: /api/server/databases/access-hosts')
    expect(html).not.toContain('Allowed hosts (one per line)')

    serve()
    expect(await renderLoaded(render(DatabaseUsersPage, '/whm/databases/users'))).toContain('Allowed hosts (one per line)')
  })
})
