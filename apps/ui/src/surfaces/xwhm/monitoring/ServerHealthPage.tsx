import { Eye, RefreshCw } from 'lucide-react'
import { useMemo, useState } from 'react'
import { Link } from 'react-router'
import { Bdi } from '../../../components/Bdi.tsx'
import { Button } from '../../../components/Button.tsx'
import { DataTable, type DataTableColumn, type RowAction } from '../../../components/DataTable.tsx'
import { Drawer } from '../../../components/Drawer.tsx'
import { ErrorState } from '../../../components/ErrorState.tsx'
import { MessageText } from '../../../components/MessageText.tsx'
import { PageHeader } from '../../../components/PageHeader.tsx'
import { Skeleton, TableSkeleton } from '../../../components/Skeleton.tsx'
import { StatStrip, type StatItem } from '../../../components/StatStrip.tsx'
import { StatusBadge } from '../../../components/StatusBadge.tsx'
import { ApiError, apiGet } from '../../../lib/api-client.ts'
import { useAuth } from '../../../lib/auth-context.tsx'
import { formatDateTime, formatNumber } from '../../../lib/formatters.ts'
import { translate, useI18n } from '../../../lib/i18n.tsx'
import { useLiveResource } from '../../../lib/live-resource.ts'
import { useWhmPageMeta } from './hooks.ts'
import { healthCheckLabel, healthEvidence, healthReasonLabel, healthStateBadge } from './i18n.ts'
import { opsAssistantRoute } from './ops-assistant-route.ts'
import type { ServerHealthCheck, ServerHealthReport, WorkspacePageProps } from './types.ts'
import './messages.ts'

type HealthSnapshot = Pick<ServerHealthReport, 'counts' | 'host'> & {
  readonly checks: readonly Pick<ServerHealthCheck, 'state'>[]
}

export function HealthSummary({ report, stale }: { report: HealthSnapshot; stale: boolean }) {
  const { locale, t } = useI18n()
  if (stale) return <StatusBadge tone="warn" label={t('states.partialDataTitle')} />
  if (report.counts.problem > 0) return <StatusBadge tone="bad" label={translate(locale, 'xwhmMonitoring.serverHealth.actionNeeded')} />
  if (report.counts.warning > 0) return <StatusBadge tone="warn" label={translate(locale, 'xwhmMonitoring.serverHealth.warningsPresent')} />
  if (report.host !== 'read' || report.checks.length === 0) {
    return <StatusBadge tone="neutral" label={t('states.unavailable')} />
  }
  if (report.counts.unavailable !== 0 || report.counts.ok !== report.checks.length || report.checks.some(c => c.state !== 'ok')) {
    return <StatusBadge tone="neutral" label={t('states.partialDataTitle')} />
  }
  return <StatusBadge tone="ok" label={translate(locale, 'xwhmMonitoring.serverHealth.allChecksHealthy')} />
}

export default function ServerHealthPage(props: WorkspacePageProps) {
  const { title, breadcrumbs } = useWhmPageMeta(props)
  const { locale, t } = useI18n()
  const { surface, me } = useAuth()
  const assistantRoute = opsAssistantRoute(surface, me)

  const [selectedId, setSelectedId] = useState<ServerHealthCheck['id'] | null>(null)

  const healthResource = useLiveResource<ServerHealthReport>(
    (signal) => apiGet<ServerHealthReport>('/api/server/server-health', { signal }),
    { topics: ['state', 'job', 'host:metrics', 'host:services'] },
  )

  const report = healthResource.data

  const selectedCheck = report?.checks.find(check => check.id === selectedId) ?? null

  const stats = useMemo<StatItem[]>(() => {
    const counts = report?.counts
    return [
      {
        id: 'ok',
        label: translate(locale, 'xwhmMonitoring.serverHealth.healthyChecks'),
        value: counts ? formatNumber(counts.ok, locale) : '—',
        badge: counts && counts.ok > 0 && !healthResource.stale ? { tone: 'ok', label: translate(locale, 'xwhmMonitoring.common.healthy') } : undefined,
      },
      {
        id: 'warning',
        label: translate(locale, 'xwhmMonitoring.serverHealth.warnings'),
        value: counts ? formatNumber(counts.warning, locale) : '—',
        badge: counts && counts.warning > 0 ? { tone: 'warn', label: translate(locale, 'xwhmMonitoring.serverHealth.warning') } : undefined,
      },
      {
        id: 'problem',
        label: translate(locale, 'xwhmMonitoring.common.problems'),
        value: counts ? formatNumber(counts.problem, locale) : '—',
        badge: counts && counts.problem > 0 ? { tone: 'bad', label: translate(locale, 'xwhmMonitoring.common.problem') } : undefined,
      },
      {
        id: 'unavailable',
        label: translate(locale, 'common.unavailable'),
        value: counts ? formatNumber(counts.unavailable, locale) : '—',
      },
    ]
  }, [healthResource.stale, locale, report])

  // What needs attention stands first, as on the server dashboard; the sort keeps the order inside each part.
  const checks = useMemo(
    () => [...(report?.checks ?? [])].sort((a, b) => Number(a.state === 'ok') - Number(b.state === 'ok')),
    [report],
  )

  const columns = useMemo<DataTableColumn<ServerHealthCheck>[]>(() => [
    {
      id: 'check',
      header: translate(locale, 'xwhmMonitoring.serverHealth.healthCheck'),
      cell: (row) => (
        <div className="min-w-0">
          <div className="font-medium text-text">{healthCheckLabel(row.id, locale)}</div>
          <div className="text-[12px] leading-[18px] text-muted"><MessageText message={healthReasonLabel(row.reason, locale)} /></div>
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
      header: translate(locale, 'xwhmMonitoring.serverHealth.observedEvidence'),
      cell: (row) => (
        <span className="text-[13px] leading-[20px] text-text-2 tabular-nums">{healthEvidence(row.id, row, locale) ?? '—'}</span>
      ),
      mobileRole: 'secondary',
    },
  ], [locale, t])

  const rowActions = useMemo<RowAction<ServerHealthCheck>[]>(() => [
    {
      id: 'inspect',
      action: (row) => row.items && row.items.length > 0 && (
        <Button
          variant="secondary"
          size="sm"
          leadingIcon={<Eye className="size-3.5" />}
          onClick={() => setSelectedId(row.id)}
        >
          {translate(locale, 'xwhmMonitoring.serverHealth.inspectCount').replace('{count}', formatNumber(row.items.length, locale))}
        </Button>
      ),
    },
  ], [locale])

  return (
    <div className="space-y-6">
      <PageHeader
        title={title}
        breadcrumbs={breadcrumbs}
        subtitle={assistantRoute && (
          <Link to={assistantRoute} className="inline-flex min-h-6 items-center font-medium text-accent underline underline-offset-2">
            {translate(locale, 'xwhmMonitoring.serverHealth.openOpsAssistant')}
          </Link>
        )}
        statusPill={report && (
          <span className="inline-flex items-center gap-2">
            <HealthSummary report={report} stale={healthResource.stale} />
            {report.observedAt && (
              <span className="text-[12px] text-muted tabular-nums" data-ds-ts="true">
                <Bdi>{formatDateTime(report.observedAt, locale)}</Bdi>
              </span>
            )}
          </span>
        )}
        primaryAction={{
          label: translate(locale, 'xwhmMonitoring.serverHealth.checkAgain'),
          icon: <RefreshCw className="size-4" />,
          disabled: healthResource.loading,
          onClick: healthResource.reload,
        }}
      />

      {healthResource.stale && <ErrorState tone="warn" title={t('states.partialDataTitle')} message={t('states.stale')} onRetry={healthResource.reload} />}
      {healthResource.error && (
        <ErrorState
          message={healthResource.error.message}
          unknownOutcome={healthResource.error instanceof ApiError ? healthResource.error.unknownOutcome : false}
          onRetry={healthResource.reload}
        />
      )}

      {healthResource.loading && !report ? (
        <div className="space-y-6" aria-busy="true">
          <div className="grid grid-cols-2 lg:grid-cols-4 gap-4">
            <Skeleton heightClass="h-28" />
            <Skeleton heightClass="h-28" />
            <Skeleton heightClass="h-28" />
            <Skeleton heightClass="h-28" />
          </div>
          <TableSkeleton rows={6} columns={4} />
        </div>
      ) : report ? (
        <>
          <StatStrip items={stats} />
          <DataTable
            rows={checks}
            columns={columns}
            rowActions={rowActions}
            getRowId={(row) => row.id}
            getRowLabel={(row) => `${healthCheckLabel(row.id, locale)} ${healthReasonLabel(row.reason, locale)} ${healthEvidence(row.id, row, locale) ?? ''}`}
            searchPlaceholder={translate(locale, 'xwhmMonitoring.serverHealth.filterHealthChecks')}
            pageSize={25}
          />
        </>
      ) : null}

      <Drawer
        open={selectedCheck !== null}
        onOpenChange={(open) => {
          if (!open) setSelectedId(null)
        }}
        title={selectedCheck ? healthCheckLabel(selectedCheck.id, locale) : ''}
        description={selectedCheck ? healthEvidence(selectedCheck.id, selectedCheck, locale) ?? undefined : undefined}
        footer={
          <Button variant="primary" onClick={() => setSelectedId(null)}>
            {t('common.close')}
          </Button>
        }
      >
        {selectedCheck && (
          <div className="space-y-3">
            {selectedCheck.omitted !== undefined && selectedCheck.omitted > 0 && (
              <p className="text-[13px] leading-[20px] text-muted">
                {translate(locale, 'xwhmMonitoring.serverHealth.countAdditionalItemsOmittedBeyond', { count: formatNumber(selectedCheck.omitted, locale) })}
              </p>
            )}
            {(selectedCheck.items ?? []).map((item, idx) => {
              const badge = healthStateBadge(item.state, locale)
              const evidence = healthEvidence(selectedCheck.id, item, locale)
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
                  <div className="text-[13px] leading-[20px] text-text-2"><MessageText message={healthReasonLabel(item.reason, locale)} /></div>
                  {evidence && <div className="text-[12px] leading-[18px] text-muted tabular-nums">{evidence}</div>}
                  {item.reason === 'service_open' && (
                    <Link to="/whm/databases/redis" className="inline-flex min-h-6 items-center text-[13px] font-medium text-accent underline underline-offset-2">
                      {translate(locale, 'xwhmMonitoring.serverHealth.openRedis')}
                    </Link>
                  )}
                </div>
              )
            })}
          </div>
        )}
      </Drawer>
    </div>
  )
}
