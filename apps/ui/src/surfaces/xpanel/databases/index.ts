import type { ComponentType } from 'react'
import { DatabaseInsightsPage } from './DatabaseInsightsPage.tsx'
import { PhpMyAdminPage, PhpPgAdminPage } from './DbWebClientPage.tsx'
import { MariaDbPage } from './MariaDbPage.tsx'
import { PostgreSqlPage } from './PostgreSqlPage.tsx'
import { RemoteDatabaseAccessPage } from './RemoteDatabaseAccessPage.tsx'
import type { WorkspacePageProps } from './types.ts'

export type { WorkspacePageProps } from './types.ts'

export const databasePages: Record<string, ComponentType<WorkspacePageProps>> = {
  phpmyadmin: PhpMyAdminPage,
  mariadb: MariaDbPage,
  'database-insights': DatabaseInsightsPage,
  'remote-database-access': RemoteDatabaseAccessPage,
  postgresql: PostgreSqlPage,
  phppgadmin: PhpPgAdminPage,
}
