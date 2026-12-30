import { RefreshCw } from 'lucide-react'
import { useCallback, useMemo, useState } from 'react'
import { Bdi } from '../../../components/Bdi.tsx'
import { DataTable, type DataTableColumn } from '../../../components/DataTable.tsx'
import { ErrorState } from '../../../components/ErrorState.tsx'
import { LiveReadState } from '../../../components/LiveReadState.tsx'
import { PageHeader } from '../../../components/PageHeader.tsx'
import { Select } from '../../../components/Select.tsx'
import { Skeleton, TableSkeleton } from '../../../components/Skeleton.tsx'
import { StatStrip, type StatItem } from '../../../components/StatStrip.tsx'
import { StatusBadge } from '../../../components/StatusBadge.tsx'
import { Tabs, type TabItem } from '../../../components/Tabs.tsx'
import { apiGet, ApiError } from '../../../lib/api-client.ts'
import { formatBytes, formatDateTime, formatNumber } from '../../../lib/formatters.ts'
import { useLiveResource } from '../../../lib/live-resource.ts'
import type { CapabilityState } from '../../../lib/types.ts'
import { fetchDatabaseInsights } from './api.ts'
import { SlowQueries, type SlowQueriesView } from './SlowQueries.tsx'
import type {
  DatabaseInsightsDatabaseRow,
  DatabaseInsightsTableRow,
  DatabaseInsightsUserRow,
  WorkspacePageProps,
} from './types.ts'
import { useI18n } from '../../../lib/i18n.tsx'
import './messages.ts'

const readSlow = (signal: AbortSignal) => apiGet<SlowQueriesView>('/api/account/slow-queries', { signal })

const ENGINE_LABELS = { mariadb: 'MariaDB', postgresql: 'PostgreSQL' } as const

/** A MariaDB and a PostgreSQL database can have the same name. */
const rowKey = (row: DatabaseInsightsDatabaseRow | DatabaseInsightsUserRow) => `${row.engine}:${row.name}`

const engineColumn = <Row extends DatabaseInsightsDatabaseRow | DatabaseInsightsUserRow>(header: string): DataTableColumn<Row> => ({
  id: 'engine',
  header,
  sortValue: row => row.engine,
  cell: row => <Bdi>{ENGINE_LABELS[row.engine]}</Bdi>,
})

export function DatabaseInsightsPage({ surface, section, page }: WorkspacePageProps) {
  const { locale, t, tPage, tSection } = useI18n()
  const pageTitle = tPage(surface, page.id, page.name)
  const sectionTitle = tSection(surface, section.id, section.name)

  const [activeTab, setActiveTab] = useState<'tables' | 'databases' | 'users' | 'slow'>('tables')
  const [pickedDb, setPickedDb] = useState('')

  const { data: insights, loading, error: loadError, reload: loadInsights } = useLiveResource(
    () => fetchDatabaseInsights(),
  )
  const error = useMemo(
    () =>
      loadError
        ? {
            message: loadError instanceof ApiError ? loadError.message : t('states.errorDefaultBody'),
            unknownOutcome: loadError instanceof ApiError ? loadError.unknownOutcome : false,
          }
        : null,
    [loadError, t],
  )

  const capabilityState: CapabilityState = useMemo(() => {
    if (!insights) return error ? 'unavailable' : (page.disposition ?? 'verified')
    if (insights.state === 'read') return 'verified'
    if (insights.state === 'partial') return 'host-gated'
    return 'unavailable'
  }, [insights, error, page.disposition])

  const presentDatabases = useMemo(
    () => (insights?.databases ?? []).filter(d => d.server === 'present'),
    [insights],
  )

  const selectedDatabase = useMemo(
    () => presentDatabases.find(d => rowKey(d) === pickedDb) ?? presentDatabases[0] ?? null,
    [presentDatabases, pickedDb],
  )

  const stats = useMemo<StatItem[]>(() => {
    if (!insights) {
      return [
        { id: 'databases', label: t('xpanelDatabases.common.databases'), value: '—' },
        { id: 'size', label: t('xpanelDatabases.insights.totalSize'), value: '—' },
        { id: 'tables', label: t('xpanelDatabases.insights.totalTables'), value: '—' },
        { id: 'users', label: t('xpanelDatabases.common.users'), value: '—' },
      ]
    }
    const allSizesKnown = insights.databases.every(
      row => row.server === 'absent' || (row.dataBytes !== null && row.indexBytes !== null && row.tables !== null),
    )
    const totalBytes = allSizesKnown
      ? presentDatabases.reduce((sum, row) => sum + (row.dataBytes ?? 0) + (row.indexBytes ?? 0), 0)
      : null
    const totalTables = allSizesKnown
      ? presentDatabases.reduce((sum, row) => sum + (row.tables ?? 0), 0)
      : null
    const absentCount = insights.databases.filter(d => d.server === 'absent').length

    return [
      {
        id: 'databases',
        label: t('xpanelDatabases.common.databases'),
        value: formatNumber(insights.databases.length, locale),
        ...(absentCount > 0
          ? { badge: { tone: 'warn' as const, label: `${formatNumber(absentCount, locale)} ${t('xpanelDatabases.common.absent')}` } }
          : {}),
      },
      {
        id: 'size',
        label: t('xpanelDatabases.insights.totalSize'),
        value: totalBytes === null ? t('common.unavailable') : formatBytes(totalBytes, locale),
      },
      {
        id: 'tables',
        label: t('xpanelDatabases.insights.totalTables'),
        value: totalTables === null ? t('common.unavailable') : formatNumber(totalTables, locale),
      },
      {
        id: 'users',
        label: t('xpanelDatabases.common.users'),
        value: formatNumber(insights.users.length, locale),
        helper: (
          <span className="tabular-nums">
            <Bdi>{formatDateTime(insights.observedAt, locale)}</Bdi>
          </span>
        ),
      },
    ]
  }, [insights, locale, presentDatabases, t])

  const renderServerBadge = useCallback((state: 'present' | 'absent' | null) => {
    if (state === 'present') return <StatusBadge tone="ok" label={t('xpanelDatabases.common.present')} />
    if (state === 'absent') return <StatusBadge tone="bad" label={t('xpanelDatabases.common.absent')} />
    return <StatusBadge tone="neutral" label={t('common.unavailable')} />
  }, [t])

  const tableColumns = useMemo<DataTableColumn<DatabaseInsightsTableRow>[]>(() => [
    {
      id: 'name',
      header: t('xpanelDatabases.common.tables'),
      sortValue: row => row.name,
      mobileRole: 'primary',
      cell: row => (
        <span className="font-mono font-medium text-text">
          <Bdi>{row.name}</Bdi>
        </span>
      ),
    },
    {
      id: 'engine',
      header: t('xpanelDatabases.common.engine'),
      sortValue: row => row.engine ?? '',
      mobileRole: 'secondary',
      cell: row => (
        <span className="font-mono text-text-2">
          <Bdi>{row.engine ?? '—'}</Bdi>
        </span>
      ),
    },
    {
      id: 'rows',
      header: t('xpanelDatabases.common.rows'),
      numeric: true,
      sortValue: row => row.rows ?? -1,
      mobileRole: 'metric',
      cell: row => (
        <span className="tabular-nums">
          {row.rows === null ? '—' : formatNumber(row.rows, locale)}
        </span>
      ),
    },
    {
      id: 'data',
      header: t('xpanelDatabases.common.data'),
      numeric: true,
      sortValue: row => row.dataBytes ?? -1,
      cell: row => (
        <span className="tabular-nums text-text-2">
          {row.dataBytes === null ? '—' : formatBytes(row.dataBytes, locale)}
        </span>
      ),
    },
    {
      id: 'indexes',
      header: t('xpanelDatabases.common.indexes'),
      numeric: true,
      sortValue: row => row.indexBytes ?? -1,
      cell: row => (
        <span className="tabular-nums text-text-2">
          {row.indexBytes === null ? '—' : formatBytes(row.indexBytes, locale)}
        </span>
      ),
    },
    {
      id: 'free',
      header: t('xpanelDatabases.common.freeSpace'),
      numeric: true,
      sortValue: row => row.freeBytes ?? -1,
      cell: row => (
        <span className="tabular-nums text-text-2">
          {row.freeBytes === null ? '—' : formatBytes(row.freeBytes, locale)}
        </span>
      ),
    },
    {
      id: 'diagnostic',
      header: t('xpanelDatabases.common.status'),
      cell: (row) => {
        if (
          row.freeBytes !== null &&
          row.dataBytes !== null &&
          row.freeBytes > 10 * 1024 * 1024 &&
          row.freeBytes > row.dataBytes * 0.25
        ) {
          return <StatusBadge tone="warn" label={t('xpanelDatabases.insights.tableDiagHighFree')} />
        }
        if (
          row.indexBytes !== null &&
          row.dataBytes !== null &&
          row.indexBytes > row.dataBytes &&
          row.indexBytes > 1024 * 1024
        ) {
          return <StatusBadge tone="info" label={t('xpanelDatabases.insights.tableDiagIndexHeavy')} />
        }
        return <StatusBadge tone="ok" label={t('xpanelDatabases.insights.tableDiagHealthy')} />
      },
    },
  ], [locale, t])

  const databaseColumns = useMemo<DataTableColumn<DatabaseInsightsDatabaseRow>[]>(() => [
    {
      id: 'name',
      header: t('xpanelDatabases.common.database'),
      sortValue: row => row.name,
      mobileRole: 'primary',
      cell: row => (
        <span className="font-mono font-medium text-text">
          <Bdi>{row.name}</Bdi>
        </span>
      ),
    },
    engineColumn(t('xpanelDatabases.common.engine')),
    {
      id: 'server',
      header: t('xpanelDatabases.common.status'),
      mobileRole: 'secondary',
      cell: row => renderServerBadge(row.server),
    },
    {
      id: 'tables',
      header: t('xpanelDatabases.common.tables'),
      numeric: true,
      sortValue: row => row.tables ?? -1,
      mobileRole: 'metric',
      cell: row => <span className="tabular-nums">{row.tables === null ? '—' : formatNumber(row.tables, locale)}</span>,
    },
    {
      id: 'data',
      header: t('xpanelDatabases.common.data'),
      numeric: true,
      sortValue: row => row.dataBytes ?? -1,
      cell: row => <span className="tabular-nums text-text-2">{row.dataBytes === null ? '—' : formatBytes(row.dataBytes, locale)}</span>,
    },
    {
      id: 'indexes',
      header: t('xpanelDatabases.common.indexes'),
      numeric: true,
      sortValue: row => row.indexBytes ?? -1,
      cell: row => <span className="tabular-nums text-text-2">{row.indexBytes === null ? '—' : formatBytes(row.indexBytes, locale)}</span>,
    },
    {
      id: 'free',
      header: t('xpanelDatabases.common.freeSpace'),
      numeric: true,
      sortValue: row => row.freeBytes ?? -1,
      cell: row => <span className="tabular-nums text-text-2">{row.freeBytes === null ? '—' : formatBytes(row.freeBytes, locale)}</span>,
    },
    {
      id: 'collation',
      header: t('xpanelDatabases.common.collation'),
      cell: row => (
        <span className="font-mono text-[13px] text-text-2">
          <Bdi>{row.collation ?? '—'}</Bdi>
        </span>
      ),
    },
  ], [locale, renderServerBadge, t])

  const userColumns = useMemo<DataTableColumn<DatabaseInsightsUserRow>[]>(() => [
    {
      id: 'name',
      header: t('xpanelDatabases.common.user'),
      sortValue: row => row.name,
      mobileRole: 'primary',
      cell: row => (
        <span className="font-mono font-medium text-text">
          <Bdi>{row.name}</Bdi>
        </span>
      ),
    },
    engineColumn(t('xpanelDatabases.common.engine')),
    {
      id: 'server',
      header: t('xpanelDatabases.common.status'),
      mobileRole: 'secondary',
      cell: row => renderServerBadge(row.server),
    },
    {
      id: 'hosts',
      header: t('xpanelDatabases.insights.hostEntries'),
      numeric: true,
      sortValue: row => row.hosts ?? -1,
      mobileRole: 'metric',
      cell: row => <span className="tabular-nums">{row.hosts === null ? '—' : formatNumber(row.hosts, locale)}</span>,
    },
  ], [locale, renderServerBadge, t])

  const tabItems: TabItem[] = [
    {
      value: 'tables',
      label: t('xpanelDatabases.tabs.tables'),
      content: (
        <DataTable
          rows={selectedDatabase?.largestTables ?? []}
          columns={tableColumns}
          getRowId={row => row.name}
          getRowLabel={row => row.name}
          searchPlaceholder={t('xpanelDatabases.common.searchTables')}
          searchMatcher={(row, q) =>
            row.name.toLowerCase().includes(q) || (row.engine?.toLowerCase().includes(q) ?? false)
          }
          toolbarExtra={
            <div className="min-w-[220px]">
              <Select
                value={selectedDatabase ? rowKey(selectedDatabase) : '__none__'}
                onValueChange={setPickedDb}
                ariaLabel={t('xpanelDatabases.insights.selectDatabase')}
                disabled={presentDatabases.length === 0}
                options={
                  presentDatabases.length > 0
                    ? presentDatabases.map(db => ({ value: rowKey(db), label: `${db.name} (${ENGINE_LABELS[db.engine]})` }))
                    : [{ value: '__none__', label: t('xpanelDatabases.insights.noPresentDbs') }]
                }
              />
            </div>
          }
          emptyTitle={
            selectedDatabase && selectedDatabase.largestTables === null
              ? t('xpanelDatabases.insights.tablesUnreadable')
              : t('xpanelDatabases.insights.noTablesTitle')
          }
          emptyDescription={t('xpanelDatabases.insights.noTablesDesc')}
        />
      ),
    },
    {
      value: 'databases',
      label: `${t('xpanelDatabases.tabs.dbOverview')} (${formatNumber(insights?.databases.length ?? 0, locale)})`,
      content: (
        <DataTable
          rows={insights?.databases ?? []}
          columns={databaseColumns}
          getRowId={rowKey}
          getRowLabel={row => row.name}
          searchPlaceholder={t('xpanelDatabases.common.searchDatabases')}
          searchMatcher={(row, q) => row.name.toLowerCase().includes(q)}
          emptyTitle={t('xpanelDatabases.mariadb.noDatabasesTitle')}
          emptyDescription={t('xpanelDatabases.mariadb.noDatabasesDesc')}
        />
      ),
    },
    {
      value: 'users',
      label: `${t('xpanelDatabases.tabs.users')} (${formatNumber(insights?.users.length ?? 0, locale)})`,
      content: (
        <DataTable
          rows={insights?.users ?? []}
          columns={userColumns}
          getRowId={rowKey}
          getRowLabel={row => row.name}
          searchPlaceholder={t('xpanelDatabases.common.searchUsers')}
          searchMatcher={(row, q) => row.name.toLowerCase().includes(q)}
          emptyTitle={t('xpanelDatabases.mariadb.noUsersTitle')}
          emptyDescription={t('xpanelDatabases.mariadb.noUsersDesc')}
        />
      ),
    },
    { value: 'slow', label: t('xpanelDatabases.slow.title'), content: <SlowQueries read={readSlow} /> },
  ]

  const omittedTotal = (insights?.omitted.databases ?? 0) + (insights?.omitted.users ?? 0)

  return (
    <div className="space-y-6">
      <PageHeader
        title={pageTitle}
        breadcrumbs={[{ label: sectionTitle }, { label: pageTitle }]}
        statusPill={<LiveReadState state={capabilityState} />}
        primaryAction={{
          label: t('xpanelDatabases.insights.runAnalysis'),
          icon: <RefreshCw className="size-4" />,
          disabled: loading,
          onClick: () => { void loadInsights() },
        }}
      />

      {error && (
        <ErrorState
          message={error.message}
          unknownOutcome={error.unknownOutcome}
          onRetry={loadInsights}
        />
      )}

      {loading ? (
        <div className="space-y-6">
          <div className="grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-4 gap-4">
            <Skeleton heightClass="h-28" />
            <Skeleton heightClass="h-28" />
            <Skeleton heightClass="h-28" />
            <Skeleton heightClass="h-28" />
          </div>
          <TableSkeleton rows={5} columns={5} />
        </div>
      ) : (
        <div className="space-y-6">
          <StatStrip items={stats} />

          {(insights?.state === 'partial' || omittedTotal > 0) && (
            <ErrorState
              tone="warn"
              title={t('states.partialDataTitle')}
              message={[
                insights?.state === 'partial' ? t('xpanelDatabases.insights.partialWarning') : '',
                omittedTotal > 0 ? t('xpanelDatabases.insights.omittedWarning', { count: formatNumber(omittedTotal, locale) }) : '',
              ].filter(Boolean).join(' ')}
              onRetry={loadInsights}
            />
          )}

          <Tabs items={tabItems} value={activeTab} onValueChange={v => setActiveTab(v as typeof activeTab)} />
        </div>
      )}
    </div>
  )
}

export default DatabaseInsightsPage
