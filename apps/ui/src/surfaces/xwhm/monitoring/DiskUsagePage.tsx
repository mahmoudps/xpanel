import { RefreshCw } from 'lucide-react'
import { useMemo } from 'react'
import { Bdi, IsolatedText } from '../../../components/Bdi.tsx'
import { DataTable, type DataTableColumn } from '../../../components/DataTable.tsx'
import { ErrorState } from '../../../components/ErrorState.tsx'
import { PageHeader } from '../../../components/PageHeader.tsx'
import { Skeleton, TableSkeleton } from '../../../components/Skeleton.tsx'
import { StatStrip, type StatItem } from '../../../components/StatStrip.tsx'
import { StatusBadge } from '../../../components/StatusBadge.tsx'
import { Tabs } from '../../../components/Tabs.tsx'
import { ApiError, apiGet } from '../../../lib/api-client.ts'
import { diskUsedPercent, formatBytes, formatDateTime, formatNumber, formatPercent } from '../../../lib/formatters.ts'
import { translate, useI18n } from '../../../lib/i18n.tsx'
import { BarMeter } from './BarMeter.tsx'
import { useLiveResource } from '../../../lib/live-resource.ts'
import { useWhmPageMeta } from './hooks.ts'
import { diskSplit } from './i18n.ts'
import type { DiskObservation, WorkspacePageProps } from './types.ts'
import { reasonLabel, stateLabel } from '../../../lib/state-labels.ts'
import './messages.ts'

const PSEUDO_FS = new Set(['tmpfs', 'devtmpfs', 'ramfs', 'squashfs', 'overlay', 'efivarfs', 'iso9660'])

export default function DiskUsagePage(props: WorkspacePageProps) {
  const { title, breadcrumbs } = useWhmPageMeta(props)
  const { locale, t } = useI18n()

  const diskResource = useLiveResource<DiskObservation>(
    (signal) => apiGet<DiskObservation>('/api/server/monitoring/disk', { signal }),
    { topics: ['state', 'job', 'host:metrics'] },
  )

  const data = diskResource.data

  const stats = useMemo<StatItem[]>(() => {
    const items = (data?.filesystems.items ?? []).filter(fs => !PSEUDO_FS.has(fs.type) && fs.totalBytes > 0)
    const totalBytes = items.reduce((s, f) => s + f.totalBytes, 0)
    const usedBytes = items.reduce((s, f) => s + f.usedBytes, 0)
    const availBytes = items.reduce((s, f) => s + f.availableBytes, 0)
    const usedPct = diskUsedPercent({ usedBytes, availableBytes: availBytes })

    return [
      {
        id: 'filesystems',
        label: translate(locale, 'xwhmMonitoring.diskUsage.persistentMounts'),
        value: data ? formatNumber(items.length, locale) : '—',
        helper: data ? translate(locale, 'xwhmMonitoring.diskUsage.nTotalMounts').replace('{n}', formatNumber(data.filesystems.items.length, locale)) : undefined,
      },
      {
        id: 'capacity',
        label: translate(locale, 'xwhmMonitoring.diskUsage.totalCapacity'),
        value: data && totalBytes > 0 ? <Bdi>{formatBytes(totalBytes, locale)}</Bdi> : '—',
        helper: data && totalBytes > 0 ? diskSplit({ totalBytes, usedBytes, availableBytes: availBytes }, locale) : undefined,
      },
      {
        id: 'used',
        label: translate(locale, 'xwhmMonitoring.diskUsage.totalUsed'),
        value: usedPct !== null ? formatPercent(usedPct, locale, 1) : '—',
        helper: data && usedBytes > 0
          ? <IsolatedText
              text={translate(locale, 'xwhmMonitoring.diskUsage.usedOfUsable', { used: formatBytes(usedBytes, locale), usable: formatBytes(usedBytes + availBytes, locale) })}
              tokens={[formatBytes(usedBytes, locale), formatBytes(usedBytes + availBytes, locale)]}
            />
          : undefined,
        badge: usedPct !== null ? { tone: usedPct >= 95 ? 'bad' : usedPct >= 85 ? 'warn' : 'ok', label: formatPercent(usedPct, locale, 0) } : undefined,
      },
      {
        id: 'quotas',
        label: translate(locale, 'xwhmMonitoring.diskUsage.accountQuotas'),
        value: data?.accounts.state === 'read' ? formatNumber(data.accounts.items.length, locale) : '—',
        helper: data?.accounts.mount ? <Bdi>{data.accounts.mount}</Bdi> : reasonLabel(locale, data?.accounts.reason),
        badge: data
          ? {
              tone: data.accounts.state === 'read' ? 'ok' : 'neutral',
              label: data.accounts.state === 'read' ? t('states.verified') : t('states.unavailable'),
            }
          : undefined,
      },
    ]
  }, [data, locale, t])

  const fsColumns = useMemo<DataTableColumn<DiskObservation['filesystems']['items'][number]>[]>(() => [
    {
      id: 'mount',
      header: translate(locale, 'xwhmMonitoring.diskUsage.mountPoint'),
      cell: (row) => (
        <div>
          <div className="font-mono font-semibold text-text"><Bdi>{row.mount}</Bdi></div>
          <div className="text-[12px] text-muted font-mono"><Bdi>{row.filesystem}</Bdi> · <Bdi>{row.type}</Bdi></div>
        </div>
      ),
      sortValue: (row) => row.mount,
      mobileRole: 'primary',
    },
    {
      id: 'space',
      header: translate(locale, 'xwhmMonitoring.common.usedTotal'),
      numeric: true,
      cell: (row) => (
        <div className="text-[13px] tabular-nums">
          <div><Bdi>{`${formatBytes(row.usedBytes, locale)} / ${formatBytes(row.totalBytes, locale)}`}</Bdi></div>
          <div className="text-[12px] text-muted">{diskSplit(row, locale)}</div>
        </div>
      ),
      sortValue: (row) => row.usedBytes,
      mobileRole: 'secondary',
    },
    {
      id: 'pct',
      header: translate(locale, 'xwhmMonitoring.common.usage'),
      numeric: true,
      cell: (row) => {
        const pct = diskUsedPercent(row)
        return (
          <div className="min-w-28 space-y-1">
            <div className="text-[12px] tabular-nums">{pct === null ? '—' : formatPercent(pct, locale, 1)}</div>
            <BarMeter value={pct} label={row.mount} warnAt={85} badAt={95} />
          </div>
        )
      },
      sortValue: (row) => diskUsedPercent(row) ?? -1,
      mobileRole: 'metric',
    },
    {
      id: 'inodes',
      header: translate(locale, 'xwhmMonitoring.diskUsage.inodes'),
      numeric: true,
      cell: (row) => {
        if (!row.inodes) return <span className="text-muted">—</span>
        const pct = row.inodes.total > 0 ? (row.inodes.used / row.inodes.total) * 100 : 0
        return (
          <div className="text-[12px] tabular-nums">
            <div>{formatNumber(row.inodes.used, locale)} / {formatNumber(row.inodes.total, locale)}</div>
            <div className="text-muted">{formatPercent(pct, locale, 1)}</div>
          </div>
        )
      },
    },
  ], [locale])

  const quotaColumns = useMemo<DataTableColumn<DiskObservation['accounts']['items'][number]>[]>(() => [
    {
      id: 'username',
      header: translate(locale, 'xwhmMonitoring.common.account'),
      cell: (row) => <span className="font-mono font-semibold text-text"><Bdi>{row.username}</Bdi></span>,
      sortValue: (row) => row.username,
      mobileRole: 'primary',
    },
    {
      id: 'used',
      header: translate(locale, 'xwhmMonitoring.diskUsage.used'),
      numeric: true,
      cell: (row) => (
        <span className="tabular-nums">
          {row.usedBytes !== null ? <Bdi>{formatBytes(row.usedBytes, locale)}</Bdi> : '—'}
        </span>
      ),
      sortValue: (row) => row.usedBytes ?? -1,
      mobileRole: 'secondary',
    },
    {
      id: 'limit',
      header: translate(locale, 'xwhmMonitoring.diskUsage.hardLimit'),
      numeric: true,
      cell: (row) => (
        <span className="tabular-nums">
          {row.limitBytes !== null ? <Bdi>{formatBytes(row.limitBytes, locale)}</Bdi> : translate(locale, 'xwhmMonitoring.common.unlimited')}
        </span>
      ),
      sortValue: (row) => row.limitBytes ?? Number.MAX_SAFE_INTEGER,
    },
    {
      id: 'pct',
      header: translate(locale, 'xwhmMonitoring.diskUsage.quotaUsage'),
      numeric: true,
      cell: (row) => {
        if (row.usedBytes === null || row.limitBytes === null || row.limitBytes <= 0) {
          return <span className="text-muted">—</span>
        }
        const pct = (row.usedBytes / row.limitBytes) * 100
        return (
          <div className="min-w-28 space-y-1">
            <div className="text-[12px] tabular-nums">{formatPercent(pct, locale, 1)}</div>
            <BarMeter value={pct} label={row.username} warnAt={80} badAt={95} />
          </div>
        )
      },
      mobileRole: 'metric',
    },
  ], [locale])

  return (
    <div className="space-y-6">
      <PageHeader
        title={title}
        breadcrumbs={breadcrumbs}
        statusPill={
          data?.observedAt ? (
            <span className="inline-flex items-center gap-2">
              <StatusBadge tone={data.filesystems.state === 'read' ? 'ok' : 'neutral'} label={stateLabel(locale, data.filesystems.state)} />
              <span className="text-[12px] text-muted tabular-nums" data-ds-ts="true">
                <Bdi>{formatDateTime(data.observedAt, locale)}</Bdi>
              </span>
            </span>
          ) : undefined
        }
        secondaryActions={[
          {
            id: 'refresh',
            label: t('common.refresh'),
            icon: <RefreshCw className="size-4" />,
            onSelect: diskResource.reload,
          },
        ]}
      />

      {diskResource.error && (
        <ErrorState
          message={diskResource.error.message}
          unknownOutcome={diskResource.error instanceof ApiError ? diskResource.error.unknownOutcome : false}
          onRetry={diskResource.reload}
        />
      )}

      {diskResource.loading && !data ? (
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

          <Tabs
            items={[
              {
                value: 'filesystems',
                label: translate(locale, 'xwhmMonitoring.diskUsage.filesystems'),
                content: (
                  <DataTable
                    rows={data?.filesystems.items ?? []}
                    columns={fsColumns}
                    getRowId={(r) => r.mount}
                    getRowLabel={(r) => `${r.mount} ${r.filesystem} ${r.type}`}
                    pageSize={25}
                  />
                ),
              },
              {
                value: 'quotas',
                label: translate(locale, 'xwhmMonitoring.diskUsage.accountDiskQuotas'),
                content: (
                  <DataTable
                    rows={data?.accounts.items ?? []}
                    columns={quotaColumns}
                    getRowId={(r) => r.username}
                    getRowLabel={(r) => r.username}
                    emptyTitle={translate(locale, 'xwhmMonitoring.diskUsage.accountQuotaReportUnavailable')}
                    emptyDescription={reasonLabel(locale, data?.accounts.reason) ?? translate(locale, 'xwhmMonitoring.diskUsage.noQuotaRecordsReportedHome')}
                    pageSize={25}
                  />
                ),
              },
            ]}
          />
        </>
      )}
    </div>
  )
}
