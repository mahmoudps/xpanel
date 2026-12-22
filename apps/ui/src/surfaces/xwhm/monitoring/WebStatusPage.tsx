import { RefreshCw } from 'lucide-react'
import { Bdi } from '../../../components/Bdi.tsx'
import { Card, CardBody, CardHeader } from '../../../components/Card.tsx'
import { DataTable, type DataTableColumn } from '../../../components/DataTable.tsx'
import { ErrorState } from '../../../components/ErrorState.tsx'
import { LiveReadState } from '../../../components/LiveReadState.tsx'
import { PageHeader } from '../../../components/PageHeader.tsx'
import { TableSkeleton } from '../../../components/Skeleton.tsx'
import { StatStrip } from '../../../components/StatStrip.tsx'
import { apiGet } from '../../../lib/api-client.ts'
import { formatBytes, formatDateTime, formatDuration, formatNumber } from '../../../lib/formatters.ts'
import { useI18n } from '../../../lib/i18n.tsx'
import { useLiveResource } from '../../../lib/live-resource.ts'
import { useWhmPageMeta } from './hooks.ts'
import type { WorkspacePageProps } from './types.ts'
import './messages.ts'

interface ApacheRequest {
  slot: number
  pid: number
  mode: 'R' | 'W' | 'L' | 'D'
  elapsedMs: number | null
  client: string | null
  virtualHost: string | null
  request: string | null
}

interface ApacheStatus {
  version: string
  uptimeSeconds: number
  busy: number
  idle: number
  scoreboard: string
  accesses: number
  bytes: number
  requestsPerSecond: number | null
  bytesPerSecond: number | null
  requests: ApacheRequest[]
  activeRequests: number
  truncated: boolean
}

const edgeCounters = ['active', 'reading', 'writing', 'waiting', 'accepted', 'handled', 'requests'] as const

interface WebStatus {
  observedAt: string
  state: 'read' | 'partial' | 'unavailable'
  engine: 'apache' | 'openlitespeed' | null
  apache: ApacheStatus | null
  nginx: Record<typeof edgeCounters[number], number> | null
}

const modes = {
  R: ['reading', '--warn'], W: ['writing', '--accent'], L: ['logging', '--text-2'], D: ['lookup', '--warn'],
  K: ['keepAlive', '--info'], C: ['closing', '--muted'], G: ['finishing', '--muted'], I: ['cleanup', '--muted'],
  S: ['starting', '--info'], _: ['ready', '--ok'], '.': ['free', '--line'], ' ': ['disabled', '--line-strong'],
} as const

function Workers({ apache }: { apache: ApacheStatus }) {
  const { t, locale } = useI18n()
  const counts = new Map<string, number>()
  for (const mode of apache.scoreboard) counts.set(mode, (counts.get(mode) ?? 0) + 1)
  let offset = 0
  const segments = Object.entries(modes).flatMap(([code, [label, color]]) => {
    const count = counts.get(code) ?? 0
    offset += count
    return count ? [{ code, label, color, count, start: offset - count }] : []
  })
  return (
    <Card>
      <CardHeader
        title={t('xwhmMonitoring.webStatus.workers')}
        subtitle={t('xwhmMonitoring.webStatus.workerCounts', { busy: formatNumber(apache.busy, locale), idle: formatNumber(apache.idle, locale) })}
      />
      <CardBody className="space-y-4">
        <svg aria-hidden="true" className="h-3 w-full rounded rtl:-scale-x-100" viewBox={`0 0 ${apache.scoreboard.length} 1`} preserveAspectRatio="none">
          {segments.map(({ code, color, count, start }) => (
            <rect key={code} x={start} width={count} height="1" fill={`var(${color})`} />
          ))}
        </svg>
        <ul className="flex flex-wrap gap-4 text-[13px] text-text-2">
          {segments.map(({ code, label, color, count }) => (
            <li key={code} className="inline-flex items-center gap-2">
              <svg aria-hidden="true" className="size-3"><circle cx="6" cy="6" r="6" fill={`var(${color})`} /></svg>
              <Bdi className="font-mono">{code}</Bdi>
              {t(`xwhmMonitoring.webStatus.modes.${label}`)}
              <Bdi className="font-semibold tabular-nums">{formatNumber(count, locale)}</Bdi>
            </li>
          ))}
        </ul>
      </CardBody>
    </Card>
  )
}

function CurrentRequests({ apache }: { apache: ApacheStatus }) {
  const { t, locale } = useI18n()
  const mode = (row: ApacheRequest) => t(`xwhmMonitoring.webStatus.modes.${modes[row.mode][0]}`)
  const columns: DataTableColumn<ApacheRequest>[] = [
    {
      id: 'request', header: t('xwhmMonitoring.webStatus.site'), mobileRole: 'primary', sortValue: row => row.virtualHost ?? '',
      cell: row => (
        <div className="wrap-anywhere">
          <Bdi className="font-semibold">{row.virtualHost ?? '—'}</Bdi>
          <div className="font-mono text-muted"><Bdi>{row.request ?? '—'}</Bdi></div>
        </div>
      ),
    },
    {
      id: 'client', header: t('xwhmMonitoring.webStatus.client'), mobileRole: 'secondary', sortValue: row => row.client ?? '',
      cell: row => (
        <div className="wrap-anywhere">
          <Bdi>{row.client ?? '—'}</Bdi>
          <div className="text-muted"><Bdi>PID {row.pid}</Bdi></div>
        </div>
      ),
    },
    {
      id: 'elapsed', header: t('xwhmMonitoring.webStatus.elapsed'), mobileRole: 'metric', numeric: true, sortValue: row => row.elapsedMs ?? -1,
      cell: row => (
        <div>
          {mode(row)}
          <div className="text-muted tabular-nums">
            {row.elapsedMs === null ? '—' : t('xwhmMonitoring.webStatus.milliseconds', { value: formatNumber(row.elapsedMs, locale) })}
          </div>
        </div>
      ),
    },
  ]
  return (
    <section className="space-y-4">
      <div>
        <h2 className="text-[20px] font-semibold">{t('xwhmMonitoring.webStatus.current')} <Bdi>({formatNumber(apache.activeRequests, locale)})</Bdi></h2>
        <p className="text-[13px] text-muted">{t('xwhmMonitoring.webStatus.redaction')}</p>
        {apache.truncated && <p role="status">{t('xwhmMonitoring.webStatus.truncated', { count: formatNumber(apache.requests.length, locale) })}</p>}
      </div>
      <DataTable
        rows={apache.requests}
        columns={columns}
        getRowId={row => String(row.slot)}
        getRowLabel={row => [row.virtualHost, row.request, row.client, row.pid, mode(row)].join(' ')}
        scrollRegionLabel={t('xwhmMonitoring.webStatus.current')}
        searchPlaceholder={t('xwhmMonitoring.webStatus.search')}
        emptyTitle={t('xwhmMonitoring.webStatus.empty')}
        emptyDescription={t('xwhmMonitoring.webStatus.emptyDetail')}
      />
    </section>
  )
}

export function WebStatusSnapshot({ snapshot }: { snapshot: WebStatus }) {
  const { t, locale } = useI18n()
  const { apache, nginx, engine } = snapshot
  const rate = (value: number | null) => value === null ? '—' : formatNumber(value, locale, { maximumSignificantDigits: 4 })
  return (
    <>
      {apache ? (
        <>
          <StatStrip items={[
            { id: 'version', label: t('xwhmMonitoring.webStatus.version'), value: <Bdi>{apache.version}</Bdi> },
            { id: 'uptime', label: t('xwhmMonitoring.webStatus.uptime'), value: formatDuration(apache.uptimeSeconds, locale) },
            { id: 'requests', label: t('xwhmMonitoring.webStatus.requestsRate'), value: <Bdi>{rate(apache.requestsPerSecond)}</Bdi>,
              helper: t('xwhmMonitoring.webStatus.requestsTotal', { count: formatNumber(apache.accesses, locale) }) },
            { id: 'bytes', label: t('xwhmMonitoring.webStatus.bytesRate'), value: <Bdi>{rate(apache.bytesPerSecond)}</Bdi>,
              helper: <Bdi>{formatBytes(apache.bytes, locale)}</Bdi> },
          ]} />
          <Workers apache={apache} />
          <CurrentRequests apache={apache} />
        </>
      ) : (
        <ErrorState hostGated title={t('xwhmMonitoring.webStatus.workers')}
          message={engine === 'openlitespeed' ? t('xwhmMonitoring.webStatus.otherEngine') : t('xwhmMonitoring.webStatus.apacheMissing')} />
      )}
      {nginx ? (
        <Card>
          <CardHeader title={t('xwhmMonitoring.webStatus.edge')} subtitle={t('xwhmMonitoring.webStatus.edgeDetail')} />
          <CardBody>
            <dl className="grid grid-cols-2 gap-4 lg:grid-cols-4">
              {edgeCounters.map(id => (
                <div key={id} className="space-y-2">
                  <dt className="text-[13px] text-muted">{t(`xwhmMonitoring.webStatus.nginx.${id}`)}</dt>
                  <dd className="font-semibold tabular-nums wrap-anywhere"><Bdi>{formatNumber(nginx[id], locale)}</Bdi></dd>
                </div>
              ))}
            </dl>
          </CardBody>
        </Card>
      ) : <ErrorState hostGated title={t('xwhmMonitoring.webStatus.edge')} message={t('xwhmMonitoring.webStatus.nginxMissing')} />}
    </>
  )
}

export default function WebStatusPage(props: WorkspacePageProps) {
  const { title, breadcrumbs } = useWhmPageMeta(props)
  const { locale, t } = useI18n()
  const { data, loading, error, stale, reload } = useLiveResource(
    signal => apiGet<WebStatus>('/api/server/services/web-status', { signal }),
    { topics: ['state', 'host:metrics', 'host:services'] },
  )
  const snapshot = stale || error ? null : data
  const state = snapshot?.state === 'read' ? 'verified' : snapshot?.state === 'partial' ? 'host-gated' : 'unavailable'
  return (
    <div className="space-y-6">
      <PageHeader title={title} breadcrumbs={breadcrumbs}
        statusPill={!loading && (
          <span className="inline-flex flex-wrap items-center gap-2">
            <LiveReadState state={state} />
            {snapshot && (
              <span className="text-[13px] leading-(--ds-lh-13) text-text-2" data-ds-ts="true">
                {t('xwhmMonitoring.webStatus.sampled')} <Bdi>{formatDateTime(snapshot.observedAt, locale)}</Bdi>
              </span>
            )}
          </span>
        )}
        primaryAction={{ label: t('common.refresh'), icon: <RefreshCw className="size-4" />, onClick: reload, disabled: loading }}
      />
      {loading ? <TableSkeleton /> : snapshot ? <WebStatusSnapshot snapshot={snapshot} /> :
        <ErrorState message={t('xwhmMonitoring.webStatus.failed')} onRetry={reload} />}
    </div>
  )
}
