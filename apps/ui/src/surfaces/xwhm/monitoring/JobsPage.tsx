import { FileText, RefreshCw, XOctagon } from 'lucide-react'
import { useCallback, useEffect, useMemo, useState } from 'react'
import { Bdi, IsolatedText } from '../../../components/Bdi.tsx'
import { Button } from '../../../components/Button.tsx'
import { Card } from '../../../components/Card.tsx'
import { DataTable, type DataTableColumn } from '../../../components/DataTable.tsx'
import { Drawer } from '../../../components/Drawer.tsx'
import { EmptyState } from '../../../components/EmptyState.tsx'
import { ErrorState } from '../../../components/ErrorState.tsx'
import { LiveReadState } from '../../../components/LiveReadState.tsx'
import { PageHeader } from '../../../components/PageHeader.tsx'
import { Select } from '../../../components/Select.tsx'
import { TableSkeleton } from '../../../components/Skeleton.tsx'
import { StatusBadge } from '../../../components/StatusBadge.tsx'
import { useToast } from '../../../components/Toast.tsx'
import { ApiError, apiGet, apiPost } from '../../../lib/api-client.ts'
import { useAuth } from '../../../lib/auth-context.tsx'
import { formatBytes, formatDateTime, formatDuration, formatPercent } from '../../../lib/formatters.ts'
import { useI18n } from '../../../lib/i18n.tsx'
import { useLiveResource } from '../../../lib/live-resource.ts'
import { useWhmPageMeta } from './hooks.ts'
import { jobStatusBadge, pick } from './i18n.ts'
import type { HostJobLogPayload, WorkspacePageProps } from './types.ts'
import type { JobView } from '../../../lib/jobs.ts'
import { stateLabel } from '../../../lib/state-labels.ts'
import { ProgressBar } from '../../../components/ProgressMeter.tsx'

export default function JobsPage(props: WorkspacePageProps) {
  const { title, breadcrumbs, capabilityState } = useWhmPageMeta(props)
  const { locale, t } = useI18n()
  const { principal } = useAuth()
  const { pushToast } = useToast()
  const isRoot = principal?.kind === 'root'

  const [statusFilter, setStatusFilter] = useState<string>('all')
  const [selectedJobId, setSelectedJobId] = useState<string | null>(null)
  const [cancelingId, setCancelingId] = useState<string | null>(null)

  const jobsResource = useLiveResource<{ readonly jobs: readonly JobView[] } | null>(
    async (signal) => {
      if (!isRoot) return null
      const params = new URLSearchParams({ limit: '100' })
      if (statusFilter !== 'all') params.set('status', statusFilter)
      return apiGet<{ readonly jobs: readonly JobView[] }>(`/api/jobs?${params.toString()}`, { signal })
    },
    { deps: [isRoot, statusFilter, locale], topics: ['state', 'job'] },
  )

  const detailResource = useLiveResource<{ readonly job: JobView } | null>(
    async (signal) => {
      if (!isRoot || !selectedJobId) return null
      return apiGet<{ readonly job: JobView }>(`/api/jobs/${selectedJobId}`, { signal })
    },
    { deps: [isRoot, selectedJobId, locale], topics: ['state', 'job'] },
  )

  const logResource = useLiveResource<HostJobLogPayload | null>(
    async (signal) => {
      if (!isRoot || !selectedJobId) return null
      return apiGet<HostJobLogPayload>(`/api/jobs/${selectedJobId}/log?offset=0&limit=65536`, { signal })
    },
    { deps: [isRoot, selectedJobId], topics: ['state', 'job'] },
  )

  const activeJob = detailResource.data?.job ?? null
  const refreshSelectedJob = useCallback(() => {
    void detailResource.reload()
    void logResource.reload()
  }, [detailResource.reload, logResource.reload])

  // The log tail of a running job grows between job row updates.
  useEffect(() => {
    if (!selectedJobId || !activeJob) return
    if (activeJob.status !== 'queued' && activeJob.status !== 'running') return
    const timer = window.setInterval(refreshSelectedJob, 3000)
    return () => window.clearInterval(timer)
  }, [selectedJobId, activeJob, refreshSelectedJob])

  const handleCancelJob = useCallback(async (job: JobView) => {
    setCancelingId(job.id)
    try {
      const res = await apiPost<{ readonly job: JobView }>(`/api/jobs/${job.id}/cancel`)
      pushToast({
        title: pick(locale, 'Cancellation requested. The running step finishes first.', 'طُلب الإلغاء. تنتهي الخطوة الجارية أولًا.'),
        description: res.job.referenceCode ?? job.id,
        tone: 'warn',
      })
      jobsResource.reload()
      if (selectedJobId === job.id) refreshSelectedJob()
    } catch (err) {
      pushToast({
        title: pick(locale, 'Could not cancel the job', 'تعذّر إلغاء المهمة'),
        description: err instanceof ApiError ? err.message : t('states.errorDefaultBody'),
        tone: err instanceof ApiError && err.unknownOutcome ? 'warn' : 'bad',
      })
    } finally {
      setCancelingId(null)
    }
  }, [jobsResource, locale, pushToast, selectedJobId, refreshSelectedJob, t])

  const columns = useMemo<DataTableColumn<JobView>[]>(() => [
    {
      id: 'reference',
      header: pick(locale, 'Reference', 'المرجع'),
      cell: (row) => (
        <div className="min-w-0">
          <div className="font-mono text-[13px] leading-[20px] font-semibold text-text">
            <Bdi>{row.referenceCode ?? row.id.slice(0, 8)}</Bdi>
          </div>
          <div className="text-[12px] leading-[18px] text-muted font-mono truncate">
            <Bdi>{row.kind}</Bdi>
          </div>
        </div>
      ),
      sortValue: (row) => row.referenceCode ?? row.id,
      mobileRole: 'primary',
    },
    {
      id: 'summary',
      header: pick(locale, 'Summary', 'الملخص'),
      cell: (row) => <span className="text-text-2"><IsolatedText text={row.summary} tokens={row.summaryValues} /></span>,
      sortValue: (row) => row.summary,
      mobileRole: 'secondary',
    },
    {
      id: 'status',
      header: t('common.status'),
      cell: (row) => {
        const badge = jobStatusBadge(row.status, locale)
        return (
          <div className="grid gap-2">
            <StatusBadge tone={badge.tone} label={badge.label} />
            {(row.status === 'running' || row.status === 'queued') && (
              <ProgressBar
                percent={row.meter?.percent ?? (row.progress > 0 ? row.progress : undefined)}
                label={badge.label}
                valueText={row.meter?.percent !== undefined ? `${formatPercent(row.meter.percent, locale, 0)}, ${badge.label}` : badge.label}
              />
            )}
          </div>
        )
      },
      sortValue: (row) => row.status,
      mobileRole: 'metric',
    },
    {
      id: 'createdAt',
      header: pick(locale, 'Created', 'تاريخ الإنشاء'),
      cell: (row) => (
        <span className="text-[13px] leading-[20px] text-text-2 tabular-nums" data-ds-ts="true">
          <Bdi>{formatDateTime(row.createdAt, locale)}</Bdi>
        </span>
      ),
      sortValue: (row) => row.createdAt,
    },
    {
      id: 'actions',
      header: t('common.actions'),
      align: 'end',
      mobileRole: 'actions',
      cell: (row) => (
        <div className="inline-flex items-center gap-2">
          <Button
            variant="secondary"
            size="sm"
            leadingIcon={<FileText className="size-3.5" />}
            onClick={() => setSelectedJobId(row.id)}
          >
            {pick(locale, 'Log', 'السجل')}
          </Button>
          {(row.status === 'queued' || row.status === 'running') && !row.cancelRequested && (
            <Button
              variant="danger"
              size="sm"
              leadingIcon={<XOctagon className="size-3.5" />}
              loading={cancelingId === row.id}
              onClick={() => { void handleCancelJob(row) }}
            >
              {t('common.cancel')}
            </Button>
          )}
        </div>
      ),
    },
  ], [cancelingId, handleCancelJob, locale, t])

  const logText = logResource.data?.text ?? logResource.data?.content ?? ''

  return (
    <div className="space-y-6">
      <PageHeader
        title={title}
        breadcrumbs={breadcrumbs}
        statusPill={<LiveReadState state={capabilityState} />}
        secondaryActions={[
          {
            id: 'refresh',
            label: t('common.refresh'),
            icon: <RefreshCw className="size-4" />,
            onSelect: jobsResource.reload,
          },
        ]}
      />

      {!isRoot ? (
        <Card>
          <EmptyState
            title={pick(locale, 'Root administrator scope required', 'يتطلب صلاحية مدير النظام الجذر')}
            description={pick(locale, 'Background host job logs contain system-wide execution state accessible only to root administrators.', 'تحتوي سجلات مهام الخادم على حالة تنفيذ على مستوى النظام متاحة فقط لمديري الجذر.')}
          />
        </Card>
      ) : (
        <>
          {jobsResource.error && (
            <ErrorState
              message={jobsResource.error.message}
              unknownOutcome={jobsResource.error instanceof ApiError ? jobsResource.error.unknownOutcome : false}
              onRetry={jobsResource.reload}
            />
          )}

          {jobsResource.loading && !jobsResource.data ? (
            <TableSkeleton rows={6} columns={5} />
          ) : (
            <DataTable
              rows={jobsResource.data?.jobs ?? []}
              columns={columns}
              getRowId={(row) => row.id}
              getRowLabel={(row) => `${row.referenceCode ?? row.id} ${row.kind} ${row.summary}`}
              searchPlaceholder={pick(locale, 'Search jobs by reference, kind, or summary...', 'ابحث في المهام بالمرجع أو النوع أو الملخص...')}
              toolbarExtra={
                <Select
                  ariaLabel={pick(locale, 'Filter by status', 'تصفية حسب الحالة')}
                  value={statusFilter}
                  onValueChange={setStatusFilter}
                  options={[
                    { value: 'all', label: t('common.all') },
                    { value: 'running', label: pick(locale, 'Running', 'قيد التنفيذ') },
                    { value: 'queued', label: pick(locale, 'Queued', 'في الانتظار') },
                    { value: 'succeeded', label: pick(locale, 'Succeeded', 'نجحت') },
                    { value: 'failed', label: pick(locale, 'Failed', 'فشلت') },
                    { value: 'cancelled', label: pick(locale, 'Cancelled', 'ملغاة') },
                  ]}
                />
              }
              emptyTitle={pick(locale, 'No background jobs recorded', 'لا توجد مهام خلفية مسجلة')}
              emptyDescription={pick(locale, 'System repairs, updates, and benchmarks appear here as they run.', 'تظهر عمليات الإصلاح والتحديث والقياس هنا أثناء تشغيلها.')}
            />
          )}
        </>
      )}

      <Drawer
        open={selectedJobId !== null}
        onOpenChange={(open) => {
          if (!open) setSelectedJobId(null)
        }}
        title={activeJob?.referenceCode ?? pick(locale, 'Job execution log', 'سجل تنفيذ المهمة')}
        description={activeJob ? <><Bdi>{activeJob.kind}</Bdi> · <IsolatedText text={activeJob.summary} tokens={activeJob.summaryValues} /></> : undefined}
        footer={
          <>
            {activeJob && (activeJob.status === 'queued' || activeJob.status === 'running') && !activeJob.cancelRequested && (
              <Button variant="danger" loading={cancelingId === activeJob.id} onClick={() => { void handleCancelJob(activeJob) }}>
                {pick(locale, 'Cancel job', 'إلغاء المهمة')}
              </Button>
            )}
            <Button
              variant="secondary"
              leadingIcon={<RefreshCw className="size-4" />}
              onClick={refreshSelectedJob}
            >
              {t('common.refresh')}
            </Button>
            <Button variant="primary" onClick={() => setSelectedJobId(null)}>
              {t('common.close')}
            </Button>
          </>
        }
      >
        {detailResource.error && <ErrorState message={detailResource.error.message} onRetry={refreshSelectedJob} />}

        {activeJob && (
          <div className="space-y-4">
            <div className="rounded-control border border-line bg-subtle p-3 grid grid-cols-2 gap-3 text-[13px] leading-[20px]">
              <div>
                <div className="text-muted">{t('common.status')}</div>
                <div className="mt-1">
                  <StatusBadge {...jobStatusBadge(activeJob.status, locale)} />
                </div>
              </div>
              <div>
                <div className="text-muted">{pick(locale, 'Actor', 'المنفّذ')}</div>
                <div className="mt-1 font-mono text-text"><Bdi>{activeJob.actor}</Bdi></div>
              </div>
              <div>
                <div className="text-muted">{pick(locale, 'Started', 'بدأ في')}</div>
                <div className="mt-1 text-text tabular-nums" data-ds-ts="true">
                  <Bdi>{formatDateTime(activeJob.startedAt, locale)}</Bdi>
                </div>
              </div>
              <div>
                <div className="text-muted">{pick(locale, 'Log size', 'حجم السجل')}</div>
                <div className="mt-1 text-text tabular-nums">{formatBytes(activeJob.logBytes, locale)}</div>
              </div>
            </div>

            {activeJob.error && (
              <ErrorState
                title={activeJob.failureClass ?? t('common.failed')}
                message={activeJob.error}
                unknownOutcome={activeJob.failureClass === 'unknown_outcome'}
              />
            )}

            {activeJob.steps.length > 0 && (
              <div className="space-y-2">
                <h3 className="text-[14px] leading-[22px] font-semibold text-text">
                  {pick(locale, 'Execution steps', 'خطوات التنفيذ')}
                </h3>
                <ul className="ps-0 list-none space-y-2">
                  {activeJob.steps.map((step) => (
                    <li
                      key={step.id}
                      className="rounded-control border border-line bg-surface px-3 py-2 flex items-center justify-between gap-3 text-[13px] leading-[20px]"
                    >
                      <div className="min-w-0">
                        <div className="font-medium text-text">{step.title}</div>
                        <div className="text-[12px] leading-[18px] text-muted font-mono">
                          <Bdi>{step.id}</Bdi>
                          {typeof step.durationMs === 'number' && ` · ${formatDuration(step.durationMs / 1000, locale)}`}
                          {step.exitCode !== null && ` · exit ${step.exitCode}`}
                        </div>
                      </div>
                      <StatusBadge
                        tone={
                          step.state === 'succeeded'
                            ? 'ok'
                            : step.state === 'failed'
                              ? 'bad'
                              : step.state === 'running'
                                ? 'info'
                                : step.state === 'unknown'
                                  ? 'warn'
                                  : 'neutral'
                        }
                        label={stateLabel(locale, step.state)}
                      />
                    </li>
                  ))}
                </ul>
              </div>
            )}

            <div className="space-y-2">
              <h3 className="text-[14px] leading-[22px] font-semibold text-text">
                {pick(locale, 'Output log', 'سجل المخرجات')}
              </h3>
              {logResource.error ? (
                <ErrorState message={logResource.error.message} onRetry={refreshSelectedJob} />
              ) : (
                <pre className="rounded-control bg-code text-code-text p-4 font-mono text-[12px] leading-[18px] overflow-x-auto max-h-80 whitespace-pre-wrap break-all">
                  <Bdi>{logText || pick(locale, '(No output recorded yet)', '(لا توجد مخرجات مسجلة بعد)')}</Bdi>
                </pre>
              )}
            </div>
          </div>
        )}
      </Drawer>
    </div>
  )
}
