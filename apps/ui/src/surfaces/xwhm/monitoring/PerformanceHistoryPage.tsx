import { RefreshCw } from 'lucide-react'
import { useMemo, useState } from 'react'
import { Bdi } from '../../../components/Bdi.tsx'
import { Card, CardBody, CardHeader } from '../../../components/Card.tsx'
import { DataTable, type DataTableColumn } from '../../../components/DataTable.tsx'
import { ErrorState } from '../../../components/ErrorState.tsx'
import { PageHeader } from '../../../components/PageHeader.tsx'
import { Select } from '../../../components/Select.tsx'
import { Skeleton, TableSkeleton } from '../../../components/Skeleton.tsx'
import { Sparkline } from '../../../components/Sparkline.tsx'
import { StatStrip, type StatItem } from '../../../components/StatStrip.tsx'
import { StatusBadge } from '../../../components/StatusBadge.tsx'
import { ApiError, apiGet } from '../../../lib/api-client.ts'
import { formatDateTime, formatDuration, formatNumber, formatPercent } from '../../../lib/formatters.ts'
import { translate, useI18n } from '../../../lib/i18n.tsx'
import { useLiveResource } from '../../../lib/live-resource.ts'
import { useWhmPageMeta } from './hooks.ts'
import type { PerformanceHistory, PerformanceMetric, PerformancePoint, PerformanceWindow, WorkspacePageProps } from './types.ts'
import './messages.ts'

export default function PerformanceHistoryPage(props: WorkspacePageProps) {
  const { title, breadcrumbs } = useWhmPageMeta(props)
  const { locale, t } = useI18n()

  const [windowRange, setWindowRange] = useState<PerformanceWindow>('24h')

  const perfResource = useLiveResource<PerformanceHistory>(
    (signal) => apiGet<PerformanceHistory>(`/api/server/monitoring/performance?window=${windowRange}`, { signal }),
    { deps: [windowRange], topics: ['state', 'job', 'host:metrics'] },
  )

  const history = perfResource.data

  const seriesOf = (metric: PerformanceMetric): number[] =>
    (history?.points ?? [])
      .map(p => p.values[metric]?.avg ?? null)
      .filter((v): v is number => typeof v === 'number' && Number.isFinite(v))

  const latestOf = (metric: PerformanceMetric) => {
    const pts = history?.points ?? []
    for (let i = pts.length - 1; i >= 0; i--) {
      const value = pts[i]?.values[metric]
      if (value && Number.isFinite(value.avg)) return value
    }
    return null
  }

  const stats = useMemo<StatItem[]>(() => {
    const cpu = seriesOf('cpuPercent')
    const mem = seriesOf('memoryMb')
    const load = seriesOf('load1')
    const procs = seriesOf('processes')
    const lastCpu = latestOf('cpuPercent')
    const lastMem = latestOf('memoryMb')
    const lastLoad = latestOf('load1')
    const lastProcs = latestOf('processes')
    const measured = (at?: string) => at && at !== history?.observedAt
      ? <>{translate(locale, 'xwhmMonitoring.common.measured')} <Bdi>{formatDateTime(at, locale)}</Bdi></>
      : undefined

    return [
      {
        id: 'cpu',
        label: translate(locale, 'xwhmMonitoring.performanceHistory.cpuUtilization'),
        value: lastCpu ? formatPercent(lastCpu.avg, locale, 1) : '—',
        helper: measured(lastCpu?.observedAt),
        sparkline: cpu,
      },
      {
        id: 'memory',
        label: translate(locale, 'xwhmMonitoring.performanceHistory.memoryUsedMib'),
        value: lastMem ? formatNumber(lastMem.avg, locale, { maximumFractionDigits: 0 }) : '—',
        helper: measured(lastMem?.observedAt),
        sparkline: mem,
      },
      {
        id: 'load',
        label: translate(locale, 'xwhmMonitoring.common.loadAverage1m'),
        value: lastLoad ? formatNumber(lastLoad.avg, locale, { minimumFractionDigits: 2, maximumFractionDigits: 2 }) : '—',
        helper: measured(lastLoad?.observedAt),
        sparkline: load,
      },
      {
        id: 'processes',
        label: translate(locale, 'xwhmMonitoring.common.processes'),
        value: lastProcs ? formatNumber(lastProcs.avg, locale, { maximumFractionDigits: 0 }) : '—',
        helper: measured(lastProcs?.observedAt),
        sparkline: procs,
      },
    ]
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [history, locale])

  const columns = useMemo<DataTableColumn<PerformancePoint>[]>(() => [
    {
      id: 'at',
      header: translate(locale, 'xwhmMonitoring.performanceHistory.bucketStart'),
      cell: (row) => (
        <span className="text-[13px] text-text-2 tabular-nums whitespace-nowrap" data-ds-ts="true">
          <Bdi>{formatDateTime(row.at, locale)}</Bdi>
        </span>
      ),
      sortValue: (row) => row.at,
      mobileRole: 'primary',
    },
    {
      id: 'samples',
      header: translate(locale, 'xwhmMonitoring.performanceHistory.samples'),
      numeric: true,
      cell: (row) => <span className="tabular-nums text-text">{formatNumber(row.samples, locale)}</span>,
      sortValue: (row) => row.samples,
      mobileRole: 'secondary',
    },
    {
      id: 'cpu',
      header: translate(locale, 'xwhmMonitoring.performanceHistory.cpuAvgMax'),
      numeric: true,
      cell: (row) => {
        const v = row.values.cpuPercent
        return v
          ? <span className="tabular-nums">{formatPercent(v.avg, locale, 1)} / {formatPercent(v.max, locale, 1)}</span>
          : <span className="text-muted">—</span>
      },
      mobileRole: 'metric',
    },
    {
      id: 'memory',
      header: translate(locale, 'xwhmMonitoring.performanceHistory.memoryMib'),
      numeric: true,
      cell: (row) => {
        const v = row.values.memoryMb
        return v
          ? <span className="tabular-nums">{formatNumber(v.avg, locale, { maximumFractionDigits: 0 })}</span>
          : <span className="text-muted">—</span>
      },
    },
    {
      id: 'load1',
      header: translate(locale, 'xwhmMonitoring.performanceHistory.load1m'),
      numeric: true,
      cell: (row) => {
        const v = row.values.load1
        return v
          ? <span className="tabular-nums">{formatNumber(v.avg, locale, { minimumFractionDigits: 2, maximumFractionDigits: 2 })}</span>
          : <span className="text-muted">—</span>
      },
    },
    {
      id: 'disk',
      header: translate(locale, 'xwhmMonitoring.performanceHistory.diskUsedMib'),
      numeric: true,
      cell: (row) => {
        const v = row.values.diskMb
        return v
          ? <span className="tabular-nums">{formatNumber(v.avg, locale, { maximumFractionDigits: 0 })}</span>
          : <span className="text-muted">—</span>
      },
    },
  ], [locale])

  const reversedPoints = useMemo(
    () => [...(history?.points ?? [])].reverse(),
    [history?.points],
  )

  return (
    <div className="space-y-6">
      <PageHeader
        title={title}
        breadcrumbs={breadcrumbs}
        statusPill={
          <>
            {history && (
              <StatusBadge
                tone={history.truncated ? 'warn' : history.state === 'read' && history.samples ? 'ok' : 'neutral'}
                label={
                  history.truncated
                    ? translate(locale, 'xwhmMonitoring.performanceHistory.partialHistory')
                    : history.state === 'read'
                      ? translate(locale, 'xwhmMonitoring.performanceHistory.countSamples').replace('{count}', formatNumber(history.samples, locale))
                      : t('states.unavailable')
                }
              />
            )}
            {/* The window scopes the numbers, the curves and the table, so it sits on the header's status line. */}
            <Select
              ariaLabel={translate(locale, 'xwhmMonitoring.performanceHistory.timeWindow')}
              className="w-44"
              value={windowRange}
              onValueChange={(val) => setWindowRange(val as PerformanceWindow)}
              options={[
                { value: '1h', label: translate(locale, 'xwhmMonitoring.performanceHistory.last1Hour') },
                { value: '24h', label: translate(locale, 'xwhmMonitoring.performanceHistory.last24Hours') },
                { value: '7d', label: translate(locale, 'xwhmMonitoring.performanceHistory.last7Days') },
              ]}
            />
          </>
        }
        secondaryActions={[
          {
            id: 'refresh',
            label: t('common.refresh'),
            icon: <RefreshCw className="size-4" />,
            onSelect: perfResource.reload,
          },
        ]}
      />

      {perfResource.error && (
        <ErrorState
          message={perfResource.error.message}
          unknownOutcome={perfResource.error instanceof ApiError ? perfResource.error.unknownOutcome : false}
          onRetry={perfResource.reload}
        />
      )}

      {perfResource.loading && !history ? (
        <div className="space-y-6" aria-busy="true">
          <div className="grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-4 gap-4">
            <Skeleton heightClass="h-28" />
            <Skeleton heightClass="h-28" />
            <Skeleton heightClass="h-28" />
            <Skeleton heightClass="h-28" />
          </div>
          <TableSkeleton rows={6} columns={6} />
        </div>
      ) : (
        <>
          <StatStrip items={stats} />

          {history && history.points.length > 0 && (
            <Card>
              <CardHeader
                title={translate(locale, 'xwhmMonitoring.performanceHistory.trendOverview')}
                subtitle={<>
                  {translate(locale, 'xwhmMonitoring.performanceHistory.interval')} <Bdi>{formatDuration(history.bucketSeconds, locale)}</Bdi>
                  {history.observedAt && <> · {translate(locale, 'xwhmMonitoring.common.lastMeasurement')} <Bdi>{formatDateTime(history.observedAt, locale)}</Bdi></>}
                </>}
              />
              <CardBody className="grid grid-cols-1 md:grid-cols-2 gap-6">
                <div className="space-y-2">
                  <div className="text-[13px] font-medium text-text-2">{translate(locale, 'xwhmMonitoring.performanceHistory.cpuSeries')}</div>
                  <Sparkline values={seriesOf('cpuPercent')} label={translate(locale, 'xwhmMonitoring.performanceHistory.cpuTrend')} width={480} height={64} className="w-full h-16" />
                </div>
                <div className="space-y-2">
                  <div className="text-[13px] font-medium text-text-2">{translate(locale, 'xwhmMonitoring.performanceHistory.memoryMibSeries')}</div>
                  <Sparkline values={seriesOf('memoryMb')} label={translate(locale, 'xwhmMonitoring.performanceHistory.memoryTrend')} width={480} height={64} tone="ok" className="w-full h-16" />
                </div>
              </CardBody>
            </Card>
          )}

          <DataTable
            rows={reversedPoints}
            columns={columns}
            getRowId={(r) => r.at}
            getRowLabel={(r) => formatDateTime(r.at, locale)}
            searchable={false}
            emptyTitle={translate(locale, 'xwhmMonitoring.performanceHistory.noPerformanceSamplesWindow')}
            emptyDescription={translate(locale, 'xwhmMonitoring.performanceHistory.metricsSamplesAccumulateHostSampler')}
            pageSize={25}
          />
        </>
      )}
    </div>
  )
}
