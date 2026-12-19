import { Eye, RefreshCw } from 'lucide-react'
import { useMemo, useState } from 'react'
import { Link } from 'react-router'
import { Bdi } from '../../../components/Bdi.tsx'
import { Button } from '../../../components/Button.tsx'
import { DataTable, type DataTableColumn } from '../../../components/DataTable.tsx'
import { Drawer } from '../../../components/Drawer.tsx'
import { ErrorState } from '../../../components/ErrorState.tsx'
import { PageHeader } from '../../../components/PageHeader.tsx'
import { Skeleton, TableSkeleton } from '../../../components/Skeleton.tsx'
import { StatStrip, type StatItem } from '../../../components/StatStrip.tsx'
import { StatusBadge } from '../../../components/StatusBadge.tsx'
import { ApiError, apiGet } from '../../../lib/api-client.ts'
import { useAuth } from '../../../lib/auth-context.tsx'
import { formatDateTime, formatNumber } from '../../../lib/formatters.ts'
import { useI18n } from '../../../lib/i18n.tsx'
import { useLiveResource } from '../../../lib/live-resource.ts'
import { useWhmPageMeta } from './hooks.ts'
import { healthCheckLabel, healthStateBadge, pick } from './i18n.ts'
import { opsAssistantRoute } from './ops-assistant-route.ts'
import type { ServerHealthCheck, ServerHealthReport, WorkspacePageProps } from './types.ts'

export default function ServerHealthPage(props: WorkspacePageProps) {
  const { title, breadcrumbs } = useWhmPageMeta(props)
  const { locale, t } = useI18n()
  const { surface, me } = useAuth()
  const assistantRoute = opsAssistantRoute(surface, me)

  const [selectedCheck, setSelectedCheck] = useState<ServerHealthCheck | null>(null)

  const healthResource = useLiveResource<ServerHealthReport>(
    (signal) => apiGet<ServerHealthReport>('/api/server/server-health', { signal }),
    { topics: ['state', 'job', 'host:metrics', 'host:services'] },
  )

  const report = healthResource.data

  const overallBadge = useMemo(() => {
    if (!report) return null
    if (report.counts.problem > 0) return <StatusBadge tone="bad" label={pick(locale, 'Action needed', 'يتطلب تدخلًا')} />
    if (report.counts.warning > 0) return <StatusBadge tone="warn" label={pick(locale, 'Warnings present', 'توجد تحذيرات')} />
    if (report.host === 'unavailable') return <StatusBadge tone="neutral" label={t('states.unavailable')} />
    return <StatusBadge tone="ok" label={pick(locale, 'All checks healthy', 'جميع الفحوصات سليمة')} />
  }, [locale, report, t])

  const stats = useMemo<StatItem[]>(() => {
    const counts = report?.counts
    return [
      {
        id: 'ok',
        label: pick(locale, 'Healthy checks', 'الفحوصات السليمة'),
        value: counts ? formatNumber(counts.ok, locale) : '—',
        badge: { tone: 'ok', label: pick(locale, 'Healthy', 'سليم') },
      },
      {
        id: 'warning',
        label: pick(locale, 'Warnings', 'التحذيرات'),
        value: counts ? formatNumber(counts.warning, locale) : '—',
        badge: counts && counts.warning > 0 ? { tone: 'warn', label: pick(locale, 'Warning', 'تحذير') } : undefined,
      },
      {
        id: 'problem',
        label: pick(locale, 'Problems', 'المشكلات'),
        value: counts ? formatNumber(counts.problem, locale) : '—',
        badge: counts && counts.problem > 0 ? { tone: 'bad', label: pick(locale, 'Problem', 'مشكلة') } : undefined,
      },
      {
        id: 'unavailable',
        label: pick(locale, 'Unavailable', 'غير متاح'),
        value: counts ? formatNumber(counts.unavailable, locale) : '—',
        helper: report?.observedAt ? (
          <span data-ds-ts="true">
            <Bdi>{formatDateTime(report.observedAt, locale)}</Bdi>
          </span>
        ) : undefined,
      },
    ]
  }, [locale, report])

  const columns = useMemo<DataTableColumn<ServerHealthCheck>[]>(() => [
    {
      id: 'check',
      header: pick(locale, 'Health check', 'الفحص'),
      cell: (row) => (
        <div className="min-w-0">
          <div className="font-medium text-text">{healthCheckLabel(row.id, locale)}</div>
          <div className="text-[12px] leading-[18px] text-muted font-mono">
            <Bdi>{row.reason}</Bdi>
          </div>
        </div>
      ),
      sortValue: (row) => healthCheckLabel(row.id, locale),
      mobileRole: 'primary',
    },
    {
      id: 'state',
      header: t('common.status'),
      cell: (row) => {
        const badge = healthStateBadge(row.state, locale)
        return <StatusBadge tone={badge.tone} label={badge.label} />
      },
      sortValue: (row) => row.state,
      mobileRole: 'metric',
    },
    {
      id: 'evidence',
      header: pick(locale, 'Observed evidence', 'الأدلة المرصودة'),
      cell: (row) => (
        <span className="text-[13px] leading-[20px] text-text-2 font-mono break-all">
          <Bdi>{row.evidence}</Bdi>
        </span>
      ),
      mobileRole: 'secondary',
    },
    {
      id: 'items',
      header: t('common.details'),
      align: 'end',
      mobileRole: 'actions',
      cell: (row) =>
        row.items && row.items.length > 0 ? (
          <Button
            variant="secondary"
            size="sm"
            leadingIcon={<Eye className="size-3.5" />}
            onClick={() => setSelectedCheck(row)}
          >
            {pick(locale, 'Inspect ({count})', 'فحص ({count})').replace('{count}', formatNumber(row.items.length, locale))}
          </Button>
        ) : (
          <span className="text-[12px] text-muted">—</span>
        ),
    },
  ], [locale, t])

  return (
    <div className="space-y-6">
      <PageHeader
        title={title}
        breadcrumbs={breadcrumbs}
        subtitle={assistantRoute && (
          <Link to={assistantRoute} className="inline-flex min-h-6 items-center font-medium text-accent underline underline-offset-2">
            {pick(locale, 'Open Ops Assistant', 'فتح مساعد العمليات')}
          </Link>
        )}
        statusPill={overallBadge}
        primaryAction={{
          label: pick(locale, 'Check again', 'فحص مجددًا'),
          icon: <RefreshCw className="size-4" />,
          disabled: healthResource.loading,
          onClick: healthResource.reload,
        }}
      />

      {healthResource.error && (
        <ErrorState
          message={healthResource.error.message}
          unknownOutcome={healthResource.error instanceof ApiError ? healthResource.error.unknownOutcome : false}
          onRetry={healthResource.reload}
        />
      )}

      {healthResource.loading && !report ? (
        <div className="space-y-6" aria-busy="true">
          <div className="grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-4 gap-4">
            <Skeleton heightClass="h-28" />
            <Skeleton heightClass="h-28" />
            <Skeleton heightClass="h-28" />
            <Skeleton heightClass="h-28" />
          </div>
          <TableSkeleton rows={6} columns={4} />
        </div>
      ) : (
        <>
          <StatStrip items={stats} />
          <DataTable
            rows={report?.checks ?? []}
            columns={columns}
            getRowId={(row) => row.id}
            getRowLabel={(row) => `${healthCheckLabel(row.id, locale)} ${row.reason} ${row.evidence}`}
            searchPlaceholder={pick(locale, 'Filter health checks...', 'تصفية فحوصات الصحة...')}
            pageSize={25}
          />
        </>
      )}

      <Drawer
        open={selectedCheck !== null}
        onOpenChange={(open) => {
          if (!open) setSelectedCheck(null)
        }}
        title={selectedCheck ? healthCheckLabel(selectedCheck.id, locale) : ''}
        description={selectedCheck?.evidence}
        footer={
          <Button variant="primary" onClick={() => setSelectedCheck(null)}>
            {t('common.close')}
          </Button>
        }
      >
        {selectedCheck && (
          <div className="space-y-3">
            {selectedCheck.omitted !== undefined && selectedCheck.omitted > 0 && (
              <p className="text-[13px] leading-[20px] text-muted">
                {pick(locale, '{count} additional items omitted beyond the 25-item cap.', 'تم إخفاء {count} عنصر إضافي بعد حد 25 عنصرًا.').replace('{count}', formatNumber(selectedCheck.omitted, locale))}
              </p>
            )}
            {(selectedCheck.items ?? []).map((item, idx) => {
              const badge = healthStateBadge(item.state, locale)
              return (
                <div
                  key={`${item.name}-${idx}`}
                  className="rounded-control border border-line bg-subtle p-3 space-y-1"
                >
                  <div className="flex items-center justify-between gap-2">
                    <span className="font-mono text-[13px] leading-[20px] font-semibold text-text">
                      <Bdi>{item.name}</Bdi>
                    </span>
                    <StatusBadge tone={badge.tone} label={badge.label} />
                  </div>
                  <div className="text-[12px] leading-[18px] text-muted font-mono">
                    <Bdi>{item.reason}</Bdi>
                  </div>
                  <div className="text-[12px] leading-[18px] text-text-2 font-mono break-all">
                    <Bdi>{item.evidence}</Bdi>
                  </div>
                </div>
              )
            })}
          </div>
        )}
      </Drawer>
    </div>
  )
}
