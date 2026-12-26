import { renderToStaticMarkup } from 'react-dom/server'
import { MemoryRouter } from 'react-router'
import { afterEach, describe, expect, it, vi } from 'vitest'
import { ToastProvider } from '../components/Toast.tsx'
import { I18nProvider } from '../lib/i18n.tsx'
import { findRouteMatch } from '../surfaces/manifests.ts'
import { SiteSettingsPage } from '../surfaces/xpanel/domains/SiteSettingsPage.tsx'

const view = vi.hoisted(() => ({ data: null as unknown }))
vi.mock('../lib/live-resource.ts', async importOriginal => ({
  ...await importOriginal<object>(),
  // The folder fields read with topics of their own; here they stay unread.
  useLiveResource: (_load: unknown, options?: { topics?: unknown }) => ({ data: options?.topics ? null : view.data, stale: false, loading: false, error: null, reload: vi.fn() }),
}))
vi.mock('../lib/auth-context.tsx', () => ({
  useAuth: () => ({ me: { disabledFeatures: [] }, principal: { username: 'alice' }, canAccessPage: () => true }),
}))

function render(site: object) {
  view.data = {
    context: { accountId: 'a1', home: '/home/alice' }, revision: 'r1', limits: {}, usage: {}, removals: [], phpVersions: [],
    domains: [{
      id: 'd1', accountId: 'a1', name: 'site.example', kind: 'primary', parentId: null, docRoot: '/home/alice/public_html',
      siteType: 'php', upstream: null, redirect: null, php: { version: '8.3', handler: 'fpm', ini: {} },
      certificateId: null, suspended: false, expiresAt: null, pathQuotaMb: 'unlimited', ...site,
    }],
  }
  const route = findRouteMatch('xpanel', '/domains/site-settings')!
  return renderToStaticMarkup(
    <MemoryRouter initialEntries={['/domains/site-settings']}>
      <I18nProvider><ToastProvider><SiteSettingsPage surface="xpanel" page={route.page} section={route.section} /></ToastProvider></I18nProvider>
    </MemoryRouter>,
  )
}

afterEach(() => vi.unstubAllGlobals())

describe('the folder of a wildcard', () => {
  it.each([
    ['en', 'Wildcard document root', 'Same as the document root'],
    ['ar', 'مجلد الجذر للنطاق الشامل', 'نفس مجلد الجذر'],
  ])('is edited beside the folder of the site only while the wildcard is on, in %s', (locale, label, same) => {
    vi.stubGlobal('window', { location: { search: `?lang=${locale}` } })
    expect(render({ wildcard: false })).not.toContain(label)
    const shared = render({ wildcard: true })
    expect(shared).toContain(label)
    expect(shared).toContain(same)
    const own = render({ wildcard: true, wildcardDocRoot: '/home/alice/wild' })
    expect(own).toContain('value="wild"')
    expect(own).not.toContain(same)
  })
})
