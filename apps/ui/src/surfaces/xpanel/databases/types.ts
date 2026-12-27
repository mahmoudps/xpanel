import type { WorkspaceViewProps } from '../../WorkspaceView.tsx'

export type WorkspacePageProps = WorkspaceViewProps

export type DbEngineKind = 'mariadb' | 'postgresql'

export type DbPrivilege =
  | 'ALL PRIVILEGES'
  | 'SELECT'
  | 'INSERT'
  | 'UPDATE'
  | 'DELETE'
  | 'CREATE'
  | 'DROP'
  | 'INDEX'
  | 'ALTER'
  | 'CREATE TEMPORARY TABLES'
  | 'LOCK TABLES'
  | 'EXECUTE'
  | 'CREATE VIEW'
  | 'SHOW VIEW'
  | 'CREATE ROUTINE'
  | 'ALTER ROUTINE'
  | 'EVENT'
  | 'TRIGGER'
  | 'REFERENCES'

export interface MariaDbRecord {
  readonly id: string
  readonly accountId: string
  readonly engine: 'mariadb' | 'postgresql'
  readonly name: string
  readonly trashedAt: string | null
}

export type SnapshotInterval = 'daily' | 'weekly'

export interface DatabaseSnapshot {
  readonly id: string
  readonly createdAt: string
  readonly label: string | null
  readonly reason: 'manual' | 'schedule' | 'import'
  readonly bytes: number
}

export interface DatabaseSnapshotsView {
  readonly databaseId: string
  readonly name: string
  readonly schedule: { readonly every: SnapshotInterval; readonly keep: number } | null
  /** Why the schedule's last run took no snapshot; null once one was taken. */
  readonly lastFailure: { readonly at: string; readonly message: string } | null
  readonly maxManual: number
  /** Other backup work of the account runs, so nothing else can start. */
  readonly busy: boolean
  readonly snapshots: readonly DatabaseSnapshot[]
}

export interface MariaDbGrant {
  readonly databaseId: string
  readonly privileges: readonly string[]
}

export interface MariaDbUserRecord {
  readonly id: string
  readonly name: string
  readonly grants: readonly MariaDbGrant[]
}

export interface MariaDbMaintenanceTableResult {
  readonly name: string
  readonly engine: string | null
  readonly result: 'ok' | 'repaired' | 'corrupt' | 'not-supported' | 'failed'
  readonly message: string | null
}

export interface MariaDbMaintenanceReport {
  readonly database: string
  readonly action: 'check' | 'repair'
  readonly observedAt: string
  readonly tables: readonly MariaDbMaintenanceTableResult[]
}

export interface PostgresLiveDatabase {
  readonly name: string
  readonly owner: string
  /** Null when PostgreSQL did not report a size. */
  readonly sizeBytes: number | null
}

export interface PostgresLiveRole {
  readonly name: string
  readonly canLogin: boolean
}

export interface PostgresSavedDatabase {
  readonly id: string
  readonly name: string
  readonly owner: string
  readonly trashedAt: string | null
}

export interface PostgresSavedUser {
  readonly id: string
  readonly name: string
}

export interface PostgresWorkspaceResponse {
  readonly context?: { readonly accountId: string; readonly username: string }
  readonly observedAt?: string
  readonly state?: 'read' | 'not-installed' | 'stopped' | 'unavailable'
  readonly version?: string | null
  readonly databases?: readonly (PostgresLiveDatabase | PostgresSavedDatabase)[]
  readonly roles?: readonly PostgresLiveRole[]
  readonly users?: readonly PostgresSavedUser[]
  readonly provisioning?: 'available' | 'unavailable'
  readonly saved?: {
    readonly databases?: readonly PostgresSavedDatabase[]
    readonly users?: readonly PostgresSavedUser[]
    readonly limit?: { readonly used: number; readonly max: number | null }
  }
}

export interface DatabaseInsightsTableRow {
  readonly name: string
  readonly engine: string | null
  readonly rows: number | null
  readonly dataBytes: number | null
  readonly indexBytes: number | null
  readonly freeBytes: number | null
}

export type DatabaseInsightsEngine = 'mariadb' | 'postgresql'

export interface DatabaseInsightsDatabaseRow {
  readonly name: string
  readonly engine: DatabaseInsightsEngine
  readonly server: 'present' | 'absent' | null
  readonly characterSet: string | null
  readonly collation: string | null
  readonly tables: number | null
  readonly dataBytes: number | null
  readonly indexBytes: number | null
  readonly freeBytes: number | null
  readonly largestTables: readonly DatabaseInsightsTableRow[] | null
}

export interface DatabaseInsightsUserRow {
  readonly name: string
  readonly engine: DatabaseInsightsEngine
  readonly server: 'present' | 'absent' | null
  readonly hosts: number | null
}

export interface DatabaseInsightsResponse {
  readonly context: { readonly accountId: string; readonly username: string }
  readonly state: 'read' | 'partial' | 'unavailable'
  readonly observedAt: string
  readonly limits: {
    readonly maxDatabases: number
    readonly maxUsers: number
    readonly tablesPerDatabase: number
  }
  readonly omitted: {
    readonly databases: number
    readonly users: number
  }
  readonly databases: readonly DatabaseInsightsDatabaseRow[]
  readonly users: readonly DatabaseInsightsUserRow[]
}

export interface RemoteDbAccessEntry {
  readonly host: string
  readonly comment: string
  readonly createdAt: string
}

export interface RemoteDbAccessResponse {
  readonly context: { readonly accountId: string; readonly username: string }
  readonly revision: string
  readonly entries: readonly RemoteDbAccessEntry[]
  readonly limit: number
  readonly users: number
  readonly databases: number
  readonly capability: {
    readonly canChange: boolean
    readonly reason: 'qualified' | 'native_provider_unavailable' | 'native_drift'
  }
  readonly application: {
    readonly status: 'read' | 'applied'
    readonly nativeQualified: boolean
  }
}

export type DbWebClientId = 'phpmyadmin' | 'phppgadmin'

export interface DbWebClientResponse {
  readonly context?: { readonly accountId: string; readonly username: string }
  readonly accountId?: string
  readonly client?: DbWebClientId
  readonly available?: boolean
  readonly sso?: boolean
  readonly installed?: boolean | null
  readonly signon?: {
    readonly state: 'ready' | 'not-installed' | 'no-package' | 'not-configured' | 'unavailable'
    readonly reason?: string | null
  }
  readonly postgresql?: boolean | null
  readonly databases?: number | null
  readonly ticketSeconds?: number
  readonly sessionSeconds?: number
}

export interface DbSignonTicketResponse {
  readonly client?: DbWebClientId
  readonly action?: string
  readonly ticket?: string
  readonly expiresAt?: string
  readonly sessionExpiresAt?: string
  readonly ok?: boolean
  readonly op?: string
  readonly data?: {
    readonly action?: string
    readonly ticket?: string
  }
}
