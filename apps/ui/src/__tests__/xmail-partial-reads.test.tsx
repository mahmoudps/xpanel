import { renderToStaticMarkup } from 'react-dom/server'
import { MemoryRouter } from 'react-router'
import type { ComponentType } from 'react'
import { beforeEach, describe, expect, it, vi } from 'vitest'
import { ToastProvider } from '../components/Toast.tsx'
import { ApiError, apiGet } from '../lib/api-client.ts'
import { I18nProvider } from '../lib/i18n.tsx'
import { findRouteMatch } from '../surfaces/manifests.ts'
import { InboxPage } from '../surfaces/xmail/mail/InboxPage.tsx'
import { MailLaterPage } from '../surfaces/xmail/mail/MailLaterPage.tsx'
import { ContactsPage } from '../surfaces/xmail/pim/ContactsPage.tsx'
import { renderLoaded } from './live-loaders.ts'

vi.mock('../lib/live-resource.ts', async original =>
  (await import('./live-loaders.ts')).withRecordedLoaders(await original()))
vi.mock('../lib/api-client.ts', async original => ({
  ...await original<typeof import('../lib/api-client.ts')>(),
  apiGet: vi.fn(),
}))
vi.mock('../lib/auth-context.tsx', () => ({ useAuth: () => ({ mailbox: 'me@example.test', me: null }) }))

const payloads: Record<string, unknown> = {
  '/api/webmail/context?lang=en': { mailbox: 'me@example.test', folderCounts: [], vacationEnabled: false, sieveRules: [] },
  '/api/webmail/search-index': { fts: 'configured', jobsAvailable: true, job: null },
  '/api/webmail/disk-usage': { mailbox: 'me@example.test', observedAt: '', quota: { state: 'no-storage-limit' }, folders: [], omittedFolders: 0, trash: null, limits: { measureMessages: 1, actionMessages: 1 } },
  '/api/webmail/folders': { mailbox: 'me@example.test', observedAt: '', subscriptionsObserved: true, statusComplete: true, folders: [] },
  '/api/webmail/contacts': { context: { mailbox: 'me@example.test' }, contacts: [] },
  '/api/webmail/contact-groups': {
    context: { mailbox: 'me@example.test' }, groups: [], revision: 'g1',
    capacity: { ownedContacts: 0, maxContacts: 10, groups: 0, maxGroups: 10, maxGroupsPerContact: 5 },
  },
}

function serve(failing: readonly string[]) {
  vi.mocked(apiGet).mockImplementation(async (path: string) => {
    if (failing.includes(path)) throw new ApiError(503, `read failed: ${path}`)
    if (!(path in payloads)) throw new Error(`unexpected read: ${path}`)
    return payloads[path]
  })
}

function renderPage(Page: ComponentType<{ surface: 'xmail'; section: never; page: never }>, route: string) {
  const { section, page } = findRouteMatch('xmail', route)!
  return () => renderToStaticMarkup(
    <MemoryRouter initialEntries={[route]}>
      <I18nProvider>
        <ToastProvider><Page surface="xmail" section={section as never} page={page as never} /></ToastProvider>
      </I18nProvider>
    </MemoryRouter>,
  )
}

const later = renderPage(MailLaterPage, '/mail/later')
const inbox = renderPage(InboxPage, '/mail/inbox')
const contacts = renderPage(ContactsPage, '/mail/contacts')

describe('xMail partial reads', () => {
  // A block body: a function returned from beforeEach would run as a cleanup hook.
  beforeEach(() => { vi.mocked(apiGet).mockReset() })

  it('mail utilities keep the real error when every read fails and show one failed part beside the others', async () => {
    serve(['/api/webmail/context?lang=en', '/api/webmail/search-index', '/api/webmail/disk-usage'])
    expect(await renderLoaded(later)).toContain('read failed: /api/webmail/context?lang=en')

    serve(['/api/webmail/context?lang=en'])
    const partial = await renderLoaded(later)
    expect(partial).toContain('Some data is missing')
    expect(partial).toContain('read failed: /api/webmail/context?lang=en')

    serve([])
    expect(await renderLoaded(later)).not.toContain('Some data is missing')
  })

  it('the inbox warns when its folder or mailbox details fail instead of showing fewer folders', async () => {
    serve(['/api/webmail/folders'])
    const html = await renderLoaded(inbox)
    expect(html).toContain('Some data is missing')
    expect(html).toContain('read failed: /api/webmail/folders')

    serve([])
    expect(await renderLoaded(inbox)).not.toContain('Some data is missing')
  })

  it('contacts report a failed group read and are not verified', async () => {
    serve(['/api/webmail/contact-groups'])
    const html = await renderLoaded(contacts)
    expect(html).toContain('Some data is missing')
    expect(html).toContain('read failed: /api/webmail/contact-groups')
    expect(html).not.toContain('data-capability-state="verified"')

    serve([])
    const fine = await renderLoaded(contacts)
    expect(fine).not.toContain('Some data is missing')
    expect(fine).toContain('data-capability-state="verified"')
  })
})
