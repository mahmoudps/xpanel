import { renderToStaticMarkup } from 'react-dom/server'
import { MemoryRouter } from 'react-router'
import { describe, expect, it, vi } from 'vitest'
import { ToastProvider } from '../components/Toast.tsx'
import { I18nProvider } from '../lib/i18n.tsx'
import { AppPasswords } from '../surfaces/AppPasswords.tsx'
import { changeOf, type MailDomainRow } from '../surfaces/xpanel/email/MailProtection.tsx'

const page = vi.hoisted(() => ({ data: null as unknown }))
vi.mock('../lib/live-resource.ts', async original => ({
  ...await original<typeof import('../lib/live-resource.ts')>(),
  useLiveResource: () => ({ data: page.data, stale: false, error: null, loading: false, reload: async () => {} }),
}))

const row: MailDomainRow = {
  domain: 'a.test', mailboxes: 2, mail: 'here', zone: 'a.test', servers: ['mail.a.test'], mode: 'testing', maxAge: 604800,
  ends: null, reports: false, reportAddress: 'reports@a.test', footer: { enabled: false, text: '' }, records: [], certificate: true, check: null,
}
const same = { mode: 'testing' as const, maxAge: '604800', servers: 'mail.a.test', reports: false, footerOn: false, footerText: '' }

describe('the settings of a mail domain', () => {
  it('sends only what changed', () => {
    expect(changeOf(row, same)).toEqual({ domain: 'a.test' })
    expect(changeOf(row, { ...same, reports: true })).toEqual({ domain: 'a.test', reports: true })
    expect(changeOf(row, { ...same, footerOn: true, footerText: 'x' })).toEqual({ domain: 'a.test', footer: { enabled: true, text: 'x' } })
  })

  it('names the servers itself only where the zone is held elsewhere', () => {
    const next = { ...same, mode: 'enforce' as const, servers: 'mx1.a.test, mx2.a.test' }
    expect(changeOf(row, next)).toEqual({ domain: 'a.test', tls: { mode: 'enforce', maxAge: 604800 } })
    expect(changeOf({ ...row, zone: null }, next).tls).toEqual({ mode: 'enforce', maxAge: 604800, mx: ['mx1.a.test', 'mx2.a.test'] })
    expect(changeOf(row, { ...next, mode: 'none' }).tls).toEqual({ mode: 'none' })
  })
})

describe('device passwords', () => {
  const html = (props: Parameters<typeof AppPasswords>[0]) => renderToStaticMarkup(
    <MemoryRouter><I18nProvider><ToastProvider><AppPasswords {...props} /></ToastProvider></I18nProvider></MemoryRouter>,
  )
  const held = { mailbox: 'a@a.test', passwords: [{ id: 'p', label: 'Phone', createdAt: '2026-12-31T10:00:00Z' }], appPasswordsOnly: false, limit: 25 }
  const add = (text: string) => /<button(?=[^>]* disabled="")[^>]*>(?:(?!<\/button>).)*Create device password/.test(text)

  it('offers a new one until the limit is reached', () => {
    page.data = held
    expect(add(html({ userId: 'u' }))).toBe(false)
    page.data = { ...held, limit: 1 }
    expect(add(html({ userId: 'u' }))).toBe(true)
  })

  it('changes nothing for somebody signed in in the place of the mailbox', () => {
    page.data = held
    expect(add(html({}))).toBe(false)
    expect(add(html({ fixed: true }))).toBe(true)
  })
})
