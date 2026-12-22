import { RefreshCw, Shield, Skull } from 'lucide-react'
import { useCallback, useMemo, useState } from 'react'
import { Bdi } from '../../../components/Bdi.tsx'
import { Button } from '../../../components/Button.tsx'
import { ConfirmDialog } from '../../../components/ConfirmDialog.tsx'
import { CutNotice } from '../../../components/CutNotice.tsx'
import { DataTable, type DataTableColumn, type RowAction } from '../../../components/DataTable.tsx'
import { ErrorState } from '../../../components/ErrorState.tsx'
import { PageHeader } from '../../../components/PageHeader.tsx'
import { Select } from '../../../components/Select.tsx'
import { Skeleton, TableSkeleton } from '../../../components/Skeleton.tsx'
import { StatStrip, type StatItem } from '../../../components/StatStrip.tsx'
import { StatusBadge } from '../../../components/StatusBadge.tsx'
import { Tabs } from '../../../components/Tabs.tsx'
import { useToast } from '../../../components/Toast.tsx'
import { ApiError, apiGet, apiPost } from '../../../lib/api-client.ts'
import { formatBytes, formatDateTime, formatDuration, formatNumber, formatPercent } from '../../../lib/formatters.ts'
import { translate, useI18n } from '../../../lib/i18n.tsx'
import { useLiveResource } from '../../../lib/live-resource.ts'
import { useWhmPageMeta } from './hooks.ts'
import { ProcessHistory, ProcessKiller } from './ProcessHistory.tsx'
import type { ProcessObservation, ProcessView, WorkspacePageProps } from './types.ts'
import { stateLabel } from '../../../lib/state-labels.ts'
import './messages.ts'

export default function ProcessesPage(props: WorkspacePageProps) {
  const { title, breadcrumbs } = useWhmPageMeta(props)
  const { locale, t } = useI18n()
  const { pushToast } = useToast()

  const [accountFilter, setAccountFilter] = useState<string>('all')
  const [signalRequest, setSignalRequest] = useState<{ readonly proc: ProcessView; readonly signal: 'TERM' | 'KILL' } | null>(null)
  const [killUserTarget, setKillUserTarget] = useState<string | null>(null)

  const procResource = useLiveResource<ProcessObservation>(
    (signal) => apiGet<ProcessObservation>('/api/server/monitoring/processes', { signal }),
    { topics: ['state', 'job', 'host:metrics', 'host:services'] },
  )

  const data = procResource.data

  const filteredProcesses = useMemo(() => {
    const items = data?.items ?? []
    if (accountFilter === 'all') return items
    if (accountFilter === '_unowned') return items.filter(p => p.account === null)
    return items.filter(p => p.account === accountFilter)
  }, [accountFilter, data?.items])

  const handleSendSignal = useCallback(async () => {
    if (!signalRequest) return
    const { proc, signal } = signalRequest
    const body = {
      pid: proc.pid,
      uid: proc.uid,
      comm: proc.comm,
      startedAt: proc.startedAt,
      signal,
      ...(signal === 'KILL' ? { killConfirmed: true } : {}),
    }
    const res = await apiPost<{ readonly state: string; readonly verificationRequired: boolean }>(
      '/api/server/monitoring/processes/signal',
      body,
    )
    pushToast({
      title: res.state === 'confirmed'
        ? translate(locale, 'xwhmMonitoring.processes.processSignalConfirmed')
        : translate(locale, 'xwhmMonitoring.processes.signalSentVerificationRequired'),
      description: `PID ${proc.pid} (${proc.comm})`,
      tone: res.state === 'confirmed' ? 'ok' : 'warn',
    })
    procResource.reload()
  }, [locale, procResource, pushToast, signalRequest])

  const handleKillUser = useCallback(async () => {
    if (!killUserTarget) return
    const res = await apiPost<{ readonly state: string; readonly signalled: number; readonly remaining: number | null }>(
      '/api/server/monitoring/processes/kill-user',
      { username: killUserTarget, killConfirmed: true },
    )
    pushToast({
      title: translate(locale, 'xwhmMonitoring.processes.accountProcessSweepComplete'),
      description: `${killUserTarget}: ${res.signalled}`,
      tone: res.state === 'confirmed' ? 'ok' : 'warn',
    })
    procResource.reload()
  }, [killUserTarget, locale, procResource, pushToast])

  const stats = useMemo<StatItem[]>(() => {
    const accounts = data?.accounts ?? []
    const totalAccountRss = accounts.reduce((sum, a) => sum + a.rssBytes, 0)
    const topCpu = accounts.reduce((max, a) => Math.max(max, a.cpuPercent), 0)
    return [
      {
        id: 'total',
        label: translate(locale, 'xwhmMonitoring.processes.totalProcesses'),
        value: data ? formatNumber(data.total, locale) : '—',
      },
      {
        id: 'accounts',
        label: translate(locale, 'xwhmMonitoring.common.activeAccounts'),
        value: data ? formatNumber(accounts.length, locale) : '—',
      },
      {
        id: 'top-cpu',
        label: translate(locale, 'xwhmMonitoring.processes.peakAccountCpu'),
        value: data ? formatPercent(topCpu, locale, 1) : '—',
      },
      {
        id: 'rss',
        label: translate(locale, 'xwhmMonitoring.processes.hostedAccountRss'),
        value: data ? formatBytes(totalAccountRss, locale) : '—',
      },
    ]
  }, [data, locale])

  const procColumns = useMemo<DataTableColumn<ProcessView>[]>(() => [
    {
      id: 'process',
      header: translate(locale, 'xwhmMonitoring.processes.process'),
      cell: (row) => (
        <div className="min-w-0">
          <div className="font-mono font-semibold text-text truncate"><Bdi>{row.comm}</Bdi></div>
          <div className="text-[12px] text-muted">
            <Bdi>PID <span className="font-mono tabular-nums">{row.pid}</span></Bdi> · <Bdi className="font-mono">{row.stat}</Bdi> · <bdi>{formatDuration(row.elapsedSeconds, locale)}</bdi>
          </div>
        </div>
      ),
      sortValue: (row) => row.comm,
      mobileRole: 'primary',
    },
    {
      id: 'owner',
      header: translate(locale, 'xwhmMonitoring.processes.userAccount'),
      cell: (row) => (
        <div className="font-mono text-[13px] text-text"><Bdi>{row.account ?? row.user}</Bdi></div>
      ),
      sortValue: (row) => row.account ?? row.user,
      mobileRole: 'secondary',
    },
    {
      id: 'cpu',
      header: 'CPU',
      numeric: true,
      cell: (row) => <span className="tabular-nums text-[13px]">{formatPercent(row.cpuPercent, locale, 1)}</span>,
      sortValue: (row) => row.cpuPercent,
      mobileRole: 'metric',
    },
    {
      id: 'memory',
      header: translate(locale, 'xwhmMonitoring.common.memory'),
      numeric: true,
      cell: (row) => <span className="tabular-nums text-[13px]"><Bdi>{formatBytes(row.rssBytes, locale)}</Bdi></span>,
      sortValue: (row) => row.rssBytes,
    },
  ], [locale])

  // A protected process says why in the place of its first signal.
  const procActions = useMemo<RowAction<ProcessView>[]>(() => [
    {
      id: 'term',
      action: (row) => row.protection ? (
        <StatusBadge
          tone="neutral"
          icon={<Shield className="size-3.5 shrink-0" />}
          label={stateLabel(locale, row.protection)}
        />
      ) : (
        <Button variant="secondary" size="sm" onClick={() => setSignalRequest({ proc: row, signal: 'TERM' })}>
          TERM
        </Button>
      ),
    },
    {
      id: 'kill',
      action: (row) => !row.protection && (
        <Button variant="danger" size="sm" onClick={() => setSignalRequest({ proc: row, signal: 'KILL' })}>
          KILL
        </Button>
      ),
    },
  ], [locale])

  const accountColumns = useMemo<DataTableColumn<ProcessObservation['accounts'][number]>[]>(() => [
    {
      id: 'username',
      header: translate(locale, 'xwhmMonitoring.common.account'),
      cell: (row) => <span className="font-mono font-semibold text-text"><Bdi>{row.username}</Bdi></span>,
      sortValue: (row) => row.username,
      mobileRole: 'primary',
    },
    {
      id: 'processes',
      header: translate(locale, 'xwhmMonitoring.common.processes'),
      numeric: true,
      cell: (row) => <span className="tabular-nums">{formatNumber(row.processes, locale)}</span>,
      sortValue: (row) => row.processes,
      mobileRole: 'secondary',
    },
    {
      id: 'cpu',
      header: 'CPU %',
      numeric: true,
      cell: (row) => <span className="tabular-nums">{formatPercent(row.cpuPercent, locale, 1)}</span>,
      sortValue: (row) => row.cpuPercent,
      mobileRole: 'metric',
    },
    {
      id: 'rss',
      header: 'RSS',
      numeric: true,
      cell: (row) => <span className="tabular-nums"><Bdi>{formatBytes(row.rssBytes, locale)}</Bdi></span>,
      sortValue: (row) => row.rssBytes,
    },
  ], [locale])

  const accountActions = useMemo<RowAction<ProcessObservation['accounts'][number]>[]>(() => [
    {
      id: 'kill',
      action: (row) => (
        <Button
          variant="danger"
          size="sm"
          leadingIcon={<Skull className="size-3.5" />}
          onClick={() => setKillUserTarget(row.username)}
        >
          {translate(locale, 'xwhmMonitoring.processes.killAll')}
        </Button>
      ),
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
              <StatusBadge tone={data.state === 'read' ? 'ok' : 'neutral'} label={stateLabel(locale, data.state)} />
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
            onSelect: procResource.reload,
          },
        ]}
      />

      {procResource.error && (
        <ErrorState
          message={procResource.error.message}
          unknownOutcome={procResource.error instanceof ApiError ? procResource.error.unknownOutcome : false}
          onRetry={procResource.reload}
        />
      )}

      {procResource.loading && !data ? (
        <div className="space-y-6" aria-busy="true">
          <div className="grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-4 gap-4">
            <Skeleton heightClass="h-28" />
            <Skeleton heightClass="h-28" />
            <Skeleton heightClass="h-28" />
            <Skeleton heightClass="h-28" />
          </div>
          <TableSkeleton rows={8} columns={4} />
        </div>
      ) : (
        <>

          <Tabs
            items={[
              {
                value: 'processes',
                label: translate(locale, 'xwhmMonitoring.processes.processList'),
                content: (
                  <DataTable
                    rows={filteredProcesses}
                    columns={procColumns}
                    rowActions={procActions}
                    getRowId={(r) => String(r.pid)}
                    getRowLabel={(r) => `${r.pid} ${r.comm} ${r.account ?? r.user}`}
                    searchPlaceholder={translate(locale, 'xwhmMonitoring.processes.searchPidCommandUser')}
                    toolbarExtra={
                      <>
                        <Select
                          ariaLabel={translate(locale, 'xwhmMonitoring.processes.accountFilter')}
                          value={accountFilter}
                          onValueChange={setAccountFilter}
                          options={[
                            { value: 'all', label: t('common.all') },
                            { value: '_unowned', label: translate(locale, 'xwhmMonitoring.processes.systemUnowned') },
                            ...(data?.accounts ?? []).map(a => ({ value: a.username, label: a.username })),
                          ]}
                        />
                        {data?.truncated && <CutNotice shown={data.items.length} />}
                      </>
                    }
                    pageSize={25}
                  />
                ),
              },
              {
                value: 'accounts',
                label: translate(locale, 'xwhmMonitoring.common.accountLabel'),
                content: (
                  <DataTable
                    rows={data?.accounts ?? []}
                    columns={accountColumns}
                    rowActions={accountActions}
                    getRowId={(r) => r.username}
                    getRowLabel={(r) => r.username}
                    pageSize={25}
                  />
                ),
              },
              { value: 'history', label: translate(locale, 'xwhmMonitoring.processes.dailyProcessLog'), content: <ProcessHistory /> },
              { value: 'killer', label: translate(locale, 'xwhmMonitoring.processes.processKiller'), content: <ProcessKiller /> },
            ]}
          />
          <StatStrip items={stats} />
        </>
      )}

      <ConfirmDialog
        reversible={false}
        open={signalRequest !== null}
        onOpenChange={(open) => {
          if (!open) setSignalRequest(null)
        }}
        title={
          signalRequest
            ? translate(locale, 'xwhmMonitoring.processes.sendSigPidPid')
                .replace('{sig}', signalRequest.signal)
                .replace('{pid}', String(signalRequest.proc.pid))
            : ''
        }
        description={translate(locale, 'xwhmMonitoring.processes.programStopLoseUnsavedWork')}
        targetLabel={signalRequest ? `${signalRequest.proc.comm} (${signalRequest.proc.pid})` : ''}
        confirmLabel={signalRequest ? `SIG${signalRequest.signal}` : t('common.confirm')}
        destructive={signalRequest?.signal === 'KILL'}
        onConfirm={handleSendSignal}
      />

      <ConfirmDialog
        reversible={false}
        open={killUserTarget !== null}
        onOpenChange={(open) => {
          if (!open) setKillUserTarget(null)
        }}
        title={translate(locale, 'xwhmMonitoring.processes.killAllAccountProcesses')}
        description={translate(locale, 'xwhmMonitoring.processes.everyProgramAccountStopsOnce')}
        targetLabel={killUserTarget ?? ''}
        confirmLabel={translate(locale, 'xwhmMonitoring.processes.killAccountProcesses')}
        destructive
        onConfirm={handleKillUser}
      />
    </div>
  )
}
