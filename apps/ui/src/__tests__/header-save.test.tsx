import type { ComponentType } from 'react'
import { renderToStaticMarkup } from 'react-dom/server'
import { expect, it, vi } from 'vitest'
import { ToastProvider } from '../components/Toast.tsx'
import { I18nProvider } from '../lib/i18n.tsx'
import { findRouteMatch } from '../surfaces/manifests.ts'
import BackupsPage from '../surfaces/xwhm/server/BackupsPage.tsx'
import NetworkingPage from '../surfaces/xwhm/server/NetworkingPage.tsx'
import PanelSettingsPage from '../surfaces/xwhm/server/PanelSettingsPage.tsx'
import type { WorkspacePageProps } from '../surfaces/xwhm/server/shared.tsx'
import UpgradePage from '../surfaces/xwhm/server/UpgradePage.tsx'
import WhmcsPage from '../surfaces/xwhm/server/WhmcsPage.tsx'

// The tab the reader opened: the state that starts as the page's first tab.
const reader = vi.hoisted(() => ({ first: '', open: '' }))
vi.mock('react', async (original) => {
  const react = await original<typeof import('react')>()
  return {
    ...react,
    useState: (initial: unknown) => react.useState(initial === reader.first ? reader.open : initial),
  }
})
vi.mock('../lib/auth-context.tsx', () => ({ useAuth: () => ({ surface: 'xwhm' }) }))

// Each page, its header's action, the tab that action belongs to, and all its tabs in their order.
const pages: readonly (readonly [route: string, Page: ComponentType<WorkspacePageProps>, action: string, own: string, tabs: readonly string[]])[] = [
  ['/whm/backups', BackupsPage, 'Save schedule', 'schedule', ['schedule', 'runs', 'archives']],
  ['/whm/server/networking', NetworkingPage, 'Save remote IPs', 'remote', ['interfaces', 'forwards', 'ddns', 'remote', 'frp']],
  ['/whm/server/networking', NetworkingPage, 'Add domain forward', 'forwards', ['interfaces', 'forwards', 'ddns', 'remote', 'frp']],
  ['/whm/server/upgrade', UpgradePage, 'Save update preferences', 'channel', ['releases', 'channel', 'upgrade', 'generations', 'changes', 'files']],
  ['/whm/panel/settings', PanelSettingsPage, 'Save panel settings', 'general', ['general', 'tls', 'tweaks']],
  ['/whm/panel/whmcs', WhmcsPage, 'Save billing settings', 'configuration', ['configuration', 'activity']],
]

it.each(pages)('%s offers an action of one tab in the header only while that tab is open', (route, Page, action, own, tabs) => {
  const { section, page } = findRouteMatch('xwhm', route)!
  for (const tab of tabs) {
    Object.assign(reader, { first: tabs[0], open: tab })
    const html = renderToStaticMarkup(
      <I18nProvider><ToastProvider><Page surface="xwhm" section={section} page={page} /></ToastProvider></I18nProvider>,
    )
    expect(html).toContain('<h1')
    expect([tab, html.includes(action)]).toEqual([tab, tab === own])
  }
})
