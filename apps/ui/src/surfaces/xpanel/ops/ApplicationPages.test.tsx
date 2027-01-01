import { renderToStaticMarkup } from 'react-dom/server'
import { MemoryRouter } from 'react-router'
import { afterEach, describe, expect, it, vi } from 'vitest'
import { ToastProvider } from '../../../components/Toast.tsx'
import { I18nProvider } from '../../../lib/i18n.tsx'
import type { AccountApplications, InstalledApplication } from '../../Applications.tsx'
import { SiteSoftwarePage } from '../../xwhm/software/SiteSoftwarePage.tsx'
import { AppCatalogPage } from './AppCatalogPage.tsx'
import type { WorkspacePageProps } from './shared.tsx'
import { WordPressPage } from './WordPressPage.tsx'

const live = vi.hoisted(() => ({ views: [] as unknown[], turn: 0 }))
vi.mock('../../../lib/live-resource.ts', async original => ({
  ...await original<typeof import('../../../lib/live-resource.ts')>(),
  // One view for each reader of the page, in the order they stand on it.
  useLiveResource: () => ({ data: live.views[Math.min(live.turn++, live.views.length - 1)], stale: false, loading: false, error: null, reload: vi.fn() }),
}))
vi.mock('../../../lib/jobs.ts', async original => ({
  ...await original<typeof import('../../../lib/jobs.ts')>(),
  useJobRun: () => ({ job: null, follow: vi.fn(), clear: vi.fn() }),
  useRunningJobs: () => [],
}))

const render = (Page: (props: WorkspacePageProps) => React.ReactNode, views: readonly unknown[], locale: string, surface = 'xpanel') => {
  live.views = [...views]
  live.turn = 0
  vi.stubGlobal('window', { location: { search: `?lang=${locale}` } })
  const props = { surface, section: { id: 'software', name: 'Software' }, page: { id: 'app-installer', name: 'App catalog' } } as unknown as WorkspacePageProps
  return renderToStaticMarkup(
    <MemoryRouter><I18nProvider><ToastProvider><Page {...props} /></ToastProvider></I18nProvider></MemoryRouter>,
  )
}
afterEach(() => { vi.unstubAllGlobals() })

const app = {
  id: 'mediawiki', name: 'MediaWiki', category: 'wiki', website: 'https://www.mediawiki.org', license: 'GPL-2.0-or-later',
  summary: { en: 'Pages everyone can write.', ar: 'صفحات يكتبها الجميع.' }, versions: ['1.47.2'],
  kind: 'site', database: true, servedFolder: null, phpMinimum: '8.3', phpMaximum: '8.5', signInWith: null,
} as const
const installed: InstalledApplication = {
  id: 'a1b2c3', application: 'mediawiki', name: 'MediaWiki', domainId: 'd1', domain: 'shop.example', path: 'wiki', folder: 'public_html/wiki',
  database: 'shop_wiki', address: 'https://shop.example/wiki', adminAddress: null, version: '1.46.6', nextVersion: '1.47.2', managedBy: null,
  createdAt: '2026-12-31T09:00:00Z', jobId: null,
}
const account = (more: Partial<AccountApplications> = {}): AccountApplications => ({
  indexRead: true, applications: [app], installed: [installed],
  sites: [{ id: 'd1', name: 'shop.example', php: '8.4', address: 'https://shop.example' }], ...more,
})

describe('the applications of an account', () => {
  it.each([
    ['en', 'Pages everyone can write.', 'Knowledge base', 'Update available'],
    ['ar', 'صفحات يكتبها الجميع.', 'قاعدة معرفة', 'يتوفر تحديث'],
  ])('shows what is installed, where, and what can be installed in %s', (locale, ...texts) => {
    const html = render(AppCatalogPage, [account()], locale)
    for (const text of ['shop.example/wiki', '1.46.6 → 1.47.2', '2026-12-31', ...texts]) expect(html).toContain(text)
    expect(html).not.toMatch(/applications\.[a-z]/)
  })

  it('says why nothing can be installed', () => {
    const none = (more: Partial<AccountApplications>) => render(AppCatalogPage, [account({ installed: [], ...more })], 'en')
    const texts = [none({ applications: [], indexRead: false }), none({ applications: [] }), none({ sites: [] })]
      .map(html => html.slice(html.indexOf('<h2')).replace(/<[^>]*>/g, ' '))
    expect(new Set(texts).size).toBe(3)
    expect(none({ sites: [] })).toMatch(/<button[^>]*disabled=""[^>]*>(?:(?!<\/button>).)*Install/)
  })
})

describe('the applications of the server', () => {
  const server = {
    state: 'read', reason: null, checkedAt: '2026-12-31T06:10:00Z', sequence: 3, issuedAt: '2026-12-30T18:00:00Z', keyId: 'apps-1', leftOut: 1,
    applications: [app, { ...app, id: 'memos', name: 'Memos', kind: 'container', port: 5230, memoryMb: 256, firstSteps: { en: '', ar: '' } }],
    withheld: ['mediawiki'], revision: 'r', installed: [],
  }
  it.each(['en', 'ar'])('shows the signed list and what accounts can install in %s', (locale) => {
    const html = render(SiteSoftwarePage, [server], locale, 'xwhm')
    for (const text of ['apps-1', '2026-12-30', 'PHP 8.3 – 8.5', 'Memos']) expect(html).toContain(text)
    // Only an application of a site has a switch, and this one is withheld.
    expect(html.match(/role="switch"/g)).toHaveLength(1)
    expect(html).toMatch(/role="switch"[^>]*aria-checked="false"|aria-checked="false"[^>]*role="switch"/)
    expect(html).not.toMatch(/>applications\.[a-z]/)
  })
})

describe('the WordPress page', () => {
  const site = { domainId: 'd1', domain: 'shop.example', path: '', version: '7.1.2', configured: true }
  const part = (slug: string, newVersion: string | null) => ({ slug, name: slug, version: '1.0', active: true, newVersion, autoUpdate: false })
  const look = {
    version: '7.1.2', newVersion: '7.2', checkedAt: null, title: 'Shop', homeUrl: 'https://shop.example/', adminUrl: 'https://shop.example/wp-admin/',
    multisite: false, plugins: [part('forms', '2.0'), part('seo', null)], themes: [part('plain', null)], users: [], userCount: 0, roles: ['editor'],
    defaultRole: 'editor', pageCache: false, objectCache: null,
    health: { php: '8.4.1', databaseServer: '11.8', databaseBytes: 2048, loadedOptionsBytes: 0, https: true, debugShown: false, searchHidden: false, lateTasks: 0 },
  }
  it.each([['en', 'Sign in'], ['ar', 'الدخول إلى ووردبريس']])('shows the version, what waits and the way in, in %s', (locale, signIn) => {
    const html = render(WordPressPage, [{ sites: [site] }, look], locale)
    for (const text of ['7.1.2', '7.2', 'PHP 8.4.1', 'forms', signIn]) expect(html).toContain(text)
    expect(html).not.toMatch(/xpanelWordpress\./)
  })

  it('explains itself when there is no WordPress, or an unfinished one', () => {
    expect(render(WordPressPage, [{ sites: [] }], 'en')).not.toContain('Sign in')
    expect(render(WordPressPage, [{ sites: [{ ...site, configured: false }] }], 'en')).toContain('role="alert"')
  })
})
