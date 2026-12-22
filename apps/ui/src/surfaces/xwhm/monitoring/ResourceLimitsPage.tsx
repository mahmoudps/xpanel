import { Eye, RefreshCw } from 'lucide-react'
import { useMemo, useState } from 'react'
import { Bdi } from '../../../components/Bdi.tsx'
import { Button } from '../../../components/Button.tsx'
import { DataTable, type DataTableColumn, type RowAction } from '../../../components/DataTable.tsx'
import { Drawer } from '../../../components/Drawer.tsx'
import { ErrorState } from '../../../components/ErrorState.tsx'
import { PageHeader } from '../../../components/PageHeader.tsx'
import { Skeleton, TableSkeleton } from '../../../components/Skeleton.tsx'
import { StatStrip, type StatItem } from '../../../components/StatStrip.tsx'
import { StatusBadge } from '../../../components/StatusBadge.tsx'
import { ApiError, apiGet } from '../../../lib/api-client.ts'
import { formatBytes, formatNumber, formatPercent, formatRate } from '../../../lib/formatters.ts'
import { translate, useI18n } from '../../../lib/i18n.tsx'
import { BarMeter } from './BarMeter.tsx'
import { useLiveResource } from '../../../lib/live-resource.ts'
import { useWhmPageMeta } from './hooks.ts'
import type { AccountLimits, AccountLimitRow, LimitResource, ServerLimitsReport, WorkspacePageProps } from './types.ts'
import { stateLabel } from '../../../lib/state-labels.ts'
import './messages.ts'

export default function ResourceLimitsPage(props: WorkspacePageProps) {
  const { title, breadcrumbs } = useWhmPageMeta(props)
  const { locale, t } = useI18n()

  const [selectedAccount, setSelectedAccount] = useState<AccountLimits | null>(null)

  const limitsResource = useLiveResource<ServerLimitsReport>(
    (signal) => apiGet<ServerLimitsReport>('/api/server/server-limits', { signal }),
    { topics: ['state', 'job', 'host:metrics'] },
  )

  const report = limitsResource.data
  const accounts = report?.accounts ?? []

  const stats = useMemo<StatItem[]>(() => {
    const totalHigh = accounts.reduce((s, a) => s + a.high, 0)
    const totalDrift = accounts.reduce((s, a) => s + a.drift, 0)
    return [
      {
        id: 'accounts',
        label: translate(locale, 'xwhmMonitoring.resourceLimits.observedAccounts'),
        value: report ? formatNumber(accounts.length, locale) : '—',
      },
      {
        id: 'high',
        label: translate(locale, 'xwhmMonitoring.resourceLimits.highUsageAlerts'),
        value: report ? formatNumber(totalHigh, locale) : '—',
        badge: report ? { tone: totalHigh > 0 ? 'warn' : 'ok', label: totalHigh > 0 ? translate(locale, 'xwhmMonitoring.resourceLimits.high') : translate(locale, 'xwhmMonitoring.resourceLimits.normal') } : undefined,
      },
      {
        id: 'drift',
        label: translate(locale, 'xwhmMonitoring.resourceLimits.enforcementDrift'),
        value: report ? formatNumber(totalDrift, locale) : '—',
        badge: report ? { tone: totalDrift > 0 ? 'bad' : 'ok', label: totalDrift > 0 ? translate(locale, 'xwhmMonitoring.resourceLimits.drift') : translate(locale, 'xwhmMonitoring.resourceLimits.matched') } : undefined,
      },
    ]
  }, [accounts, locale, report])

  const resourceLabel = (id: LimitResource): string => {
    const map: Record<LimitResource, string> = {
      cpu: 'xwhmMonitoring.resourceLimits.map.cpu',
      memory: 'xwhmMonitoring.resourceLimits.map.memory',
      processes: 'xwhmMonitoring.resourceLimits.map.processes',
      'io-read-bps': 'xwhmMonitoring.resourceLimits.map.ioReadBps',
      'io-write-bps': 'xwhmMonitoring.resourceLimits.map.ioWriteBps',
      'io-read-iops': 'xwhmMonitoring.resourceLimits.map.ioReadIops',
      'io-write-iops': 'xwhmMonitoring.resourceLimits.map.ioWriteIops',
      disk: 'xwhmMonitoring.resourceLimits.map.disk',
    }
    return translate(locale, map[id])
  }

  const formatLimitValue = (id: LimitResource, value: AccountLimitRow['limit']): string => {
    if (value === null) return '—'
    if (value === 'unlimited') return translate(locale, 'xwhmMonitoring.common.unlimited')
    if (id === 'memory' || id === 'disk') return formatBytes(value * 1024 * 1024, locale)
    if (id === 'io-read-bps' || id === 'io-write-bps') return formatRate(value, locale)
    if (id === 'io-read-iops' || id === 'io-write-iops') return formatNumber(value, locale, { maximumFractionDigits: 1 })
    if (id === 'cpu') return formatPercent(value, locale, 1)
    return formatNumber(value, locale)
  }

  const columns = useMemo<DataTableColumn<AccountLimits>[]>(() => [
    {
      id: 'username',
      header: translate(locale, 'xwhmMonitoring.common.account'),
      cell: (row) => (
        <div>
          <div className="font-mono font-semibold text-text"><Bdi>{row.username}</Bdi></div>
          <div className="text-[12px] text-muted">{row.plan ?? '—'}</div>
        </div>
      ),
      sortValue: (row) => row.username,
      mobileRole: 'primary',
    },
    {
      id: 'slice',
      header: translate(locale, 'xwhmMonitoring.resourceLimits.cgroupSlice'),
      cell: (row) => (
        <StatusBadge
          tone={row.slice === 'read' ? 'ok' : row.slice === 'not-active' ? 'info' : 'neutral'}
          label={stateLabel(locale, row.slice)}
        />
      ),
      sortValue: (row) => row.slice,
      mobileRole: 'secondary',
    },
    {
      id: 'drift',
      header: translate(locale, 'xwhmMonitoring.resourceLimits.driftHeader'),
      numeric: true,
      cell: (row) => (
        <StatusBadge
          tone={row.drift > 0 ? 'bad' : 'ok'}
          label={formatNumber(row.drift, locale)}
        />
      ),
      sortValue: (row) => row.drift,
      mobileRole: 'metric',
    },
    {
      id: 'high',
      header: translate(locale, 'xwhmMonitoring.resourceLimits.highUsage'),
      numeric: true,
      cell: (row) => (
        <StatusBadge
          tone={row.high > 0 ? 'warn' : 'neutral'}
          label={formatNumber(row.high, locale)}
        />
      ),
      sortValue: (row) => row.high,
    },
  ], [locale])

  const rowActions = useMemo<RowAction<AccountLimits>[]>(() => [
    {
      id: 'inspect',
      action: (row) => (
        <Button
          variant="secondary"
          size="sm"
          leadingIcon={<Eye className="size-3.5" />}
          onClick={() => setSelectedAccount(row)}
        >
          {translate(locale, 'xwhmMonitoring.resourceLimits.inspect')}
        </Button>
      ),
    },
  ], [locale])

  return (
    <div className="space-y-6">
      <PageHeader
        title={title}
        breadcrumbs={breadcrumbs}
        secondaryActions={[
          {
            id: 'refresh',
            label: t('common.refresh'),
            icon: <RefreshCw className="size-4" />,
            onSelect: limitsResource.reload,
          },
        ]}
      />

      {limitsResource.error && (
        <ErrorState
          message={limitsResource.error.message}
          unknownOutcome={limitsResource.error instanceof ApiError ? limitsResource.error.unknownOutcome : false}
          onRetry={limitsResource.reload}
        />
      )}

      {limitsResource.loading && !report ? (
        <div className="space-y-6" aria-busy="true">
          <div className="grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-4 gap-4">
            <Skeleton heightClass="h-28" />
            <Skeleton heightClass="h-28" />
            <Skeleton heightClass="h-28" />
            <Skeleton heightClass="h-28" />
          </div>
          <TableSkeleton rows={6} columns={5} />
        </div>
      ) : (
        <>
          <DataTable
            rows={accounts}
            columns={columns}
            rowActions={rowActions}
            getRowId={(r) => r.username}
            getRowLabel={(r) => `${r.username} ${r.plan ?? ''}`}
            emptyTitle={translate(locale, 'xwhmMonitoring.resourceLimits.noAccountsInspect')}
            pageSize={25}
          />
          <StatStrip items={stats} />
        </>
      )}

      <Drawer
        open={selectedAccount !== null}
        onOpenChange={(open) => {
          if (!open) setSelectedAccount(null)
        }}
        title={selectedAccount?.username ?? ''}
        description={selectedAccount?.plan ?? undefined}
        footer={
          <Button variant="primary" onClick={() => setSelectedAccount(null)}>
            {t('common.close')}
          </Button>
        }
      >
        {selectedAccount && (
          <div className="space-y-3">
            {selectedAccount.rows.map((row) => (
              <div key={row.id} className="rounded-control border border-line bg-subtle p-3 space-y-2">
                <div className="flex items-center justify-between gap-2">
                  <span className="text-[14px] font-semibold text-text">{resourceLabel(row.id)}</span>
                  <StatusBadge
                    tone={row.enforcement === 'match' ? 'ok' : row.enforcement === 'drift' ? 'bad' : 'neutral'}
                    label={stateLabel(locale, row.enforcement)}
                  />
                </div>
                <div className="grid grid-cols-2 gap-2 text-[12px] leading-[18px]">
                  <div>
                    <span className="text-muted">{translate(locale, 'xwhmMonitoring.resourceLimits.planLimit')}: </span>
                    <span className="text-text tabular-nums"><Bdi>{formatLimitValue(row.id, row.limit)}</Bdi></span>
                  </div>
                  <div>
                    <span className="text-muted">{translate(locale, 'xwhmMonitoring.resourceLimits.usage')}: </span>
                    <span className="text-text tabular-nums"><Bdi>{formatLimitValue(row.id, row.usage)}</Bdi></span>
                  </div>
                </div>
                {row.percent !== null && (
                  <BarMeter value={row.percent} label={resourceLabel(row.id)} warnAt={report?.highPercent ?? 90} />
                )}
                {row.enforcement === 'drift' && (
                  <div className="text-[12px] leading-[18px]">
                    <span className="text-muted">{translate(locale, 'xwhmMonitoring.resourceLimits.appliedServer')}: </span>
                    <span className="text-text tabular-nums"><Bdi>{formatLimitValue(row.id, row.enforced)}</Bdi></span>
                  </div>
                )}
              </div>
            ))}
          </div>
        )}
      </Drawer>
    </div>
  )
}
