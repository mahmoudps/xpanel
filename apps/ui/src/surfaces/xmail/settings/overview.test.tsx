import { renderToStaticMarkup } from 'react-dom/server'
import { MemoryRouter } from 'react-router'
import { expect, it, vi } from 'vitest'
import { I18nProvider } from '../../../lib/i18n.tsx'
import { findRouteMatch } from '../../manifests.ts'
import { OverviewPage } from './OverviewPage.tsx'

const mailbox = vi.hoisted(() => ({ folders: [] as string[] }))
vi.mock('../../../lib/live-resource.ts', async original => ({
  ...await original<typeof import('../../../lib/live-resource.ts')>(),
  useLiveResource: () => ({
    loading: false, error: null, stale: false,
    data: {
      context: {
        mailbox: 'inbox@example.invalid', quotaUsedMb: 1, quotaUsedBytes: 1_048_576, quotaLimitMb: 'unlimited', vacationEnabled: false, sieveRules: [],
        identityDkim: true, identitySpf: true, identitySizeBytes: 10, preferences: null,
        folderCounts: mailbox.folders.map(folder => ({ folder, total: 1, unread: 0 })),
      },
      recentMessages: [{ uid: 1, from: 'lina@example.invalid', fromName: 'لينا حداد', subject: 'Subject', receivedAt: '2026-03-01T12:00:00Z', unread: false }],
    },
  }),
}))

function renderOverview(folders: string[]) {
  mailbox.folders = folders
  const path = '/mail/overview'
  const { section, page } = findRouteMatch('xmail', path)!
  return renderToStaticMarkup(
    <MemoryRouter initialEntries={[path]}><I18nProvider><OverviewPage surface="xmail" section={section} page={page} /></I18nProvider></MemoryRouter>,
  )
}

it('shows the system folders first, whatever the order of the mail server, and says that there are more', () => {
  const html = renderOverview(['Clients', 'Invoices', 'Trash', 'Archive', 'Sent', 'INBOX', 'Drafts', 'Junk'])
  const at = ['INBOX', 'Sent', 'Drafts', 'Junk', 'Trash', 'Archive'].map(name => html.indexOf(`>${name}</bdi>`))
  expect(at).not.toContain(-1)
  expect(at).toEqual([...at].sort((a, b) => a - b))
  expect(html).not.toContain('>Clients</bdi>')
  expect(html).toMatch(/<a [^>]*href="\/mail\/folders"[^>]*>Showing 1-6 of 8<\/a>/)
})

it('says nothing about more folders when all are shown, and lets a name keep its own direction', () => {
  const html = renderOverview(['INBOX', 'Sent'])
  expect(html).not.toContain('Showing 1-')
  expect(html).toContain('<bdi>لينا حداد</bdi>')
})
