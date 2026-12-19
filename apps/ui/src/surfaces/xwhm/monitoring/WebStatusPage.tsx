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
        title={t('webStatus.workers')}
        subtitle={t('webStatus.workerCounts', { busy: formatNumber(apache.busy, locale), idle: formatNumber(apache.idle, locale) })}
      />
      <CardBody className="space-y-4">
        <svg aria-hidden="true" className="h-3 w-full rounded" viewBox={`0 0 ${apache.scoreboard.length} 1`} preserveAspectRatio="none">
          {segments.map(({ code, color, count, start }) => (
            <rect key={code} x={start} width={count} height="1" fill={`var(${color})`} />
          ))}
        </svg>
        <ul className="flex flex-wrap gap-4 text-[13px] text-text-2">
          {segments.map(({ code, label, color, count }) => (
            <li key={code} className="inline-flex items-center gap-2">
              <svg aria-hidden="true" className="size-3"><circle cx="6" cy="6" r="6" fill={`var(${color})`} /></svg>
              <Bdi className="font-mono">{code}</Bdi>
              {t(`webStatus.modes.${label}`)}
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
  const mode = (row: ApacheRequest) => t(`webStatus.modes.${modes[row.mode][0]}`)
  const columns: DataTableColumn<ApacheRequest>[] = [
    {
      id: 'request', header: t('webStatus.site'), mobileRole: 'primary', sortValue: row => row.virtualHost ?? '',
      cell: row => (
        <div className="wrap-anywhere">
          <Bdi className="font-semibold">{row.virtualHost ?? '—'}</Bdi>
          <div className="font-mono text-muted"><Bdi>{row.request ?? '—'}</Bdi></div>
        </div>
      ),
    },
    {
      id: 'client', header: t('webStatus.client'), mobileRole: 'secondary', sortValue: row => row.client ?? '',
      cell: row => (
        <div className="wrap-anywhere">
          <Bdi>{row.client ?? '—'}</Bdi>
          <div className="text-muted"><Bdi>PID {row.pid}</Bdi></div>
        </div>
      ),
    },
    {
      id: 'elapsed', header: t('webStatus.elapsed'), mobileRole: 'metric', numeric: true, sortValue: row => row.elapsedMs ?? -1,
      cell: row => (
        <div>
          {mode(row)}
          <div className="text-muted tabular-nums">
            {row.elapsedMs === null ? '—' : t('webStatus.milliseconds', { value: formatNumber(row.elapsedMs, locale) })}
          </div>
        </div>
      ),
    },
  ]
  return (
    <section className="space-y-4">
      <div>
        <h2 className="text-[20px] font-semibold">{t('webStatus.current')} <Bdi>({formatNumber(apache.activeRequests, locale)})</Bdi></h2>
        <p className="text-[13px] text-muted">{t('webStatus.redaction')}</p>
        {apache.truncated && <p role="status">{t('webStatus.truncated', { count: formatNumber(apache.requests.length, locale) })}</p>}
      </div>
      <DataTable
        rows={apache.requests}
        columns={columns}
        getRowId={row => String(row.slot)}
        getRowLabel={row => [row.virtualHost, row.request, row.client, row.pid, mode(row)].join(' ')}
        scrollRegionLabel={t('webStatus.current')}
        searchPlaceholder={t('webStatus.search')}
        emptyTitle={t('webStatus.empty')}
        emptyDescription={t('webStatus.emptyDetail')}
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
            { id: 'version', label: t('webStatus.version'), value: <Bdi>{apache.version}</Bdi> },
            { id: 'uptime', label: t('webStatus.uptime'), value: formatDuration(apache.uptimeSeconds, locale) },
            { id: 'requests', label: t('webStatus.requestsRate'), value: <Bdi>{rate(apache.requestsPerSecond)}</Bdi>,
              helper: t('webStatus.requestsTotal', { count: formatNumber(apache.accesses, locale) }) },
            { id: 'bytes', label: t('webStatus.bytesRate'), value: <Bdi>{rate(apache.bytesPerSecond)}</Bdi>,
              helper: <Bdi>{formatBytes(apache.bytes, locale)}</Bdi> },
          ]} />
          <Workers apache={apache} />
          <CurrentRequests apache={apache} />
        </>
      ) : (
        <ErrorState hostGated title={t('webStatus.workers')}
          message={engine === 'openlitespeed' ? t('webStatus.otherEngine') : t('webStatus.apacheMissing')} />
      )}
      {nginx ? (
        <Card>
          <CardHeader title={t('webStatus.edge')} subtitle={t('webStatus.edgeDetail')} />
          <CardBody>
            <dl className="grid grid-cols-2 gap-4 lg:grid-cols-4">
              {edgeCounters.map(id => (
                <div key={id} className="space-y-2">
                  <dt className="text-[13px] text-muted">{t(`webStatus.nginx.${id}`)}</dt>
                  <dd className="font-semibold tabular-nums wrap-anywhere"><Bdi>{formatNumber(nginx[id], locale)}</Bdi></dd>
                </div>
              ))}
            </dl>
          </CardBody>
        </Card>
      ) : <ErrorState hostGated title={t('webStatus.edge')} message={t('webStatus.nginxMissing')} />}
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
    <div className="space-y-8">
      <PageHeader title={title} breadcrumbs={breadcrumbs}
        statusPill={!loading && <LiveReadState state={state} />}
        subtitle={snapshot && <>{t('webStatus.sampled')} <Bdi>{formatDateTime(snapshot.observedAt, locale)}</Bdi></>}
        primaryAction={{ label: t('common.refresh'), icon: <RefreshCw className="size-4" />, onClick: reload, disabled: loading }}
      />
      {loading ? <TableSkeleton /> : snapshot ? <WebStatusSnapshot snapshot={snapshot} /> :
        <ErrorState message={t('webStatus.failed')} onRetry={reload} />}
    </div>
  )
}
