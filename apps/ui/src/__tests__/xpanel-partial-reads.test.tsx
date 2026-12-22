import { renderToStaticMarkup } from 'react-dom/server'
import { MemoryRouter } from 'react-router'
import type { ComponentType, ReactNode } from 'react'
import { beforeEach, describe, expect, it, vi } from 'vitest'
import { ToastProvider } from '../components/Toast.tsx'
import { ApiError, apiGet } from '../lib/api-client.ts'
import { I18nProvider } from '../lib/i18n.tsx'
import { findRouteMatch } from '../surfaces/manifests.ts'
import { PostgreSqlPage } from '../surfaces/xpanel/databases/PostgreSqlPage.tsx'
import { CalendarsContactsPage } from '../surfaces/xpanel/email/CalendarsContactsPage.tsx'
import { SpamFiltersPage } from '../surfaces/xpanel/email/SpamFiltersPage.tsx'
import { GitDeploymentsPage } from '../surfaces/xpanel/files/GitDeploymentsPage.tsx'
import type { WorkspacePageProps } from '../surfaces/xpanel/files/shared.tsx'
import { renderLoaded } from './live-loaders.ts'

vi.mock('../lib/live-resource.ts', async original =>
  (await import('./live-loaders.ts')).withRecordedLoaders(await original()))
vi.mock('../lib/api-client.ts', async original => ({
  ...await original<typeof import('../lib/api-client.ts')>(),
  apiGet: vi.fn(),
}))
vi.mock('../lib/auth-context.tsx', () => ({
  useAuth: () => ({ me: { disabledFeatures: [] }, principal: { username: 'acct' } }),
}))
// Every tab's content at once, so one render shows the state of each tab.
vi.mock('../components/Tabs.tsx', () => ({
  Tabs: ({ items }: { readonly items: readonly { readonly value: string; readonly content: ReactNode }[] }) => (
    <>{items.map(item => <section key={item.value} data-tab={item.value}>{item.content}</section>)}</>
  ),
}))

const payloads: Record<string, unknown> = {
  '/api/mail/spam-settings': {
    settings: {
      enabled: true, rewriteSubjectScore: 6, addHeaderScore: 5, greylistScore: 4, rejectScore: 15,
      spamBoxEnabled: true, autoDeleteSpam: false, autoDeleteScore: 12, allowlist: [], blocklist: [], updatedAt: null,
    },
  },
  '/api/account/mailx/mail-tools': {
    host: 'mail.example.test', observedAt: null, engine: null, mailboxes: [], compositeRevision: 'c1',
    capabilities: { learning: true },
  },
  '/api/account/mailx/greylisting': { revision: 'g1', state: 'read', engine: null, domains: [] },
  '/api/account/calendars-contacts/connection': { port: 443, unsecuredDomains: [], principals: [] },
  '/api/account/collaboration': { mailboxes: [] },
  '/api/account/mailx/collections': { mailboxes: [] },
  '/api/account/git': {
    revision: 'r1', repositories: ['site'], deployed: null, releases: [], webhook: null, nativeAvailable: true,
    selected: { path: 'site', branch: 'main', head: null, dirty: false, changedFiles: 0, branches: [], commits: [], remote: null },
  },
  '/api/account/ssh/keys': {
    file: { revision: 's1' }, keys: [], capacity: { maxKeys: 10, used: 0 }, capabilities: { canAdd: true, canRemove: true },
  },
  '/api/account/database-engines/postgresql': {
    state: 'read',
    provisioning: 'available',
    databases: [
      { name: 'acct_shop', owner: 'acct_app', sizeBytes: null },
      { name: 'acct_extra', owner: 'acct_app', sizeBytes: 2048 },
    ],
    roles: [],
    saved: {
      databases: [
        { id: 'd1', name: 'acct_shop', owner: 'acct_app', trashedAt: null },
        { id: 'd2', name: 'acct_new', owner: 'acct_app', trashedAt: null },
      ],
      users: [],
    },
  },
}

function serve(failing: Readonly<Record<string, number>> = {}) {
  vi.mocked(apiGet).mockImplementation(async (path: string) => {
    const status = failing[path]
    if (status) throw new ApiError(status, `read failed: ${path}`)
    if (!(path in payloads)) throw new Error(`unexpected read: ${path}`)
    return payloads[path]
  })
}

function render(Page: ComponentType<WorkspacePageProps>, route: string) {
  const { section, page } = findRouteMatch('xpanel', route)!
  return () => renderToStaticMarkup(
    <MemoryRouter>
      <I18nProvider>
        <ToastProvider><Page surface="xpanel" section={section} page={page} /></ToastProvider>
      </I18nProvider>
    </MemoryRouter>,
  )
}

/** The markup of one tab, up to the next tab. */
function tab(html: string, value: string): string {
  const start = html.indexOf(`data-tab="${value}"`)
  expect(start).toBeGreaterThan(-1)
  const next = html.indexOf('data-tab="', start + 1)
  return html.slice(start, next === -1 ? undefined : next)
}

const missing = 'Some data is missing'

describe('xPanel pages keep a failed secondary read visible', () => {
  // A block body: a returned mock would run as the hook's teardown.
  beforeEach(() => { vi.mocked(apiGet).mockReset() })

  it('spam filters: a failed mailbox-tools or greylisting read shows in its own tab', async () => {
    const page = render(SpamFiltersPage, '/email/spam-filters')
    serve()
    const ok = await renderLoaded(page)
    expect(ok).not.toContain(missing)

    serve({ '/api/account/mailx/mail-tools': 503 })
    const tools = await renderLoaded(page)
    expect(tab(tools, 'mailboxes')).toContain('read failed: /api/account/mailx/mail-tools')
    expect(tab(tools, 'greylist')).not.toContain(missing)

    serve({ '/api/account/mailx/greylisting': 503 })
    const grey = await renderLoaded(page)
    expect(tab(grey, 'greylist')).toContain(missing)
    expect(tab(grey, 'greylist')).toContain('read failed: /api/account/mailx/greylisting')
    expect(tab(grey, 'mailboxes')).not.toContain(missing)

    serve({ '/api/mail/spam-settings': 503 })
    const primary = await renderLoaded(page)
    expect(primary).toContain('read failed: /api/mail/spam-settings')
    expect(primary).not.toContain('data-tab=')
  })

  it('calendars and contacts: each failed read shows in its tab; all three failing fails the page', async () => {
    const page = render(CalendarsContactsPage, '/email/calendars-contacts')
    serve({ '/api/account/collaboration': 503 })
    const html = await renderLoaded(page)
    expect(tab(html, 'calendars')).toContain(missing)
    expect(tab(html, 'calendars')).toContain('read failed: /api/account/collaboration')
    expect(tab(html, 'calendars')).not.toContain('No calendars yet')
    expect(tab(html, 'endpoints')).not.toContain(missing)
    expect(tab(html, 'collections')).not.toContain(missing)

    serve({
      '/api/account/calendars-contacts/connection': 503,
      '/api/account/collaboration': 503,
      '/api/account/mailx/collections': 503,
    })
    const all = await renderLoaded(page)
    expect(all).toContain('read failed: /api/account/calendars-contacts/connection')
    expect(all).not.toContain('data-tab=')
  })

  it('git deployments: a failed SSH key read is shown, a plan refusal is not a failure', async () => {
    const page = render(GitDeploymentsPage, '/files/git')
    serve({ '/api/account/ssh/keys': 503 })
    const failed = tab(await renderLoaded(page), 'ssh')
    expect(failed).toContain('read failed: /api/account/ssh/keys')
    expect(failed).not.toContain('unavailable on this account plan')

    serve({ '/api/account/ssh/keys': 403 })
    const refused = tab(await renderLoaded(page), 'ssh')
    expect(refused).toContain('unavailable on this account plan')
    expect(refused).not.toContain('read failed')
  })

  it('PostgreSQL: a live database without a reported size is not measured, never a size', async () => {
    serve()
    const html = await renderLoaded(render(PostgreSqlPage, '/databases/postgresql'))
    const row = (name: string) => {
      const start = html.indexOf(name)
      expect(start).toBeGreaterThan(-1)
      return html.slice(start, html.indexOf('</tr>', start))
    }
    expect(row('acct_shop')).toContain('Not measured')
    expect(row('acct_extra')).toContain('2')
    expect(row('acct_extra')).not.toContain('Not measured')
    expect(row('acct_new')).not.toContain('Not measured')
  })
})
