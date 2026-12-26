import { renderToStaticMarkup } from 'react-dom/server'
import { MemoryRouter } from 'react-router'
import { afterEach, describe, expect, it, vi } from 'vitest'
import { ToastProvider } from '../components/Toast.tsx'
import { I18nProvider } from '../lib/i18n.tsx'
import { findRouteMatch } from '../surfaces/manifests.ts'
import { DeliverabilityPage } from '../surfaces/xpanel/email/DeliverabilityPage.tsx'
import { QuotaBar } from '../surfaces/xpanel/email/shared.tsx'
import { matchesEditorRead } from '../surfaces/xpanel/files/FileManagerPage.tsx'
import { HomePage } from '../surfaces/xpanel/general/HomePage.tsx'
import { ResourcesPage } from '../surfaces/xpanel/general/ResourcesPage.tsx'

const view = vi.hoisted(() => ({ data: null as unknown, stale: false, closed: ['site-settings'], announcements: true, kind: 'user' }))
vi.mock('../lib/live-resource.ts', () => ({
  useLiveResource: () => ({ data: view.data, stale: view.stale, loading: false, error: null, reload: vi.fn() }),
}))
vi.mock('../lib/auth-context.tsx', () => ({
  useAuth: () => ({
    me: { principal: { kind: view.kind }, disabledFeatures: [], personalPreferences: { notifications: { announcements: view.announcements } } },
    canAccessPage: (page: { id: string }) => !view.closed.includes(page.id),
  }),
}))

const home = {
  account: { primaryDomain: 'site.example', status: 'active', uid: 12345 },
  plan: { name: 'Hosting', resources: {}, caps: {} },
  domains: [{
    id: 'one', name: 'site.example', kind: 'primary', docRoot: 'public_html',
    certificateId: 'certificate', siteType: 'php', php: { version: '8.3', handler: 'fpm' },
  }],
  certificates: [{ id: 'certificate', notAfter: 'unknown' }],
  usage: null, databases: [], serviceUsers: [], recentAudit: [], announcements: [],
}

function renderPage(path: string, data: unknown) {
  view.data = data
  const route = findRouteMatch('xpanel', path.split('?')[0]!)
  if (!route) throw new Error('Missing test route')
  const Page = route.page.id === 'home' ? HomePage : route.page.id === 'resources' ? ResourcesPage : DeliverabilityPage
  return renderToStaticMarkup(
    <MemoryRouter initialEntries={[path]}>
      <I18nProvider><ToastProvider><Page surface="xpanel" page={route.page} section={route.section} /></ToastProvider></I18nProvider>
    </MemoryRouter>,
  )
}

afterEach(() => {
  vi.unstubAllGlobals()
  view.closed = ['site-settings']
  view.stale = false
  view.announcements = true
  view.kind = 'user'
})

describe('account workspaces', () => {
  it.each(['en', 'ar'])('keeps one DNS check action and restores selection for larger accounts in %s', locale => {
    vi.stubGlobal('window', { location: { search: `?lang=${locale}` } })
    const path = '/email/deliverability'
    const domains = [{ domain: 'site.example', mailboxes: 1, zone: null }]
    const data = { domains, zones: new Map(), maxCheck: 20 }
    const one = renderPage(path, data)
    expect(one).toContain('site.example')
    const buttons = Array.from(one.matchAll(/<button\b[^>]*>(.*?)<\/button>/gs),
      match => match[1]!.replace(/<[^>]+>/g, '').trim())
    expect(buttons.filter(text => text === (locale === 'ar' ? 'فحص النطاق' : 'Check domain'))).toHaveLength(1)
    expect(one).not.toContain('type="search"')
    expect(one).not.toContain('data-row-select')
    const filtered = renderPage(path + '?result=passed', data)
    expect(filtered).toContain(locale === 'ar' ? 'تصفية حسب النتيجة' : 'Filter by result')
    domains.push({ domain: 'other.example', mailboxes: 0, zone: null })
    const many = renderPage(path, data)
    expect(many).toContain('type="search"')
    expect(many).toContain('data-row-select')
    view.stale = true
    const stale = renderPage(path, data)
    expect(stale).not.toContain('site.example')
    expect(stale).not.toContain('data-row-select')
    expect(stale).toContain('role="alert"')
  })

  it('respects page grants and treats malformed certificate dates as unknown', () => {
    const restricted = renderPage('/home', home)
    expect(restricted).toContain('site.example')
    expect(restricted).not.toContain('/domains/site-settings')
    expect(restricted).not.toContain('SSL active')
    view.closed = []
    expect(renderPage('/home', home)).toContain('/domains/site-settings')
    view.stale = true
    expect(renderPage('/home', home)).not.toContain('site.example')
  })

  it('shows the announcements of the provider unless the owner turned them off', () => {
    const item = { id: 'n1', severity: 'maintenance', title: { en: 'Work tonight', ar: 'صيانة' }, body: { en: 'At ten.', ar: 'العاشرة.' } }
    const announced = { ...home, announcements: [item] }
    expect(renderPage('/home', announced)).toContain('Work tonight')
    view.announcements = false
    expect(renderPage('/home', announced)).not.toContain('Work tonight')
  })

  it('names a recent event in the words the server gives, never by its code', () => {
    const entry = {
      label: 'Moved an account to the trash', action: 'accounts.trash', actor: 'owner', target: 'account:one',
      detail: {}, at: '2026-12-22T10:00:00.000Z', outcome: 'ok',
    }
    const page = renderPage('/home', { ...home, recentAudit: [entry] })
    expect(page).toContain(entry.label)
    expect(page).not.toContain(entry.action)
  })

  it('shows a team member no count of a page its roles do not open, and not the activity of the owner', () => {
    const counts = ['>Addon domains<', '>Databases<', '>Mailboxes<', '>Email accounts<']
    const shown = (data: unknown) => { const page = renderPage('/home', data); return counts.filter(text => page.includes(text)) }
    expect(renderPage('/home', home)).toContain('Recent activity')
    expect(shown(home)).toEqual(counts)
    view.kind = 'team'
    view.closed = ['email-accounts', 'mariadb', 'postgresql']
    expect(renderPage('/home', home)).not.toContain('Recent activity')
    expect(shown({ ...home, databases: null })).toEqual(['>Addon domains<'])
    view.closed = ['domains', 'email-accounts']
    expect(shown({ ...home, serviceUsers: null })).toEqual(['>Databases<'])
  })

  it('only displays the slice returned by the host', () => {
    const live = {
      state: 'read', account: { configuredSlice: 'xpanel-12345.slice' },
      counts: { addonDomains: 0, mailboxes: 0, mariadbDatabases: 0 }, usage: { processCount: 0 },
    }
    expect(renderPage('/resources', { home, live })).toContain('xpanel-12345.slice')
    expect(renderPage('/resources', { home, live: null })).not.toContain('.slice')
  })

  it('distinguishes measured zero from absent data and unbounded quotas', () => {
    const renderQuota = (usedMb: number | null, quotaMb: number | 'unlimited' = 10) =>
      renderToStaticMarkup(<I18nProvider><QuotaBar usedMb={usedMb} quotaMb={quotaMb} label="Mailbox" /></I18nProvider>)
    expect(renderQuota(0)).toContain('aria-valuenow="0"')
    expect(renderQuota(3)).toContain('aria-valuenow="30"')
    expect(renderQuota(null)).toContain('Unavailable')
    for (const html of [renderQuota(null), renderQuota(-1), renderQuota(1, 'unlimited')]) {
      expect(html).not.toContain('role="meter"')
    }
  })

  it('accepts a read only for the target file and requires matching saved content', () => {
    const read = { path: 'index.txt', content: '', sizeBytes: 0, mtime: '2026-01-01T00:00:00Z' }
    expect(matchesEditorRead(read.path, read, '')).toBe(true)
    expect(matchesEditorRead(read.path, read, 'draft')).toBe(false)
    expect(matchesEditorRead('another.txt', read)).toBe(false)
    expect(matchesEditorRead(read.path, null)).toBe(false)
    expect(matchesEditorRead(read.path, { ...read, mtime: '' })).toBe(false)
  })
})
