import { RefreshCw } from 'lucide-react'
import { useEffect, useMemo, useState } from 'react'
import { Bdi } from '../../../components/Bdi.tsx'
import { CutNotice } from '../../../components/CutNotice.tsx'
import { DataTable, type DataTableColumn } from '../../../components/DataTable.tsx'
import { ErrorState } from '../../../components/ErrorState.tsx'
import { PageHeader } from '../../../components/PageHeader.tsx'
import { Skeleton, TableSkeleton } from '../../../components/Skeleton.tsx'
import { StatStrip, type StatItem } from '../../../components/StatStrip.tsx'
import { StatusBadge } from '../../../components/StatusBadge.tsx'
import { Switch } from '../../../components/Switch.tsx'
import { Tabs } from '../../../components/Tabs.tsx'
import { ApiError, apiGet } from '../../../lib/api-client.ts'
import { formatBytes, formatDateTime, formatNumber, formatRate } from '../../../lib/formatters.ts'
import { translate, useI18n } from '../../../lib/i18n.tsx'
import { useLiveResource } from '../../../lib/live-resource.ts'
import { useWhmPageMeta } from './hooks.ts'
import type { MonitoringHistoryRingResponse, TrafficReport, WorkspacePageProps } from './types.ts'
import { stateLabel } from '../../../lib/state-labels.ts'
import './messages.ts'

export default function TrafficMonitorPage(props: WorkspacePageProps) {
  const { title, breadcrumbs } = useWhmPageMeta(props)
  const { locale, t } = useI18n()
  const [autoRefresh, setAutoRefresh] = useState(false)

  const trafficResource = useLiveResource<TrafficReport>(
    (signal) => apiGet<TrafficReport>('/api/server/monitoring/traffic', { signal }),
    { topics: ['state', 'job', 'host:metrics'] },
  )

  const historyResource = useLiveResource<MonitoringHistoryRingResponse>(
    (signal) => apiGet<MonitoringHistoryRingResponse>('/api/server/monitoring/history?kind=traffic', { signal }),
    { topics: ['state', 'job', 'host:metrics'] },
  )

  useEffect(() => {
    if (!autoRefresh) return
    const timer = window.setInterval(() => {
      trafficResource.reload()
      historyResource.reload()
    }, 10_000)
    return () => window.clearInterval(timer)
  }, [autoRefresh, historyResource, trafficResource])

  const report = trafficResource.data
  const samples = historyResource.data?.samples ?? []

  const rxSeries = useMemo(
    () => samples.map(s => s.rxBps).filter((v): v is number => typeof v === 'number' && Number.isFinite(v)),
    [samples],
  )
  const txSeries = useMemo(
    () => samples.map(s => s.txBps).filter((v): v is number => typeof v === 'number' && Number.isFinite(v)),
    [samples],
  )

  const stats = useMemo<StatItem[]>(() => {
    const activeIfs = (report?.interfaces.items ?? []).filter(i => i.state === 'read')
    const totalRx = activeIfs.length > 0 ? activeIfs.reduce((sum, i) => sum + (i.receivedBps ?? 0), 0) : null
    const totalTx = activeIfs.length > 0 ? activeIfs.reduce((sum, i) => sum + (i.sentBps ?? 0), 0) : null
    const totalRequests = (report?.http.accounts ?? []).reduce((sum, r) => sum + r.requests, 0)
    const totalErrors = (report?.http.accounts ?? []).reduce((sum, r) => sum + r.errors, 0)
    const httpRead = report ? report.http.state !== 'unavailable' : false

    return [
      {
        id: 'rx',
        label: translate(locale, 'xwhmMonitoring.trafficMonitor.inboundThroughput'),
        value: totalRx !== null ? <Bdi>{formatRate(totalRx, locale)}</Bdi> : '—',
        helper: report ? translate(locale, 'xwhmMonitoring.trafficMonitor.nInterfaces').replace('{n}', formatNumber(report.interfaces.items.length, locale)) : undefined,
        sparkline: rxSeries,
      },
      {
        id: 'tx',
        label: translate(locale, 'xwhmMonitoring.trafficMonitor.outboundThroughput'),
        value: totalTx !== null ? <Bdi>{formatRate(totalTx, locale)}</Bdi> : '—',
        sparkline: txSeries,
      },
      {
        id: 'http-requests',
        label: translate(locale, 'xwhmMonitoring.trafficMonitor.httpRequestsMonth'),
        value: httpRead ? formatNumber(totalRequests, locale) : '—',
        helper: report && httpRead
          ? translate(locale, 'xwhmMonitoring.trafficMonitor.nSitesRead').replace('{n}', formatNumber(report.http.readSites, locale))
          : report ? stateLabel(locale, report.http.state) : undefined,
      },
      {
        id: 'http-errors',
        label: translate(locale, 'xwhmMonitoring.trafficMonitor.http4xx5xxErrors'),
        value: httpRead ? formatNumber(totalErrors, locale) : '—',
        badge: httpRead
          ? {
              tone: totalErrors > 0 ? 'warn' : 'ok',
              label: totalErrors > 0 ? translate(locale, 'xwhmMonitoring.trafficMonitor.errorsSeen') : translate(locale, 'xwhmMonitoring.trafficMonitor.clean'),
            }
          : undefined,
      },
    ]
  }, [locale, report, rxSeries, txSeries])

  const ifColumns = useMemo<DataTableColumn<TrafficReport['interfaces']['items'][number]>[]>(() => [
    {
      id: 'name',
      header: translate(locale, 'xwhmMonitoring.trafficMonitor.interface'),
      cell: (row) => <span className="font-mono font-semibold text-text"><Bdi>{row.name}</Bdi></span>,
      sortValue: (row) => row.name,
      mobileRole: 'primary',
    },
    {
      id: 'state',
      header: t('common.status'),
      cell: (row) => (
        <StatusBadge
          tone={row.state === 'read' ? 'ok' : 'warn'}
          label={row.state === 'read' ? t('states.verified') : translate(locale, 'xwhmMonitoring.trafficMonitor.counterReset')}
        />
      ),
      mobileRole: 'metric',
    },
    {
      id: 'rx',
      header: translate(locale, 'xwhmMonitoring.trafficMonitor.receiveRate'),
      numeric: true,
      cell: (row) => (
        <span className="tabular-nums text-text">
          {row.receivedBps !== null ? <Bdi>{formatRate(row.receivedBps, locale)}</Bdi> : '—'}
        </span>
      ),
      sortValue: (row) => row.receivedBps ?? -1,
      mobileRole: 'secondary',
    },
    {
      id: 'tx',
      header: translate(locale, 'xwhmMonitoring.trafficMonitor.transmitRate'),
      numeric: true,
      cell: (row) => (
        <span className="tabular-nums text-text">
          {row.sentBps !== null ? <Bdi>{formatRate(row.sentBps, locale)}</Bdi> : '—'}
        </span>
      ),
      sortValue: (row) => row.sentBps ?? -1,
    },
  ], [locale, t])

  const siteColumns = useMemo<DataTableColumn<TrafficReport['http']['rows'][number]>[]>(() => [
    {
      id: 'domain',
      header: translate(locale, 'xwhmMonitoring.trafficMonitor.domain'),
      cell: (row) => (
        <div>
          <div className="font-mono font-semibold text-text"><Bdi>{row.domain}</Bdi></div>
          <div className="text-[12px] text-muted font-mono"><Bdi>{row.account}</Bdi></div>
        </div>
      ),
      sortValue: (row) => row.domain,
      mobileRole: 'primary',
    },
    {
      id: 'requests',
      header: translate(locale, 'xwhmMonitoring.trafficMonitor.requests'),
      numeric: true,
      cell: (row) => <span className="tabular-nums">{formatNumber(row.requests, locale)}</span>,
      sortValue: (row) => row.requests,
      mobileRole: 'secondary',
    },
    {
      id: 'sent',
      header: translate(locale, 'xwhmMonitoring.trafficMonitor.sent'),
      numeric: true,
      cell: (row) => <span className="tabular-nums"><Bdi>{formatBytes(row.sentBytes, locale)}</Bdi></span>,
      sortValue: (row) => row.sentBytes,
      mobileRole: 'metric',
    },
    {
      id: 'received',
      header: translate(locale, 'xwhmMonitoring.trafficMonitor.received'),
      numeric: true,
      cell: (row) => <span className="tabular-nums"><Bdi>{formatBytes(row.receivedBytes, locale)}</Bdi></span>,
      sortValue: (row) => row.receivedBytes,
    },
    {
      id: 'errors',
      header: translate(locale, 'xwhmMonitoring.common.errors'),
      numeric: true,
      cell: (row) => (
        <StatusBadge tone={row.errors > 0 ? 'warn' : 'neutral'} label={formatNumber(row.errors, locale)} />
      ),
      sortValue: (row) => row.errors,
    },
  ], [locale])

  const accountColumns = useMemo<DataTableColumn<TrafficReport['http']['accounts'][number]>[]>(() => [
    {
      id: 'account',
      header: translate(locale, 'xwhmMonitoring.common.account'),
      cell: (row) => <span className="font-mono font-semibold text-text"><Bdi>{row.account}</Bdi></span>,
      sortValue: (row) => row.account,
      mobileRole: 'primary',
    },
    {
      id: 'requests',
      header: translate(locale, 'xwhmMonitoring.trafficMonitor.requests'),
      numeric: true,
      cell: (row) => <span className="tabular-nums">{formatNumber(row.requests, locale)}</span>,
      sortValue: (row) => row.requests,
      mobileRole: 'secondary',
    },
    {
      id: 'sent',
      header: translate(locale, 'xwhmMonitoring.trafficMonitor.sent'),
      numeric: true,
      cell: (row) => <span className="tabular-nums"><Bdi>{formatBytes(row.sentBytes, locale)}</Bdi></span>,
      sortValue: (row) => row.sentBytes,
      mobileRole: 'metric',
    },
    {
      id: 'errors',
      header: translate(locale, 'xwhmMonitoring.common.errors'),
      numeric: true,
      cell: (row) => <span className="tabular-nums">{formatNumber(row.errors, locale)}</span>,
      sortValue: (row) => row.errors,
    },
  ], [locale])

  return (
    <div className="space-y-6">
      <PageHeader
        title={title}
        breadcrumbs={breadcrumbs}
        statusPill={
          <>
            {report?.observedAt && (
              <span className="inline-flex items-center gap-2">
                <StatusBadge
                  tone={report.interfaces.state === 'read' ? 'ok' : report.interfaces.state === 'partial' ? 'warn' : 'neutral'}
                  label={stateLabel(locale, report.interfaces.state)}
                />
                <span className="text-[12px] text-muted tabular-nums" data-ds-ts="true">
                  <Bdi>{formatDateTime(report.observedAt, locale)}</Bdi>
                </span>
              </span>
            )}
            {/* It refreshes the numbers and every tab, so it sits on the header's status line. */}
            <Switch
              className="sm:ms-3"
              checked={autoRefresh}
              onCheckedChange={setAutoRefresh}
              label={translate(locale, 'xwhmMonitoring.trafficMonitor.autorefresh10s')}
            />
          </>
        }
        secondaryActions={[
          {
            id: 'refresh',
            label: t('common.refresh'),
            icon: <RefreshCw className="size-4" />,
            onSelect: () => {
              trafficResource.reload()
              historyResource.reload()
            },
          },
        ]}
      />

      {trafficResource.error && (
        <ErrorState
          message={trafficResource.error.message}
          unknownOutcome={trafficResource.error instanceof ApiError ? trafficResource.error.unknownOutcome : false}
          onRetry={trafficResource.reload}
        />
      )}

      {trafficResource.loading && !report ? (
        <div className="space-y-6" aria-busy="true">
          <div className="grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-4 gap-4">
            <Skeleton heightClass="h-28" />
            <Skeleton heightClass="h-28" />
            <Skeleton heightClass="h-28" />
            <Skeleton heightClass="h-28" />
          </div>
          <TableSkeleton rows={5} columns={4} />
        </div>
      ) : (
        <>
          <StatStrip items={stats} />

          <Tabs
            items={[
              {
                value: 'interfaces',
                label: translate(locale, 'xwhmMonitoring.trafficMonitor.networkInterfaces'),
                content: (
                  <DataTable
                    rows={report?.interfaces.items ?? []}
                    columns={ifColumns}
                    getRowId={(r) => r.name}
                    getRowLabel={(r) => r.name}
                    pageSize={25}
                  />
                ),
              },
              {
                value: 'sites',
                label: translate(locale, 'xwhmMonitoring.trafficMonitor.topDomains'),
                content: (
                  <DataTable
                    rows={report?.http.rows ?? []}
                    columns={siteColumns}
                    getRowId={(r) => r.domain}
                    getRowLabel={(r) => `${r.domain} ${r.account}`}
                    toolbarExtra={report && report.http.omittedRows > 0 && <CutNotice shown={report.http.rows.length} />}
                    pageSize={25}
                  />
                ),
              },
              {
                value: 'accounts',
                label: translate(locale, 'xwhmMonitoring.common.accountLabel'),
                content: (
                  <DataTable
                    rows={report?.http.accounts ?? []}
                    columns={accountColumns}
                    getRowId={(r) => r.account}
                    getRowLabel={(r) => r.account}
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
