import { lazy, type ComponentType } from 'react'
import { HomePage } from './HomePage.tsx'
import { LanguagePage } from './LanguagePage.tsx'
import { ManageTeamPage } from './ManageTeamPage.tsx'
import { PreferencesPage } from './PreferencesPage.tsx'
import { ResourcesPage } from './ResourcesPage.tsx'
import { ServerInfoPage } from './ServerInfoPage.tsx'
import { SiteHealthPage } from './SiteHealthPage.tsx'
import { UserManagerPage } from './UserManagerPage.tsx'
import type { WorkspacePageProps } from './shared.tsx'

export type { WorkspacePageProps } from './shared.tsx'
export {
  HomePage,
  ResourcesPage,
  SiteHealthPage,
  ServerInfoPage,
  PreferencesPage,
  LanguagePage,
  UserManagerPage,
  ManageTeamPage,
}

// Alerts loads on demand, outside the first bundle.
const AlertsPage = lazy(() => import('./AlertsPage.tsx'))

export const generalPages: Record<string, ComponentType<WorkspacePageProps>> = {
  home: HomePage,
  resources: ResourcesPage,
  'site-health': SiteHealthPage,
  alerts: AlertsPage,
  'server-information': ServerInfoPage,
  'account-preferences': PreferencesPage,
  language: LanguagePage,
  'user-manager': UserManagerPage,
  'manage-team': ManageTeamPage,
}
