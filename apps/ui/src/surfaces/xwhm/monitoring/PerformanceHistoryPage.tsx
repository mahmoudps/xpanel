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
import { useI18n } from '../../../lib/i18n.tsx'
import { useLiveResource } from '../../../lib/live-resource.ts'
import { useWhmPageMeta } from './hooks.ts'
import { pick } from './i18n.ts'
import type { PerformanceHistory, PerformanceMetric, PerformancePoint, PerformanceWindow, WorkspacePageProps } from './types.ts'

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
      ? <>{pick(locale, 'Measured', 'وقت القياس')} <Bdi>{formatDateTime(at, locale)}</Bdi></>
      : undefined

    return [
      {
        id: 'cpu',
        label: pick(locale, 'CPU utilization', 'استخدام المعالج'),
        value: lastCpu ? formatPercent(lastCpu.avg, locale, 1) : '—',
        helper: measured(lastCpu?.observedAt),
        sparkline: cpu,
      },
      {
        id: 'memory',
        label: pick(locale, 'Memory used (MiB)', 'الذاكرة المستخدمة (MiB)'),
        value: lastMem ? formatNumber(lastMem.avg, locale, { maximumFractionDigits: 0 }) : '—',
        helper: measured(lastMem?.observedAt),
        sparkline: mem,
      },
      {
        id: 'load',
        label: pick(locale, 'Load average (1m)', 'متوسط الحمل (1 د)'),
        value: lastLoad ? formatNumber(lastLoad.avg, locale, { minimumFractionDigits: 2, maximumFractionDigits: 2 }) : '—',
        helper: measured(lastLoad?.observedAt),
        sparkline: load,
      },
      {
        id: 'processes',
        label: pick(locale, 'Processes', 'العمليات'),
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
      header: pick(locale, 'Bucket start', 'بداية الفترة'),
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
      header: pick(locale, 'Samples', 'العينات'),
      numeric: true,
      cell: (row) => <span className="tabular-nums text-text">{formatNumber(row.samples, locale)}</span>,
      sortValue: (row) => row.samples,
      mobileRole: 'secondary',
    },
    {
      id: 'cpu',
      header: pick(locale, 'CPU avg / max', 'المعالج (متوسط / أقصى)'),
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
      header: pick(locale, 'Memory (MiB)', 'الذاكرة (MiB)'),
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
      header: pick(locale, 'Load 1m', 'الحمل 1 د'),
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
      header: pick(locale, 'Disk used (MiB)', 'القرص المستخدم (MiB)'),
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
          history ? (
            <StatusBadge
              tone={history.truncated ? 'warn' : history.state === 'read' && history.samples ? 'ok' : 'neutral'}
              label={
                history.truncated
                  ? pick(locale, 'Partial history', 'السجل غير مكتمل')
                  : history.state === 'read'
                    ? pick(locale, '{count} samples', '{count} عينة').replace('{count}', formatNumber(history.samples, locale))
                    : t('states.unavailable')
              }
            />
          ) : undefined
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
                title={pick(locale, 'Trend overview', 'نظرة عامة على الاتجاه')}
                subtitle={<>
                  {pick(locale, 'Interval', 'مدة الفترة')} <Bdi>{formatDuration(history.bucketSeconds, locale)}</Bdi>
                  {history.observedAt && <> · {pick(locale, 'Last measurement', 'آخر قياس')} <Bdi>{formatDateTime(history.observedAt, locale)}</Bdi></>}
                </>}
              />
              <CardBody className="grid grid-cols-1 md:grid-cols-2 gap-6">
                <div className="space-y-2">
                  <div className="text-[13px] font-medium text-text-2">{pick(locale, 'CPU % series', 'سلسلة المعالج %')}</div>
                  <Sparkline values={seriesOf('cpuPercent')} label={pick(locale, 'CPU % trend', 'اتجاه المعالج %')} width={480} height={64} className="w-full h-16" />
                </div>
                <div className="space-y-2">
                  <div className="text-[13px] font-medium text-text-2">{pick(locale, 'Memory MiB series', 'سلسلة الذاكرة MiB')}</div>
                  <Sparkline values={seriesOf('memoryMb')} label={pick(locale, 'Memory trend', 'اتجاه الذاكرة')} width={480} height={64} tone="ok" className="w-full h-16" />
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
            toolbarExtra={
              <Select
                ariaLabel={pick(locale, 'Time window', 'النطاق الزمني')}
                value={windowRange}
                onValueChange={(val) => setWindowRange(val as PerformanceWindow)}
                options={[
                  { value: '1h', label: pick(locale, 'Last 1 hour', 'آخر ساعة') },
                  { value: '24h', label: pick(locale, 'Last 24 hours', 'آخر 24 ساعة') },
                  { value: '7d', label: pick(locale, 'Last 7 days', 'آخر 7 أيام') },
                ]}
              />
            }
            emptyTitle={pick(locale, 'No performance samples in this window', 'لا توجد عينات أداء في هذا النطاق')}
            emptyDescription={pick(locale, 'Metrics samples accumulate as the host sampler records periodic snapshots.', 'تتراكم عينات القياس أثناء تسجيل اللقطات الدورية للخادم.')}
            pageSize={25}
          />
        </>
      )}
    </div>
  )
}
