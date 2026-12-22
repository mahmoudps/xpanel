import { useCallback, useMemo, useState } from 'react'
import { RefreshCw } from 'lucide-react'
import {
  Bdi,
  CutNotice,
  DataTable,
  Select,
  StatusBadge,
  type DataTableColumn,
  type StatusTone,
} from '../../../components/index.ts'
import { apiGet } from '../../../lib/api-client.ts'
import { useLiveResource } from '../../../lib/live-resource.ts'
import { formatBytes } from '../../../lib/formatters.ts'
import { useSecurityText } from './i18n.ts'
import { HostNoticeCard, SecurityPageShell } from './shared.tsx'
import type { WorkspacePageProps } from './types.ts'
import './messages.ts'

type FtpEventKind =
  | 'connect'
  | 'login'
  | 'login-failed'
  | 'upload'
  | 'download'
  | 'delete'
  | 'logout'
  | 'timeout'

interface FtpLogEvent {
  readonly at: string
  readonly kind: FtpEventKind
  readonly client: string
  readonly user: string | null
  readonly account: string | null
  readonly path: string | null
  readonly pathBase: 'home' | 'host' | null
  readonly bytes: number | null
}

interface FtpLogActivityResponse {
  readonly scope: 'server'
  readonly state: 'read' | 'unavailable'
  readonly reason?: string | null
  readonly observedAt: string
  readonly matched?: number
  readonly omittedEvents?: number
  readonly lineLimitReached?: boolean
  readonly events: readonly FtpLogEvent[]
  readonly summary: {
    readonly events?: number
    readonly logins?: number
    readonly failedLogins?: number
    readonly uploads?: number
    readonly downloads?: number
    readonly bytesTransferred?: number
  }
}

export function FtpLogAnalysisPage(props: WorkspacePageProps) {
  const { locale, t, formatTs, formatNum } = useSecurityText()

  const [kindFilter, setKindFilter] = useState<string>('all')
  const { data, loading, error, reload: loadData } = useLiveResource(
    (signal) => {
      const params = new URLSearchParams()
      if (kindFilter !== 'all') params.set('kind', kindFilter)
      const qs = params.toString()
      return apiGet<FtpLogActivityResponse>(`/api/server/ftp-log/activity${qs ? `?${qs}` : ''}`, { signal })
    },
    { deps: [kindFilter] },
  )

  const kindLabel = useCallback((kind: string) => t(`xwhmSecurity.ftpLogAnalysis.kinds.${kind}`), [t])

  const columns = useMemo<DataTableColumn<FtpLogEvent>[]>(
    () => [
      {
        id: 'at',
        header: t('xwhmSecurity.ftpLogAnalysis.timestamp'),
        sortValue: (row) => row.at,
        mobileRole: 'secondary',
        cell: (row) => (
          <span className="text-[13px] text-text-2 tabular-nums" data-ds-ts="true">
            <Bdi>{formatTs(row.at)}</Bdi>
          </span>
        ),
      },
      {
        id: 'user',
        header: t('xwhmSecurity.ftpLogAnalysis.userClient'),
        sortValue: (row) => row.user ?? row.client,
        mobileRole: 'primary',
        cell: (row) => (
          <div className="flex flex-col gap-0.5">
            {row.user
              ? <span className="font-mono font-medium text-text"><Bdi>{row.user}</Bdi></span>
              : <span className="font-medium text-text">{t('xwhmSecurity.ftpLogAnalysis.beforeSignIn')}</span>}
            <span className="font-mono text-[12px] text-muted">
              <Bdi>{row.client}</Bdi>
            </span>
          </div>
        ),
      },
      {
        id: 'kind',
        header: t('xwhmSecurity.ftpLogAnalysis.event'),
        sortValue: (row) => row.kind,
        mobileRole: 'metric',
        cell: (row) => {
          const tone: StatusTone =
            row.kind === 'login-failed' || row.kind === 'delete'
              ? 'bad'
              : row.kind === 'timeout'
                ? 'warn'
                : row.kind === 'upload' || row.kind === 'download' || row.kind === 'login'
                  ? 'ok'
                  : 'info'
          return <StatusBadge tone={tone} label={kindLabel(row.kind)} />
        },
      },
      {
        id: 'path',
        header: t('xwhmSecurity.ftpLogAnalysis.path'),
        cell: (row) =>
          row.path ? (
            <span className="font-mono text-[13px] text-text-2 break-all">
              <Bdi>{row.path}</Bdi>
            </span>
          ) : (
            <span className="text-muted">—</span>
          ),
      },
      {
        id: 'bytes',
        header: t('xwhmSecurity.ftpLogAnalysis.bytes'),
        numeric: true,
        sortValue: (row) => row.bytes ?? 0,
        cell: (row) => (row.bytes !== null ? formatBytes(row.bytes, locale) : '—'),
      },
    ],
    [t, formatTs, kindLabel, locale],
  )

  return (
    <SecurityPageShell
      {...props}
      loading={loading}
      error={error}
      onRetry={() => void loadData()}
      primaryAction={{
        label: t('common.refresh'),
        icon: <RefreshCw className="size-4" aria-hidden="true" />,
        onClick: () => void loadData(),
      }}
    >
      {data && data.state === 'unavailable' ? (
        <HostNoticeCard
          title={t('xwhmSecurity.ftpLogAnalysis.ftpJournalUnavailable')}
          message={t('xwhmSecurity.ftpLogAnalysis.pureftpdJournalObservationsHostgatedUnavailable')}
          onRefresh={() => void loadData()}
        />
      ) : (
        <DataTable
          rows={data?.events ?? []}
          columns={columns}
          getRowId={(row, ) => `${row.at}-${row.client}-${row.kind}-${row.user ?? ''}-${row.path ?? ''}`}
          getRowLabel={(row) => row.user ?? row.client}
          searchPlaceholder={t('xwhmSecurity.ftpLogAnalysis.searchUserIpPath')}
          searchMatcher={(row, q) =>
            (row.user?.toLowerCase().includes(q) ?? false) ||
            row.client.toLowerCase().includes(q) ||
            (row.path?.toLowerCase().includes(q) ?? false)
          }
          toolbarExtra={
            <div className="flex flex-wrap items-center gap-3">
              {data?.summary && (
                <span className="text-[13px] text-muted tabular-nums">
                  {t('xwhmSecurity.ftpLogAnalysis.eventsEventsFailedFailedLogins', {
                    events: formatNum(data.summary.events ?? data.events.length),
                    failed: formatNum(data.summary.failedLogins ?? 0),
                  })}
                </span>
              )}
              <Select
                value={kindFilter}
                onValueChange={setKindFilter}
                ariaLabel={t('xwhmSecurity.ftpLogAnalysis.eventType')}
                options={[
                  { value: 'all', label: t('xwhmSecurity.ftpLogAnalysis.allEvents') },
                  ...['login', 'login-failed', 'upload', 'download', 'delete', 'connect', 'logout', 'timeout']
                    .map(value => ({ value, label: kindLabel(value) })),
                ]}
              />
              {Boolean(data?.omittedEvents) && <CutNotice shown={data?.events.length} />}
              {data?.lineLimitReached && <CutNotice />}
            </div>
          }
          emptyTitle={t('xwhmSecurity.ftpLogAnalysis.noFtpEventsLast24')}
          emptyDescription={t('xwhmSecurity.ftpLogAnalysis.pureftpdConnectionLoginTransferEvents')}
        />
      )}
    </SecurityPageShell>
  )
}
