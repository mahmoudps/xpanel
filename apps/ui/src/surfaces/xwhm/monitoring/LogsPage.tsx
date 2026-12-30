import { Eye, RefreshCw } from 'lucide-react'
import { useEffect, useMemo, useState } from 'react'
import { Bdi } from '../../../components/Bdi.tsx'
import { Button } from '../../../components/Button.tsx'
import { Card } from '../../../components/Card.tsx'
import { CodeBlock } from '../../../components/CodeBlock.tsx'
import { CutNotice } from '../../../components/CutNotice.tsx'
import { DataTable, type DataTableColumn, type RowAction } from '../../../components/DataTable.tsx'
import { Drawer } from '../../../components/Drawer.tsx'
import { ErrorState } from '../../../components/ErrorState.tsx'
import { PageHeader } from '../../../components/PageHeader.tsx'
import { Select } from '../../../components/Select.tsx'
import { TableSkeleton } from '../../../components/Skeleton.tsx'
import { StatusBadge } from '../../../components/StatusBadge.tsx'
import { Switch } from '../../../components/Switch.tsx'
import { Tabs } from '../../../components/Tabs.tsx'
import { ApiError, apiGet } from '../../../lib/api-client.ts'
import { formatBytes, formatDateTime, formatNumber } from '../../../lib/formatters.ts'
import { translate, useI18n } from '../../../lib/i18n.tsx'
import { useLiveResource } from '../../../lib/live-resource.ts'
import type { LocaleCode } from '../../../lib/types.ts'
import { useWhmPageMeta } from './hooks.ts'
import { LogCleanup, LogRetention, RawLogFiles } from './ServerLogFiles.tsx'
import { WebStatisticsSection } from './WebStatisticsSection.tsx'
import type { DatabaseLogView, LogObservation, LogSecurityReport, WorkspacePageProps } from './types.ts'
import './messages.ts'

const JOURNAL_UNITS = [
  'nginx.service',
  'apache2.service',
  'httpd.service',
  'php8.3-fpm.service',
  'php8.2-fpm.service',
  'php8.1-fpm.service',
  'mariadb.service',
  'postfix.service',
  'dovecot.service',
  'pdns.service',
  'xpanel-agent.service',
  'xpanel-api.service',
  'ssh.service',
  'sshd.service',
  'nftables.service',
] as const

/** Why the log has nothing to show, for an administrator. */
function databaseLogNote(locale: LocaleCode, view: DatabaseLogView | null | undefined): string | undefined {
  switch (view?.reason) {
    case undefined:
    case null:
      return view?.log === 'slow' && view.recording?.slowQueryLog === false
        ? translate(locale, 'xwhmMonitoring.logs.slowQueryLoggingOffServer')
        : undefined
    case 'not_installed':
      return translate(locale, 'xwhmMonitoring.logs.databaseServerNotInstalled')
    case 'server_unreachable':
      return translate(locale, 'xwhmMonitoring.logs.databaseServerDidNotAnswer')
    case 'slow_log_not_in_a_file':
      return translate(locale, 'xwhmMonitoring.logs.serverWritesSlowQueriesTable')
    case 'slow_log_not_opened':
      return translate(locale, 'xwhmMonitoring.logs.serverDidNotOpenSlowLog')
    case 'log_path_not_reviewed':
      return translate(locale, 'xwhmMonitoring.logs.serverWritesLogOutsideFolders')
    default:
      return translate(locale, 'xwhmMonitoring.logs.logCouldNotRead')
  }
}

interface DomainsListResponse {
  readonly domains?: readonly { readonly id: string; readonly name: string }[]
}

export default function LogsPage(props: WorkspacePageProps) {
  const { title, breadcrumbs } = useWhmPageMeta(props)
  const { locale, t } = useI18n()

  const [unit, setUnit] = useState<string>('nginx.service')
  const [lines, setLines] = useState<string>('100')
  const [priority, setPriority] = useState<string>('all')
  const [liveTail, setLiveTail] = useState(false)
  const [selectedLogEntry, setSelectedLogEntry] = useState<LogObservation['items'][number] | null>(null)

  const [dbEngine, setDbEngine] = useState<DatabaseLogView['engine']>('mariadb')
  const [dbLogKind, setDbLogKind] = useState<'error' | 'slow'>('error')
  const [selectedDomainId, setSelectedDomainId] = useState<string>('')

  const journalResource = useLiveResource<LogObservation>(
    (signal) => {
      const params = new URLSearchParams({ unit, lines })
      if (priority !== 'all') params.set('priority', priority)
      return apiGet<LogObservation>(`/api/server/monitoring/logs?${params.toString()}`, { signal })
    },
    { deps: [unit, lines, priority], topics: ['state', 'job', 'host:services', 'host:ssh'] },
  )

  const dbLogResource = useLiveResource<DatabaseLogView>(
    (signal) => apiGet<DatabaseLogView>(`/api/server/logs/database?engine=${dbEngine}&log=${dbLogKind}`, { signal }),
    { deps: [dbEngine, dbLogKind], topics: ['state', 'job', 'host:services', 'host:ssh'] },
  )

  const domainsResource = useLiveResource<DomainsListResponse>(
    (signal) => apiGet<DomainsListResponse>('/api/domains', { signal }),
    { topics: ['state', 'job', 'host:services', 'host:ssh'] },
  )

  const domains = domainsResource.data?.domains ?? []
  const effectiveDomainId = selectedDomainId || (domains[0]?.id ?? '')

  const securityAnalysisResource = useLiveResource<LogSecurityReport | null>(
    async (signal) => {
      if (!effectiveDomainId) return null
      return apiGet<LogSecurityReport>(`/api/server/logs/security-analysis?domainId=${encodeURIComponent(effectiveDomainId)}`, { signal })
    },
    { deps: [effectiveDomainId], topics: ['state', 'job', 'host:services', 'host:ssh'] },
  )

  useEffect(() => {
    if (!liveTail) return
    const timer = window.setInterval(() => {
      journalResource.reload()
    }, 5000)
    return () => window.clearInterval(timer)
  }, [journalResource, liveTail])

  const priorityTone = (p: number | null): 'bad' | 'warn' | 'info' | 'neutral' => {
    if (p === null) return 'neutral'
    if (p <= 3) return 'bad'
    if (p === 4) return 'warn'
    if (p <= 6) return 'info'
    return 'neutral'
  }

  const journalRows = useMemo(
    () =>
      (journalResource.data?.items ?? []).map((entry, idx) => ({
        rowId: `${idx}-${entry.at}-${entry.pid ?? 0}`,
        entry,
      })),
    [journalResource.data?.items],
  )

  const dbRows = useMemo(
    () =>
      (dbLogResource.data?.entries ?? []).map((entry, idx) => ({
        rowId: `${idx}-${String(entry.at ?? '')}`,
        entry,
      })),
    [dbLogResource.data?.entries],
  )

  const journalColumns = useMemo<DataTableColumn<(typeof journalRows)[number]>[]>(() => [
    {
      id: 'at',
      header: translate(locale, 'xwhmMonitoring.common.timestamp'),
      cell: ({ entry: row }) => (
        <span className="text-[12px] text-text-2 tabular-nums whitespace-nowrap" data-ds-ts="true">
          <Bdi>{formatDateTime(row.at, locale)}</Bdi>
        </span>
      ),
      sortValue: ({ entry: row }) => row.at,
      mobileRole: 'secondary',
    },
    {
      id: 'priority',
      header: translate(locale, 'xwhmMonitoring.logs.level'),
      cell: ({ entry: row }) => (
        <StatusBadge
          tone={priorityTone(row.priority)}
          label={row.priority !== null ? `P${row.priority}` : '—'}
        />
      ),
      sortValue: ({ entry: row }) => row.priority ?? 9,
      mobileRole: 'metric',
    },
    {
      id: 'message',
      header: translate(locale, 'xwhmMonitoring.logs.message'),
      cell: ({ entry: row }) => (
        <div className="font-mono text-[12px] leading-[18px] text-text max-w-2xl truncate">
          <Bdi>{row.message ?? '—'}</Bdi>
        </div>
      ),
      mobileRole: 'primary',
    },
  ], [locale])

  const journalActions = useMemo<RowAction<(typeof journalRows)[number]>[]>(() => [
    {
      id: 'details',
      action: ({ entry: row }) => (
        <Button
          variant="ghost"
          size="sm"
          leadingIcon={<Eye className="size-3.5" />}
          onClick={() => setSelectedLogEntry(row)}
        >
          {t('common.details')}
        </Button>
      ),
    },
  ], [t])

  const dbColumns = useMemo<DataTableColumn<(typeof dbRows)[number]>[]>(() => [
    {
      id: 'at',
      header: translate(locale, 'xwhmMonitoring.common.timestamp'),
      cell: ({ entry: row }) => (
        <span className="text-[12px] text-text-2 tabular-nums whitespace-nowrap" data-ds-ts="true">
          {row.at ? <Bdi>{formatDateTime(row.at, locale)}</Bdi> : '—'}
        </span>
      ),
      mobileRole: 'secondary',
    },
    {
      id: 'level',
      header: translate(locale, 'xwhmMonitoring.logs.levelUser'),
      cell: ({ entry: row }) => {
        const label = row.level ?? row.user ?? '—'
        const tone = label === 'error' ? 'bad' : label === 'warning' ? 'warn' : 'neutral'
        return <StatusBadge tone={tone} label={label} />
      },
      mobileRole: 'metric',
    },
    {
      id: 'content',
      header: translate(locale, 'xwhmMonitoring.logs.entry'),
      cell: ({ entry: row }) => (
        <div className="font-mono text-[12px] leading-[18px] text-text max-w-2xl wrap-anywhere">
          <Bdi>{row.message || row.sql || '—'}</Bdi>
        </div>
      ),
      mobileRole: 'primary',
    },
    ...(dbLogKind === 'slow' ? [{
      id: 'queryTime',
      header: translate(locale, 'xwhmMonitoring.logs.durationS'),
      numeric: true,
      cell: ({ entry: row }) => row.queryTime == null ? '—' : formatNumber(row.queryTime, locale),
      sortValue: ({ entry: row }) => row.queryTime ?? -1,
    } satisfies DataTableColumn<(typeof dbRows)[number]>] : []),
  ], [dbLogKind, locale])

  const findingColumns = useMemo<DataTableColumn<LogSecurityReport['findings'][number]>[]>(() => [
    {
      id: 'type',
      header: translate(locale, 'xwhmMonitoring.logs.pattern'),
      cell: (row) => <span className="font-mono font-semibold text-text"><Bdi>{row.type}</Bdi></span>,
      sortValue: (row) => row.type,
      mobileRole: 'primary',
    },
    {
      id: 'count',
      header: translate(locale, 'xwhmMonitoring.logs.hits'),
      numeric: true,
      cell: (row) => <StatusBadge tone="warn" label={formatNumber(row.count, locale)} />,
      sortValue: (row) => row.count,
      mobileRole: 'metric',
    },
    {
      id: 'clients',
      header: translate(locale, 'xwhmMonitoring.logs.uniqueIps'),
      numeric: true,
      cell: (row) => <span className="tabular-nums">{formatNumber(row.clients, locale)}</span>,
      sortValue: (row) => row.clients,
      mobileRole: 'secondary',
    },
  ], [locale])

  return (
    <div className="space-y-6">
      <PageHeader
        title={title}
        breadcrumbs={breadcrumbs}
        statusPill={
          journalResource.data ? (
            <StatusBadge
              tone={journalResource.data.state === 'read' ? 'ok' : 'neutral'}
              label={journalResource.data.unit}
            />
          ) : undefined
        }
        secondaryActions={[
          {
            id: 'refresh',
            label: t('common.refresh'),
            icon: <RefreshCw className="size-4" />,
            onSelect: () => {
              journalResource.reload()
              dbLogResource.reload()
              securityAnalysisResource.reload()
            },
          },
        ]}
      />

      <Tabs
        items={[
          {
            value: 'journal',
            label: translate(locale, 'xwhmMonitoring.logs.systemdJournal'),
            content: (
              <div className="space-y-4">
                {journalResource.error && (
                  <ErrorState
                    message={journalResource.error.message}
                    unknownOutcome={journalResource.error instanceof ApiError ? journalResource.error.unknownOutcome : false}
                    onRetry={journalResource.reload}
                  />
                )}
                {journalResource.loading && !journalResource.data ? (
                  <TableSkeleton rows={8} columns={4} />
                ) : (
                  <DataTable
                    rows={journalRows}
                    columns={journalColumns}
                    rowActions={journalActions}
                    getRowId={(r) => r.rowId}
                    getRowLabel={(r) => `${r.entry.unit ?? ''} ${r.entry.message ?? ''}`}
                    searchPlaceholder={translate(locale, 'xwhmMonitoring.logs.searchLoadedLogEntries')}
                    toolbarExtra={
                      <div className="flex flex-wrap items-center gap-2">
                        <Select
                          ariaLabel={translate(locale, 'xwhmMonitoring.logs.serviceUnit')}
                          value={unit}
                          onValueChange={setUnit}
                          options={JOURNAL_UNITS.map(u => ({ value: u, label: u, technical: true }))}
                        />
                        <Select
                          ariaLabel={translate(locale, 'xwhmMonitoring.logs.lines')}
                          value={lines}
                          onValueChange={setLines}
                          options={[
                            { value: '50', label: '50' },
                            { value: '100', label: '100' },
                            { value: '250', label: '250' },
                            { value: '500', label: '500' },
                          ]}
                        />
                        <Select
                          ariaLabel={translate(locale, 'xwhmMonitoring.logs.priority')}
                          value={priority}
                          onValueChange={setPriority}
                          options={[
                            { value: 'all', label: t('common.all') },
                            { value: '3', label: translate(locale, 'xwhmMonitoring.logs.error3') },
                            { value: '4', label: translate(locale, 'xwhmMonitoring.logs.warning4') },
                            { value: '6', label: translate(locale, 'xwhmMonitoring.logs.info6') },
                          ]}
                        />
                        <Switch
                          checked={liveTail}
                          onCheckedChange={setLiveTail}
                          label={translate(locale, 'xwhmMonitoring.logs.live5s')}
                        />
                      </div>
                    }
                    emptyTitle={translate(locale, 'xwhmMonitoring.logs.noJournalEntries')}
                    emptyDescription={journalResource.data?.reason ?? translate(locale, 'xwhmMonitoring.logs.selectAnotherUnitAdjustPriority')}
                    pageSize={25}
                  />
                )}
              </div>
            ),
          },
          {
            value: 'database',
            label: translate(locale, 'xwhmMonitoring.logs.databaseLogs'),
            content: (
              <div className="space-y-4">
                {dbLogResource.error && (
                  <ErrorState message={dbLogResource.error.message} onRetry={dbLogResource.reload} />
                )}
                {dbLogResource.loading && !dbLogResource.data ? (
                  <TableSkeleton rows={6} columns={3} />
                ) : (
                  <DataTable
                    rows={dbRows}
                    columns={dbColumns}
                    getRowId={(r) => r.rowId}
                    getRowLabel={(r) => `${String(r.entry.message ?? r.entry.sql ?? '')}`}
                    toolbarExtra={
                      <div className="flex flex-wrap items-center gap-2">
                        <Select
                          ariaLabel={translate(locale, 'xwhmMonitoring.logs.databaseServer')}
                          value={dbEngine}
                          onValueChange={(v) => setDbEngine(v as DatabaseLogView['engine'])}
                          options={[
                            { value: 'mariadb', label: 'MariaDB' },
                            { value: 'postgresql', label: 'PostgreSQL' },
                          ]}
                        />
                        <Select
                          ariaLabel={translate(locale, 'xwhmMonitoring.logs.logType')}
                          value={dbLogKind}
                          onValueChange={(v) => setDbLogKind(v as 'error' | 'slow')}
                          options={[
                            { value: 'error', label: translate(locale, 'xwhmMonitoring.logs.errorLog') },
                            { value: 'slow', label: translate(locale, 'xwhmMonitoring.logs.slowQueryLog') },
                          ]}
                        />
                        {dbLogResource.data?.sizeBytes !== null && dbLogResource.data?.sizeBytes !== undefined && (
                          <span className="text-[12px] text-muted tabular-nums">
                            <Bdi>{formatBytes(dbLogResource.data.sizeBytes, locale)}</Bdi>
                          </span>
                        )}
                        {dbLogResource.data?.truncated && <CutNotice />}
                      </div>
                    }
                    emptyTitle={translate(locale, 'xwhmMonitoring.logs.noDatabaseLogEntries')}
                    emptyDescription={databaseLogNote(locale, dbLogResource.data)}
                    pageSize={25}
                  />
                )}
              </div>
            ),
          },
          {
            value: 'security',
            label: translate(locale, 'xwhmMonitoring.logs.securityLogAnalysis'),
            content: (
              <div className="space-y-6">
                {domains.length > 0 && (
                  <Card className="ds-card--row">
                    <h2 className="text-[16px] leading-[24px] font-semibold text-text">{translate(locale, 'xwhmMonitoring.logs.accessLogScan')}</h2>
                    <div className="flex min-w-0 grow flex-wrap gap-x-4 gap-y-2 text-[13px] text-text-2 tabular-nums">
                      {securityAnalysisResource.data && (
                        <>
                          <span>{translate(locale, 'xwhmMonitoring.logs.requestsScanned')}: {formatNumber(securityAnalysisResource.data.scan.requests, locale)}</span>
                          <span>{translate(locale, 'xwhmMonitoring.logs.flagged')}: {formatNumber(securityAnalysisResource.data.scan.flagged, locale)}</span>
                          <span>{translate(locale, 'xwhmMonitoring.common.size')}: <Bdi>{formatBytes(securityAnalysisResource.data.scan.scannedBytes, locale)}</Bdi></span>
                        </>
                      )}
                    </div>
                    <Select
                      ariaLabel={translate(locale, 'xwhmMonitoring.logs.selectDomain')}
                      className="w-auto"
                      value={effectiveDomainId}
                      onValueChange={setSelectedDomainId}
                      options={domains.map(d => ({ value: d.id, label: d.name }))}
                    />
                  </Card>
                )}

                {securityAnalysisResource.error && (
                  <ErrorState message={securityAnalysisResource.error.message} onRetry={securityAnalysisResource.reload} />
                )}

                <DataTable
                  rows={securityAnalysisResource.data?.findings ?? []}
                  columns={findingColumns}
                  getRowId={(r) => r.type}
                  getRowLabel={(r) => r.type}
                  emptyTitle={translate(locale, 'xwhmMonitoring.logs.noSuspiciousPatternsFlagged')}
                  pageSize={25}
                />
              </div>
            ),
          },
          { value: 'files', label: translate(locale, 'xwhmMonitoring.logs.logFiles'), content: <RawLogFiles /> },
          { value: 'retention', label: translate(locale, 'xwhmMonitoring.logs.retention'), content: <LogRetention /> },
          { value: 'cleanup', label: translate(locale, 'xwhmMonitoring.common.cleanup'), content: <LogCleanup /> },
          {
            value: 'statistics',
            label: translate(locale, 'xwhmMonitoring.logs.webStatistics'),
            content: <WebStatisticsSection />,
          },
        ]}
      />

      <Drawer
        open={selectedLogEntry !== null}
        onOpenChange={(open) => {
          if (!open) setSelectedLogEntry(null)
        }}
        title={selectedLogEntry?.unit ?? unit}
        description={selectedLogEntry ? formatDateTime(selectedLogEntry.at, locale) : undefined}
        footer={
          <Button variant="primary" onClick={() => setSelectedLogEntry(null)}>
            {t('common.close')}
          </Button>
        }
      >
        {selectedLogEntry && (
          <div className="space-y-4">
            <div className="flex flex-wrap gap-2">
              <StatusBadge tone={priorityTone(selectedLogEntry.priority)} label={`P${selectedLogEntry.priority ?? '?'}`} />
              {selectedLogEntry.pid !== null && (
                <StatusBadge tone="neutral" label={`PID ${String(selectedLogEntry.pid)}`} />
              )}
              {selectedLogEntry.messageTruncated && (
                <StatusBadge tone="warn" label={translate(locale, 'xwhmMonitoring.logs.truncated4Kib')} />
              )}
            </div>
            <CodeBlock title={translate(locale, 'xwhmMonitoring.logs.message')} wrap code={selectedLogEntry.message ?? ''} />
          </div>
        )}
      </Drawer>
    </div>
  )
}
