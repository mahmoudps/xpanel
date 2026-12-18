import { Gauge, RefreshCw } from 'lucide-react'
import { useCallback, useEffect, useMemo, useState } from 'react'
import { Bdi, IsolatedText } from '../../../components/Bdi.tsx'
import { Card, CardBody, CardHeader } from '../../../components/Card.tsx'
import { ConfirmDialog } from '../../../components/ConfirmDialog.tsx'
import { DataTable, type DataTableColumn } from '../../../components/DataTable.tsx'
import { ErrorState } from '../../../components/ErrorState.tsx'
import { PageHeader } from '../../../components/PageHeader.tsx'
import { Skeleton, TableSkeleton } from '../../../components/Skeleton.tsx'
import { StatStrip, type StatItem } from '../../../components/StatStrip.tsx'
import { StatusBadge } from '../../../components/StatusBadge.tsx'
import { useToast } from '../../../components/Toast.tsx'
import { ApiError, apiGet, apiPost } from '../../../lib/api-client.ts'
import { formatBytes, formatDateTime, formatDuration, formatRate } from '../../../lib/formatters.ts'
import { useI18n } from '../../../lib/i18n.tsx'
import { useLiveResource } from '../../../lib/live-resource.ts'
import { useWhmPageMeta } from './hooks.ts'
import { jobStatusBadge, pick } from './i18n.ts'
import type { BenchmarkResult, BenchmarkView, HostJobView, WorkspacePageProps } from './types.ts'
import { stateLabel } from '../../../lib/state-labels.ts'

export default function PerformanceBenchmarkPage(props: WorkspacePageProps) {
  const { title, breadcrumbs } = useWhmPageMeta(props)
  const { locale, t } = useI18n()
  const { pushToast } = useToast()

  const [confirmOpen, setConfirmOpen] = useState(false)
  const [activeJobId, setActiveJobId] = useState<string | null>(null)
  const [activeJob, setActiveJob] = useState<HostJobView | null>(null)

  const benchResource = useLiveResource<BenchmarkView>(
    (signal) => apiGet<BenchmarkView>('/api/server/monitoring/benchmark', { signal }),
    { topics: ['state', 'job'] },
  )

  useEffect(() => {
    if (!activeJobId) return
    let cancelled = false
    const poll = async () => {
      try {
        const res = await apiGet<{ readonly job: HostJobView }>(`/api/jobs/${activeJobId}`)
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
    const res = await apiPost<{ readonly job: { readonly id: string; readonly kind: string; readonly status: string } }>(
      '/api/server/monitoring/benchmark/jobs',
      { confirm: 'RUN' },
    )
    setActiveJobId(res.job.id)
    pushToast({
      title: pick(locale, 'Benchmark job queued', 'تمت جدولة قياس الأداء'),
      description: res.job.id,
      tone: 'info',
    })
  }, [locale, pushToast])

  const view = benchResource.data
  const latest = view?.history.results[0] ?? null

  const stats = useMemo<StatItem[]>(() => [
    {
      id: 'cpu',
      label: pick(locale, 'CPU (SHA-256)', 'سرعة المعالج (SHA-256)'),
      value: latest?.cpuBytesPerSecond ? formatRate(latest.cpuBytesPerSecond, locale) : '—',
      helper: latest ? (
        <span data-ds-ts="true">
          <Bdi>{formatDateTime(latest.finishedAt, locale)}</Bdi>
        </span>
      ) : undefined,
    },
    {
      id: 'disk-write',
      label: pick(locale, 'Disk write (64 MiB)', 'كتابة القرص (64 MiB)'),
      value: latest?.diskWriteBytesPerSecond ? formatRate(latest.diskWriteBytesPerSecond, locale) : '—',
    },
    {
      id: 'disk-read',
      label: pick(locale, 'Disk read (64 MiB)', 'قراءة القرص (64 MiB)'),
      value: latest?.diskReadBytesPerSecond ? formatRate(latest.diskReadBytesPerSecond, locale) : '—',
    },
    {
      id: 'network',
      label: pick(locale, 'Network speed', 'سرعة الشبكة'),
      value: pick(locale, 'Not measured', 'غير مقاس'),
      badge: { tone: 'neutral', label: pick(locale, 'Offline test', 'اختبار محلي') },
    },
  ], [latest, locale])

  const columns = useMemo<DataTableColumn<BenchmarkResult>[]>(() => [
    {
      id: 'startedAt',
      header: pick(locale, 'Run time', 'وقت التشغيل'),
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
      header: pick(locale, 'CPU', 'المعالج'),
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
      header: pick(locale, 'Disk write', 'كتابة القرص'),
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
      header: pick(locale, 'Disk read', 'قراءة القرص'),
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
      header: pick(locale, 'Cleanup', 'التنظيف'),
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
          label: pick(locale, 'Run benchmark', 'تشغيل قياس الأداء'),
          icon: <Gauge className="size-4" />,
          disabled: !view?.jobsAvailable || activeJobId !== null,
          onClick: () => setConfirmOpen(true),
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
                title={pick(locale, 'Active benchmark job', 'مهمة قياس الأداء الجارية')}
                subtitle={<span className="font-mono"><Bdi>{activeJob.referenceCode ?? activeJob.id}</Bdi></span>}
                actions={<StatusBadge {...jobStatusBadge(activeJob.status, locale)} />}
              />
              <CardBody className="text-[13px] text-text-2">
                <IsolatedText text={activeJob.summary} tokens={activeJob.summaryValues} />
              </CardBody>
            </Card>
          )}

          <DataTable
            rows={view?.history.results ?? []}
            columns={columns}
            getRowId={(r) => r.startedAt}
            getRowLabel={(r) => formatDateTime(r.startedAt, locale)}
            emptyTitle={pick(locale, 'No benchmark runs recorded', 'لا توجد قياسات أداء مسجلة')}
            emptyDescription={pick(locale, 'Run a bounded CPU and disk benchmark to record baseline throughput.', 'شغّل قياس أداء محدود للمعالج والقرص لتسجيل خط الأساس.')}
            pageSize={25}
          />
        </>
      )}

      <ConfirmDialog
        open={confirmOpen}
        onOpenChange={setConfirmOpen}
        title={pick(locale, 'Run bounded performance benchmark', 'تشغيل قياس الأداء المحدود')}
        description={
          view
            ? pick(
                locale,
                'Runs a low-priority CPU ({cpu}) and temporary disk ({disk}) test capped at {max}. Network throughput is not measured.',
                'ينفّذ اختبار معالج منخفض الأولوية ({cpu}) وقرص مؤقت ({disk}) بحد أقصى {max}. لا يتم قياس الشبكة.',
              )
                .replace('{cpu}', formatDuration(view.limits.cpuSeconds, locale))
                .replace('{disk}', formatBytes(view.limits.diskBytes, locale))
                .replace('{max}', formatDuration(view.limits.maxRuntimeSeconds, locale))
            : ''
        }
        targetLabel="RUN"
        confirmLabel={pick(locale, 'Start benchmark', 'بدء القياس')}
        onConfirm={handleRunBenchmark}
      />
    </div>
  )
}
