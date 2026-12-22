import { RefreshCw } from 'lucide-react'
import { useMemo } from 'react'
import { Bdi } from '../../../components/Bdi.tsx'
import { DataTable, type DataTableColumn } from '../../../components/DataTable.tsx'
import { ErrorState } from '../../../components/ErrorState.tsx'
import { PageHeader } from '../../../components/PageHeader.tsx'
import { Skeleton, TableSkeleton } from '../../../components/Skeleton.tsx'
import { StatStrip, type StatItem } from '../../../components/StatStrip.tsx'
import { StatusBadge } from '../../../components/StatusBadge.tsx'
import { Tabs } from '../../../components/Tabs.tsx'
import { ApiError, apiGet } from '../../../lib/api-client.ts'
import { formatBytes, formatDateTime, formatNumber, formatPercent, formatRate } from '../../../lib/formatters.ts'
import { translate, useI18n } from '../../../lib/i18n.tsx'
import { BarMeter } from './BarMeter.tsx'
import { useLiveResource } from '../../../lib/live-resource.ts'
import { useWhmPageMeta } from './hooks.ts'
import type { IoWorkspaceView, MonitoringHistoryRingResponse, WorkspacePageProps } from './types.ts'
import { stateLabel } from '../../../lib/state-labels.ts'
import './messages.ts'

export default function IoMonitorPage(props: WorkspacePageProps) {
  const { title, breadcrumbs } = useWhmPageMeta(props)
  const { locale, t } = useI18n()

  const ioResource = useLiveResource<IoWorkspaceView>(
    (signal) => apiGet<IoWorkspaceView>('/api/server/monitoring/io', { signal }),
    { topics: ['state', 'job', 'host:metrics'] },
  )

  const historyResource = useLiveResource<MonitoringHistoryRingResponse>(
    (signal) => apiGet<MonitoringHistoryRingResponse>('/api/server/monitoring/history?kind=io', { signal }),
    { topics: ['state', 'job', 'host:metrics'] },
  )

  const view = ioResource.data
  const samples = historyResource.data?.samples ?? []
  const ioThroughputSeries = useMemo(
    () =>
      samples
        .map(s => (typeof s.readBps === 'number' && typeof s.writeBps === 'number' ? s.readBps + s.writeBps : null))
        .filter((v): v is number => v !== null && Number.isFinite(v)),
    [samples],
  )
  const iopsSeries = useMemo(
    () => samples.map(s => s.iops).filter((v): v is number => typeof v === 'number' && Number.isFinite(v)),
    [samples],
  )

  const stats = useMemo<StatItem[]>(() => {
    const h = view?.host
    const memPct = h?.memoryUsedBytes !== null && h?.memoryUsedBytes !== undefined && h?.memoryTotalBytes
      ? (h.memoryUsedBytes / h.memoryTotalBytes) * 100
      : null
    const totalRead = (view?.accounts ?? []).reduce((sum, a) => sum + a.readBytesPerSec, 0)
    const totalWrite = (view?.accounts ?? []).reduce((sum, a) => sum + a.writeBytesPerSec, 0)

    return [
      {
        id: 'io-rate',
        label: translate(locale, 'xwhmMonitoring.ioMonitor.aggregateAccountIO'),
        value: view && view.state !== 'unavailable' ? <Bdi>{formatRate(totalRead + totalWrite, locale)}</Bdi> : '—',
        helper: view ? <Bdi>{`${formatRate(totalRead, locale)} R · ${formatRate(totalWrite, locale)} W`}</Bdi> : undefined,
        sparkline: ioThroughputSeries,
      },
      {
        id: 'await',
        label: translate(locale, 'xwhmMonitoring.ioMonitor.diskAwaitLatency'),
        value: view?.disk.awaitMs !== null && view?.disk.awaitMs !== undefined
          ? <Bdi>{`${formatNumber(view.disk.awaitMs, locale, { maximumFractionDigits: 1 })} ms`}</Bdi>
          : '—',
        helper: h?.psiSomeAvg10 !== null && h?.psiSomeAvg10 !== undefined
          ? <Bdi>{`PSI some ${formatNumber(h.psiSomeAvg10, locale, { maximumFractionDigits: 2 })}%`}</Bdi>
          : undefined,
        sparkline: iopsSeries,
      },
      {
        id: 'cpu',
        label: translate(locale, 'xwhmMonitoring.ioMonitor.hostCpuBusy'),
        value: h?.cpuPercent !== null && h?.cpuPercent !== undefined ? formatPercent(h.cpuPercent, locale, 1) : '—',
        helper: h?.loadAvg1m !== null && h?.loadAvg1m !== undefined
          ? <Bdi>{`load1 ${formatNumber(h.loadAvg1m, locale, { minimumFractionDigits: 2, maximumFractionDigits: 2 })}`}</Bdi>
          : undefined,
      },
      {
        id: 'mem',
        label: translate(locale, 'xwhmMonitoring.ioMonitor.hostMemory'),
        value: memPct !== null ? formatPercent(memPct, locale, 1) : '—',
        helper:
          h?.memoryUsedBytes !== null && h?.memoryUsedBytes !== undefined && h?.memoryTotalBytes
            ? <Bdi>{`${formatBytes(h.memoryUsedBytes, locale)} / ${formatBytes(h.memoryTotalBytes, locale)}`}</Bdi>
            : undefined,
      },
    ]
  }, [ioThroughputSeries, iopsSeries, locale, view])

  const accountColumns = useMemo<DataTableColumn<IoWorkspaceView['accounts'][number]>[]>(() => [
    {
      id: 'username',
      header: translate(locale, 'xwhmMonitoring.common.account'),
      cell: (row) => (
        <div>
          <div className="font-mono font-semibold text-text"><Bdi>{row.username}</Bdi></div>
          <div className="text-[12px] text-muted tabular-nums">UID {String(row.uid)}</div>
        </div>
      ),
      sortValue: (row) => row.username,
      mobileRole: 'primary',
    },
    {
      id: 'ioRate',
      header: translate(locale, 'xwhmMonitoring.ioMonitor.readWriteRate'),
      numeric: true,
      cell: (row) => (
        <div className="text-[13px] tabular-nums">
          <div><Bdi>{`R: ${formatRate(row.readBytesPerSec, locale)}`}</Bdi></div>
          <div className="text-muted"><Bdi>{`W: ${formatRate(row.writeBytesPerSec, locale)}`}</Bdi></div>
        </div>
      ),
      sortValue: (row) => row.readBytesPerSec + row.writeBytesPerSec,
      mobileRole: 'secondary',
    },
    {
      id: 'iops',
      header: 'IOPS (R / W)',
      numeric: true,
      cell: (row) => (
        <span className="tabular-nums">
          <Bdi>{`${formatNumber(row.readIops, locale)} / ${formatNumber(row.writeIops, locale)}`}</Bdi>
        </span>
      ),
      sortValue: (row) => row.readIops + row.writeIops,
    },
    {
      id: 'cpuMem',
      header: translate(locale, 'xwhmMonitoring.ioMonitor.cpuRam'),
      numeric: true,
      cell: (row) => (
        <div className="text-[13px] tabular-nums">
          <div>{formatPercent(row.cpuPercent, locale, 1)}</div>
          <div className="text-muted"><Bdi>{formatBytes(row.memoryCurrentBytes, locale)}</Bdi></div>
        </div>
      ),
      sortValue: (row) => row.cpuPercent,
    },
    {
      id: 'statusLevel',
      header: t('common.status'),
      cell: (row) => (
        <StatusBadge
          tone={row.statusLevel === 'ok' ? 'ok' : row.statusLevel === 'warn' ? 'warn' : 'bad'}
          label={stateLabel(locale, row.statusLevel)}
        />
      ),
      sortValue: (row) => row.statusLevel,
      mobileRole: 'metric',
    },
  ], [locale, t])

  const deviceColumns = useMemo<DataTableColumn<IoWorkspaceView['disk']['devices'][number]>[]>(() => [
    {
      id: 'name',
      header: translate(locale, 'xwhmMonitoring.ioMonitor.blockDevice'),
      cell: (row) => <span className="font-mono font-semibold text-text"><Bdi>{row.name}</Bdi></span>,
      sortValue: (row) => row.name,
      mobileRole: 'primary',
    },
    {
      id: 'readAwait',
      header: translate(locale, 'xwhmMonitoring.ioMonitor.readAwaitMs'),
      numeric: true,
      cell: (row) => (
        <span className="tabular-nums">
          {row.readAwaitMs !== null ? formatNumber(row.readAwaitMs, locale, { maximumFractionDigits: 2 }) : '—'}
        </span>
      ),
      mobileRole: 'secondary',
    },
    {
      id: 'writeAwait',
      header: translate(locale, 'xwhmMonitoring.ioMonitor.writeAwaitMs'),
      numeric: true,
      cell: (row) => (
        <span className="tabular-nums">
          {row.writeAwaitMs !== null ? formatNumber(row.writeAwaitMs, locale, { maximumFractionDigits: 2 }) : '—'}
        </span>
      ),
    },
    {
      id: 'util',
      header: translate(locale, 'xwhmMonitoring.ioMonitor.utilization'),
      numeric: true,
      cell: (row) => (
        <div className="min-w-28 space-y-1">
          <div className="text-[12px] tabular-nums">{formatPercent(row.utilPercent, locale, 1)}</div>
          <BarMeter value={row.utilPercent} label={row.name} />
        </div>
      ),
      sortValue: (row) => row.utilPercent,
      mobileRole: 'metric',
    },
  ], [locale])

  return (
    <div className="space-y-6">
      <PageHeader
        title={title}
        breadcrumbs={breadcrumbs}
        statusPill={
          view ? (
            <span className="inline-flex items-center gap-2">
              <StatusBadge
                tone={view.state === 'read' ? 'ok' : view.state === 'partial' ? 'warn' : 'neutral'}
                label={stateLabel(locale, view.state)}
              />
              {view.observedAt && (
                <span className="text-[12px] text-muted tabular-nums" data-ds-ts="true">
                  <Bdi>{formatDateTime(view.observedAt, locale)}</Bdi>
                </span>
              )}
            </span>
          ) : undefined
        }
        secondaryActions={[
          {
            id: 'refresh',
            label: t('common.refresh'),
            icon: <RefreshCw className="size-4" />,
            onSelect: () => {
              ioResource.reload()
              historyResource.reload()
            },
          },
        ]}
      />

      {ioResource.error && (
        <ErrorState
          message={ioResource.error.message}
          unknownOutcome={ioResource.error instanceof ApiError ? ioResource.error.unknownOutcome : false}
          onRetry={ioResource.reload}
        />
      )}

      {ioResource.loading && !view ? (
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
          <StatStrip items={stats} />

          <Tabs
            items={[
              {
                value: 'accounts',
                label: translate(locale, 'xwhmMonitoring.ioMonitor.peraccountIO'),
                content: (
                  <DataTable
                    rows={view?.accounts ?? []}
                    columns={accountColumns}
                    getRowId={(r) => r.username}
                    getRowLabel={(r) => r.username}
                    toolbarExtra={
                      view && view.unmeasuredAccounts > 0 ? (
                        <StatusBadge
                          tone="warn"
                          label={translate(locale, 'xwhmMonitoring.ioMonitor.nUnmeasuredAccounts').replace('{n}', formatNumber(view.unmeasuredAccounts, locale))}
                        />
                      ) : undefined
                    }
                    emptyTitle={translate(locale, 'xwhmMonitoring.ioMonitor.noCgroupIOSamples')}
                    emptyDescription={translate(locale, 'xwhmMonitoring.ioMonitor.accountCgroupV2SlicesAppear')}
                    pageSize={25}
                  />
                ),
              },
              {
                value: 'devices',
                label: translate(locale, 'xwhmMonitoring.ioMonitor.blockDevices'),
                content: (
                  <DataTable
                    rows={view?.disk.devices ?? []}
                    columns={deviceColumns}
                    getRowId={(r) => r.name}
                    getRowLabel={(r) => r.name}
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
