import { lazy, type ComponentType } from 'react'
import { AddonServicesPage, SystemUpdatesPage } from './addon-updates-pages.tsx'
import { DatabaseServersPage, DatabaseTuningPage, PhpMyAdminPage } from './db-admin-pages.tsx'
import { DatabaseUpgradePage, MongodbPage, RedisPage } from './db-engine-pages.tsx'
import { DatabaseProcessesPage, DatabaseUsersPage, DatabasesPage } from './db-overview-pages.tsx'
import { ApplicationDeploymentsPage, ApplicationProjectsPage, ComposerPage } from './project-pages.tsx'
import type { WorkspacePageProps } from './shared.tsx'
import {
  AppRuntimesPage,
  ModuleInstallersPage,
  SoftwareCatalogPage,
} from './software-center-pages.tsx'

// Load the large container and PHP pages only when requested.
const ContainerEnginePage = lazy(async () => ({ default: (await import('./container-pages.tsx')).ContainerEnginePage }))
const ContainersPage = lazy(async () => ({ default: (await import('./container-pages.tsx')).ContainersPage }))
const DatabaseUsePage = lazy(() => import('./DatabaseUsePage.tsx'))
const SiteSoftwarePage = lazy(async () => ({ default: (await import('./SiteSoftwarePage.tsx')).SiteSoftwarePage }))
const PhpPage = lazy(async () => ({ default: (await import('./php-page.tsx')).PhpPage }))

export type { WorkspacePageProps } from './shared.tsx'
export {
  AddonServicesPage,
  AppRuntimesPage,
  ApplicationDeploymentsPage,
  ApplicationProjectsPage,
  ComposerPage,
  ContainerEnginePage,
  ContainersPage,
  DatabaseProcessesPage,
  DatabaseServersPage,
  DatabaseTuningPage,
  DatabaseUpgradePage,
  DatabaseUsersPage,
  DatabasesPage,
  ModuleInstallersPage,
  MongodbPage,
  PhpMyAdminPage,
  PhpPage,
  RedisPage,
  SiteSoftwarePage,
  SoftwareCatalogPage,
  SystemUpdatesPage,
}

export const whmDbSoftwarePages: Record<string, ComponentType<WorkspacePageProps>> = {
  databases: DatabasesPage,
  'database-users': DatabaseUsersPage,
  phpmyadmin: PhpMyAdminPage,
  'database-tuning': DatabaseTuningPage,
  'database-processes': DatabaseProcessesPage,
  'database-use': DatabaseUsePage,
  'database-servers': DatabaseServersPage,
  'database-upgrade': DatabaseUpgradePage,
  redis: RedisPage,
  mongodb: MongodbPage,
  php: PhpPage,
  'app-runtimes': AppRuntimesPage,
  'software-catalog': SoftwareCatalogPage,
  'site-software': SiteSoftwarePage,
  'module-installers': ModuleInstallersPage,
  'addon-services': AddonServicesPage,
  containers: ContainersPage,
  'container-engine': ContainerEnginePage,
  'system-updates': SystemUpdatesPage,
  'application-deployments': ApplicationDeploymentsPage,
  'application-projects': ApplicationProjectsPage,
  composer: ComposerPage,
}
