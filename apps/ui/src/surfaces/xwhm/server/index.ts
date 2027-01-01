import { lazy, type ComponentType } from 'react'
import ApiTokensPage from './ApiTokensPage.tsx'
import BackupsPage from './BackupsPage.tsx'
import BrandingPage from './BrandingPage.tsx'
import ConvertAddonPage from './ConvertAddonPage.tsx'
import DeveloperToolsPage from './DeveloperToolsPage.tsx'
import FileSharingPage from './FileSharingPage.tsx'
import IpAddressesPage from './IpAddressesPage.tsx'
import LanguagesPage from './LanguagesPage.tsx'
import MyPreferencesPage from './MyPreferencesPage.tsx'
import NetworkingPage from './NetworkingPage.tsx'
import PanelDataPage from './PanelDataPage.tsx'
import PanelSettingsPage from './PanelSettingsPage.tsx'
import ServerRolePage from './ServerRolePage.tsx'
import ServerTuningPage from './ServerTuningPage.tsx'
import SetupServerPage from './SetupServerPage.tsx'
import TerminalPage from './TerminalPage.tsx'
import TrustedProxiesPage from './TrustedProxiesPage.tsx'
import WhmcsPage from './WhmcsPage.tsx'
import type { WorkspacePageProps } from './shared.tsx'

// Load the large workflows only when requested.
const NotificationsPage = lazy(() => import('./NotificationsPage.tsx'))
const AssistantPage = lazy(() => import('./AssistantPage.tsx'))
const RecoveryPage = lazy(() => import('./RecoveryPage.tsx'))
const StandbyPage = lazy(() => import('./StandbyPage.tsx'))
const RestoreAccountsPage = lazy(() => import('./RestoreAccountsPage.tsx'))
const RestoreFilesPage = lazy(() => import('./RestoreFilesPage.tsx'))
const TransferToolPage = lazy(() => import('./TransferToolPage.tsx'))
const MoveServerPage = lazy(() => import('./MoveServerPage.tsx'))
const ServerMigrationPage = lazy(() => import('./ServerMigrationPage.tsx'))
const BackupDestinationsPage = lazy(() => import('./BackupDestinationsPage.tsx'))
const ScheduledTasksPage = lazy(() => import('./ScheduledTasksPage.tsx'))
const ServerNodesPage = lazy(() => import('./ServerNodesPage.tsx'))
const UpgradePage = lazy(() => import('./UpgradePage.tsx'))
const IntegrationsPage = lazy(() => import('./IntegrationsPage.tsx'))

export type { WorkspacePageProps } from './shared.tsx'

export {
  ApiTokensPage,
  AssistantPage,
  BackupDestinationsPage,
  BackupsPage,
  BrandingPage,
  ConvertAddonPage,
  DeveloperToolsPage,
  FileSharingPage,
  IntegrationsPage,
  IpAddressesPage,
  LanguagesPage,
  MoveServerPage,
  MyPreferencesPage,
  NetworkingPage,
  NotificationsPage,
  PanelDataPage,
  PanelSettingsPage,
  RecoveryPage,
  RestoreAccountsPage,
  RestoreFilesPage,
  ScheduledTasksPage,
  ServerMigrationPage,
  ServerNodesPage,
  ServerRolePage,
  ServerTuningPage,
  SetupServerPage,
  StandbyPage,
  TerminalPage,
  TrustedProxiesPage,
  UpgradePage,
  WhmcsPage,
}

export const whmServerPanelPages: Record<string, ComponentType<WorkspacePageProps>> = {
  // Backups & Transfers (10)
  backups: BackupsPage,
  'backup-destinations': BackupDestinationsPage,
  'restore-accounts': RestoreAccountsPage,
  'restore-files': RestoreFilesPage,
  recovery: RecoveryPage,
  'transfer-tool': TransferToolPage,
  'move-server': MoveServerPage,
  'convert-addon': ConvertAddonPage,
  'server-migration': ServerMigrationPage,
  standby: StandbyPage,

  // Server (11)
  terminal: TerminalPage,
  'file-sharing': FileSharingPage,
  setup: SetupServerPage,
  networking: NetworkingPage,
  'ip-addresses': IpAddressesPage,
  'trusted-proxies': TrustedProxiesPage,
  'scheduled-tasks': ScheduledTasksPage,
  'server-nodes': ServerNodesPage,
  'server-role': ServerRolePage,
  'server-tuning': ServerTuningPage,
  'server-assistant': AssistantPage,
  upgrade: UpgradePage,

  // Panel (10)
  'panel-settings': PanelSettingsPage,
  'panel-data': PanelDataPage,
  branding: BrandingPage,
  languages: LanguagesPage,
  notifications: NotificationsPage,
  integrations: IntegrationsPage,
  whmcs: WhmcsPage,
  'api-tokens': ApiTokensPage,
  'developer-tools': DeveloperToolsPage,
  'my-preferences': MyPreferencesPage,
}
