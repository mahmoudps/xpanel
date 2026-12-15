import { useCallback, useEffect, useMemo, useState } from 'react'
import { RefreshCw } from 'lucide-react'
import {
  Bdi,
  DataTable,
  Select,
  StatusBadge,
  type DataTableColumn,
  type StatusTone,
} from '../../../components/index.ts'
import { apiGet } from '../../../lib/api-client.ts'
import { formatBytes } from '../../../lib/formatters.ts'
import { useSecurityText } from './i18n.ts'
import { HostNoticeCard, SecurityPageShell } from './shared.tsx'
import type { WorkspacePageProps } from './types.ts'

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
  const { locale, text, formatTs, formatNum } = useSecurityText()

  const [loading, setLoading] = useState(true)
  const [error, setError] = useState<unknown>(null)
  const [kindFilter, setKindFilter] = useState<string>('all')
  const [data, setData] = useState<FtpLogActivityResponse | null>(null)

  const loadData = useCallback(async () => {
    setLoading(true)
    setError(null)
    try {
      const params = new URLSearchParams()
      if (kindFilter !== 'all') params.set('kind', kindFilter)
      const qs = params.toString()
      const res = await apiGet<FtpLogActivityResponse>(
        `/api/server/ftp-log/activity${qs ? `?${qs}` : ''}`,
      )
      setData(res)
    } catch (err) {
      setError(err)
      setData(null)
    } finally {
      setLoading(false)
    }
  }, [kindFilter])

  useEffect(() => {
    void loadData()
  }, [loadData])

  const columns = useMemo<DataTableColumn<FtpLogEvent>[]>(
    () => [
      {
        id: 'at',
        header: text('Timestamp', 'الوقت'),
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
        header: text('User / client', 'المستخدم / العميل'),
        sortValue: (row) => row.user ?? row.client,
        mobileRole: 'primary',
        cell: (row) => (
          <div className="flex flex-col gap-0.5">
            <span className="font-mono font-medium text-text">
              <Bdi>{row.user ?? text('Anonymous', 'مجهول')}</Bdi>
            </span>
            <span className="font-mono text-[12px] text-muted">
              <Bdi>{row.client}</Bdi>
            </span>
          </div>
        ),
      },
      {
        id: 'kind',
        header: text('Event', 'الحدث'),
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
          return <StatusBadge tone={tone} label={row.kind} />
        },
      },
      {
        id: 'path',
        header: text('Path', 'المسار'),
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
        header: text('Bytes', 'الحجم'),
        numeric: true,
        sortValue: (row) => row.bytes ?? 0,
        cell: (row) => (row.bytes !== null ? formatBytes(row.bytes, locale) : '—'),
      },
    ],
    [text, formatTs, locale],
  )

  return (
    <SecurityPageShell
      {...props}
      loading={loading}
      error={error}
      onRetry={() => void loadData()}
      primaryAction={{
        label: text('Refresh', 'تحديث'),
        icon: <RefreshCw className="size-4" aria-hidden="true" />,
        onClick: () => void loadData(),
      }}
    >
      {data && data.state === 'unavailable' ? (
        <HostNoticeCard
          title={text('FTP journal unavailable', 'سجل FTP غير متاح')}
          message={text(
            'Pure-FTPd journal observations are host-gated or unavailable on this environment.',
            'سجلات Pure-FTPd مقيدة بالمضيف أو غير متاحة في هذه البيئة.',
          )}
          onRefresh={() => void loadData()}
        />
      ) : (
        <DataTable
          rows={data?.events ?? []}
          columns={columns}
          getRowId={(row, ) => `${row.at}-${row.client}-${row.kind}-${row.user ?? ''}-${row.path ?? ''}`}
          getRowLabel={(row) => row.user ?? row.client}
          searchPlaceholder={text('Search user, IP, or path...', 'ابحث بالمستخدم أو IP أو المسار...')}
          searchMatcher={(row, q) =>
            (row.user?.toLowerCase().includes(q) ?? false) ||
            row.client.toLowerCase().includes(q) ||
            (row.path?.toLowerCase().includes(q) ?? false)
          }
          toolbarExtra={
            <div className="flex flex-wrap items-center gap-3">
              {data?.summary && (
                <span className="text-[13px] text-muted tabular-nums">
                  {text('{events} events · {failed} failed logins', '{events} حدث · {failed} دخول فاشل', {
                    events: formatNum(data.summary.events ?? data.events.length),
                    failed: formatNum(data.summary.failedLogins ?? 0),
                  })}
                </span>
              )}
              <Select
                value={kindFilter}
                onValueChange={setKindFilter}
                ariaLabel={text('Event type', 'نوع الحدث')}
                options={[
                  { value: 'all', label: text('All events', 'جميع الأحداث') },
                  { value: 'login', label: 'login' },
                  { value: 'login-failed', label: 'login-failed' },
                  { value: 'upload', label: 'upload' },
                  { value: 'download', label: 'download' },
                  { value: 'delete', label: 'delete' },
                  { value: 'connect', label: 'connect' },
                  { value: 'logout', label: 'logout' },
                  { value: 'timeout', label: 'timeout' },
                ]}
              />
            </div>
          }
          emptyTitle={text('No FTP events in the last 24 hours', 'لا توجد أحداث FTP خلال آخر 24 ساعة')}
          emptyDescription={text(
            'Pure-FTPd connection, login, and transfer events appear here as activity occurs.',
            'تظهر أحداث الاتصال وتسجيل الدخول ونقل الملفات عبر FTP هنا عند حدوث نشاط.',
          )}
        />
      )}
    </SecurityPageShell>
  )
}
