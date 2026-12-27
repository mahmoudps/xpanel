import { apiDelete, apiGet, apiPost } from '../../../lib/api-client.ts'
import type { JobStarted } from '../../../lib/jobs.ts'
import type {
  DatabaseInsightsResponse,
  DatabaseSnapshotsView,
  DbPrivilege,
  DbSignonTicketResponse,
  DbWebClientId,
  DbWebClientResponse,
  MariaDbMaintenanceReport,
  MariaDbRecord,
  MariaDbUserRecord,
  PostgresWorkspaceResponse,
  RemoteDbAccessResponse,
  SnapshotInterval,
} from './types.ts'

export const ALL_MARIADB_PRIVILEGES: readonly DbPrivilege[] = [
  'ALL PRIVILEGES',
  'SELECT',
  'INSERT',
  'UPDATE',
  'DELETE',
  'CREATE',
  'DROP',
  'INDEX',
  'ALTER',
  'CREATE TEMPORARY TABLES',
  'LOCK TABLES',
  'EXECUTE',
  'CREATE VIEW',
  'SHOW VIEW',
  'CREATE ROUTINE',
  'ALTER ROUTINE',
  'EVENT',
  'TRIGGER',
  'REFERENCES',
]

export const BASIC_MARIADB_PRIVILEGES: readonly DbPrivilege[] = [
  'SELECT',
  'INSERT',
  'UPDATE',
  'DELETE',
  'CREATE',
  'DROP',
  'INDEX',
  'ALTER',
  'REFERENCES',
]

export const MATRIX_OVERVIEW_PRIVILEGES: readonly DbPrivilege[] = [
  'SELECT',
  'INSERT',
  'UPDATE',
  'DELETE',
  'CREATE',
  'ALTER',
]

export const ADVANCED_MARIADB_PRIVILEGES: readonly DbPrivilege[] = ALL_MARIADB_PRIVILEGES.filter(
  p => p !== 'ALL PRIVILEGES' && !BASIC_MARIADB_PRIVILEGES.includes(p),
)

export function countGrantUnits(name: string): number {
  return name.length + (name.match(/_/g)?.length ?? 0)
}

export function validateOwnedSuffix(username: string, rawSuffix: string, engine: 'mariadb' | 'postgresql', isUser = false): string | null {
  // PostgreSQL folds unquoted names to lowercase; MariaDB keeps capitals as cPanel does.
  const clean = engine === 'postgresql' ? rawSuffix.trim().toLowerCase() : rawSuffix.trim()
  if (!clean || !/^[A-Za-z0-9][A-Za-z0-9_]*$/.test(clean)) return 'invalid'
  const full = `${username}_${clean}`
  if (isUser) {
    return full.length > 32 ? 'long' : null
  }
  if (engine === 'postgresql') {
    return full.length > 63 ? 'long' : null
  }
  return countGrantUnits(full) > 64 ? 'long' : null
}

export function hasWildcardOrBroadCidr(input: string): boolean {
  const trimmed = input.trim()
  if (!trimmed) return false
  if (trimmed.includes('%') || trimmed.includes('*')) return true
  const slashIdx = trimmed.indexOf('/')
  if (slashIdx > 0 && !trimmed.includes(':')) {
    const prefix = Number(trimmed.slice(slashIdx + 1))
    if (Number.isInteger(prefix) && prefix < 24) return true
  }
  return false
}

export function isGlobalAnyHostWildcard(input: string): boolean {
  const trimmed = input.trim()
  return trimmed === '%' || trimmed === '*' || trimmed === '0.0.0.0/0' || trimmed === '::/0' || trimmed.endsWith('/0')
}

export function normalizeRemoteHostInput(raw: string): string | null {
  let candidate = raw.trim()
  if (!candidate || candidate.length > 64 || candidate.toLowerCase() === 'localhost') return null
  if (isGlobalAnyHostWildcard(candidate)) return null

  const wildcard = /^((?:[0-9]{1,3}\.){1,3})%$/.exec(candidate)
  if (wildcard?.[1]) {
    const octets = wildcard[1].slice(0, -1).split('.')
    if (octets.some(o => !/^(?:0|[1-9][0-9]{0,2})$/.test(o) || Number(o) > 255)) return null
    candidate = [...octets, ...Array<string>(4 - octets.length).fill('0')].join('.') + '/' + String(octets.length * 8)
  }

  if (candidate.includes(':')) {
    if (candidate.includes('/')) return null
    try {
      const parsed = new URL(`http://[${candidate}]/`)
      if (parsed.hostname !== `[${candidate.toLowerCase()}]` && !parsed.hostname.startsWith('[')) return null
      candidate = parsed.hostname.slice(1, -1)
      const mapped = /^::ffff:([a-f0-9]{1,4}):([a-f0-9]{1,4})$/.exec(candidate)
      if (mapped?.[1] && mapped[2]) {
        const ip = parseInt(mapped[1], 16) * 65536 + parseInt(mapped[2], 16)
        candidate = [24, 16, 8, 0].map(shift => String(Math.floor(ip / 2 ** shift) % 256)).join('.')
      } else {
        return candidate
      }
    } catch {
      return null
    }
  }

  if (candidate.endsWith('/32')) candidate = candidate.slice(0, -3)
  const parts = candidate.split('/')
  if (parts.length > 2) return null
  const octets = parts[0]?.split('.') ?? []
  if (octets.length !== 4 || octets.some(o => !/^(?:0|[1-9][0-9]{0,2})$/.test(o) || Number(o) > 255)) return null
  if (parts.length === 1) return candidate
  const prefixStr = parts[1] ?? ''
  if (!/^(?:[1-9]|[12][0-9]|3[01])$/.test(prefixStr)) return null
  const prefix = Number(prefixStr)
  const ip = octets.reduce((acc, oct) => acc * 256 + Number(oct), 0)
  const blockSize = 2 ** (32 - prefix)
  if (ip % blockSize !== 0) return null
  return candidate
}

// ---- MariaDB APIs ----------------------------------------------------------

export async function fetchMariaDbWorkspace(accountId?: string): Promise<{
  readonly accountId: string
  readonly databases: readonly MariaDbRecord[]
  readonly users: readonly MariaDbUserRecord[]
}> {
  const dbPath = '/api/databases?includeTrashed=true'
  const dbRes = await apiGet<{ context?: { accountId: string }; databases: readonly MariaDbRecord[] }>(dbPath)
  const resolvedAccountId = dbRes.context?.accountId ?? accountId ?? ''
  const userPath = resolvedAccountId
    ? `/api/databases/users${dbRes.context ? '' : `?accountId=${encodeURIComponent(resolvedAccountId)}`}`
    : '/api/databases/users'
  const userRes = await apiGet<{ users: readonly MariaDbUserRecord[] }>(userPath)
  return {
    accountId: resolvedAccountId,
    databases: dbRes.databases.filter(db => db.engine === 'mariadb'),
    users: userRes.users,
  }
}

export async function createMariaDbDatabase(name: string): Promise<MariaDbRecord> {
  const res = await apiPost<{ database: MariaDbRecord }>('/api/databases', { name })
  return res.database
}

export async function trashMariaDbDatabase(id: string, expectedTrashedAt: string | null): Promise<void> {
  await apiPost(`/api/databases/${encodeURIComponent(id)}/trash`, { expectedTrashedAt })
}

export async function restoreMariaDbDatabase(id: string, expectedTrashedAt: string): Promise<void> {
  await apiPost(`/api/databases/${encodeURIComponent(id)}/restore`, { expectedTrashedAt })
}

export async function purgeMariaDbDatabase(id: string): Promise<void> {
  await apiDelete(`/api/databases/${encodeURIComponent(id)}`)
}

export async function renameMariaDbDatabase(id: string, name: string): Promise<void> {
  await apiPost(`/api/databases/${encodeURIComponent(id)}/rename`, { name })
}

/** Starts the import; with `snapshot`, the database is copied first and nothing loads without that copy. */
export async function importMariaDbDump(id: string, path: string, snapshot: boolean): Promise<JobStarted> {
  return apiPost<JobStarted>(`/api/databases/${encodeURIComponent(id)}/import`, { path, snapshot })
}

export async function runMariaDbMaintenance(
  accountId: string,
  database: string,
  operation: 'check' | 'repair',
): Promise<MariaDbMaintenanceReport> {
  return apiPost<MariaDbMaintenanceReport>(
    `/api/databases/${encodeURIComponent(accountId)}/maintenance`,
    { database, engine: 'mariadb', operation },
  )
}

export async function createMariaDbUser(payload: {
  readonly name: string
  readonly password: string
  readonly databaseId?: string
  readonly privileges?: readonly string[]
}): Promise<MariaDbUserRecord> {
  const body = payload.databaseId
    ? { name: payload.name, password: payload.password, databaseId: payload.databaseId, privileges: payload.privileges ?? ['SELECT', 'INSERT', 'UPDATE', 'DELETE'] }
    : { name: payload.name, password: payload.password }
  const res = await apiPost<{ databaseUser: MariaDbUserRecord }>('/api/databases/users', body)
  return res.databaseUser
}

export async function resetMariaDbUserPassword(userId: string, password: string): Promise<void> {
  await apiPost(`/api/databases/users/${encodeURIComponent(userId)}/password`, { password })
}

export async function deleteMariaDbUser(userId: string): Promise<void> {
  await apiDelete(`/api/databases/users/${encodeURIComponent(userId)}`)
}

export async function saveMariaDbUserGrant(
  userId: string,
  databaseId: string,
  privileges: readonly string[],
  expectedPrivileges: readonly string[] | null,
): Promise<void> {
  await apiPost(`/api/databases/users/${encodeURIComponent(userId)}/grants`, {
    databaseId,
    privileges: [...privileges],
    expectedPrivileges: expectedPrivileges ? [...expectedPrivileges] : null,
  })
}

// ---- PostgreSQL APIs -------------------------------------------------------

const PG_BASE = '/api/account/database-engines/postgresql'

export async function fetchPostgresWorkspace(): Promise<PostgresWorkspaceResponse> {
  return apiGet<PostgresWorkspaceResponse>(PG_BASE)
}

export async function createPostgresDatabase(name: string, owner: string): Promise<void> {
  await apiPost(`${PG_BASE}/databases`, { name, owner })
}

export async function trashPostgresDatabase(id: string, expectedTrashedAt: string | null): Promise<void> {
  await apiPost(`${PG_BASE}/databases/${encodeURIComponent(id)}/trash`, { expectedTrashedAt })
}

export async function restorePostgresDatabase(id: string, expectedTrashedAt: string): Promise<void> {
  await apiPost(`${PG_BASE}/databases/${encodeURIComponent(id)}/restore`, { expectedTrashedAt })
}

export async function purgePostgresDatabase(id: string): Promise<void> {
  await apiDelete(`${PG_BASE}/databases/${encodeURIComponent(id)}`)
}

export async function createPostgresUser(name: string, password: string): Promise<void> {
  await apiPost(`${PG_BASE}/users`, { name, password })
}

export async function resetPostgresUserPassword(id: string, password: string): Promise<void> {
  await apiPost(`${PG_BASE}/users/${encodeURIComponent(id)}/password`, { password })
}

export async function deletePostgresUser(id: string): Promise<void> {
  await apiDelete(`${PG_BASE}/users/${encodeURIComponent(id)}`)
}

// ---- Snapshots of a database of either engine -------------------------------

export async function fetchDatabaseSnapshots(databaseId: string, signal?: AbortSignal): Promise<DatabaseSnapshotsView> {
  return apiGet<DatabaseSnapshotsView>(`/api/account/database-snapshots?databaseId=${encodeURIComponent(databaseId)}`, { signal })
}

export async function takeDatabaseSnapshot(databaseId: string, label: string): Promise<JobStarted> {
  return apiPost<JobStarted>('/api/account/database-snapshots', { op: 'create', databaseId, label })
}

export async function restoreDatabaseSnapshot(databaseId: string, id: string): Promise<JobStarted> {
  return apiPost<JobStarted>('/api/account/database-snapshots', { op: 'restore', databaseId, id })
}

export async function deleteDatabaseSnapshot(databaseId: string, id: string): Promise<void> {
  await apiPost<{ deleted: number }>('/api/account/database-snapshots', { op: 'delete', databaseId, ids: [id] })
}

export async function scheduleDatabaseSnapshots(databaseId: string, every: SnapshotInterval | 'off', keep: number): Promise<void> {
  await apiPost<Pick<DatabaseSnapshotsView, 'schedule'>>('/api/account/database-snapshots', { op: 'schedule', databaseId, every, keep })
}

// ---- Insights API ----------------------------------------------------------

export async function fetchDatabaseInsights(): Promise<DatabaseInsightsResponse> {
  return apiGet<DatabaseInsightsResponse>('/api/account/database-insights')
}

// ---- Remote Database Access APIs -------------------------------------------

export async function fetchRemoteDbAccess(): Promise<RemoteDbAccessResponse> {
  return apiGet<RemoteDbAccessResponse>('/api/account/database-remote-access')
}

export async function mutateRemoteDbAccess(
  body:
    | { readonly action: 'add'; readonly expectedRevision: string; readonly host: string; readonly comment: string }
    | { readonly action: 'edit'; readonly expectedRevision: string; readonly host: string; readonly replacement: string; readonly comment: string }
    | { readonly action: 'remove'; readonly expectedRevision: string; readonly host: string },
): Promise<RemoteDbAccessResponse> {
  return apiPost<RemoteDbAccessResponse>('/api/account/database-remote-access', body)
}

// ---- phpMyAdmin / phpPgAdmin APIs ------------------------------------------

export async function fetchDbWebClient(client: DbWebClientId): Promise<DbWebClientResponse> {
  return apiGet<DbWebClientResponse>(`/api/account/database-engines/${client}`)
}

export async function requestDbWebClientSignon(client: DbWebClientId): Promise<DbSignonTicketResponse> {
  return apiPost<DbSignonTicketResponse>(`/api/account/database-engines/${client}/sign-on`, {})
}
