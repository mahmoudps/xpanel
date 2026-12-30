import type { ReactNode } from 'react'
import { renderToStaticMarkup } from 'react-dom/server'
import { afterEach, expect, it, vi } from 'vitest'
import { I18nProvider } from '../lib/i18n.tsx'
import {
  TransferAccountSource,
  certificateExpiry,
  completeInventory,
  signInBody,
  type AccountInventory,
} from '../surfaces/xwhm/server/TransferAccountSource.tsx'
import { InboxFileList } from '../surfaces/xwhm/server/TransferInbox.tsx'
import { canImport, checkArchiveReply, originLabel } from '../surfaces/xwhm/server/TransferToolPage.tsx'

function render(node: ReactNode, language: 'en' | 'ar' = 'en') {
  if (language === 'ar') vi.stubGlobal('window', { location: { search: '?lang=ar' } })
  return renderToStaticMarkup(<I18nProvider>{node}</I18nProvider>)
}

afterEach(() => { vi.unstubAllGlobals() })

it('sends exactly one of the password and the API token, and nothing for an empty secret', () => {
  expect(signInBody('password', ' p a ss ')).toEqual({ password: ' p a ss ' })
  expect(signInBody('token', '  ABCDEFGHIJKLMNOP1234\n')).toEqual({ token: 'ABCDEFGHIJKLMNOP1234' })
  expect(signInBody('password', '')).toBeNull()
  expect(signInBody('token', '   ')).toBeNull()
})

it('reads the certificate end date the server prints and leaves any other text unparsed', () => {
  expect(certificateExpiry('Dec  1 09:05:00 2027 GMT')?.toISOString()).toBe('2027-12-01T09:05:00.000Z')
  expect(certificateExpiry('Feb 28 23:59:59 2030 GMT')?.toISOString()).toBe('2030-02-28T23:59:59.000Z')
  for (const other of [null, '', '2027-12-01', 'Foo 1 09:05:00 2027 GMT', 'Dec 1 09:05:00 2027 UTC']) {
    expect(certificateExpiry(other)).toBeNull()
  }
})

it('shows an account only when the reply names its lists and one of the two methods', () => {
  const account = {
    cpanelUser: 'bob', mainDomain: 'site.test', addonDomains: [], subDomains: [], parkedDomains: [], databases: [],
    mailboxes: null, diskUsedBytes: null, quotaFreeBytes: null,
  }
  expect(completeInventory({ account, method: 'stream' })).toBe(true)
  expect(completeInventory({ account, method: 'tar' } as unknown as AccountInventory)).toBe(false)
  expect(completeInventory({ account: { ...account, databases: null }, method: 'backup' } as unknown as AccountInventory)).toBe(false)
  expect(completeInventory({ method: 'backup' } as unknown as AccountInventory)).toBe(false)
})

it('lists each inbox file with its size, its UTC date and one inspect action, in both languages', () => {
  const listing = {
    folder: '/var/lib/xpanel/server/transfers/inbox',
    files: [{ name: 'backup-12.20.2026_bob.tar.gz', bytes: 3 * 1024 ** 3, modifiedAt: Date.UTC(2026, 11, 20, 8, 5) / 1000 }],
  }
  // Arabic isolates a value with a Latin unit.
  for (const [language, action, size, date] of [
    ['en', 'Inspect', '3.0\u00a0GiB', '2026-12-20 08:05 UTC'],
    ['ar', 'فحص', '\u20663.0\u00a0GiB\u2069', '\u20662026-12-20 08:05 UTC\u2069'],
  ] as const) {
    const html = render(<InboxFileList listing={listing} disabled={false} onInspect={() => {}} />, language)
    expect(html).toContain('<bdi dir="ltr" class="font-mono font-medium wrap-anywhere">backup-12.20.2026_bob.tar.gz</bdi>')
    expect(html).toContain(`<bdi dir="ltr">${size}</bdi>`)
    const pieces = date.split(' ').map(piece => `<span class="whitespace-nowrap">${piece}</span>`).join(' ')
    expect(html).toMatch(new RegExp(`<bdi dir="ltr"[^>]*>${pieces}</bdi>`))
    expect(html.match(new RegExp(`>${action}</button>`, 'g'))).toHaveLength(1)
    vi.unstubAllGlobals()
  }
  expect(render(<InboxFileList listing={listing} disabled onInspect={() => {}} />)).toMatch(/<button[^>]* disabled=""[^>]*>Inspect<\/button>/)
})

it('says an empty inbox is empty and what to do next', () => {
  const listing = { folder: '/var/lib/xpanel/server/transfers/inbox', files: [] }
  const en = render(<InboxFileList listing={listing} disabled={false} onInspect={() => {}} />)
  expect(en).toContain('The folder is empty')
  expect(en).toContain('Copy a backup into it, then refresh the list.')
  expect(en).not.toContain('<table')
  const ar = render(<InboxFileList listing={listing} disabled={false} onInspect={() => {}} />, 'ar')
  expect(ar).toContain('المجلد فارغ')
  expect(ar).toContain('انسخ إليه نسخة احتياطية ثم حدّث القائمة.')
})

it('starts the cPanel sign-in on port 2083 with a concealed secret and nothing to press yet', () => {
  const html = render(<TransferAccountSource target="" busy={false} enabled onBusy={() => {}} onFetch={async () => false} />)
  expect(html).toContain('value="2083"')
  expect(html.match(/type="password"/g)).toHaveLength(1)
  expect(html).toMatch(/<input[^>]*type="password"[^>]*autoComplete="off"|<input[^>]*autoComplete="off"[^>]*type="password"/i)
  expect(html.match(/type="radio"/g)).toHaveLength(2)
  for (const label of ['Show the server’s certificate', 'Read account']) {
    expect(html).toMatch(new RegExp(`<button[^>]* disabled=""[^>]*>${label}</button>`))
  }
  expect(html).not.toContain('Fetch account')
  expect(html).toContain('Manage API Tokens')
})

it('names each origin of a record in the reader’s language', () => {
  expect((['upload', 'ssh', 'inbox', 'account'] as const).map(origin => originLabel('en', origin)))
    .toEqual(['Browser upload', 'SSH', 'Server folder', 'cPanel account'])
  expect((['upload', 'ssh', 'inbox', 'account'] as const).map(origin => originLabel('ar', origin)))
    .toEqual(['رفع من المتصفح', 'SSH', 'مجلد على الخادم', 'حساب cPanel'])
})

it('accepts only a fetching record of the same id as the start of an inbox or account import', () => {
  const id = '00000000-0000-4000-8000-000000000001'
  expect(() => checkArchiveReply({ cpanelImport: { id, state: 'fetching' } }, id, 'fetching')).not.toThrow()
  expect(() => checkArchiveReply({ cpanelImport: { id, state: 'failed' } }, id, 'fetching'))
    .toThrow(expect.objectContaining({ verificationRequired: true }))
})

it('offers a reviewed import, and one that failed after its review, but none that is running or done', () => {
  expect(canImport({ state: 'review', plan: {} })).toBe(true)
  expect(canImport({ state: 'failed', plan: {} })).toBe(true)
  expect(canImport({ state: 'failed', plan: null })).toBe(false)
  for (const state of ['uploading', 'queued', 'inspecting', 'importing', 'imported', 'syncing'] as const) {
    expect(canImport({ state, plan: {} })).toBe(false)
  }
})
