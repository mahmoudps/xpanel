import { RefreshCw, ShieldAlert, Wrench } from 'lucide-react'
import { useCallback, useMemo, useState } from 'react'
import { useNavigate } from 'react-router'
import { Bdi } from '../../../components/Bdi.tsx'
import { Button } from '../../../components/Button.tsx'
import { Card, CardBody, CardHeader } from '../../../components/Card.tsx'
import { ConfirmDialog } from '../../../components/ConfirmDialog.tsx'
import { EmptyState } from '../../../components/EmptyState.tsx'
import { ErrorState } from '../../../components/ErrorState.tsx'
import { LiveReadState } from '../../../components/LiveReadState.tsx'
import { PageHeader } from '../../../components/PageHeader.tsx'
import { Skeleton } from '../../../components/Skeleton.tsx'
import { StatStrip, type StatItem } from '../../../components/StatStrip.tsx'
import { StatusBadge } from '../../../components/StatusBadge.tsx'
import { useToast } from '../../../components/Toast.tsx'
import { ApiError, apiGet, apiPost } from '../../../lib/api-client.ts'
import { useAuth } from '../../../lib/auth-context.tsx'
import { formatBytes, formatDateTime, formatDuration, formatNumber, formatPercent } from '../../../lib/formatters.ts'
import { useI18n } from '../../../lib/i18n.tsx'
import { useApiResource, useLiveEvents, useWhmPageMeta } from './hooks.ts'
import { pick } from './i18n.ts'
import type { ServerOverviewPayload, WorkspacePageProps } from './types.ts'

interface LiveHostSnapshot {
  readonly load1?: number
  readonly cpuPercent?: number
  readonly memoryUsedBytes?: number
  readonly memoryTotalBytes?: number
}

interface ResellerAccountsResponse {
  readonly accounts?: readonly {
    readonly id: string
    readonly username: string
    readonly status: string
  }[]
}

export default function DashboardPage(props: WorkspacePageProps) {
  const { title, breadcrumbs, capabilityState } = useWhmPageMeta(props)
  const { locale, t } = useI18n()
  const { principal } = useAuth()
  const { pushToast } = useToast()
  const navigate = useNavigate()
  const isRoot = principal?.kind === 'root'

  const [reconcileOpen, setReconcileOpen] = useState(false)
  const [autoSslBusy, setAutoSslBusy] = useState(false)
  const [liveHost, setLiveHost] = useState<LiveHostSnapshot | null>(null)

  const overview = useApiResource<ServerOverviewPayload | null>(
    async (signal) => {
      if (!isRoot) return null
      return apiGet<ServerOverviewPayload>('/api/server/overview', { signal })
    },
    [isRoot],
  )

  const resellerSummary = useApiResource<ResellerAccountsResponse | null>(
    async (signal) => {
      if (isRoot) return null
      return apiGet<ResellerAccountsResponse>('/api/accounts', { signal })
    },
    [isRoot],
  )

  useLiveEvents(
    (event) =>
      event.type === 'host.metrics' ||
      event.type.startsWith('reconcile.') ||
      event.type.startsWith('job.'),
    (event) => {
      if (event.type === 'host.metrics' && event.payload) {
        const p = event.payload
        setLiveHost({
          load1: typeof p.load1 === 'number' ? p.load1 : undefined,
          cpuPercent: typeof p.cpuPercent === 'number' ? p.cpuPercent : undefined,
          memoryUsedBytes: typeof p.memoryUsedBytes === 'number' ? p.memoryUsedBytes : undefined,
          memoryTotalBytes: typeof p.memoryTotalBytes === 'number' ? p.memoryTotalBytes : undefined,
        })
        return
      }
      if (isRoot && (event.type.startsWith('reconcile.') || event.type === 'job.completed' || event.type === 'job.failed')) {
        overview.reload()
      }
    },
  )

  const handleReconcile = useCallback(async () => {
    const result = await apiPost<{ status?: string; generationId?: number; verificationRequired?: boolean }>('/api/reconcile', { force: true })
    if (result?.verificationRequired) {
      pushToast({
        title: pick(locale, 'Reconcile outcome requires verification', 'نتيجة المواءمة تحتاج تحققًا'),
        tone: 'warn',
      })
    } else {
      pushToast({
        title: pick(locale, 'Configuration reconciled', 'تمت مواءمة الإعدادات'),
        description: result?.status ? String(result.status) : undefined,
        tone: 'ok',
      })
    }
    overview.reload()
  }, [locale, overview, pushToast])

  const handleRunAutoSsl = useCallback(async () => {
    if (autoSslBusy) return
    setAutoSslBusy(true)
    try {
      await apiPost('/api/server/ssl/autossl/run', {})
      pushToast({
        title: pick(locale, 'AutoSSL run queued', 'تمت جدولة تشغيل AutoSSL'),
        tone: 'ok',
      })
      overview.reload()
    } catch (err) {
      const msg = err instanceof ApiError ? err.message : t('states.errorDefaultBody')
      pushToast({
        title: pick(locale, 'AutoSSL request failed', 'تعذّر طلب AutoSSL'),
        description: msg,
        tone: err instanceof ApiError && err.unknownOutcome ? 'warn' : 'bad',
      })
    } finally {
      setAutoSslBusy(false)
    }
  }, [autoSslBusy, locale, overview, pushToast, t])

  const data = overview.data
  const host = data?.hostSample ?? null
  const perf = data?.performanceHistory ?? null
  const orderedSamples = useMemo(() => {
    const raw = Array.isArray(perf?.samples) ? perf.samples : []
    if (raw.length >= 2 && raw[0]?.at && raw[raw.length - 1]?.at && raw[0].at! > raw[raw.length - 1]!.at!) {
      return [...raw].reverse()
    }
    return raw
  }, [perf?.samples])
  const cpuSeries = useMemo(() => {
    const direct = Array.isArray(perf?.cpuPercent)
      ? perf.cpuPercent.filter((v): v is number => typeof v === 'number' && Number.isFinite(v))
      : []
    if (direct.length > 0) return direct
    return orderedSamples
      .map(sample => sample?.cpuPercent)
      .filter((v): v is number => typeof v === 'number' && Number.isFinite(v))
  }, [orderedSamples, perf?.cpuPercent])
  const memorySeries = useMemo(() => {
    const direct = Array.isArray(perf?.memoryMb)
      ? perf.memoryMb.filter((v): v is number => typeof v === 'number' && Number.isFinite(v))
      : []
    if (direct.length > 0) return direct
    return orderedSamples
      .map(sample => sample?.memoryMb)
      .filter((v): v is number => typeof v === 'number' && Number.isFinite(v))
  }, [orderedSamples, perf?.memoryMb])

  const stats = useMemo<StatItem[]>(() => {
    if (!isRoot) {
      const accounts = resellerSummary.data?.accounts ?? []
      const activeCount = accounts.filter(a => a.status === 'active').length
      const suspendedCount = accounts.filter(a => a.status === 'suspended').length
      return [
        {
          id: 'accounts',
          label: pick(locale, 'Owned accounts', 'الحسابات المملوكة'),
          value: formatNumber(accounts.length, locale),
        },
        {
          id: 'active',
          label: pick(locale, 'Active accounts', 'الحسابات النشطة'),
          value: formatNumber(activeCount, locale),
          badge: { tone: 'ok', label: t('common.active') },
        },
        {
          id: 'suspended',
          label: pick(locale, 'Suspended accounts', 'الحسابات الموقوفة'),
          value: formatNumber(suspendedCount, locale),
          badge: suspendedCount > 0 ? { tone: 'warn', label: pick(locale, 'Review', 'مراجعة') } : undefined,
        },
        {
          id: 'scope',
          label: pick(locale, 'Access scope', 'نطاق الصلاحية'),
          value: pick(locale, 'Reseller', 'موزّع'),
          badge: { tone: 'info', label: pick(locale, 'Delegated', 'مفوّض') },
        },
      ]
    }

    const load1 = liveHost?.load1 ?? host?.load1
    const cores = host?.cores
    const memTotal = liveHost?.memoryTotalBytes ?? host?.memory?.totalBytes
    const memAvail = host?.memory?.availableBytes
    const memUsed = liveHost?.memoryUsedBytes ?? (memTotal !== undefined && memAvail !== undefined ? Math.max(0, memTotal - memAvail) : undefined)
    const memPct = memTotal && memTotal > 0 && memUsed !== undefined ? (memUsed / memTotal) * 100 : null

    const disk = host?.disk
    const diskPct = disk && disk.totalBytes > 0 ? (disk.usedBytes / disk.totalBytes) * 100 : null

    const driftCount = data?.driftCount ?? null
    const driftTone = driftCount === null ? 'neutral' : driftCount === 0 ? 'ok' : 'warn'
    const driftLabel =
      driftCount === null
        ? t('states.unavailable')
        : driftCount === 0
          ? pick(locale, 'Clean', 'متطابق')
          : pick(locale, '{count} drifted', '{count} منحرف').replace('{count}', formatNumber(driftCount, locale))

    return [
      {
        id: 'cpu-load',
        label: pick(locale, 'Load average (1m)', 'متوسط الحمل (1 د)'),
        value: load1 !== undefined ? formatNumber(load1, locale, { minimumFractionDigits: 2, maximumFractionDigits: 2 }) : '—',
        helper: cores !== undefined ? pick(locale, '{cores} CPU cores', '{cores} نواة معالج').replace('{cores}', formatNumber(cores, locale)) : t('states.unavailable'),
        badge:
          load1 !== undefined && cores
            ? {
                tone: load1 / cores >= 2 ? 'bad' : load1 / cores >= 1 ? 'warn' : 'ok',
                label: formatPercent((load1 / cores) * 100, locale, 0),
              }
            : undefined,
        sparkline: cpuSeries.slice(-24),
      },
      {
        id: 'memory',
        label: pick(locale, 'Memory usage', 'استخدام الذاكرة'),
        value: memPct !== null ? formatPercent(memPct, locale, 1) : '—',
        helper:
          memUsed !== undefined && memTotal !== undefined
            ? `${formatBytes(memUsed, locale)} / ${formatBytes(memTotal, locale)}`
            : t('states.unavailable'),
        badge: memPct !== null ? { tone: memPct >= 95 ? 'bad' : memPct >= 85 ? 'warn' : 'ok', label: formatPercent(memPct, locale, 0) } : undefined,
        sparkline: memorySeries.slice(-24),
      },
      {
        id: 'disk',
        label: pick(locale, 'Root disk', 'القرص الرئيسي'),
        value: diskPct !== null ? formatPercent(diskPct, locale, 1) : '—',
        helper: disk ? (
          <span>
            <Bdi>{disk.mount}</Bdi> · {formatBytes(disk.usedBytes, locale)} / {formatBytes(disk.totalBytes, locale)}
          </span>
        ) : t('states.unavailable'),
        badge: diskPct !== null ? { tone: diskPct >= 95 ? 'bad' : diskPct >= 85 ? 'warn' : 'ok', label: formatPercent(diskPct, locale, 0) } : undefined,
      },
      {
        id: 'drift',
        label: pick(locale, 'Config drift', 'انحراف الإعدادات'),
        value: driftCount !== null ? formatNumber(driftCount, locale) : '—',
        helper: data?.generationId !== null && data?.generationId !== undefined
          ? pick(locale, 'Generation #{id}', 'الجيل #{id}').replace('{id}', formatNumber(data.generationId, locale))
          : t('states.unavailable'),
        badge: { tone: driftTone, label: driftLabel },
      },
    ]
  }, [isRoot, resellerSummary.data, locale, t, liveHost, host, data, cpuSeries, memorySeries])

  const primaryAction = useMemo(
    () => ({
      label: pick(locale, 'Create account', 'إنشاء حساب'),
      onClick: () => navigate('/whm/accounts/new'),
    }),
    [locale, navigate],
  )

  const secondaryActions = useMemo(() => {
    const items = [
      {
        id: 'refresh',
        label: t('common.refresh'),
        icon: <RefreshCw className="size-4" />,
        onSelect: () => {
          if (isRoot) overview.reload()
          else resellerSummary.reload()
        },
      },
    ]
    if (isRoot) {
      items.push({
        id: 'reconcile',
        label: pick(locale, 'Reconcile configuration', 'مواءمة الإعدادات'),
        icon: <Wrench className="size-4" />,
        onSelect: () => setReconcileOpen(true),
      })
    }
    return items
  }, [isRoot, locale, overview, resellerSummary, t])

  return (
    <div className="space-y-6">
      <PageHeader
        title={title}
        breadcrumbs={breadcrumbs}
        statusPill={<LiveReadState state={capabilityState} />}
        primaryAction={primaryAction}
        secondaryActions={secondaryActions}
      />

      {isRoot && overview.error && (
        <ErrorState
          message={overview.error.message}
          unknownOutcome={overview.error instanceof ApiError ? overview.error.unknownOutcome : false}
          onRetry={overview.reload}
        />
      )}

      {!isRoot && resellerSummary.error && (
        <ErrorState
          message={resellerSummary.error.message}
          onRetry={resellerSummary.reload}
        />
      )}

      <div data-ds-dashboard="true">
        {(isRoot ? overview.loading && !data : resellerSummary.loading && !resellerSummary.data) ? (
          <div className="grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-4 gap-4" aria-busy="true">
            <Skeleton heightClass="h-32" />
            <Skeleton heightClass="h-32" />
            <Skeleton heightClass="h-32" />
            <Skeleton heightClass="h-32" />
          </div>
        ) : (
          <StatStrip items={stats} />
        )}
      </div>

      {!isRoot ? (
        <Card>
          <CardHeader
            title={pick(locale, 'Reseller workspace', 'مساحة عمل الموزّع')}
            subtitle={pick(locale, 'Manage delegated accounts, plans, and DNS zones within your reseller allocation.', 'إدارة الحسابات والخطط ومناطق DNS المفوّضة ضمن حصتك.')}
          />
          <CardBody>
            <div className="flex flex-wrap gap-3">
              <Button variant="primary" onClick={() => navigate('/whm/accounts')}>
                {pick(locale, 'View accounts', 'عرض الحسابات')}
              </Button>
              <Button variant="secondary" onClick={() => navigate('/whm/plans')}>
                {pick(locale, 'Manage plans', 'إدارة الخطط')}
              </Button>
              <Button variant="secondary" onClick={() => navigate('/whm/support')}>
                {pick(locale, 'Support summary', 'ملخص الدعم')}
              </Button>
            </div>
          </CardBody>
        </Card>
      ) : data ? (
        <div className="grid grid-cols-1 lg:grid-cols-2 gap-6">
          <Card>
            <CardHeader
              title={pick(locale, 'Services status', 'حالة الخدمات')}
              subtitle={
                data.hostname || host?.system ? (
                  <span className="inline-flex flex-wrap items-center gap-x-2">
                    {data.hostname && <Bdi className="font-mono">{data.hostname}</Bdi>}
                    {data.hostname && host?.system && <span aria-hidden="true">·</span>}
                    {host?.system && (
                      <span>{`${host.system}${host.uptimeSeconds !== undefined ? ` · ${formatDuration(host.uptimeSeconds, locale)}` : ''}`}</span>
                    )}
                  </span>
                ) : undefined
              }
              actions={
                <Button variant="ghost" size="sm" onClick={() => navigate('/whm/services')}>
                  {pick(locale, 'Manage services', 'إدارة الخدمات')}
                </Button>
              }
            />
            <CardBody>
              {!data.services || data.services.length === 0 ? (
                <EmptyState
                  title={pick(locale, 'No host service probe', 'لا تتوفر قراءة للخدمات')}
                  description={pick(locale, 'Connect the host agent to inspect live systemd units.', 'اربط وكيل الخادم لفحص وحدات systemd المباشرة.')}
                />
              ) : (
                <div className="grid grid-cols-1 sm:grid-cols-2 gap-3">
                  {data.services.map((svc) => (
                    <div
                      key={svc.unit || svc.name}
                      className="rounded-control border border-line bg-subtle p-3 flex items-center justify-between gap-3"
                    >
                      <div className="min-w-0">
                        <p className="m-0 text-[14px] leading-[22px] font-medium text-text truncate">{svc.name}</p>
                        {svc.unit && (
                          <p className="m-0 text-[12px] leading-[18px] text-muted font-mono truncate">
                            <Bdi>{svc.unit}</Bdi>
                          </p>
                        )}
                      </div>
                      <StatusBadge
                        tone={!svc.checked ? 'neutral' : !svc.installed ? 'neutral' : svc.active ? 'ok' : 'bad'}
                        label={
                          !svc.checked
                            ? t('common.unknown')
                            : !svc.installed
                              ? pick(locale, 'Not installed', 'غير مثبّت')
                              : svc.active
                                ? t('common.active')
                                : pick(locale, 'Inactive', 'متوقف')
                        }
                      />
                    </div>
                  ))}
                </div>
              )}
            </CardBody>
          </Card>

          <Card>
            <CardHeader
              title={pick(locale, 'Configuration & drift', 'الإعدادات والانحراف')}
              subtitle={
                data.driftCheckedAt ? (
                  <span data-ds-ts="true">
                    {pick(locale, 'Checked', 'آخر فحص')}: <Bdi>{formatDateTime(data.driftCheckedAt, locale)}</Bdi>
                  </span>
                ) : undefined
              }
              actions={
                <Button
                  variant={data.driftCount && data.driftCount > 0 ? 'primary' : 'secondary'}
                  size="sm"
                  leadingIcon={<Wrench className="size-4" />}
                  onClick={() => setReconcileOpen(true)}
                >
                  {pick(locale, 'Reconcile', 'مواءمة')}
                </Button>
              }
            />
            <CardBody className="space-y-4">
              <div className="grid grid-cols-1 sm:grid-cols-2 gap-4">
                <div className="rounded-control border border-line bg-subtle p-3">
                  <div className="text-[12px] leading-[18px] text-muted">{pick(locale, 'Active generation', 'الجيل النشط')}</div>
                  <div className="mt-1 text-[16px] leading-[24px] font-semibold text-text tabular-nums">
                    {data.generationId !== null ? `#${formatNumber(data.generationId, locale)}` : '—'}
                  </div>
                  {data.generationActivatedAt && (
                    <div className="mt-1 text-[12px] leading-[18px] text-muted" data-ds-ts="true">
                      <Bdi>{formatDateTime(data.generationActivatedAt, locale)}</Bdi>
                    </div>
                  )}
                </div>
                <div className="rounded-control border border-line bg-subtle p-3">
                  <div className="text-[12px] leading-[18px] text-muted">{pick(locale, 'Rollback target', 'نقطة الاسترجاع')}</div>
                  <div className="mt-1 text-[16px] leading-[24px] font-semibold text-text tabular-nums">
                    {data.rollbackGenerationId !== null ? `#${formatNumber(data.rollbackGenerationId, locale)}` : '—'}
                  </div>
                  <div className="mt-1 text-[12px] leading-[18px] text-muted">
                    {data.driftCount === null
                      ? t('states.unavailable')
                      : data.driftCount === 0
                        ? pick(locale, 'Zero drifted files', 'لا توجد ملفات منحرفة')
                        : pick(locale, '{count} files differ from generation', '{count} ملفات تختلف عن الجيل').replace('{count}', formatNumber(data.driftCount, locale))}
                  </div>
                </div>
              </div>

              {(host?.nginxTest || host?.apacheTest) && (
                <div className="flex flex-wrap items-center gap-3">
                  {host.nginxTest && (
                    <StatusBadge
                      tone={host.nginxTest.ok ? 'ok' : 'bad'}
                      label={`nginx -t: ${host.nginxTest.ok ? pick(locale, 'OK', 'سليم') : t('common.failed')}`}
                    />
                  )}
                  {host.apacheTest && (
                    <StatusBadge
                      tone={host.apacheTest.ok ? 'ok' : 'bad'}
                      label={`apachectl: ${host.apacheTest.ok ? pick(locale, 'OK', 'سليم') : t('common.failed')}`}
                    />
                  )}
                </div>
              )}

              <div className="flex flex-wrap gap-2">
                <Button variant="secondary" size="sm" onClick={() => navigate('/whm/monitoring/repair')}>
                  {pick(locale, 'Open repair center', 'فتح مركز الإصلاح')}
                </Button>
                <Button variant="ghost" size="sm" onClick={() => navigate('/whm/monitoring/health')}>
                  {pick(locale, 'Server health', 'صحة الخادم')}
                </Button>
              </div>
            </CardBody>
          </Card>

          <Card>
            <CardHeader
              title={pick(locale, 'AutoSSL & account limits', 'شهادات AutoSSL وحدود الحسابات')}
              actions={
                <Button
                  variant="secondary"
                  size="sm"
                  loading={autoSslBusy}
                  disabled={autoSslBusy}
                  onClick={() => {
                    void handleRunAutoSsl()
                  }}
                >
                  {pick(locale, 'Run AutoSSL', 'تشغيل AutoSSL')}
                </Button>
              }
            />
            <CardBody className="space-y-4">
              <div className="rounded-control border border-line bg-subtle p-3 flex flex-wrap items-center justify-between gap-3">
                <div>
                  <div className="text-[14px] leading-[22px] font-medium text-text">
                    {pick(locale, 'AutoSSL scheduler', 'مجدول AutoSSL')}
                  </div>
                  <div className="text-[12px] leading-[18px] text-muted" data-ds-ts="true">
                    {data.autoSsl?.nextRunAt ? (
                      <>
                        {pick(locale, 'Next run', 'التشغيل القادم')}: <Bdi>{formatDateTime(data.autoSsl.nextRunAt, locale)}</Bdi>
                      </>
                    ) : data.autoSsl?.lastRunAt ? (
                      <>
                        {pick(locale, 'Last run', 'آخر تشغيل')}: <Bdi>{formatDateTime(data.autoSsl.lastRunAt, locale)}</Bdi>
                      </>
                    ) : (
                      pick(locale, 'No scheduled run recorded', 'لا يوجد تشغيل مجدول مسجل')
                    )}
                  </div>
                </div>
                <StatusBadge
                  tone={data.autoSsl?.state === 'active' ? 'ok' : data.autoSsl?.state === 'disabled' ? 'neutral' : 'warn'}
                  label={
                    data.autoSsl?.state === 'active'
                      ? t('common.active')
                      : data.autoSsl?.state === 'disabled'
                        ? t('common.disabled')
                        : t('states.unavailable')
                  }
                />
              </div>

              {data.nearLimits.length > 0 ? (
                <div className="space-y-2">
                  <h3 className="m-0 text-[14px] leading-[22px] font-semibold text-text flex items-center gap-2">
                    <ShieldAlert className="size-4 text-warn" aria-hidden="true" />
                    <span>{pick(locale, 'Near-limit accounts (>= 80%)', 'حسابات قريبة من الحد (>= 80%)')}</span>
                  </h3>
                  <ul className="m-0 ps-0 list-none space-y-2">
                    {data.nearLimits.slice(0, 6).map((item, idx) => (
                      <li
                        key={`${item.name}-${idx}`}
                        className="rounded-control border border-warn-line bg-warn-soft px-3 py-2 flex items-center justify-between gap-3 text-[13px] leading-[20px]"
                      >
                        <Bdi className="font-semibold text-text">{item.name}</Bdi>
                        <span className="text-text-2 tabular-nums">
                          <Bdi>{item.note}</Bdi>
                        </span>
                      </li>
                    ))}
                  </ul>
                </div>
              ) : (
                <p className="m-0 text-[13px] leading-[20px] text-muted">
                  {pick(locale, 'No hosted accounts are at or above 80% of mailbox, addon domain, or database caps.', 'لا توجد حسابات مستضافة بلغت 80% أو أكثر من حدود صناديق البريد أو النطاقات أو قواعد البيانات.')}
                </p>
              )}

              {data.certificates.length > 0 && (
                <div className="text-[13px] leading-[20px] text-text-2">
                  {pick(locale, '{count} TLS certificates tracked', 'يتم تتبع {count} شهادة TLS').replace('{count}', formatNumber(data.certificates.length, locale))}
                  {' · '}
                  <Button variant="ghost" size="sm" onClick={() => navigate('/whm/ssl')}>
                    {pick(locale, 'View SSL/TLS', 'عرض SSL/TLS')}
                  </Button>
                </div>
              )}
            </CardBody>
          </Card>

          <Card>
            <CardHeader
              title={pick(locale, 'Recent audit log', 'أحدث سجلات التدقيق')}
              actions={
                <Button variant="ghost" size="sm" onClick={() => navigate('/whm/audit')}>
                  {pick(locale, 'View all', 'عرض الكل')}
                </Button>
              }
            />
            <CardBody>
              {data.recentAudit.length === 0 ? (
                <EmptyState
                  title={pick(locale, 'No recent audit events', 'لا توجد أحداث تدقيق حديثة')}
                  description={pick(locale, 'Administrative actions will appear here.', 'ستظهر الإجراءات الإدارية هنا.')}
                />
              ) : (
                <div className="space-y-2">
                  {data.recentAudit.slice(0, 6).map((entry) => (
                    <div
                      key={String(entry.id)}
                      className="rounded-control border border-line bg-subtle px-3 py-2 flex flex-wrap items-center justify-between gap-2"
                    >
                      <div className="min-w-0 flex-1">
                        <div className="text-[13px] leading-[20px] font-medium text-text truncate">
                          <Bdi>{entry.action}</Bdi>
                        </div>
                        <div className="text-[12px] leading-[18px] text-muted truncate" data-ds-ts="true">
                          <Bdi>{entry.actor}</Bdi> · <Bdi>{entry.target}</Bdi> · <Bdi>{formatDateTime(entry.at, locale)}</Bdi>
                        </div>
                      </div>
                      <StatusBadge
                        tone={entry.outcome === 'ok' ? 'ok' : entry.outcome === 'denied' ? 'warn' : 'bad'}
                        label={entry.outcome}
                      />
                    </div>
                  ))}
                </div>
              )}
            </CardBody>
          </Card>
        </div>
      ) : null}

      <ConfirmDialog
        open={reconcileOpen}
        onOpenChange={setReconcileOpen}
        title={pick(locale, 'Reconcile server configuration', 'مواءمة إعدادات الخادم')}
        description={pick(
          locale,
          'Re-render managed configuration files from saved desired state, validate services, and activate a verified generation.',
          'إعادة توليد ملفات الإعداد المدارة من الحالة المحفوظة، والتحقق من الخدمات، وتفعيل جيل موثّق.',
        )}
        targetLabel={data?.hostname ?? 'server:reconcile'}
        confirmLabel={pick(locale, 'Reconcile now', 'مواءمة الآن')}
        onConfirm={handleReconcile}
      />
    </div>
  )
}
