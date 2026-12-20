import { RefreshCw, Shield, Skull } from 'lucide-react'
import { useCallback, useMemo, useState } from 'react'
import { Bdi } from '../../../components/Bdi.tsx'
import { Button } from '../../../components/Button.tsx'
import { ConfirmDialog } from '../../../components/ConfirmDialog.tsx'
import { DataTable, type DataTableColumn } from '../../../components/DataTable.tsx'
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
import { useI18n } from '../../../lib/i18n.tsx'
import { useLiveResource } from '../../../lib/live-resource.ts'
import { useWhmPageMeta } from './hooks.ts'
import { pick } from './i18n.ts'
import { ProcessHistory, ProcessKiller } from './ProcessHistory.tsx'
import type { ProcessObservation, ProcessView, WorkspacePageProps } from './types.ts'
import { stateLabel } from '../../../lib/state-labels.ts'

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
        ? pick(locale, 'Process signal confirmed', 'تم تأكيد إشارة العملية')
        : pick(locale, 'Signal sent; verification required', 'تم إرسال الإشارة؛ يلزم التحقق'),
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
      title: pick(locale, 'Account process sweep complete', 'اكتمل إنهاء عمليات الحساب'),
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
        label: pick(locale, 'Total processes', 'إجمالي العمليات'),
        value: data ? formatNumber(data.total, locale) : '—',
        helper: data?.truncated ? pick(locale, 'Capped at 4,000 rows', 'محدود عند 4,000 صف') : undefined,
      },
      {
        id: 'accounts',
        label: pick(locale, 'Active accounts', 'الحسابات النشطة'),
        value: data ? formatNumber(accounts.length, locale) : '—',
      },
      {
        id: 'top-cpu',
        label: pick(locale, 'Peak account CPU', 'أعلى استهلاك معالج للحساب'),
        value: data ? formatPercent(topCpu, locale, 1) : '—',
      },
      {
        id: 'rss',
        label: pick(locale, 'Hosted account RSS', 'ذاكرة الحسابات المستضافة'),
        value: data ? formatBytes(totalAccountRss, locale) : '—',
      },
    ]
  }, [data, locale])

  const procColumns = useMemo<DataTableColumn<ProcessView>[]>(() => [
    {
      id: 'process',
      header: pick(locale, 'Process', 'العملية'),
      cell: (row) => (
        <div className="min-w-0">
          <div className="font-mono font-semibold text-text truncate"><Bdi>{row.comm}</Bdi></div>
          <div className="text-[12px] text-muted">
            PID <Bdi className="font-mono tabular-nums">{row.pid}</Bdi> · <Bdi className="font-mono">{row.stat}</Bdi> · {formatDuration(row.elapsedSeconds, locale)}
          </div>
        </div>
      ),
      sortValue: (row) => row.comm,
      mobileRole: 'primary',
    },
    {
      id: 'owner',
      header: pick(locale, 'User / Account', 'المستخدم / الحساب'),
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
      header: pick(locale, 'Memory', 'الذاكرة'),
      numeric: true,
      cell: (row) => <span className="tabular-nums text-[13px]">{formatBytes(row.rssBytes, locale)}</span>,
      sortValue: (row) => row.rssBytes,
    },
    {
      id: 'actions',
      header: t('common.actions'),
      align: 'end',
      mobileRole: 'actions',
      cell: (row) =>
        row.protection ? (
          <StatusBadge
            tone="neutral"
            icon={<Shield className="size-3.5 shrink-0" />}
            label={stateLabel(locale, row.protection)}
          />
        ) : (
          <div className="inline-flex items-center gap-2">
            <Button
              variant="secondary"
              size="sm"
              onClick={() => setSignalRequest({ proc: row, signal: 'TERM' })}
            >
              TERM
            </Button>
            <Button
              variant="danger"
              size="sm"
              onClick={() => setSignalRequest({ proc: row, signal: 'KILL' })}
            >
              KILL
            </Button>
          </div>
        ),
    },
  ], [locale, t])

  const accountColumns = useMemo<DataTableColumn<ProcessObservation['accounts'][number]>[]>(() => [
    {
      id: 'username',
      header: pick(locale, 'Account', 'الحساب'),
      cell: (row) => <span className="font-mono font-semibold text-text"><Bdi>{row.username}</Bdi></span>,
      sortValue: (row) => row.username,
      mobileRole: 'primary',
    },
    {
      id: 'processes',
      header: pick(locale, 'Processes', 'العمليات'),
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
      cell: (row) => <span className="tabular-nums">{formatBytes(row.rssBytes, locale)}</span>,
      sortValue: (row) => row.rssBytes,
    },
    {
      id: 'actions',
      header: t('common.actions'),
      align: 'end',
      mobileRole: 'actions',
      cell: (row) => (
        <Button
          variant="danger"
          size="sm"
          leadingIcon={<Skull className="size-3.5" />}
          onClick={() => setKillUserTarget(row.username)}
        >
          {pick(locale, 'Kill all', 'إنهاء الكل')}
        </Button>
      ),
    },
  ], [locale, t])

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
                label: pick(locale, 'Process list', 'قائمة العمليات'),
                content: (
                  <DataTable
                    rows={filteredProcesses}
                    columns={procColumns}
                    getRowId={(r) => String(r.pid)}
                    getRowLabel={(r) => `${r.pid} ${r.comm} ${r.account ?? r.user}`}
                    searchPlaceholder={pick(locale, 'Search by PID, command, or user...', 'ابحث برقم العملية أو الأمر أو المستخدم...')}
                    toolbarExtra={
                      <Select
                        ariaLabel={pick(locale, 'Account filter', 'تصفية حسب الحساب')}
                        value={accountFilter}
                        onValueChange={setAccountFilter}
                        options={[
                          { value: 'all', label: t('common.all') },
                          { value: '_unowned', label: pick(locale, 'System / unowned', 'النظام') },
                          ...(data?.accounts ?? []).map(a => ({ value: a.username, label: a.username })),
                        ]}
                      />
                    }
                    pageSize={25}
                  />
                ),
              },
              {
                value: 'accounts',
                label: pick(locale, 'By account', 'حسب الحساب'),
                content: (
                  <DataTable
                    rows={data?.accounts ?? []}
                    columns={accountColumns}
                    getRowId={(r) => r.username}
                    getRowLabel={(r) => r.username}
                    pageSize={25}
                  />
                ),
              },
              { value: 'history', label: pick(locale, 'Daily process log', 'سجل العمليات اليومي'), content: <ProcessHistory /> },
              { value: 'killer', label: pick(locale, 'Process killer', 'إيقاف العمليات'), content: <ProcessKiller /> },
            ]}
          />
          <StatStrip items={stats} />
        </>
      )}

      <ConfirmDialog
        open={signalRequest !== null}
        onOpenChange={(open) => {
          if (!open) setSignalRequest(null)
        }}
        title={
          signalRequest
            ? pick(locale, 'Send {sig} to PID {pid}', 'إرسال {sig} إلى العملية {pid}')
                .replace('{sig}', signalRequest.signal)
                .replace('{pid}', String(signalRequest.proc.pid))
            : ''
        }
        description={pick(
          locale,
          'The program can stop and lose unsaved work, and whoever uses it is disconnected. This cannot be undone.',
          'قد يتوقف البرنامج ويفقد عملًا غير محفوظ وينقطع من يستخدمه. لا يمكن التراجع.',
        )}
        targetLabel={signalRequest ? `${signalRequest.proc.comm} (${signalRequest.proc.pid})` : undefined}
        confirmLabel={signalRequest ? `SIG${signalRequest.signal}` : t('common.confirm')}
        destructive={signalRequest?.signal === 'KILL'}
        onConfirm={handleSendSignal}
      />

      <ConfirmDialog
        open={killUserTarget !== null}
        onOpenChange={(open) => {
          if (!open) setKillUserTarget(null)
        }}
        title={pick(locale, 'Kill all account processes', 'إنهاء جميع عمليات الحساب')}
        description={pick(
          locale,
          'Every program of this account stops at once and may lose unsaved work. Programs of the panel keep running. This cannot be undone.',
          'تتوقف كل برامج هذا الحساب فورًا وقد تفقد عملًا غير محفوظ، وتستمر برامج اللوحة. لا يمكن التراجع.',
        )}
        targetLabel={killUserTarget ?? undefined}
        confirmLabel={pick(locale, 'Kill account processes', 'إنهاء عمليات الحساب')}
        destructive
        onConfirm={handleKillUser}
      />
    </div>
  )
}
