import { RefreshCw } from 'lucide-react'
import { useCallback, useEffect, useMemo, useState } from 'react'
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
import { ApiError } from '../../../lib/api-client.ts'
import { formatBytes, formatDateTime, formatNumber } from '../../../lib/formatters.ts'
import type { CapabilityState } from '../../../lib/types.ts'
import { fetchDatabaseInsights } from './api.ts'
import { useDbI18n } from './i18n.ts'
import type {
  DatabaseInsightsDatabaseRow,
  DatabaseInsightsResponse,
  DatabaseInsightsTableRow,
  DatabaseInsightsUserRow,
  WorkspacePageProps,
} from './types.ts'

export function DatabaseInsightsPage({ surface, section, page }: WorkspacePageProps) {
  const { locale, t, tPage, tSection, td } = useDbI18n()
  const pageTitle = tPage(surface, page.id, page.name)
  const sectionTitle = tSection(surface, section.id, section.name)

  const [activeTab, setActiveTab] = useState<'tables' | 'databases' | 'users'>('tables')
  const [loading, setLoading] = useState(true)
  const [refreshing, setRefreshing] = useState(false)
  const [error, setError] = useState<{ message: string; unknownOutcome: boolean } | null>(null)
  const [insights, setInsights] = useState<DatabaseInsightsResponse | null>(null)
  const [selectedDbName, setSelectedDbName] = useState('')

  const loadInsights = useCallback(async (isInitial = false) => {
    if (isInitial) setLoading(true)
    else setRefreshing(true)
    setError(null)
    try {
      const data = await fetchDatabaseInsights()
      setInsights(data)
      const presentDbs = data.databases.filter(d => d.server === 'present')
      setSelectedDbName((prev) => {
        if (prev && presentDbs.some(d => d.name === prev)) return prev
        return presentDbs[0]?.name ?? ''
      })
    } catch (err) {
      setError({
        message: err instanceof ApiError ? err.message : t('states.errorDefaultBody'),
        unknownOutcome: err instanceof ApiError ? err.unknownOutcome : false,
      })
    } finally {
      setLoading(false)
      setRefreshing(false)
    }
  }, [t])

  useEffect(() => {
    void loadInsights(true)
  }, [loadInsights])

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
    () => presentDatabases.find(d => d.name === selectedDbName) ?? null,
    [presentDatabases, selectedDbName],
  )

  const stats = useMemo<StatItem[]>(() => {
    if (!insights) {
      return [
        { id: 'databases', label: td('common.databases'), value: '—' },
        { id: 'size', label: td('insights.totalSize'), value: '—' },
        { id: 'tables', label: td('insights.totalTables'), value: '—' },
        { id: 'users', label: td('common.users'), value: '—' },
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
        label: td('common.databases'),
        value: formatNumber(insights.databases.length, locale),
        ...(absentCount > 0
          ? { badge: { tone: 'warn' as const, label: `${formatNumber(absentCount, locale)} ${td('common.absent')}` } }
          : {}),
      },
      {
        id: 'size',
        label: td('insights.totalSize'),
        value: totalBytes === null ? t('common.unavailable') : formatBytes(totalBytes, locale),
      },
      {
        id: 'tables',
        label: td('insights.totalTables'),
        value: totalTables === null ? t('common.unavailable') : formatNumber(totalTables, locale),
      },
      {
        id: 'users',
        label: td('common.users'),
        value: formatNumber(insights.users.length, locale),
        helper: (
          <span className="tabular-nums">
            <Bdi>{formatDateTime(insights.observedAt, locale)}</Bdi>
          </span>
        ),
      },
    ]
  }, [insights, locale, presentDatabases, t, td])

  const renderServerBadge = useCallback((state: 'present' | 'absent' | null) => {
    if (state === 'present') return <StatusBadge tone="ok" label={td('common.present')} />
    if (state === 'absent') return <StatusBadge tone="bad" label={td('common.absent')} />
    return <StatusBadge tone="neutral" label={t('common.unavailable')} />
  }, [t, td])

  const tableColumns = useMemo<DataTableColumn<DatabaseInsightsTableRow>[]>(() => [
    {
      id: 'name',
      header: td('common.tables'),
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
      header: td('common.engine'),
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
      header: td('common.rows'),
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
      header: td('common.data'),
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
      header: td('common.indexes'),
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
      header: td('common.freeSpace'),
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
      header: td('common.status'),
      cell: (row) => {
        if (
          row.freeBytes !== null &&
          row.dataBytes !== null &&
          row.freeBytes > 10 * 1024 * 1024 &&
          row.freeBytes > row.dataBytes * 0.25
        ) {
          return <StatusBadge tone="warn" label={td('insights.tableDiagHighFree')} />
        }
        if (
          row.indexBytes !== null &&
          row.dataBytes !== null &&
          row.indexBytes > row.dataBytes &&
          row.indexBytes > 1024 * 1024
        ) {
          return <StatusBadge tone="info" label={td('insights.tableDiagIndexHeavy')} />
        }
        return <StatusBadge tone="ok" label={td('insights.tableDiagHealthy')} />
      },
    },
  ], [locale, td])

  const databaseColumns = useMemo<DataTableColumn<DatabaseInsightsDatabaseRow>[]>(() => [
    {
      id: 'name',
      header: td('common.database'),
      sortValue: row => row.name,
      mobileRole: 'primary',
      cell: row => (
        <span className="font-mono font-medium text-text">
          <Bdi>{row.name}</Bdi>
        </span>
      ),
    },
    {
      id: 'server',
      header: td('common.status'),
      mobileRole: 'secondary',
      cell: row => renderServerBadge(row.server),
    },
    {
      id: 'tables',
      header: td('common.tables'),
      numeric: true,
      sortValue: row => row.tables ?? -1,
      mobileRole: 'metric',
      cell: row => <span className="tabular-nums">{row.tables === null ? '—' : formatNumber(row.tables, locale)}</span>,
    },
    {
      id: 'data',
      header: td('common.data'),
      numeric: true,
      sortValue: row => row.dataBytes ?? -1,
      cell: row => <span className="tabular-nums text-text-2">{row.dataBytes === null ? '—' : formatBytes(row.dataBytes, locale)}</span>,
    },
    {
      id: 'indexes',
      header: td('common.indexes'),
      numeric: true,
      sortValue: row => row.indexBytes ?? -1,
      cell: row => <span className="tabular-nums text-text-2">{row.indexBytes === null ? '—' : formatBytes(row.indexBytes, locale)}</span>,
    },
    {
      id: 'free',
      header: td('common.freeSpace'),
      numeric: true,
      sortValue: row => row.freeBytes ?? -1,
      cell: row => <span className="tabular-nums text-text-2">{row.freeBytes === null ? '—' : formatBytes(row.freeBytes, locale)}</span>,
    },
    {
      id: 'collation',
      header: td('common.collation'),
      cell: row => (
        <span className="font-mono text-[13px] text-text-2">
          <Bdi>{row.collation ?? '—'}</Bdi>
        </span>
      ),
    },
  ], [locale, renderServerBadge, td])

  const userColumns = useMemo<DataTableColumn<DatabaseInsightsUserRow>[]>(() => [
    {
      id: 'name',
      header: td('common.user'),
      sortValue: row => row.name,
      mobileRole: 'primary',
      cell: row => (
        <span className="font-mono font-medium text-text">
          <Bdi>{row.name}</Bdi>
        </span>
      ),
    },
    {
      id: 'server',
      header: td('common.status'),
      mobileRole: 'secondary',
      cell: row => renderServerBadge(row.server),
    },
    {
      id: 'hosts',
      header: td('insights.hostEntries'),
      numeric: true,
      sortValue: row => row.hosts ?? -1,
      mobileRole: 'metric',
      cell: row => <span className="tabular-nums">{row.hosts === null ? '—' : formatNumber(row.hosts, locale)}</span>,
    },
  ], [locale, renderServerBadge, td])

  const tabItems: TabItem[] = [
    {
      value: 'tables',
      label: td('tabs.tables'),
      content: (
        <DataTable
          rows={selectedDatabase?.largestTables ?? []}
          columns={tableColumns}
          getRowId={row => row.name}
          getRowLabel={row => row.name}
          searchPlaceholder={td('common.searchTables')}
          searchMatcher={(row, q) =>
            row.name.toLowerCase().includes(q) || (row.engine?.toLowerCase().includes(q) ?? false)
          }
          toolbarExtra={
            <div className="min-w-[220px]">
              <Select
                value={selectedDbName || '__none__'}
                onValueChange={val => setSelectedDbName(val === '__none__' ? '' : val)}
                ariaLabel={td('insights.selectDatabase')}
                disabled={presentDatabases.length === 0}
                options={
                  presentDatabases.length > 0
                    ? presentDatabases.map(db => ({ value: db.name, label: db.name }))
                    : [{ value: '__none__', label: td('insights.noPresentDbs') }]
                }
              />
            </div>
          }
          emptyTitle={
            selectedDatabase && selectedDatabase.largestTables === null
              ? td('insights.tablesUnreadable')
              : td('insights.noTablesTitle')
          }
          emptyDescription={td('insights.noTablesDesc')}
        />
      ),
    },
    {
      value: 'databases',
      label: `${td('tabs.dbOverview')} (${formatNumber(insights?.databases.length ?? 0, locale)})`,
      content: (
        <DataTable
          rows={insights?.databases ?? []}
          columns={databaseColumns}
          getRowId={row => row.name}
          getRowLabel={row => row.name}
          searchPlaceholder={td('common.searchDatabases')}
          searchMatcher={(row, q) => row.name.toLowerCase().includes(q)}
          emptyTitle={td('mariadb.noDatabasesTitle')}
          emptyDescription={td('mariadb.noDatabasesDesc')}
        />
      ),
    },
    {
      value: 'users',
      label: `${td('tabs.users')} (${formatNumber(insights?.users.length ?? 0, locale)})`,
      content: (
        <DataTable
          rows={insights?.users ?? []}
          columns={userColumns}
          getRowId={row => row.name}
          getRowLabel={row => row.name}
          searchPlaceholder={td('common.searchUsers')}
          searchMatcher={(row, q) => row.name.toLowerCase().includes(q)}
          emptyTitle={td('mariadb.noUsersTitle')}
          emptyDescription={td('mariadb.noUsersDesc')}
        />
      ),
    },
  ]

  const omittedTotal = (insights?.omitted.databases ?? 0) + (insights?.omitted.users ?? 0)

  return (
    <div className="space-y-6">
      <PageHeader
        title={pageTitle}
        breadcrumbs={[{ label: sectionTitle }, { label: pageTitle }]}
        statusPill={<LiveReadState state={capabilityState} />}
        primaryAction={{
          label: td('insights.runAnalysis'),
          icon: <RefreshCw className="size-4" />,
          disabled: refreshing,
          onClick: () => { void loadInsights(false) },
        }}
      />

      {error && (
        <ErrorState
          message={error.message}
          unknownOutcome={error.unknownOutcome}
          onRetry={() => { void loadInsights(true) }}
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
              unknownOutcome
              message={[
                insights?.state === 'partial' ? td('insights.partialWarning') : '',
                omittedTotal > 0 ? td('insights.omittedWarning', { count: formatNumber(omittedTotal, locale) }) : '',
              ].filter(Boolean).join(' ')}
              onRetry={() => { void loadInsights(false) }}
            />
          )}

          <Tabs items={tabItems} value={activeTab} onValueChange={v => setActiveTab(v as typeof activeTab)} />
        </div>
      )}
    </div>
  )
}

export default DatabaseInsightsPage
