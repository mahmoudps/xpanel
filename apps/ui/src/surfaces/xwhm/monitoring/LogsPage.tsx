import { Eye, RefreshCw } from 'lucide-react'
import { useEffect, useMemo, useState } from 'react'
import { Bdi } from '../../../components/Bdi.tsx'
import { Button } from '../../../components/Button.tsx'
import { Card, CardBody, CardHeader } from '../../../components/Card.tsx'
import { DataTable, type DataTableColumn } from '../../../components/DataTable.tsx'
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
import { useI18n } from '../../../lib/i18n.tsx'
import { useLiveResource } from '../../../lib/live-resource.ts'
import type { LocaleCode } from '../../../lib/types.ts'
import { useWhmPageMeta } from './hooks.ts'
import { pick } from './i18n.ts'
import { LogCleanup, LogRetention, RawLogFiles } from './ServerLogFiles.tsx'
import { WebStatisticsSection } from './WebStatisticsSection.tsx'
import type { DatabaseLogView, LogObservation, LogSecurityReport, WorkspacePageProps } from './types.ts'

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
        ? pick(locale, 'Slow query logging is off on this server. Turn it on in the database settings.', 'تسجيل الاستعلامات البطيئة متوقف على هذا الخادم. فعّله من إعدادات قاعدة البيانات.')
        : undefined
    case 'not_installed':
      return pick(locale, 'This database server is not installed.', 'خادم قاعدة البيانات هذا غير مثبّت.')
    case 'server_unreachable':
      return pick(locale, 'The database server did not answer, so its slow query log could not be located.', 'لم يستجب خادم قاعدة البيانات، لذلك تعذر تحديد موضع سجل الاستعلامات البطيئة.')
    case 'slow_log_not_in_a_file':
      return pick(locale, 'The server writes slow queries to a table, not to a file.', 'يكتب الخادم الاستعلامات البطيئة في جدول وليس في ملف.')
    case 'log_path_not_reviewed':
      return pick(locale, 'The server writes this log outside the folders the panel may read.', 'يكتب الخادم هذا السجل خارج المجلدات المسموح للوحة بقراءتها.')
    default:
      return pick(locale, 'The log could not be read.', 'تعذرت قراءة السجل.')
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
      header: pick(locale, 'Timestamp', 'الوقت'),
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
      header: pick(locale, 'Level', 'المستوى'),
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
      header: pick(locale, 'Message', 'الرسالة'),
      cell: ({ entry: row }) => (
        <div className="font-mono text-[12px] leading-[18px] text-text max-w-2xl truncate">
          <Bdi>{row.message ?? '—'}</Bdi>
        </div>
      ),
      mobileRole: 'primary',
    },
    {
      id: 'inspect',
      header: t('common.details'),
      align: 'end',
      mobileRole: 'actions',
      cell: ({ entry: row }) => (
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
  ], [locale, t])

  const dbColumns = useMemo<DataTableColumn<(typeof dbRows)[number]>[]>(() => [
    {
      id: 'at',
      header: pick(locale, 'Timestamp', 'الوقت'),
      cell: ({ entry: row }) => (
        <span className="text-[12px] text-text-2 tabular-nums whitespace-nowrap" data-ds-ts="true">
          {row.at ? <Bdi>{formatDateTime(row.at, locale)}</Bdi> : '—'}
        </span>
      ),
      mobileRole: 'secondary',
    },
    {
      id: 'level',
      header: pick(locale, 'Level / User', 'المستوى / المستخدم'),
      cell: ({ entry: row }) => {
        const label = row.level ?? row.user ?? '—'
        const tone = label === 'error' ? 'bad' : label === 'warning' ? 'warn' : 'neutral'
        return <StatusBadge tone={tone} label={label} />
      },
      mobileRole: 'metric',
    },
    {
      id: 'content',
      header: pick(locale, 'Entry', 'المحتوى'),
      cell: ({ entry: row }) => (
        <div className="font-mono text-[12px] leading-[18px] text-text max-w-2xl break-all">
          <Bdi>{row.message || row.sql || '—'}</Bdi>
        </div>
      ),
      mobileRole: 'primary',
    },
    ...(dbLogKind === 'slow' ? [{
      id: 'queryTime',
      header: pick(locale, 'Duration (s)', 'المدة (ث)'),
      numeric: true,
      cell: ({ entry: row }) => row.queryTime == null ? '—' : formatNumber(row.queryTime, locale),
      sortValue: ({ entry: row }) => row.queryTime ?? -1,
    } satisfies DataTableColumn<(typeof dbRows)[number]>] : []),
  ], [dbLogKind, locale])

  const findingColumns = useMemo<DataTableColumn<LogSecurityReport['findings'][number]>[]>(() => [
    {
      id: 'type',
      header: pick(locale, 'Pattern', 'النمط'),
      cell: (row) => <span className="font-mono font-semibold text-text"><Bdi>{row.type}</Bdi></span>,
      sortValue: (row) => row.type,
      mobileRole: 'primary',
    },
    {
      id: 'count',
      header: pick(locale, 'Hits', 'التكرار'),
      numeric: true,
      cell: (row) => <StatusBadge tone="warn" label={formatNumber(row.count, locale)} />,
      sortValue: (row) => row.count,
      mobileRole: 'metric',
    },
    {
      id: 'clients',
      header: pick(locale, 'Unique IPs', 'عناوين IP الفريدة'),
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
            label: pick(locale, 'Systemd journal', 'سجل النظام (Journal)'),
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
                    getRowId={(r) => r.rowId}
                    getRowLabel={(r) => `${r.entry.unit ?? ''} ${r.entry.message ?? ''}`}
                    searchPlaceholder={pick(locale, 'Search loaded log entries...', 'ابحث في السجلات المحمّلة...')}
                    toolbarExtra={
                      <div className="flex flex-wrap items-center gap-2">
                        <Select
                          ariaLabel={pick(locale, 'Service unit', 'وحدة الخدمة')}
                          value={unit}
                          onValueChange={setUnit}
                          options={JOURNAL_UNITS.map(u => ({ value: u, label: u, technical: true }))}
                        />
                        <Select
                          ariaLabel={pick(locale, 'Lines', 'عدد الأسطر')}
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
                          ariaLabel={pick(locale, 'Priority', 'الأولوية')}
                          value={priority}
                          onValueChange={setPriority}
                          options={[
                            { value: 'all', label: t('common.all') },
                            { value: '3', label: pick(locale, 'Error (<=3)', 'أخطاء (<=3)') },
                            { value: '4', label: pick(locale, 'Warning (<=4)', 'تحذيرات (<=4)') },
                            { value: '6', label: pick(locale, 'Info (<=6)', 'معلومات (<=6)') },
                          ]}
                        />
                        <Switch
                          checked={liveTail}
                          onCheckedChange={setLiveTail}
                          label={pick(locale, 'Live (5s)', 'مباشر (5 ث)')}
                        />
                      </div>
                    }
                    emptyTitle={pick(locale, 'No journal entries', 'لا توجد مدخلات سجل')}
                    emptyDescription={journalResource.data?.reason ?? pick(locale, 'Select another unit or adjust the priority filter.', 'اختر وحدة أخرى أو عدّل مرشح الأولوية.')}
                    pageSize={25}
                  />
                )}
              </div>
            ),
          },
          {
            value: 'database',
            label: pick(locale, 'Database logs', 'سجلات قاعدة البيانات'),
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
                          ariaLabel={pick(locale, 'Database server', 'خادم قاعدة البيانات')}
                          value={dbEngine}
                          onValueChange={(v) => setDbEngine(v as DatabaseLogView['engine'])}
                          options={[
                            { value: 'mariadb', label: 'MariaDB' },
                            { value: 'postgresql', label: 'PostgreSQL' },
                          ]}
                        />
                        <Select
                          ariaLabel={pick(locale, 'Log type', 'نوع السجل')}
                          value={dbLogKind}
                          onValueChange={(v) => setDbLogKind(v as 'error' | 'slow')}
                          options={[
                            { value: 'error', label: pick(locale, 'Error log', 'سجل الأخطاء') },
                            { value: 'slow', label: pick(locale, 'Slow query log', 'سجل الاستعلامات البطيئة') },
                          ]}
                        />
                        {dbLogResource.data?.sizeBytes !== null && dbLogResource.data?.sizeBytes !== undefined && (
                          <span className="text-[12px] text-muted tabular-nums">
                            {formatBytes(dbLogResource.data.sizeBytes, locale)}
                          </span>
                        )}
                      </div>
                    }
                    emptyTitle={pick(locale, 'No database log entries', 'لا توجد مدخلات في سجل قاعدة البيانات')}
                    emptyDescription={databaseLogNote(locale, dbLogResource.data)}
                    pageSize={25}
                  />
                )}
              </div>
            ),
          },
          {
            value: 'security',
            label: pick(locale, 'Security log analysis', 'تحليل السجل الأمني'),
            content: (
              <div className="space-y-4">
                {domains.length > 0 && (
                  <Card>
                    <CardHeader
                      title={pick(locale, 'Access log scan', 'فحص سجل الوصول')}
                      actions={
                        <Select
                          ariaLabel={pick(locale, 'Select domain', 'اختر النطاق')}
                          value={effectiveDomainId}
                          onValueChange={setSelectedDomainId}
                          options={domains.map(d => ({ value: d.id, label: d.name }))}
                        />
                      }
                    />
                    {securityAnalysisResource.data && (
                      <CardBody className="flex flex-wrap items-center gap-4 text-[13px] text-text-2 tabular-nums">
                        <span>{pick(locale, 'Requests scanned', 'الطلبات المفحوصة')}: {formatNumber(securityAnalysisResource.data.scan.requests, locale)}</span>
                        <span>{pick(locale, 'Flagged', 'المُعلّمة')}: {formatNumber(securityAnalysisResource.data.scan.flagged, locale)}</span>
                        <span>{pick(locale, 'Size', 'الحجم')}: {formatBytes(securityAnalysisResource.data.scan.scannedBytes, locale)}</span>
                      </CardBody>
                    )}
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
                  emptyTitle={pick(locale, 'No suspicious patterns flagged', 'لم تُرصد أنماط مشبوهة')}
                  pageSize={25}
                />
              </div>
            ),
          },
          { value: 'files', label: pick(locale, 'Log files', 'ملفات السجلات'), content: <RawLogFiles /> },
          { value: 'retention', label: pick(locale, 'Retention', 'مدة الحفظ'), content: <LogRetention /> },
          { value: 'cleanup', label: pick(locale, 'Cleanup', 'التنظيف'), content: <LogCleanup /> },
          {
            value: 'statistics',
            label: pick(locale, 'Web statistics', 'إحصاءات الويب'),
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
                <StatusBadge tone="neutral" label={`PID ${formatNumber(selectedLogEntry.pid, locale)}`} />
              )}
              {selectedLogEntry.messageTruncated && (
                <StatusBadge tone="warn" label={pick(locale, 'Truncated at 4 KiB', 'مقتطع عند 4 KiB')} />
              )}
            </div>
            <pre className="rounded-control bg-code text-code-text p-4 font-mono text-[12px] leading-[18px] overflow-x-auto whitespace-pre-wrap break-all">
              <Bdi>{selectedLogEntry.message ?? ''}</Bdi>
            </pre>
          </div>
        )}
      </Drawer>
    </div>
  )
}
