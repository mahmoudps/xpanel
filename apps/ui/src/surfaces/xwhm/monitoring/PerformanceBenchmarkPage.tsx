import { Gauge, RefreshCw } from 'lucide-react'
import { useCallback, useEffect, useMemo, useState } from 'react'
import { Bdi } from '../../../components/Bdi.tsx'
import { Card, CardBody, CardHeader } from '../../../components/Card.tsx'
import { DataTable, type DataTableColumn } from '../../../components/DataTable.tsx'
import { ErrorState } from '../../../components/ErrorState.tsx'
import { PageHeader } from '../../../components/PageHeader.tsx'
import { Skeleton, TableSkeleton } from '../../../components/Skeleton.tsx'
import { StatStrip, type StatItem } from '../../../components/StatStrip.tsx'
import { StatusBadge } from '../../../components/StatusBadge.tsx'
import { useToast } from '../../../components/Toast.tsx'
import { ApiError, apiGet, apiPost } from '../../../lib/api-client.ts'
import { formatDateTime, formatRate } from '../../../lib/formatters.ts'
import { translate, useI18n } from '../../../lib/i18n.tsx'
import { useLiveResource } from '../../../lib/live-resource.ts'
import { useWhmPageMeta } from './hooks.ts'
import type { BenchmarkResult, BenchmarkView, WorkspacePageProps } from './types.ts'
import type { JobView } from '../../../lib/jobs.ts'
import { stateLabel } from '../../../lib/state-labels.ts'
import { JobProgress } from '../../../components/ProgressMeter.tsx'
import './messages.ts'

export default function PerformanceBenchmarkPage(props: WorkspacePageProps) {
  const { title, breadcrumbs } = useWhmPageMeta(props)
  const { locale, t } = useI18n()
  const { pushToast } = useToast()

  const [starting, setStarting] = useState(false)
  const [activeJobId, setActiveJobId] = useState<string | null>(null)
  const [activeJob, setActiveJob] = useState<JobView | null>(null)

  const benchResource = useLiveResource<BenchmarkView>(
    (signal) => apiGet<BenchmarkView>('/api/server/monitoring/benchmark', { signal }),
    { topics: ['state', 'job'] },
  )

  useEffect(() => {
    if (!activeJobId) return
    let cancelled = false
    const poll = async () => {
      try {
        const res = await apiGet<{ readonly job: JobView }>(`/api/jobs/${activeJobId}`)
        if (cancelled) return
        setActiveJob(res.job)
        if (res.job.status !== 'queued' && res.job.status !== 'running') {
          setActiveJobId(null)
          benchResource.reload()
        }
      } catch {
        // Ignore transient polling failures cleanly.
      }
    }
    void poll()
    const timer = window.setInterval(() => {
      void poll()
    }, 2500)
    return () => {
      cancelled = true
      window.clearInterval(timer)
    }
  }, [activeJobId, benchResource])

  const handleRunBenchmark = useCallback(async () => {
    setStarting(true)
    try {
      const res = await apiPost<{ readonly job: { readonly id: string; readonly kind: string; readonly status: string } }>(
        '/api/server/monitoring/benchmark/jobs',
        { confirm: 'RUN' },
      )
      setActiveJobId(res.job.id)
      pushToast({
        title: translate(locale, 'xwhmMonitoring.performanceBenchmark.benchmarkJobQueued'),
        description: res.job.id,
        tone: 'info',
      })
    } catch (err) {
      pushToast({
        title: translate(locale, 'xwhmMonitoring.performanceBenchmark.couldNotStartBenchmark'),
        description: err instanceof ApiError ? err.message : t('states.errorDefaultBody'),
        tone: err instanceof ApiError && err.unknownOutcome ? 'warn' : 'bad',
      })
    } finally {
      setStarting(false)
    }
  }, [locale, pushToast, t])

  const view = benchResource.data
  const latest = view?.history.results[0] ?? null

  const stats = useMemo<StatItem[]>(() => [
    {
      id: 'cpu',
      label: translate(locale, 'xwhmMonitoring.performanceBenchmark.cpuSha256'),
      value: latest?.cpuBytesPerSecond ? formatRate(latest.cpuBytesPerSecond, locale) : '—',
      helper: latest ? (
        <span data-ds-ts="true">
          <Bdi>{formatDateTime(latest.finishedAt, locale)}</Bdi>
        </span>
      ) : undefined,
    },
    {
      id: 'disk-write',
      label: translate(locale, 'xwhmMonitoring.performanceBenchmark.diskWrite64Mib'),
      value: latest?.diskWriteBytesPerSecond ? formatRate(latest.diskWriteBytesPerSecond, locale) : '—',
    },
    {
      id: 'disk-read',
      label: translate(locale, 'xwhmMonitoring.performanceBenchmark.diskRead64Mib'),
      value: latest?.diskReadBytesPerSecond ? formatRate(latest.diskReadBytesPerSecond, locale) : '—',
    },
    {
      id: 'network',
      label: translate(locale, 'xwhmMonitoring.performanceBenchmark.networkSpeed'),
      value: translate(locale, 'xwhmMonitoring.performanceBenchmark.notMeasured'),
      badge: { tone: 'neutral', label: translate(locale, 'xwhmMonitoring.performanceBenchmark.offlineTest') },
    },
  ], [latest, locale])

  const columns = useMemo<DataTableColumn<BenchmarkResult>[]>(() => [
    {
      id: 'startedAt',
      header: translate(locale, 'xwhmMonitoring.performanceBenchmark.runTime'),
      cell: (row) => (
        <span className="text-[13px] text-text-2 tabular-nums" data-ds-ts="true">
          <Bdi>{formatDateTime(row.startedAt, locale)}</Bdi>
        </span>
      ),
      sortValue: (row) => row.startedAt,
      mobileRole: 'primary',
    },
    {
      id: 'state',
      header: t('common.status'),
      cell: (row) => (
        <StatusBadge
          tone={row.state === 'measured' ? 'ok' : row.state === 'partial' ? 'warn' : 'neutral'}
          label={stateLabel(locale, row.state)}
        />
      ),
      mobileRole: 'metric',
    },
    {
      id: 'cpu',
      header: translate(locale, 'xwhmMonitoring.common.cpu'),
      numeric: true,
      cell: (row) => (
        <span className="tabular-nums">
          {row.cpuBytesPerSecond ? formatRate(row.cpuBytesPerSecond, locale) : '—'}
        </span>
      ),
      sortValue: (row) => row.cpuBytesPerSecond ?? -1,
      mobileRole: 'secondary',
    },
    {
      id: 'write',
      header: translate(locale, 'xwhmMonitoring.performanceBenchmark.diskWrite'),
      numeric: true,
      cell: (row) => (
        <span className="tabular-nums">
          {row.diskWriteBytesPerSecond ? formatRate(row.diskWriteBytesPerSecond, locale) : '—'}
        </span>
      ),
      sortValue: (row) => row.diskWriteBytesPerSecond ?? -1,
    },
    {
      id: 'read',
      header: translate(locale, 'xwhmMonitoring.performanceBenchmark.diskRead'),
      numeric: true,
      cell: (row) => (
        <span className="tabular-nums">
          {row.diskReadBytesPerSecond ? formatRate(row.diskReadBytesPerSecond, locale) : '—'}
        </span>
      ),
      sortValue: (row) => row.diskReadBytesPerSecond ?? -1,
    },
    {
      id: 'cleanup',
      header: translate(locale, 'xwhmMonitoring.common.cleanup'),
      cell: (row) => (
        <StatusBadge
          tone={row.cleanup === 'verified' ? 'ok' : 'warn'}
          label={row.cleanup}
        />
      ),
    },
  ], [locale, t])

  return (
    <div className="space-y-6">
      <PageHeader
        title={title}
        breadcrumbs={breadcrumbs}
        statusPill={
          view ? (
            <StatusBadge
              tone={view.history.state === 'read' ? 'ok' : 'neutral'}
              label={view.history.state === 'read' ? t('states.verified') : t('states.unavailable')}
            />
          ) : undefined
        }
        primaryAction={{
          label: translate(locale, 'xwhmMonitoring.common.runBenchmark'),
          icon: <Gauge className="size-4" />,
          disabled: !view?.jobsAvailable || activeJobId !== null || starting,
          onClick: () => { void handleRunBenchmark() },
        }}
        secondaryActions={[
          {
            id: 'refresh',
            label: t('common.refresh'),
            icon: <RefreshCw className="size-4" />,
            onSelect: benchResource.reload,
          },
        ]}
      />

      {benchResource.error && (
        <ErrorState
          message={benchResource.error.message}
          unknownOutcome={benchResource.error instanceof ApiError ? benchResource.error.unknownOutcome : false}
          onRetry={benchResource.reload}
        />
      )}

      {benchResource.loading && !view ? (
        <div className="space-y-6" aria-busy="true">
          <div className="grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-4 gap-4">
            <Skeleton heightClass="h-28" />
            <Skeleton heightClass="h-28" />
            <Skeleton heightClass="h-28" />
            <Skeleton heightClass="h-28" />
          </div>
          <TableSkeleton rows={5} columns={6} />
        </div>
      ) : (
        <>
          <StatStrip items={stats} />

          {activeJob && (
            <Card>
              <CardHeader
                title={translate(locale, 'xwhmMonitoring.performanceBenchmark.activeBenchmarkJob')}
                subtitle={<span className="font-mono"><Bdi>{activeJob.referenceCode ?? activeJob.id}</Bdi></span>}
              />
              <CardBody>
                <JobProgress job={activeJob} title={activeJob.summary} />
              </CardBody>
            </Card>
          )}

          <DataTable
            rows={view?.history.results ?? []}
            columns={columns}
            getRowId={(r) => r.startedAt}
            getRowLabel={(r) => formatDateTime(r.startedAt, locale)}
            emptyTitle={translate(locale, 'xwhmMonitoring.performanceBenchmark.noBenchmarkRunsRecorded')}
            emptyDescription={translate(locale, 'xwhmMonitoring.performanceBenchmark.runBoundedCpuDiskBenchmark')}
            pageSize={25}
          />
        </>
      )}
    </div>
  )
}
