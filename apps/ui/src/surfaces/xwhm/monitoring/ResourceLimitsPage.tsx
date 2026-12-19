import { Eye, RefreshCw } from 'lucide-react'
import { useCallback, useMemo, useState } from 'react'
import { Bdi } from '../../../components/Bdi.tsx'
import { Button } from '../../../components/Button.tsx'
import { DataTable, type DataTableColumn } from '../../../components/DataTable.tsx'
import { Drawer } from '../../../components/Drawer.tsx'
import { ErrorState } from '../../../components/ErrorState.tsx'
import { PageHeader } from '../../../components/PageHeader.tsx'
import { Skeleton, TableSkeleton } from '../../../components/Skeleton.tsx'
import { StatStrip, type StatItem } from '../../../components/StatStrip.tsx'
import { StatusBadge } from '../../../components/StatusBadge.tsx'
import { ApiError, apiGet } from '../../../lib/api-client.ts'
import { formatBytes, formatDateTime, formatNumber, formatPercent, formatRate } from '../../../lib/formatters.ts'
import { useI18n } from '../../../lib/i18n.tsx'
import { BarMeter } from './BarMeter.tsx'
import { useLiveResource } from '../../../lib/live-resource.ts'
import { useWhmPageMeta } from './hooks.ts'
import { pick } from './i18n.ts'
import type { AccountLimits, LimitResource, ServerLimitsReport, WorkspacePageProps } from './types.ts'
import { stateLabel } from '../../../lib/state-labels.ts'

export default function ResourceLimitsPage(props: WorkspacePageProps) {
  const { title, breadcrumbs } = useWhmPageMeta(props)
  const { locale, t } = useI18n()

  const [extraAccounts, setExtraAccounts] = useState<readonly AccountLimits[]>([])
  const [loadingMore, setLoadingMore] = useState(false)
  const [selectedAccount, setSelectedAccount] = useState<AccountLimits | null>(null)

  const limitsResource = useLiveResource<ServerLimitsReport>(
    (signal) => apiGet<ServerLimitsReport>('/api/server/server-limits', { signal }),
    { topics: ['state', 'job', 'host:metrics'] },
  )

  const report = limitsResource.data
  const allAccounts = useMemo(() => {
    const base = report?.accounts ?? []
    if (extraAccounts.length === 0) return base
    const seen = new Set(base.map(a => a.username))
    return [...base, ...extraAccounts.filter(a => !seen.has(a.username))]
  }, [extraAccounts, report?.accounts])

  const remainingPending = useMemo(() => {
    const loaded = new Set(allAccounts.map(a => a.username))
    return (report?.pending ?? []).filter(name => !loaded.has(name))
  }, [allAccounts, report?.pending])

  const handleLoadNextBatch = useCallback(async () => {
    if (loadingMore || remainingPending.length === 0) return
    setLoadingMore(true)
    try {
      const batch = remainingPending.slice(0, 50)
      const params = new URLSearchParams()
      for (const name of batch) params.append('username', name)
      const next = await apiGet<ServerLimitsReport>(`/api/server/server-limits?${params.toString()}`)
      setExtraAccounts(prev => [...prev, ...next.accounts])
    } finally {
      setLoadingMore(false)
    }
  }, [loadingMore, remainingPending])

  const stats = useMemo<StatItem[]>(() => {
    const totalHigh = allAccounts.reduce((s, a) => s + a.high, 0)
    const totalDrift = allAccounts.reduce((s, a) => s + a.drift, 0)
    return [
      {
        id: 'accounts',
        label: pick(locale, 'Observed accounts', 'الحسابات المرصودة'),
        value: report ? formatNumber(allAccounts.length, locale) : '—',
        helper: remainingPending.length > 0
          ? pick(locale, '{n} pending', '{n} في الانتظار').replace('{n}', formatNumber(remainingPending.length, locale))
          : undefined,
      },
      {
        id: 'high',
        label: pick(locale, 'High usage alerts', 'تنبيهات الاستخدام العالي'),
        value: report ? formatNumber(totalHigh, locale) : '—',
        badge: report ? { tone: totalHigh > 0 ? 'warn' : 'ok', label: totalHigh > 0 ? pick(locale, 'High', 'مرتفع') : pick(locale, 'Normal', 'طبيعي') } : undefined,
      },
      {
        id: 'drift',
        label: pick(locale, 'Enforcement drift', 'انحراف التقييد'),
        value: report ? formatNumber(totalDrift, locale) : '—',
        badge: report ? { tone: totalDrift > 0 ? 'bad' : 'ok', label: totalDrift > 0 ? pick(locale, 'Drift', 'انحراف') : pick(locale, 'Matched', 'متطابق') } : undefined,
      },
      {
        id: 'sample',
        label: pick(locale, 'Resource sampler', 'راصد الموارد'),
        value: report ? stateLabel(locale, report.sample.state) : '—',
        helper: report?.observedAt ? (
          <span data-ds-ts="true">
            <Bdi>{formatDateTime(report.observedAt, locale)}</Bdi>
          </span>
        ) : undefined,
      },
    ]
  }, [allAccounts, locale, remainingPending.length, report])

  const resourceLabel = (id: LimitResource): string => {
    const map: Record<LimitResource, readonly [string, string]> = {
      cpu: ['CPU quota', 'حصة المعالج'],
      memory: ['Memory limit', 'حد الذاكرة'],
      processes: ['Max processes (PIDs)', 'الحد الأقصى للعمليات'],
      'io-read-bps': ['Disk read throughput', 'سرعة القراءة'],
      'io-write-bps': ['Disk write throughput', 'سرعة الكتابة'],
      'io-read-iops': ['Disk read IOPS', 'عمليات القراءة/ث'],
      'io-write-iops': ['Disk write IOPS', 'عمليات الكتابة/ث'],
      disk: ['Disk quota', 'حصة القرص'],
    }
    const pair = map[id]
    return pick(locale, pair[0], pair[1])
  }

  const formatLimitValue = (id: LimitResource, value: number | 'unlimited' | null): string => {
    if (value === null) return '—'
    if (value === 'unlimited') return pick(locale, 'Unlimited', 'غير محدود')
    if (id === 'memory' || id === 'disk') return formatBytes(value, locale)
    if (id === 'io-read-bps' || id === 'io-write-bps') return formatRate(value, locale)
    if (id === 'cpu') return formatPercent(value, locale, 0)
    return formatNumber(value, locale)
  }

  const columns = useMemo<DataTableColumn<AccountLimits>[]>(() => [
    {
      id: 'username',
      header: pick(locale, 'Account', 'الحساب'),
      cell: (row) => (
        <div>
          <div className="font-mono font-semibold text-text"><Bdi>{row.username}</Bdi></div>
          <div className="text-[12px] text-muted">{row.plan ?? '—'}</div>
        </div>
      ),
      sortValue: (row) => row.username,
      mobileRole: 'primary',
    },
    {
      id: 'slice',
      header: pick(locale, 'Cgroup slice', 'شريحة Cgroup'),
      cell: (row) => (
        <StatusBadge
          tone={row.slice === 'read' ? 'ok' : row.slice === 'not-active' ? 'info' : 'neutral'}
          label={stateLabel(locale, row.slice)}
        />
      ),
      sortValue: (row) => row.slice,
      mobileRole: 'secondary',
    },
    {
      id: 'drift',
      header: pick(locale, 'Drift', 'الانحراف'),
      numeric: true,
      cell: (row) => (
        <StatusBadge
          tone={row.drift > 0 ? 'bad' : 'ok'}
          label={formatNumber(row.drift, locale)}
        />
      ),
      sortValue: (row) => row.drift,
      mobileRole: 'metric',
    },
    {
      id: 'high',
      header: pick(locale, 'High usage', 'استخدام مرتفع'),
      numeric: true,
      cell: (row) => (
        <StatusBadge
          tone={row.high > 0 ? 'warn' : 'neutral'}
          label={formatNumber(row.high, locale)}
        />
      ),
      sortValue: (row) => row.high,
    },
    {
      id: 'actions',
      header: t('common.details'),
      align: 'end',
      mobileRole: 'actions',
      cell: (row) => (
        <Button
          variant="secondary"
          size="sm"
          leadingIcon={<Eye className="size-3.5" />}
          onClick={() => setSelectedAccount(row)}
        >
          {pick(locale, 'Inspect', 'فحص')}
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
          report ? (
            <StatusBadge
              tone={report.host === 'read' ? 'ok' : 'neutral'}
              label={report.host === 'read' ? t('states.verified') : t('states.unavailable')}
            />
          ) : undefined
        }
        secondaryActions={[
          {
            id: 'refresh',
            label: t('common.refresh'),
            icon: <RefreshCw className="size-4" />,
            onSelect: () => {
              setExtraAccounts([])
              limitsResource.reload()
            },
          },
        ]}
      />

      {limitsResource.error && (
        <ErrorState
          message={limitsResource.error.message}
          unknownOutcome={limitsResource.error instanceof ApiError ? limitsResource.error.unknownOutcome : false}
          onRetry={limitsResource.reload}
        />
      )}

      {limitsResource.loading && !report ? (
        <div className="space-y-6" aria-busy="true">
          <div className="grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-4 gap-4">
            <Skeleton heightClass="h-28" />
            <Skeleton heightClass="h-28" />
            <Skeleton heightClass="h-28" />
            <Skeleton heightClass="h-28" />
          </div>
          <TableSkeleton rows={6} columns={5} />
        </div>
      ) : (
        <>
          <DataTable
            rows={allAccounts}
            columns={columns}
            getRowId={(r) => r.username}
            getRowLabel={(r) => `${r.username} ${r.plan ?? ''}`}
            toolbarExtra={
              remainingPending.length > 0 ? (
                <Button
                  variant="secondary"
                  size="sm"
                  loading={loadingMore}
                  onClick={() => {
                    void handleLoadNextBatch()
                  }}
                >
                  {pick(locale, 'Load next 50 ({n} left)', 'تحميل 50 تالية (متبقي {n})').replace('{n}', formatNumber(remainingPending.length, locale))}
                </Button>
              ) : undefined
            }
            emptyTitle={pick(locale, 'No accounts to inspect', 'لا توجد حسابات للفحص')}
            pageSize={25}
          />
          <StatStrip items={stats} />
        </>
      )}

      <Drawer
        open={selectedAccount !== null}
        onOpenChange={(open) => {
          if (!open) setSelectedAccount(null)
        }}
        title={selectedAccount?.username ?? ''}
        description={selectedAccount?.plan ?? undefined}
        footer={
          <Button variant="primary" onClick={() => setSelectedAccount(null)}>
            {t('common.close')}
          </Button>
        }
      >
        {selectedAccount && (
          <div className="space-y-3">
            {selectedAccount.rows.map((row) => (
              <div key={row.id} className="rounded-control border border-line bg-subtle p-3 space-y-2">
                <div className="flex items-center justify-between gap-2">
                  <span className="text-[14px] font-semibold text-text">{resourceLabel(row.id)}</span>
                  <StatusBadge
                    tone={row.enforcement === 'match' ? 'ok' : row.enforcement === 'drift' ? 'bad' : 'neutral'}
                    label={stateLabel(locale, row.enforcement)}
                  />
                </div>
                <div className="grid grid-cols-2 gap-2 text-[12px] leading-[18px]">
                  <div>
                    <span className="text-muted">{pick(locale, 'Plan limit', 'حد الخطة')}: </span>
                    <span className="text-text tabular-nums">{formatLimitValue(row.id, row.limit)}</span>
                  </div>
                  <div>
                    <span className="text-muted">{pick(locale, 'Usage', 'الاستخدام')}: </span>
                    <span className="text-text tabular-nums">{formatLimitValue(row.id, row.usage)}</span>
                  </div>
                </div>
                {row.percent !== null && (
                  <BarMeter value={row.percent} label={resourceLabel(row.id)} warnAt={report?.highPercent ?? 90} />
                )}
                {row.enforced && (
                  <div className="text-[11px] font-mono text-muted break-all">
                    <Bdi>{row.enforced}</Bdi>
                  </div>
                )}
              </div>
            ))}
          </div>
        )}
      </Drawer>
    </div>
  )
}
