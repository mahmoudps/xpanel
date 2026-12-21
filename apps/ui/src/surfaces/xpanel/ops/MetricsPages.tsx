import { Activity, Ban, Download, FileText, Globe, RefreshCw, ShieldAlert } from 'lucide-react'
import { useCallback, useEffect, useMemo, useState } from 'react'
import { apiGet, apiPost, apiPut } from '../../../lib/api-client.ts'
import { formatBytes, formatDateTime, formatNumber, toAsciiDigits } from '../../../lib/formatters.ts'
import { useAuth } from '../../../lib/auth-context.tsx'
import { useI18n } from '../../../lib/i18n.tsx'
import { useLiveForm, useLiveResource } from '../../../lib/live-resource.ts'
import { Bdi } from '../../../components/Bdi.tsx'
import { Button } from '../../../components/Button.tsx'
import { Card, CardBody, CardHeader } from '../../../components/Card.tsx'
import { DataTable, type DataTableColumn } from '../../../components/DataTable.tsx'
import { EmptyState } from '../../../components/EmptyState.tsx'
import { LiveFormNotice } from '../../../components/LiveFormNotice.tsx'
import { Select } from '../../../components/Select.tsx'
import { StatStrip, type StatItem } from '../../../components/StatStrip.tsx'
import { StatusBadge } from '../../../components/StatusBadge.tsx'
import { Switch } from '../../../components/Switch.tsx'
import { Tabs } from '../../../components/Tabs.tsx'
import { useToast } from '../../../components/Toast.tsx'
import {
  formatApiError,
  FormattedTime,
  OpsPageShell,
  TechnicalCode,
  tr,
  useOwnedDomains,
  type WorkspacePageProps,
} from './shared.tsx'

// ---------------------------------------------------------------------------
// 1. Traffic & bandwidth (/metrics/traffic)
// ---------------------------------------------------------------------------

interface TrafficMonitorView {
  readonly context: { readonly username: string; readonly domain: string | null; readonly domains: readonly string[] }
  readonly state: 'read' | 'no_domains'
  readonly observedAt: string
  readonly summary: {
    readonly totalRequests: number
    /** Null when the site's log keeps no addresses. */
    readonly uniqueVisitors: number | null
    readonly totalBytes: number
    readonly error5xx: number
    readonly truncated: boolean
    readonly unparsedLines: number
    readonly fileExists: boolean
  } | null
  readonly dailyVisitors: readonly {
    readonly date: string
    readonly uniqueVisitors: number | null
    readonly requests: number
    readonly bytes: number
  }[]
  readonly recentRequests: readonly {
    readonly time: string
    readonly method: string
    readonly path: string
    readonly status: number
    readonly bytes: number
    readonly ip: string
    readonly agent: string
  }[]
  readonly topUserAgents: readonly { readonly agent: string; readonly requests: number; readonly bytes: number }[]
  readonly topClientIps: readonly {
    readonly ip: string
    readonly requests: number
    readonly bytes: number
    readonly errors: number
    readonly blocked: boolean
  }[]
  readonly ipBlocker: { readonly available: boolean; readonly revision: string; readonly blockedCount: number }
}

function statusTone(code: number): 'ok' | 'info' | 'warn' | 'bad' {
  if (code >= 500) return 'bad'
  if (code >= 400) return 'warn'
  if (code >= 300) return 'info'
  return 'ok'
}

export function TrafficPage({ surface, section, page }: WorkspacePageProps) {
  const { locale, t } = useI18n()
  const { pushToast } = useToast()
  // Empty until the user picks a domain; the server's default domain applies until then.
  const [selectedDomain, setSelectedDomain] = useState<string>('')
  const [blocking, setBlocking] = useState<string | null>(null)

  const { data, loading, error: loadError, reload: load } = useLiveResource(
    (signal) => {
      const qs = selectedDomain ? `?domain=${encodeURIComponent(selectedDomain)}` : ''
      return apiGet<TrafficMonitorView>(`/api/account/traffic-monitor${qs}`, { signal })
    },
    { deps: [selectedDomain] },
  )
  const error = loadError ? formatApiError(loadError, t('states.errorDefaultBody')) : null

  const blockIp = useCallback(async (ip: string) => {
    if (!data) return
    setBlocking(ip)
    try {
      await apiPost('/api/account/traffic-monitor/block-ip', { expectedRevision: data.ipBlocker.revision, ip })
      pushToast({ title: tr(locale, 'IP address blocked', 'تم حظر عنوان IP'), description: ip, tone: 'ok' })
      await load()
    } catch (err) {
      pushToast({ title: formatApiError(err, t('states.errorDefaultBody')).message, tone: 'bad' })
    } finally {
      setBlocking(null)
    }
  }, [data, load, locale, pushToast, t])

  const stats = useMemo<StatItem[]>(() => {
    const summary = data?.summary
    const dailyReqs = (data?.dailyVisitors ?? []).map(d => d.requests)
    const dailyUnique = (data?.dailyVisitors ?? []).flatMap(d => d.uniqueVisitors ?? [])
    return [
      {
        id: 'requests',
        label: tr(locale, 'Total requests', 'إجمالي الطلبات'),
        value: summary ? formatNumber(summary.totalRequests, locale) : '0',
        sparkline: dailyReqs.length > 0 ? dailyReqs : undefined,
      },
      {
        id: 'visitors',
        label: tr(locale, 'Unique visitors', 'الزوار الفريدون'),
        value: summary?.uniqueVisitors == null ? '—' : formatNumber(summary.uniqueVisitors, locale),
        sparkline: dailyUnique.length > 0 ? dailyUnique : undefined,
      },
      {
        id: 'bytes',
        label: tr(locale, 'Bandwidth', 'نقل البيانات'),
        value: summary ? formatBytes(summary.totalBytes, locale, 'iec') : '0 B',
      },
      {
        id: 'errors',
        label: tr(locale, '5xx errors', 'أخطاء 5xx'),
        value: summary ? formatNumber(summary.error5xx, locale) : '0',
        badge: !summary?.fileExists ? undefined : {
          tone: summary.error5xx > 0 ? 'bad' : 'ok',
          label: summary.error5xx > 0 ? tr(locale, 'Attention', 'تتبع') : tr(locale, 'Healthy', 'سليم'),
        },
      },
    ]
  }, [data, locale])

  const requestColumns = useMemo<DataTableColumn<TrafficMonitorView['recentRequests'][number]>[]>(() => [
    {
      id: 'time',
      header: tr(locale, 'Time', 'الوقت'),
      cell: row => <FormattedTime value={row.time} locale={locale} />,
      sortValue: row => row.time,
      mobileRole: 'secondary',
    },
    {
      id: 'method',
      header: tr(locale, 'Request', 'الطلب'),
      cell: row => (
        <span className="inline-flex items-center gap-2 min-w-0">
          <StatusBadge tone="neutral" label={row.method} />
          <TechnicalCode className="truncate max-w-[320px]">{row.path}</TechnicalCode>
        </span>
      ),
      sortValue: row => row.path,
      mobileRole: 'primary',
    },
    {
      id: 'status',
      header: tr(locale, 'Status', 'الحالة'),
      cell: row => <StatusBadge tone={statusTone(row.status)} label={formatNumber(row.status, locale)} />,
      sortValue: row => row.status,
      mobileRole: 'metric',
    },
    {
      id: 'ip',
      header: tr(locale, 'Client IP', 'عنوان العميل'),
      cell: row => <TechnicalCode>{row.ip}</TechnicalCode>,
      sortValue: row => row.ip,
    },
    {
      id: 'bytes',
      header: tr(locale, 'Size', 'الحجم'),
      cell: row => formatBytes(row.bytes, locale, 'iec'),
      sortValue: row => row.bytes,
      numeric: true,
    },
  ], [locale])

  const ipColumns = useMemo<DataTableColumn<TrafficMonitorView['topClientIps'][number]>[]>(() => [
    {
      id: 'ip',
      header: tr(locale, 'IP address', 'عنوان IP'),
      cell: row => <TechnicalCode>{row.ip}</TechnicalCode>,
      sortValue: row => row.ip,
      mobileRole: 'primary',
    },
    {
      id: 'requests',
      header: tr(locale, 'Requests', 'الطلبات'),
      cell: row => formatNumber(row.requests, locale),
      sortValue: row => row.requests,
      numeric: true,
      mobileRole: 'metric',
    },
    {
      id: 'bytes',
      header: tr(locale, 'Bandwidth', 'نقل البيانات'),
      cell: row => formatBytes(row.bytes, locale, 'iec'),
      sortValue: row => row.bytes,
      numeric: true,
    },
    {
      id: 'errors',
      header: tr(locale, 'Errors', 'الأخطاء'),
      cell: row => formatNumber(row.errors, locale),
      sortValue: row => row.errors,
      numeric: true,
      mobileRole: 'secondary',
    },
    {
      id: 'blocked',
      header: tr(locale, 'Policy', 'السياسة'),
      cell: row => row.blocked
        ? <StatusBadge tone="bad" label={tr(locale, 'Blocked', 'محظور')} />
        : <StatusBadge tone="ok" label={tr(locale, 'Allowed', 'مسموح')} />,
    },
    {
      id: 'actions',
      header: t('common.actions'),
      align: 'end',
      mobileRole: 'actions',
      cell: row => (
        <Button
          variant="secondary"
          size="sm"
          loading={blocking === row.ip}
          disabled={!data?.ipBlocker.available || row.blocked || blocking !== null}
          leadingIcon={<Ban className="size-3.5" />}
          onClick={() => { void blockIp(row.ip) }}
        >
          {tr(locale, 'Block IP', 'حظر IP')}
        </Button>
      ),
    },
  ], [blockIp, blocking, data?.ipBlocker.available, locale, t])

  const agentColumns = useMemo<DataTableColumn<TrafficMonitorView['topUserAgents'][number]>[]>(() => [
    {
      id: 'agent',
      header: tr(locale, 'User agent', 'وكيل المستخدم'),
      cell: row => <TechnicalCode className="break-all">{row.agent}</TechnicalCode>,
      sortValue: row => row.agent,
      mobileRole: 'primary',
    },
    {
      id: 'requests',
      header: tr(locale, 'Requests', 'الطلبات'),
      cell: row => formatNumber(row.requests, locale),
      sortValue: row => row.requests,
      numeric: true,
      mobileRole: 'metric',
    },
    {
      id: 'bytes',
      header: tr(locale, 'Bandwidth', 'نقل البيانات'),
      cell: row => formatBytes(row.bytes, locale, 'iec'),
      sortValue: row => row.bytes,
      numeric: true,
      mobileRole: 'secondary',
    },
  ], [locale])

  const dailyColumns = useMemo<DataTableColumn<TrafficMonitorView['dailyVisitors'][number]>[]>(() => [
    {
      id: 'date',
      header: tr(locale, 'Date', 'التاريخ'),
      cell: row => <Bdi>{toAsciiDigits(row.date)}</Bdi>,
      sortValue: row => row.date,
      mobileRole: 'primary',
    },
    {
      id: 'uniqueVisitors',
      header: tr(locale, 'Unique visitors', 'الزوار الفريدون'),
      cell: row => row.uniqueVisitors === null ? '—' : formatNumber(row.uniqueVisitors, locale),
      sortValue: row => row.uniqueVisitors ?? -1,
      numeric: true,
      mobileRole: 'metric',
    },
    {
      id: 'requests',
      header: tr(locale, 'Requests', 'الطلبات'),
      cell: row => formatNumber(row.requests, locale),
      sortValue: row => row.requests,
      numeric: true,
      mobileRole: 'secondary',
    },
    {
      id: 'bytes',
      header: tr(locale, 'Bandwidth', 'نقل البيانات'),
      cell: row => formatBytes(row.bytes, locale, 'iec'),
      sortValue: row => row.bytes,
      numeric: true,
    },
  ], [locale])

  const domainOptions = useMemo(() =>
    (data?.context.domains ?? []).map(d => ({ value: d, label: d })),
    [data?.context.domains],
  )

  const domainToolbar = domainOptions.length > 0 ? (
    <div className="min-w-[200px]">
      <Select
        value={selectedDomain || (data?.context.domain ?? '')}
        ariaLabel={tr(locale, 'Select domain', 'اختر النطاق')}
        options={domainOptions}
        onValueChange={setSelectedDomain}
      />
    </div>
  ) : null

  return (
    <OpsPageShell
      surface={surface}
      section={section}
      page={page}
      loading={loading && !data}
      error={error}
      onRetry={load}
      primaryAction={{
        label: t('common.refresh'),
        icon: <RefreshCw className="size-4" />,
        onClick: () => { void load() },
      }}
    >
      {data && data.state === 'no_domains' ? (
        <Card>
          <EmptyState
            icon={<Globe className="size-5" />}
            title={tr(locale, 'No domains configured', 'لا توجد نطاقات مضافة')}
            description={tr(locale, 'Add a domain to collect traffic and bandwidth telemetry.', 'أضف نطاقًا لجمع إحصاءات الزيارات ونقل البيانات.')}
          />
        </Card>
      ) : data && (
        <div className="space-y-6">
          <StatStrip items={stats} />
          {data.summary && (!data.summary.fileExists || data.summary.truncated) && (
            <p className="text-[14px] text-text-2">
              {data.summary.fileExists
                ? tr(locale, 'This site is busy: only the newest part of its log is counted here.', 'هذا الموقع نشط: يُحسب هنا أحدث جزء من سجله فقط.')
                : tr(locale, 'This site has no access log yet.', 'لا يوجد سجل زيارات لهذا الموقع بعد.')}
            </p>
          )}

          <Tabs
            defaultValue="recent"
            items={[
              {
                value: 'recent',
                label: tr(locale, 'Recent requests', 'الطلبات الأخيرة'),
                content: (
                  <DataTable
                    rows={data.recentRequests}
                    columns={requestColumns}
                    getRowId={r => `${r.time}-${r.ip}-${r.path}-${r.status}`}
                    getRowLabel={r => `${r.method} ${r.path}`}
                    searchMatcher={(r, q) => r.path.toLowerCase().includes(q) || r.ip.toLowerCase().includes(q) || r.method.toLowerCase().includes(q)}
                    toolbarExtra={domainToolbar}
                    searchable
                  />
                ),
              },
              {
                value: 'ips',
                label: tr(locale, 'Top client IPs', 'أكثر عناوين IP'),
                content: (
                  <DataTable
                    rows={data.topClientIps}
                    columns={ipColumns}
                    getRowId={r => r.ip}
                    getRowLabel={r => r.ip}
                    toolbarExtra={domainToolbar}
                    searchable
                  />
                ),
              },
              {
                value: 'agents',
                label: tr(locale, 'User agents', 'وكلاء المستخدم'),
                content: (
                  <DataTable
                    rows={data.topUserAgents}
                    columns={agentColumns}
                    getRowId={r => r.agent}
                    getRowLabel={r => r.agent}
                    toolbarExtra={domainToolbar}
                    searchable
                  />
                ),
              },
              {
                value: 'daily',
                label: tr(locale, 'Daily breakdown', 'التفصيل اليومي'),
                content: (
                  <DataTable
                    rows={[...data.dailyVisitors].reverse()}
                    columns={dailyColumns}
                    getRowId={r => r.date}
                    getRowLabel={r => r.date}
                    toolbarExtra={domainToolbar}
                    searchable={false}
                  />
                ),
              },
            ]}
          />

        </div>
      )}
    </OpsPageShell>
  )
}

// ---------------------------------------------------------------------------
// 2. Site logs (/metrics/logs)
// ---------------------------------------------------------------------------

interface AccessLogEntry {
  readonly time: string
  readonly host: string
  readonly ip: string
  readonly method: string
  readonly uri: string
  readonly status: number
  readonly bytes: number
  readonly referer: string
  readonly agent: string
}

interface ErrorLogEntry {
  readonly time: string | null
  readonly level: string | null
  readonly message: string
}

interface AccountLogView {
  readonly context: { readonly accountId: string; readonly domainId: string; readonly domainName: string; readonly site: string; readonly kind: 'access' | 'error' }
  readonly file: { readonly exists: boolean; readonly sizeBytes: number; readonly mtime: string | null; readonly truncated: boolean }
  readonly limits: { readonly maxBytes: number; readonly maxLines: number; readonly linesDropped: number }
  readonly observedAt: string
  readonly entries: readonly (AccessLogEntry | ErrorLogEntry)[]
  readonly unparsedLines: number
}

interface LogArchivesView {
  readonly available: boolean
  readonly archives: readonly { readonly name: string; readonly site: string; readonly day: string; readonly sizeBytes: number; readonly mtime: string }[]
  readonly pending: { readonly count: number; readonly bytes: number; readonly oldest: string; readonly reason: string } | null
  readonly observedAt: string
}

interface LogSettingsFields {
  readonly archive?: boolean
  readonly removePrevious?: boolean
  readonly removePreviousMonthArchive?: boolean
  readonly retentionDays?: number | null
}

interface LogSettingsView {
  readonly settings?: LogSettingsFields | null
  readonly logs?: LogSettingsFields | null
  readonly source?: 'account' | 'server'
  readonly serverDefaults?: LogSettingsFields | null
}

function extractLogSettings(res: LogSettingsView | null | undefined): {
  readonly archive: boolean
  readonly removePrevious: boolean
} {
  const raw = res?.settings ?? res?.logs ?? res?.serverDefaults ?? null
  return {
    archive: Boolean(raw?.archive),
    removePrevious: Boolean(raw?.removePrevious ?? raw?.removePreviousMonthArchive),
  }
}

export function LogsPage({ surface, section, page }: WorkspacePageProps) {
  const { locale, t } = useI18n()
  const { pushToast } = useToast()
  const { domains, loading: domainsLoading, error: domainsError, reload: reloadDomains } = useOwnedDomains()
  const [domainId, setDomainId] = useState('')
  const [activeTab, setActiveTab] = useState<'access' | 'error' | 'archives' | 'settings'>('access')
  const [autoRefresh, setAutoRefresh] = useState(false)
  const [savingSettings, setSavingSettings] = useState(false)

  useEffect(() => {
    if (!domainId && domains.length > 0) {
      setDomainId(domains[0]!.id)
    }
  }, [domains, domainId])

  const { data: tabData, loading, error: loadError, reload: loadTab } = useLiveResource(
    async (signal) => {
      if (activeTab === 'access' || activeTab === 'error') {
        if (!domainId) return { logView: null }
        return { logView: await apiGet<AccountLogView>(`/api/account/logs/${domainId}/${activeTab}`, { signal }) }
      }
      if (activeTab === 'archives') {
        return { archives: await apiGet<LogArchivesView>('/api/account/logs/archives', { signal }) }
      }
      return { logSettings: await apiGet<LogSettingsView>('/api/account/logs/settings', { signal }) }
    },
    { deps: [activeTab, domainId] },
  )
  const error = loadError ? formatApiError(loadError, t('states.errorDefaultBody')) : null
  const logView = tabData && 'logView' in tabData ? tabData.logView : null
  const archives = tabData && 'archives' in tabData ? tabData.archives : null
  const logSettings = tabData && 'logSettings' in tabData ? tabData.logSettings : null
  const savedSettings = useMemo(() => (logSettings ? extractLogSettings(logSettings) : null), [logSettings])
  const settingsForm = useLiveForm(savedSettings, { archive: true, removePrevious: false })
  const { archive: archiveEnabled, removePrevious: removePrev } = settingsForm.values
  const setArchiveEnabled = (value: boolean) => settingsForm.set('archive', value)
  const setRemovePrev = (value: boolean) => settingsForm.set('removePrevious', value)

  // Log lines are appended without a live event, so the tail polls while the user asks for it.
  useEffect(() => {
    if (!autoRefresh || (activeTab !== 'access' && activeTab !== 'error')) return
    const timer = window.setInterval(() => {
      void loadTab()
    }, 10_000)
    return () => window.clearInterval(timer)
  }, [autoRefresh, activeTab, loadTab])

  const accessRows = useMemo(() => {
    if (!logView || logView.context.kind !== 'access') return []
    return [...(logView.entries as readonly AccessLogEntry[])].reverse().map((e, i) => ({ ...e, _idx: i }))
  }, [logView])

  const errorRows = useMemo(() => {
    if (!logView || logView.context.kind !== 'error') return []
    return [...(logView.entries as readonly ErrorLogEntry[])].reverse().map((e, i) => ({ ...e, _idx: i }))
  }, [logView])

  const accessColumns = useMemo<DataTableColumn<AccessLogEntry & { readonly _idx: number }>[]>(() => [
    {
      id: 'time',
      header: tr(locale, 'Time', 'الوقت'),
      cell: row => <FormattedTime value={row.time} locale={locale} />,
      sortValue: row => row.time,
      mobileRole: 'secondary',
    },
    {
      id: 'request',
      header: tr(locale, 'Request', 'الطلب'),
      cell: row => (
        <span className="inline-flex items-center gap-2">
          <StatusBadge tone="neutral" label={row.method} />
          <TechnicalCode className="truncate max-w-[340px]">{row.uri}</TechnicalCode>
        </span>
      ),
      sortValue: row => row.uri,
      mobileRole: 'primary',
    },
    {
      id: 'status',
      header: tr(locale, 'Status', 'الحالة'),
      cell: row => <StatusBadge tone={statusTone(row.status)} label={formatNumber(row.status, locale)} />,
      sortValue: row => row.status,
      mobileRole: 'metric',
    },
    {
      id: 'ip',
      header: tr(locale, 'IP', 'IP'),
      cell: row => <TechnicalCode>{row.ip}</TechnicalCode>,
      sortValue: row => row.ip,
    },
    {
      id: 'bytes',
      header: tr(locale, 'Bytes', 'الحجم'),
      cell: row => formatBytes(row.bytes, locale, 'iec'),
      sortValue: row => row.bytes,
      numeric: true,
    },
  ], [locale])

  const errorColumns = useMemo<DataTableColumn<ErrorLogEntry & { readonly _idx: number }>[]>(() => [
    {
      id: 'time',
      header: tr(locale, 'Time', 'الوقت'),
      cell: row => row.time ? <Bdi>{toAsciiDigits(row.time)}</Bdi> : <span>—</span>,
      mobileRole: 'secondary',
    },
    {
      id: 'level',
      header: tr(locale, 'Level', 'المستوى'),
      cell: row => {
        const lvl = row.level ?? 'info'
        const tone = lvl === 'error' || lvl === 'crit' || lvl === 'alert' || lvl === 'emerg' ? 'bad' : lvl === 'warn' ? 'warn' : 'info'
        return <StatusBadge tone={tone} label={lvl} />
      },
      mobileRole: 'metric',
    },
    {
      id: 'message',
      header: tr(locale, 'Message', 'الرسالة'),
      cell: row => <TechnicalCode className="break-all">{row.message}</TechnicalCode>,
      mobileRole: 'primary',
    },
  ], [locale])

  const archiveColumns = useMemo<DataTableColumn<LogArchivesView['archives'][number]>[]>(() => [
    {
      id: 'name',
      header: tr(locale, 'Archive file', 'ملف الأرشيف'),
      cell: row => <TechnicalCode>{row.name}</TechnicalCode>,
      sortValue: row => row.name,
      mobileRole: 'primary',
    },
    {
      id: 'day',
      header: tr(locale, 'Date', 'التاريخ'),
      cell: row => <Bdi>{toAsciiDigits(row.day)}</Bdi>,
      sortValue: row => row.day,
      mobileRole: 'secondary',
    },
    {
      id: 'size',
      header: tr(locale, 'Size', 'الحجم'),
      cell: row => formatBytes(row.sizeBytes, locale, 'iec'),
      sortValue: row => row.sizeBytes,
      numeric: true,
      mobileRole: 'metric',
    },
    {
      id: 'download',
      header: t('common.actions'),
      align: 'end',
      mobileRole: 'actions',
      cell: row => (
        <a
          href={`/api/account/logs/archives/${encodeURIComponent(row.name)}`}
          download={row.name}
          className="ds-btn ds-btn--secondary ds-btn--sm no-underline"
        >
          <Download className="size-3.5" aria-hidden="true" />
          <span>{tr(locale, 'Download', 'تنزيل')}</span>
        </a>
      ),
    },
  ], [locale, t])

  const toolbarExtra = (
    <div className="flex flex-wrap items-center gap-3">
      {domains.length > 0 && (
        <div className="min-w-[200px]">
          <Select
            value={domainId}
            ariaLabel={tr(locale, 'Domain', 'النطاق')}
            options={domains.map(d => ({ value: d.id, label: d.name }))}
            onValueChange={setDomainId}
          />
        </div>
      )}
      {(activeTab === 'access' || activeTab === 'error') && (
        <Switch
          checked={autoRefresh}
          onCheckedChange={setAutoRefresh}
          label={tr(locale, 'Live tail (10s)', 'تحديث تلقائي (10ث)')}
        />
      )}
      {activeTab === 'access' && domainId && (
        <a
          href={`/api/account/logs/${domainId}/access/download`}
          className="ds-btn ds-btn--secondary ds-btn--sm no-underline"
        >
          <Download className="size-3.5" aria-hidden="true" />
          <span>{tr(locale, 'Download .gz', 'تنزيل .gz')}</span>
        </a>
      )}
    </div>
  )

  return (
    <OpsPageShell
      surface={surface}
      section={section}
      page={page}
      loading={domainsLoading}
      skeletonMode="table"
      error={domainsError ? { message: domainsError } : error}
      onRetry={domainsError ? reloadDomains : loadTab}
      primaryAction={{
        label: t('common.refresh'),
        icon: <RefreshCw className="size-4" />,
        onClick: () => { void loadTab() },
      }}
    >
      <Tabs
        value={activeTab}
        onValueChange={(v) => setActiveTab(v as typeof activeTab)}
        items={[
          {
            value: 'access',
            label: tr(locale, 'Access log', 'سجل الوصول'),
            content: loading && !logView ? (
              <Card><p className="text-muted">{t('common.loading')}</p></Card>
            ) : (
              <DataTable
                rows={accessRows}
                columns={accessColumns}
                getRowId={r => `${r._idx}-${r.time}-${r.uri}`}
                getRowLabel={r => `${r.method} ${r.uri}`}
                searchMatcher={(r, q) => r.uri.toLowerCase().includes(q) || r.ip.toLowerCase().includes(q) || String(r.status).includes(q)}
                toolbarExtra={toolbarExtra}
                emptyTitle={tr(locale, 'No access log lines yet', 'لا توجد سطور في سجل الوصول بعد')}
                emptyDescription={tr(locale, 'Requests served for this domain will appear here.', 'ستظهر الطلبات المخدومة لهذا النطاق هنا.')}
              />
            ),
          },
          {
            value: 'error',
            label: tr(locale, 'Error log', 'سجل الأخطاء'),
            content: (
              <DataTable
                rows={errorRows}
                columns={errorColumns}
                getRowId={r => `${r._idx}-${r.message.slice(0, 32)}`}
                getRowLabel={r => r.message}
                searchMatcher={(r, q) => r.message.toLowerCase().includes(q) || (r.level ?? '').toLowerCase().includes(q)}
                toolbarExtra={toolbarExtra}
                emptyTitle={tr(locale, 'No error entries', 'لا توجد أخطاء مسجلة')}
                emptyDescription={tr(locale, 'Web server errors for this domain appear here.', 'ستظهر أخطاء خادم الويب لهذا النطاق هنا.')}
              />
            ),
          },
          {
            value: 'archives',
            label: tr(locale, 'Archives', 'الأرشيف'),
            content: (
              <DataTable
                rows={archives?.archives ?? []}
                columns={archiveColumns}
                getRowId={r => r.name}
                getRowLabel={r => r.name}
                emptyTitle={tr(locale, 'No log archives yet', 'لا توجد ملفات أرشيف بعد')}
                emptyDescription={archives?.available === false
                  ? tr(locale, 'Log archives are unavailable on this host.', 'أرشيف السجلات غير متاح على هذا الخادم.')
                  : tr(locale, 'Rotated daily access logs appear here.', 'تظهر ملفات السجل المؤرشفة يوميًا هنا.')}
              />
            ),
          },
          {
            value: 'settings',
            label: tr(locale, 'Retention', 'الاحتفاظ بالسجلات'),
            content: (
              <Card>
                <CardHeader
                  title={tr(locale, 'Raw log archive preferences', 'تفضيلات أرشفة السجلات')}
                  subtitle={logSettings?.source === 'account'
                    ? tr(locale, 'Using account override settings.', 'تُستخدم إعدادات مخصصة للحساب.')
                    : tr(locale, 'Using server default settings.', 'تُستخدم الإعدادات الافتراضية للخادم.')}
                />
                <CardBody className="ds-form">
                  <LiveFormNotice form={settingsForm} />
                  <Switch
                    checked={archiveEnabled}
                    onCheckedChange={setArchiveEnabled}
                    label={tr(locale, 'Archive raw access logs daily', 'أرشفة سجلات الوصول يوميًا')}
                    description={tr(locale, 'Save compressed .gz access logs in your home directory.', 'حفظ سجلات الوصول المضغوطة بصيغة .gz داخل مجلدك.')}
                  />
                  <Switch
                    checked={removePrev}
                    onCheckedChange={setRemovePrev}
                    label={tr(locale, 'Prune previous month archives', 'حذف أرشيف الشهر السابق تلقائيًا')}
                    description={tr(locale, 'Remove archived logs older than the current month.', 'إزالة السجلات المؤرشفة الأقدم من الشهر الحالي.')}
                  />
                  <div className="flex flex-wrap gap-3 pt-2">
                    <Button
                      variant="primary"
                      loading={savingSettings}
                      onClick={async () => {
                        setSavingSettings(true)
                        try {
                          await apiPut<LogSettingsView>('/api/account/logs/settings', {
                            settings: { archive: archiveEnabled, removePrevious: removePrev },
                          })
                          settingsForm.markSaved()
                          await loadTab()
                          pushToast({ title: tr(locale, 'Log settings saved', 'تم حفظ إعدادات السجلات'), tone: 'ok' })
                        } catch (err) {
                          pushToast({ title: formatApiError(err, t('states.errorDefaultBody')).message, tone: 'bad' })
                        } finally {
                          setSavingSettings(false)
                        }
                      }}
                    >
                      {t('common.save')}
                    </Button>
                    <Button
                      variant="secondary"
                      loading={savingSettings}
                      onClick={async () => {
                        setSavingSettings(true)
                        try {
                          const res = await apiPut<LogSettingsView>('/api/account/logs/settings', { settings: null })
                          settingsForm.setValues(extractLogSettings(res))
                          await loadTab()
                          pushToast({ title: tr(locale, 'Reset to server defaults', 'تمت الاستعادة للإعدادات الافتراضية'), tone: 'ok' })
                        } catch (err) {
                          pushToast({ title: formatApiError(err, t('states.errorDefaultBody')).message, tone: 'bad' })
                        } finally {
                          setSavingSettings(false)
                        }
                      }}
                    >
                      {t('common.reset')}
                    </Button>
                  </div>
                </CardBody>
              </Card>
            ),
          },
        ]}
      />
    </OpsPageShell>
  )
}

// ---------------------------------------------------------------------------
// 3. Web statistics (/metrics/web-stats)
// ---------------------------------------------------------------------------

type WebStatsGenerator = 'analog' | 'awstats' | 'webalizer'

const WEB_STATS_GENERATORS = ['awstats', 'webalizer', 'analog'] as const
const WEB_STATS_ENGINE_NAMES: Readonly<Record<WebStatsGenerator, string>> = { awstats: 'AWStats', webalizer: 'Webalizer', analog: 'Analog' }

interface WebStatsView {
  readonly context: { readonly accountId: string; readonly username: string }
  readonly observedAt: string
  readonly engines: Record<WebStatsGenerator, { readonly installed: boolean; readonly entitled: boolean }>
  readonly geoip: { readonly installed: boolean; readonly month: string | null; readonly source: string }
  readonly schedule: { readonly intervalHours: number | null; readonly lastRunAt: string | null; readonly nextRunAt: string | null }
  readonly choice: { readonly choosable: readonly WebStatsGenerator[]; readonly revision: string | null }
  readonly sites: readonly {
    readonly site: string
    readonly names: readonly string[]
    readonly selected: readonly WebStatsGenerator[]
    readonly schemes: Record<'http' | 'https', {
      readonly awstats: { readonly state: string; readonly at: string; readonly reason?: string } | null
      readonly webalizer: { readonly state: string; readonly at: string; readonly reason?: string } | null
      readonly droppedLines: number
      readonly lostBytes: number
      readonly pendingBytes: number
    }>
  }[]
  readonly selection: { readonly site: string; readonly scheme: 'http' | 'https'; readonly month: string } | null
  readonly months: readonly {
    readonly month: string
    readonly visits: number
    readonly unique: number
    readonly pages: number
    readonly hits: number
    readonly bytes: number
    readonly lastUpdate: string | null
  }[]
  readonly report: {
    readonly month: string
    readonly visits: number
    readonly unique: number
    readonly pages: number
    readonly hits: number
    readonly bytes: number
    readonly lastUpdate: string | null
    readonly days: readonly [string, number, number, number, number][]
    readonly urls: readonly [string, number, number, number, number][]
    readonly status: readonly [string, number, number][]
    readonly countries: readonly [string, number, number, number][]
    readonly browsers: readonly [string, number][]
  } | null
}

/** The plan's engines, split by what the server reports: `offered` are installed here, `missing` are not. */
export function webStatsEngines(engines: WebStatsView['engines']): { offered: WebStatsGenerator[]; missing: WebStatsGenerator[] } {
  const entitled = WEB_STATS_GENERATORS.filter(eng => engines[eng].entitled)
  return { offered: entitled.filter(eng => engines[eng].installed), missing: entitled.filter(eng => !engines[eng].installed) }
}

export function WebStatisticsPage({ surface, section, page }: WorkspacePageProps) {
  const { locale, t } = useI18n()
  const { me } = useAuth()
  const canEdit = me?.disabledFeatures?.includes('metrics-editor') === false
  const { pushToast } = useToast()
  const [site, setSite] = useState('')
  const [scheme, setScheme] = useState<'http' | 'https'>('https')
  const [month, setMonth] = useState('')
  const [saving, setSaving] = useState(false)

  const { data, loading, error: loadError, reload: load } = useLiveResource(
    (signal) => {
      const params = new URLSearchParams()
      if (site) params.set('site', site)
      if (site && scheme) params.set('scheme', scheme)
      if (site && month) params.set('month', month)
      const qs = params.toString()
      return apiGet<WebStatsView>(`/api/account/web-stats${qs ? `?${qs}` : ''}`, { signal })
    },
    { deps: [site, scheme, month] },
  )
  const error = loadError ? formatApiError(loadError, t('states.errorDefaultBody')) : null

  // The server resolves the report it served; the pickers follow that selection.
  useEffect(() => {
    if (!data) return
    if (data.selection) {
      setSite(data.selection.site)
      setScheme(data.selection.scheme)
      setMonth(data.selection.month)
    } else if (data.sites.length > 0) {
      setSite(current => current || data.sites[0]!.site)
    }
  }, [data])

  const savedChoices = useMemo(() => {
    if (!data) return null
    const sites: Record<string, WebStatsGenerator[]> = {}
    for (const item of data.sites) {
      sites[item.site] = [...item.selected]
    }
    return { sites, revision: data.choice.revision }
  }, [data])
  const choicesForm = useLiveForm(savedChoices, { sites: {} as Record<string, WebStatsGenerator[]>, revision: null as string | null })
  const siteChoices = choicesForm.values.sites

  const stats = useMemo<StatItem[]>(() => {
    const active = data?.report ?? data?.months[0] ?? null
    const dayVisits = (data?.report?.days ?? []).map(d => d[1])
    return [
      {
        id: 'visits',
        label: tr(locale, 'Visits', 'الزيارات'),
        value: active ? formatNumber(active.visits, locale) : '—',
        sparkline: dayVisits.length > 0 ? dayVisits : undefined,
      },
      {
        id: 'unique',
        label: tr(locale, 'Unique visitors', 'الزوار الفريدون'),
        value: active ? formatNumber(active.unique, locale) : '—',
      },
      {
        id: 'pages',
        label: tr(locale, 'Pages viewed', 'الصفحات المشاهدة'),
        value: active ? formatNumber(active.pages, locale) : '—',
      },
      {
        id: 'bytes',
        label: tr(locale, 'Bandwidth', 'نقل البيانات'),
        value: active ? formatBytes(active.bytes, locale, 'iec') : '—',
      },
    ]
  }, [data, locale])

  const monthColumns = useMemo<DataTableColumn<WebStatsView['months'][number]>[]>(() => [
    {
      id: 'month',
      header: tr(locale, 'Month', 'الشهر'),
      cell: row => <Bdi>{toAsciiDigits(row.month)}</Bdi>,
      sortValue: row => row.month,
      mobileRole: 'primary',
    },
    {
      id: 'visits',
      header: tr(locale, 'Visits', 'الزيارات'),
      cell: row => formatNumber(row.visits, locale),
      sortValue: row => row.visits,
      numeric: true,
      mobileRole: 'metric',
    },
    {
      id: 'unique',
      header: tr(locale, 'Unique', 'فريدون'),
      cell: row => formatNumber(row.unique, locale),
      sortValue: row => row.unique,
      numeric: true,
    },
    {
      id: 'hits',
      header: tr(locale, 'Hits', 'الضربات'),
      cell: row => formatNumber(row.hits, locale),
      sortValue: row => row.hits,
      numeric: true,
      mobileRole: 'secondary',
    },
    {
      id: 'bytes',
      header: tr(locale, 'Bandwidth', 'نقل البيانات'),
      cell: row => formatBytes(row.bytes, locale, 'iec'),
      sortValue: row => row.bytes,
      numeric: true,
    },
  ], [locale])

  const urlColumns = useMemo<DataTableColumn<{ readonly url: string; readonly hits: number; readonly bytes: number }>[]>(() => [
    {
      id: 'url',
      header: tr(locale, 'URL', 'المسار'),
      cell: row => <TechnicalCode className="break-all">{row.url}</TechnicalCode>,
      sortValue: row => row.url,
      mobileRole: 'primary',
    },
    {
      id: 'hits',
      header: tr(locale, 'Hits', 'الضربات'),
      cell: row => formatNumber(row.hits, locale),
      sortValue: row => row.hits,
      numeric: true,
      mobileRole: 'metric',
    },
    {
      id: 'bytes',
      header: tr(locale, 'Bandwidth', 'نقل البيانات'),
      cell: row => formatBytes(row.bytes, locale, 'iec'),
      sortValue: row => row.bytes,
      numeric: true,
      mobileRole: 'secondary',
    },
  ], [locale])

  const urlRows = useMemo(() =>
    (data?.report?.urls ?? []).map(u => ({ url: u[0], hits: u[1], bytes: u[2] })),
    [data?.report?.urls],
  )

  const toggleEngine = (siteName: string, engine: WebStatsGenerator, enabled: boolean) => {
    choicesForm.setValues((prev) => {
      const current = new Set(prev.sites[siteName] ?? [])
      if (enabled) current.add(engine)
      else current.delete(engine)
      return { ...prev, sites: { ...prev.sites, [siteName]: [...current] } }
    })
  }

  const activeSite = site || data?.selection?.site || data?.sites[0]?.site || ''
  const webalizerReady = Boolean(data?.engines.webalizer.installed && data?.engines.webalizer.entitled && activeSite)
  const engines = data ? webStatsEngines(data.engines) : { offered: [], missing: [] }

  const toolbarExtra = (
    <div className="flex flex-wrap items-center gap-3">
      {data && data.sites.length > 0 && (
        <div className="min-w-[180px]">
          <Select
            value={activeSite}
            ariaLabel={tr(locale, 'Site', 'الموقع')}
            options={data.sites.map(s => ({ value: s.site, label: s.site }))}
            onValueChange={setSite}
          />
        </div>
      )}
      <div className="min-w-[110px]">
        <Select
          value={scheme}
          ariaLabel={tr(locale, 'Protocol', 'البروتوكول')}
          options={[
            { value: 'https', label: 'HTTPS' },
            { value: 'http', label: 'HTTP' },
          ]}
          onValueChange={(next) => {
            setSite(activeSite)
            setScheme(next as 'http' | 'https')
          }}
        />
      </div>
      {data && data.months.length > 0 && (
        <div className="min-w-[130px]">
          <Select
            value={month || data.months[0]!.month}
            ariaLabel={tr(locale, 'Month', 'الشهر')}
            options={data.months.map(m => ({ value: m.month, label: toAsciiDigits(m.month) }))}
            onValueChange={(next) => {
              setSite(activeSite)
              setMonth(next)
            }}
          />
        </div>
      )}
      {webalizerReady && (
        <a
          href={`/api/account/web-stats/webalizer/${scheme}/${encodeURIComponent(activeSite)}/index.html`}
          target="_blank"
          rel="noopener noreferrer"
          className="ds-btn ds-btn--secondary ds-btn--sm no-underline"
        >
          <FileText className="size-3.5" aria-hidden="true" />
          <span>{tr(locale, 'Webalizer snapshot', 'تقرير Webalizer')}</span>
        </a>
      )}
    </div>
  )

  return (
    <OpsPageShell
      surface={surface}
      section={section}
      page={page}
      loading={loading && !data}
      error={error}
      onRetry={load}
      primaryAction={{
        label: t('common.refresh'),
        icon: <RefreshCw className="size-4" />,
        onClick: () => { void load() },
      }}
    >
      {data && (
        <div className="space-y-6">
          {data.engines.awstats.entitled && <StatStrip items={stats} />}

          <Tabs
            defaultValue="overview"
            items={[
              {
                value: 'overview',
                label: data.engines.awstats.entitled ? tr(locale, 'Monthly summary', 'الملخص الشهري') : 'Webalizer',
                content: data.engines.awstats.entitled ? (
                  <DataTable
                    rows={data.months}
                    columns={monthColumns}
                    getRowId={r => r.month}
                    getRowLabel={r => r.month}
                    toolbarExtra={toolbarExtra}
                    searchable={false}
                    emptyTitle={tr(locale, 'No statistics snapshots yet', 'لا توجد إحصاءات مسجلة بعد')}
                    emptyDescription={tr(locale, 'Reports appear after AWStats runs.', 'تظهر التقارير بعد تشغيل AWStats.')}
                  />
                ) : data.engines.webalizer.installed ? toolbarExtra : (
                  <EmptyState title={tr(locale, 'Webalizer is not installed', 'لم يُثبّت Webalizer على الخادم')} />
                ),
              },
              {
                value: 'urls',
                label: tr(locale, 'Top URLs', 'أكثر المسارات'),
                content: (
                  <DataTable
                    rows={urlRows}
                    columns={urlColumns}
                    getRowId={r => r.url}
                    getRowLabel={r => r.url}
                    toolbarExtra={toolbarExtra}
                    emptyTitle={tr(locale, 'No URL data in this report', 'لا توجد مسارات في هذا التقرير')}
                  />
                ),
              },
              {
                value: 'engines',
                label: tr(locale, 'Metrics editor', 'محرر المقاييس'),
                content: (
                  <Card>
                    <CardHeader
                      title={tr(locale, 'Statistics engines per site', 'محركات الإحصاء لكل موقع')}
                      subtitle={data.schedule.lastRunAt
                        ? `${tr(locale, 'Last run', 'آخر تشغيل')}: ${formatDateTime(data.schedule.lastRunAt, locale)}`
                        : tr(locale, 'Choose which engines run for each site.', 'اختر المحركات المفعّلة لكل موقع.')}
                      actions={
                        <Button
                          variant="primary"
                          size="sm"
                          loading={saving}
                          disabled={!data.choice.revision || data.choice.choosable.length === 0}
                          onClick={async () => {
                            const revision = choicesForm.values.revision
                            if (!revision) return
                            setSaving(true)
                            try {
                              await apiPut('/api/account/web-stats', {
                                revision,
                                sites: siteChoices,
                              })
                              choicesForm.markSaved()
                              pushToast({ title: tr(locale, 'Statistics settings saved', 'تم حفظ إعدادات الإحصاءات'), tone: 'ok' })
                              await load()
                            } catch (err) {
                              pushToast({ title: formatApiError(err, t('states.errorDefaultBody')).message, tone: 'bad' })
                            } finally {
                              setSaving(false)
                            }
                          }}
                        >
                          {t('common.save')}
                        </Button>
                      }
                    />
                    <CardBody className="space-y-4">
                      <LiveFormNotice form={choicesForm} />
                      {data.sites.length === 0 ? (
                        <EmptyState
                          icon={<Activity className="size-5" />}
                          title={tr(locale, 'No sites available', 'لا توجد مواقع متاحة')}
                        />
                      ) : (
                        <div className="space-y-4">
                          {data.sites.map((item) => (
                            <div key={item.site} className="rounded-control border border-line p-4 space-y-3">
                              <div className="flex flex-wrap items-center justify-between gap-2">
                                <span className="font-semibold text-text">
                                  <Bdi>{item.site}</Bdi>
                                </span>
                                <span className="text-[12px] leading-[18px] text-muted">
                                  {tr(locale, 'Pending', 'معلق')}: {formatBytes(item.schemes.https.pendingBytes + item.schemes.http.pendingBytes, locale)}
                                </span>
                              </div>
                              <div className="grid grid-cols-1 sm:grid-cols-3 gap-4">
                                {engines.offered.map((eng) => {
                                  const choosable = data.choice.choosable.includes(eng)
                                  const checked = (siteChoices[item.site] ?? []).includes(eng)
                                  return (
                                    <Switch
                                      key={eng}
                                      checked={checked}
                                      disabled={!choosable || saving}
                                      label={WEB_STATS_ENGINE_NAMES[eng]}
                                      onCheckedChange={(on) => toggleEngine(item.site, eng, on)}
                                    />
                                  )
                                })}
                              </div>
                            </div>
                          ))}
                        </div>
                      )}
                      {engines.missing.length > 0 && (
                        <div className="flex items-center gap-2 text-[13px] leading-[20px] text-muted">
                          <ShieldAlert className="size-4 shrink-0" aria-hidden="true" />
                          <span>
                            {tr(locale, 'Not installed on this server:', 'غير مثبت على هذا الخادم:')}
                            {' '}
                            <Bdi>{engines.missing.map(eng => WEB_STATS_ENGINE_NAMES[eng]).join(', ')}</Bdi>
                          </span>
                        </div>
                      )}
                      {!data.geoip.installed && (
                        <div className="flex items-center gap-2 text-[13px] leading-[20px] text-muted">
                          <ShieldAlert className="size-4 shrink-0" aria-hidden="true" />
                          <span>{tr(locale, 'GeoIP database is not installed on this server.', 'قاعدة بيانات GeoIP غير مثبتة على هذا الخادم.')}</span>
                        </div>
                      )}
                    </CardBody>
                  </Card>
                ),
              },
            ].filter(item => (item.value !== 'engines' || canEdit) && (item.value !== 'urls' || data.engines.awstats.entitled))}
          />
        </div>
      )}
    </OpsPageShell>
  )
}
