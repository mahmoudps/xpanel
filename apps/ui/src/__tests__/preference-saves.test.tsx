import type { ComponentType } from 'react'
import { renderToStaticMarkup } from 'react-dom/server'
import { MemoryRouter } from 'react-router'
import { expect, it, vi } from 'vitest'
import { ToastProvider } from '../components/Toast.tsx'
import { I18nProvider } from '../lib/i18n.tsx'
import { findRouteMatch } from '../surfaces/manifests.ts'
import { PreferencesPage as MailboxPreferences } from '../surfaces/xmail/settings/PreferencesPage.tsx'
import { PreferencesPage as AccountPreferences } from '../surfaces/xpanel/general/PreferencesPage.tsx'
import { renderLoaded } from './live-loaders.ts'

const replies: Record<string, unknown> = {
  '/api/auth/personal-preferences': {
    locale: 'en', noticePosition: 'center', timeZone: 'local', notifications: { disk: true, bandwidth: true, announcements: true },
    onboardingDismissed: false, revision: 'p1', updatedAt: null, choices: { positions: ['center'], timeZones: ['local'] },
  },
  '/api/account/preferences': { preferences: { contactEmail: 'owner@example.test' }, revision: 'c1' },
  '/api/webmail/preferences': {
    context: { mailbox: 'me@example.test' }, preferences: null, revision: 'm1', identities: [], plusAddressing: { state: 'supported', delimiter: '+' },
  },
  '/api/webmail/mailbox-settings': {
    context: { mailbox: 'me@example.test' }, settings: { addresses: [], loginAlerts: false, alertKnownRanges: false, plusFolders: 'off' }, senderAvailable: true,
  },
}

vi.mock('../lib/live-resource.ts', async original =>
  (await import('./live-loaders.ts')).withRecordedLoaders(await original()))
vi.mock('../lib/api-client.ts', async original => ({
  ...await original<typeof import('../lib/api-client.ts')>(),
  apiGet: async (path: string) => replies[path],
}))
vi.mock('../lib/auth-context.tsx', () => ({ useAuth: () => ({ theme: 'light', density: 'comfortable' }) }))

const pages: readonly (readonly [route: string, surface: 'xpanel' | 'xmail', Page: ComponentType<never>])[] = [
  ['/preferences', 'xpanel', AccountPreferences],
  ['/mail/settings/preferences', 'xmail', MailboxPreferences],
]

it.each(pages)('%s has one Save for its preferences', async (route, surface, Page) => {
  const { section, page } = findRouteMatch(surface, route)!
  const Shown = Page as ComponentType<object>
  const html = await renderLoaded(() => renderToStaticMarkup(
    <MemoryRouter initialEntries={[route]}>
      <I18nProvider><ToastProvider><Shown {...{ surface, section, page }} /></ToastProvider></I18nProvider>
    </MemoryRouter>,
  ))
  // The form is drawn, not its loading state.
  expect(html).toContain('role="combobox"')
  expect(html.match(/>Save<\/span>|>Save<\/button>/g)).toHaveLength(1)
})
