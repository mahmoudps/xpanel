import type { ReactNode } from 'react'
import { renderToStaticMarkup } from 'react-dom/server'
import { MemoryRouter } from 'react-router'
import { describe, expect, it, vi } from 'vitest'
import { CommandPalette, filterPaletteItems } from '../components/CommandPalette.tsx'
import { I18nProvider, pageLabel } from '../lib/i18n.tsx'
import { ACCOUNT_PASSWORD_ROUTE, passwordSettingsRoute } from '../lib/password-settings.ts'
import { matchesToolSearch, normalizeToolSearch } from '../lib/tool-search.ts'
import type { RoutePageDef } from '../lib/types.ts'

// Keep the real dialog and list, rendering the portal's children inline for server markup.
vi.mock('@radix-ui/react-dialog', async original => ({
  ...await original<typeof import('@radix-ui/react-dialog')>(),
  Portal: ({ children }: { children: ReactNode }) => children,
}))
const session = vi.hoisted(() => ({ principal: { kind: 'user', username: 'demo', id: 'demo' }, mailbox: '' }))
vi.mock('../lib/auth-context.tsx', () => ({ useAuth: () => ({ me: session, theme: 'light', density: 'comfortable' }) }))

it('offers only the password settings appropriate to the interactive session', () => {
  const principal = { kind: 'user', username: 'demo', id: 'demo' } as const
  const mailbox = 'demo@example.test'
  expect(passwordSettingsRoute('xpanel', { principal })).toBe(ACCOUNT_PASSWORD_ROUTE)
  expect(passwordSettingsRoute('xwhm', { principal: { ...principal, kind: 'reseller' } })).toBe(ACCOUNT_PASSWORD_ROUTE)
  expect(passwordSettingsRoute('xmail', { principal, mailbox })).toBe('/mail/settings/security')
  expect(passwordSettingsRoute('xmail', { principal })).toBeNull()
  expect(passwordSettingsRoute('xpanel', { principal, mailbox })).toBeNull()
  expect(passwordSettingsRoute('xpanel', { principal: { ...principal, kind: 'team' } })).toBeNull()
  expect(passwordSettingsRoute('xpanel', { principal, impersonation: { issuer: 'admin', target: 'demo' } })).toBeNull()
  expect(passwordSettingsRoute('xwhm', { principal })).toBeNull()
  expect(passwordSettingsRoute('xpanel', null)).toBeNull()
})

describe('tool search', () => {
  it('resolves an alternate page name only on its own surface', () => {
    expect(pageLabel('ar', 'xwhm', 'audit-log')).toBe('سجل التدقيق')
    expect(pageLabel('ar', 'xmail', 'audit-log')).toBeNull()
    expect(pageLabel('ar', 'xpanel', 'not-a-page')).toBeNull()
  })

  it('matches Arabic variants, technical punctuation and ASCII or Arabic digits in any order', () => {
    expect(normalizeToolSearch('إِدَارَةُ الـبريد')).toBe('اداره البريد')
    expect(matchesToolSearch('حِسابات البريد الإلكتروني', 'الالكتروني حسابات')).toBe(true)
    expect(matchesToolSearch('إعدادات PHP-FPM 8.3', '٨.٣ php اعدادات')).toBe(true)
    expect(matchesToolSearch('dns_zone-editor', 'DNS zone editor')).toBe(true)
    expect(matchesToolSearch('الإصدار ۱۲', 'اصدار 12')).toBe(true)
    expect(matchesToolSearch('PHP 8.3', 'php 8.4')).toBe(false)
    expect(matchesToolSearch('PHP 8.3', '!!!')).toBe(false)
    const mail = 'Account Password & security /mail/settings/security'
    expect(matchesToolSearch(mail, '/account/password')).toBe(false)
    expect(matchesToolSearch(mail, '/SETTINGS/security')).toBe(true)
    expect(matchesToolSearch(mail, 'account password')).toBe(true)
  })

  it('keeps every authorized result and prioritizes exact routes and labels over prefixes and section names', () => {
    const items = Array.from({ length: 65 }, (_, i) => ({
      id: `route:/whm/tool-${i}`, label: `Tool ${i}`, keywords: `/whm/tool-${i}`, meta: 'Server',
    }))
    const exact = { id: 'route:/whm', label: 'Server', keywords: '/whm', meta: 'Overview' }
    const prefix = { ...exact, id: 'route:/whm/config', label: 'Server settings' }
    const routes = [...items, prefix, exact]
    expect(filterPaletteItems(routes, '  ')).toEqual(routes)
    expect(filterPaletteItems(routes, '/whm')[0]).toBe(exact)
    expect(filterPaletteItems(routes, 'Server')).toEqual([exact, prefix, ...items])
    expect(filterPaletteItems(routes, 'server 64')).toEqual([items[64]])
    expect(filterPaletteItems(routes, 'unlisted')).toEqual([])
  })
})

it.each(['xpanel', 'xwhm', 'xmail'] as const)('links the %s input to its selected option using only supplied pages', surface => {
  session.principal.kind = surface === 'xwhm' ? 'root' : 'user'
  session.mailbox = surface === 'xmail' ? 'demo@example.test' : ''
  const page: RoutePageDef = {
    id: 'sample', name: 'Allowed tool', route: '/allowed', template: 'list',
    primaryAction: null, roles: [surface === 'xwhm' ? 'root' : 'owner'], summaryKey: '',
  }
  const html = renderToStaticMarkup(
    <MemoryRouter><I18nProvider>
      <CommandPalette open onOpenChange={() => {}} surface={surface} sections={[{ id: 'group', name: 'Group', pages: [page] }]} />
    </I18nProvider></MemoryRouter>,
  )
  expect(html).toContain('role="combobox"')
  expect(html).toContain('role="listbox"')
  const selected = html.match(/aria-activedescendant="([^"]+)"/)?.[1]
  expect(selected).toBeTruthy()
  expect(html).toContain(`id="${selected}" role="option" aria-selected="true"`)
  expect(html.match(/aria-selected="true"/g)).toHaveLength(1)
  expect(html.match(/role="option"/g)).toHaveLength(surface === 'xmail' ? 5 : 6)
  expect(html).toContain('Allowed tool')
  expect(html.includes('Change password')).toBe(surface !== 'xmail')
  expect(html).toContain('Compact density')
  expect(html).not.toContain('Comfortable density')
  expect(html).toContain('Sign out')
})
