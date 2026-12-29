import { RefreshCw, Wrench } from 'lucide-react'
import { useCallback, useMemo, useState } from 'react'
import { useNavigate } from 'react-router'
import { Bdi } from '../../../components/Bdi.tsx'
import { Button } from '../../../components/Button.tsx'
import { Card, CardBody, CardHeader } from '../../../components/Card.tsx'
import { Column, Columns } from '../../../components/Columns.tsx'
import { EmptyState } from '../../../components/EmptyState.tsx'
import { ErrorState } from '../../../components/ErrorState.tsx'
import { LiveReadState } from '../../../components/LiveReadState.tsx'
import { PageHeader } from '../../../components/PageHeader.tsx'
import { JobProgress } from '../../../components/ProgressMeter.tsx'
import { Skeleton } from '../../../components/Skeleton.tsx'
import { StatStrip, type StatItem } from '../../../components/StatStrip.tsx'
import { StatusBadge } from '../../../components/StatusBadge.tsx'
import { useToast } from '../../../components/Toast.tsx'
import { ApiError, apiGet, apiPost } from '../../../lib/api-client.ts'
import { useAuth } from '../../../lib/auth-context.tsx'
import { diskUsedPercent, formatBytes, formatDateTime, formatDuration, formatNumber, formatPercent } from '../../../lib/formatters.ts'
import { hostServiceTone } from '../../../lib/host-services.ts'
import { translate, useI18n } from '../../../lib/i18n.tsx'
import { useJobRun, type JobStarted } from '../../../lib/jobs.ts'
import { useLiveResource } from '../../../lib/live-resource.ts'
import { runToast, type AutoSslRun } from '../../auto-ssl.ts'
import { useWhmPageMeta } from './hooks.ts'
import { diskSplit } from './i18n.ts'
import { ServerHealthCard } from './ServerHealthCard.tsx'
import AdminHome from '../AdminHome.tsx'
import type { ServerOverviewPayload, WorkspacePageProps } from './types.ts'
import { stateLabel } from '../../../lib/state-labels.ts'
import './messages.ts'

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

  const [reconciling, setReconciling] = useState(false)
  const [autoSslBusy, setAutoSslBusy] = useState(false)
  const { job: autoSslJob, follow: followAutoSsl } = useJobRun()

  const overview = useLiveResource<ServerOverviewPayload | null>(
    async (signal) => {
      if (!isRoot) return null
      return apiGet<ServerOverviewPayload>('/api/server/overview', { signal })
    },
    { deps: [isRoot], topics: ['state', 'job', 'host:metrics', 'host:services'] },
  )

  const resellerSummary = useLiveResource<ResellerAccountsResponse | null>(
    async (signal) => {
      if (isRoot) return null
      return apiGet<ResellerAccountsResponse>('/api/accounts', { signal })
    },
    { deps: [isRoot], topics: ['state', 'job', 'host:metrics', 'host:services'] },
  )

  const handleReconcile = useCallback(async () => {
    if (reconciling) return
    setReconciling(true)
    try {
      const result = await apiPost<{ status?: string; generationId?: number; verificationRequired?: boolean }>('/api/reconcile', { force: true })
      if (result?.verificationRequired) {
        pushToast({
          title: translate(locale, 'xwhmMonitoring.dashboard.reconcileOutcomeRequiresVerification'),
          tone: 'warn',
        })
      } else {
        pushToast({
          title: translate(locale, 'xwhmMonitoring.dashboard.configurationReconciled'),
          description: result?.status ? String(result.status) : undefined,
          tone: 'ok',
        })
      }
      overview.reload()
    } catch (err) {
      pushToast({
        title: translate(locale, 'xwhmMonitoring.dashboard.reconcileFailed'),
        description: err instanceof ApiError ? err.message : t('states.errorDefaultBody'),
        tone: err instanceof ApiError && err.unknownOutcome ? 'warn' : 'bad',
      })
    } finally {
      setReconciling(false)
    }
  }, [locale, overview, pushToast, reconciling, t])

  const handleRunAutoSsl = useCallback(async () => {
    if (autoSslBusy) return
    setAutoSslBusy(true)
    try {
      pushToast(runToast(locale, await followAutoSsl<AutoSslRun>(apiPost<JobStarted>('/api/server/ssl/autossl/run', {}))))
      overview.reload()
    } catch (err) {
      const msg = err instanceof ApiError ? err.message : t('states.errorDefaultBody')
      pushToast({
        title: translate(locale, 'xwhmMonitoring.dashboard.autosslRequestFailed'),
        description: msg,
        tone: err instanceof ApiError && err.unknownOutcome ? 'warn' : 'bad',
      })
    } finally {
      setAutoSslBusy(false)
    }
  }, [autoSslBusy, followAutoSsl, locale, overview, pushToast, t])

  const current = isRoot ? overview : resellerSummary
  const data = isRoot ? overview.data : null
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
          label: translate(locale, 'xwhmMonitoring.dashboard.ownedAccounts'),
          value: formatNumber(accounts.length, locale),
        },
        {
          id: 'active',
          label: translate(locale, 'xwhmMonitoring.common.activeAccounts'),
          value: formatNumber(activeCount, locale),
          badge: { tone: 'ok', label: t('common.active') },
        },
        {
          id: 'suspended',
          label: translate(locale, 'xwhmMonitoring.dashboard.suspendedAccounts'),
          value: formatNumber(suspendedCount, locale),
          badge: suspendedCount > 0 ? { tone: 'warn', label: translate(locale, 'xwhmMonitoring.dashboard.review') } : undefined,
        },
        {
          id: 'scope',
          label: translate(locale, 'xwhmMonitoring.dashboard.accessScope'),
          value: translate(locale, 'xwhmMonitoring.dashboard.reseller'),
          badge: { tone: 'info', label: translate(locale, 'xwhmMonitoring.dashboard.delegated') },
        },
      ]
    }

    const load1 = host?.load1 ?? undefined
    const cores = host?.cores ?? undefined
    const memTotal = host?.memory?.totalBytes
    const memAvail = host?.memory?.availableBytes
    const memUsed = memTotal !== undefined && memAvail !== undefined ? Math.max(0, memTotal - memAvail) : undefined
    const memPct = memTotal && memTotal > 0 && memUsed !== undefined ? (memUsed / memTotal) * 100 : null

    const disk = host?.disk
    const diskPct = disk ? diskUsedPercent(disk) : null

    const driftCount = data?.driftCount ?? null
    const driftTone = driftCount === null ? 'neutral' : driftCount === 0 ? 'ok' : 'warn'
    const driftLabel =
      driftCount === null
        ? t('states.unavailable')
        : driftCount === 0
          ? translate(locale, 'xwhmMonitoring.dashboard.clean')
          : translate(locale, 'xwhmMonitoring.dashboard.countDrifted').replace('{count}', formatNumber(driftCount, locale))

    return [
      {
        id: 'cpu-load',
        label: translate(locale, 'xwhmMonitoring.common.loadAverage1m'),
        value: load1 !== undefined ? formatNumber(load1, locale, { minimumFractionDigits: 2, maximumFractionDigits: 2 }) : '—',
        helper: cores !== undefined ? translate(locale, 'xwhmMonitoring.dashboard.coresCpuCores', { cores: formatNumber(cores, locale) }) : t('states.unavailable'),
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
        label: translate(locale, 'xwhmMonitoring.common.memoryUsage'),
        value: memPct !== null ? formatPercent(memPct, locale, 1) : '—',
        helper:
          memUsed !== undefined && memTotal !== undefined
            ? <Bdi>{`${formatBytes(memUsed, locale)} / ${formatBytes(memTotal, locale)}`}</Bdi>
            : t('states.unavailable'),
        badge: memPct !== null ? { tone: memPct >= 95 ? 'bad' : memPct >= 85 ? 'warn' : 'ok', label: formatPercent(memPct, locale, 0) } : undefined,
        sparkline: memorySeries.slice(-24),
      },
      {
        id: 'disk',
        label: translate(locale, 'xwhmMonitoring.dashboard.rootDisk'),
        value: diskPct !== null ? formatPercent(diskPct, locale, 1) : '—',
        helper: disk ? (
          <span>
            <Bdi>{disk.mount}</Bdi> · <Bdi>{`${formatBytes(disk.usedBytes, locale)} / ${formatBytes(disk.totalBytes, locale)}`}</Bdi> · {diskSplit(disk, locale)}
          </span>
        ) : t('states.unavailable'),
        badge: diskPct !== null ? { tone: diskPct >= 95 ? 'bad' : diskPct >= 85 ? 'warn' : 'ok', label: formatPercent(diskPct, locale, 0) } : undefined,
      },
      {
        id: 'drift',
        label: translate(locale, 'xwhmMonitoring.dashboard.configDrift'),
        value: driftCount !== null ? formatNumber(driftCount, locale) : '—',
        helper: data?.generationId !== null && data?.generationId !== undefined
          ? translate(locale, 'xwhmMonitoring.common.generationId').replace('{id}', String(data.generationId))
          : t('states.unavailable'),
        badge: { tone: driftTone, label: driftLabel },
      },
    ]
  }, [isRoot, resellerSummary.data, locale, t, host, data, cpuSeries, memorySeries])

  const primaryAction = useMemo(
    () => ({
      label: translate(locale, 'xwhmMonitoring.dashboard.createAccount'),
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
        disabled: false,
        onSelect: () => {
          if (isRoot) overview.reload()
          else resellerSummary.reload()
        },
      },
    ]
    if (isRoot) {
      items.push({
        id: 'reconcile',
        label: translate(locale, 'xwhmMonitoring.dashboard.reconcileConfiguration'),
        icon: <Wrench className="size-4" />,
        disabled: reconciling,
        onSelect: () => { void handleReconcile() },
      })
    }
    return items
  }, [handleReconcile, isRoot, locale, overview, reconciling, resellerSummary, t])

  return (
    <div className="space-y-6">
      <PageHeader
        title={title}
        breadcrumbs={breadcrumbs}
        statusPill={!current.loading && <LiveReadState state={current.stale || current.error || !current.data ? 'unavailable' : capabilityState} />}
        primaryAction={primaryAction}
        secondaryActions={secondaryActions}
      />

      {current.stale && <ErrorState tone="warn" title={t('states.partialDataTitle')} message={t('states.stale')} onRetry={current.reload} />}
      {current.error && (
        <ErrorState
          message={current.error.message}
          unknownOutcome={current.error instanceof ApiError && current.error.unknownOutcome}
          onRetry={current.reload}
        />
      )}

      <div data-ds-dashboard="true">
        {current.loading && !current.data ? (
          <div className="grid grid-cols-2 lg:grid-cols-4 gap-4" aria-busy="true">
            <Skeleton heightClass="h-32" />
            <Skeleton heightClass="h-32" />
            <Skeleton heightClass="h-32" />
            <Skeleton heightClass="h-32" />
          </div>
        ) : current.data ? (
          <StatStrip items={stats} />
        ) : null}
      </div>

      <AdminHome layout="cards" />

      {!isRoot ? (
        <Card>
          <CardHeader
            title={translate(locale, 'xwhmMonitoring.dashboard.resellerWorkspace')}
            subtitle={translate(locale, 'xwhmMonitoring.dashboard.manageDelegatedAccountsPlansDns')}
          />
          <CardBody>
            <div className="flex flex-wrap gap-3">
              <Button variant="primary" onClick={() => navigate('/whm/accounts')}>
                {translate(locale, 'xwhmMonitoring.dashboard.viewAccounts')}
              </Button>
              <Button variant="secondary" onClick={() => navigate('/whm/plans')}>
                {translate(locale, 'xwhmMonitoring.dashboard.managePlans')}
              </Button>
              <Button variant="secondary" onClick={() => navigate('/whm/support')}>
                {translate(locale, 'xwhmMonitoring.dashboard.supportSummary')}
              </Button>
            </div>
          </CardBody>
        </Card>
      ) : data ? (
        <>
          <ServerHealthCard />

          <Card>
            <CardHeader
              title={translate(locale, 'xwhmMonitoring.dashboard.servicesStatus')}
              subtitle={
                data.hostname || host?.system ? (
                  <span className="inline-flex flex-wrap items-center gap-x-2">
                    {data.hostname && <Bdi className="font-mono">{data.hostname}</Bdi>}
                    {data.hostname && host?.system && <span aria-hidden="true">·</span>}
                    {host?.system && (
                      <span>{`${host.system}${host.uptimeSeconds !== null ? ` · ${formatDuration(host.uptimeSeconds, locale)}` : ''}`}</span>
                    )}
                  </span>
                ) : undefined
              }
              actions={
                <Button variant="ghost" size="sm" onClick={() => navigate('/whm/services')}>
                  {translate(locale, 'xwhmMonitoring.dashboard.manageServices')}
                </Button>
              }
            />
            <CardBody>
              {!data.services || data.services.length === 0 ? (
                <EmptyState
                  title={translate(locale, 'xwhmMonitoring.dashboard.noHostServiceProbe')}
                  description={translate(locale, 'xwhmMonitoring.dashboard.connectHostAgentInspectLive')}
                />
              ) : (
                <div className="grid grid-cols-1 sm:grid-cols-2 xl:grid-cols-4 gap-3">
                  {data.services.map((svc) => (
                    <div
                      key={svc.id}
                      className="rounded-control border border-line bg-subtle p-3 grid min-w-0 grid-cols-[minmax(0,1fr)_auto] items-center gap-2"
                    >
                      <div className="min-w-0">
                        <p className="text-[14px] leading-[22px] font-medium text-text wrap-anywhere">{svc.label}</p>
                        {svc.unit && (
                          <p className="text-[12px] leading-[18px] text-muted font-mono wrap-anywhere">
                            <Bdi>{svc.unit}</Bdi>
                          </p>
                        )}
                      </div>
                      <StatusBadge tone={hostServiceTone(svc.state)} label={stateLabel(locale, svc.state)} />
                    </div>
                  ))}
                </div>
              )}
            </CardBody>
          </Card>

          <Columns>
            <Column>
              <Card>
                <CardHeader
                  title={translate(locale, 'xwhmMonitoring.dashboard.configurationDrift')}
                  subtitle={
                    data.driftCheckedAt ? (
                      <span data-ds-ts="true">
                        {translate(locale, 'xwhmMonitoring.dashboard.checked')}: <Bdi>{formatDateTime(data.driftCheckedAt, locale)}</Bdi>
                      </span>
                    ) : undefined
                  }
                  actions={
                    <Button
                      variant={data.driftCount && data.driftCount > 0 ? 'primary' : 'secondary'}
                      size="sm"
                      leadingIcon={<Wrench className="size-4" />}
                      loading={reconciling}
                      onClick={() => { void handleReconcile() }}
                    >
                      {translate(locale, 'xwhmMonitoring.dashboard.reconcile')}
                    </Button>
                  }
                />
                <CardBody className="space-y-4">
                  <div className="grid grid-cols-1 sm:grid-cols-2 gap-4">
                    <div className="rounded-control border border-line bg-subtle p-3">
                      <div className="text-[12px] leading-[18px] text-muted">{translate(locale, 'xwhmMonitoring.dashboard.activeGeneration')}</div>
                      <div className="mt-1 text-[16px] leading-[24px] font-semibold text-text tabular-nums">
                        {data.generationId !== null ? `#${String(data.generationId)}` : '—'}
                      </div>
                      {data.generationActivatedAt && (
                        <div className="mt-1 text-[12px] leading-[18px] text-muted" data-ds-ts="true">
                          <Bdi>{formatDateTime(data.generationActivatedAt, locale)}</Bdi>
                        </div>
                      )}
                    </div>
                    <div className="rounded-control border border-line bg-subtle p-3">
                      <div className="text-[12px] leading-[18px] text-muted">{translate(locale, 'xwhmMonitoring.dashboard.rollbackTarget')}</div>
                      <div className="mt-1 text-[16px] leading-[24px] font-semibold text-text tabular-nums">
                        {data.rollbackGenerationId !== null ? `#${String(data.rollbackGenerationId)}` : '—'}
                      </div>
                      <div className="mt-1 text-[12px] leading-[18px] text-muted">
                        {data.driftCount === null
                          ? t('states.unavailable')
                          : data.driftCount === 0
                            ? translate(locale, 'xwhmMonitoring.dashboard.zeroDriftedFiles')
                            : translate(locale, 'xwhmMonitoring.dashboard.countFilesDifferGeneration', { count: formatNumber(data.driftCount, locale) })}
                      </div>
                    </div>
                  </div>

                  <div className="flex flex-wrap gap-2">
                    <Button variant="secondary" size="sm" onClick={() => navigate('/whm/monitoring/repair')}>
                      {translate(locale, 'xwhmMonitoring.dashboard.openRepairCenter')}
                    </Button>
                  </div>
                </CardBody>
              </Card>

              <Card>
                <CardHeader
                  title={translate(locale, 'xwhmMonitoring.dashboard.autosslAccountLimits')}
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
                      {translate(locale, 'xwhmMonitoring.dashboard.runAutossl')}
                    </Button>
                  }
                />
                <CardBody className="space-y-4">
                  {autoSslJob && <JobProgress job={autoSslJob} />}
                  <div className="rounded-control border border-line bg-subtle p-3 flex flex-wrap items-center justify-between gap-3">
                    <div>
                      <div className="text-[14px] leading-[22px] font-medium text-text">
                        {translate(locale, 'xwhmMonitoring.dashboard.autosslScheduler')}
                      </div>
                      <div className="text-[12px] leading-[18px] text-muted" data-ds-ts="true">
                        {data.autoSsl?.nextRunAt ? (
                          <>
                            {translate(locale, 'xwhmMonitoring.dashboard.nextRun')}: <Bdi>{formatDateTime(data.autoSsl.nextRunAt, locale)}</Bdi>
                          </>
                        ) : data.autoSsl?.lastRunAt ? (
                          <>
                            {translate(locale, 'xwhmMonitoring.common.lastRun')}: <Bdi>{formatDateTime(data.autoSsl.lastRunAt, locale)}</Bdi>
                          </>
                        ) : (
                          translate(locale, 'xwhmMonitoring.dashboard.noScheduledRunRecorded')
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

                  {data.certificates !== null && data.certificates > 0 && (
                    <div className="text-[13px] leading-[20px] text-text-2">
                      {translate(locale, 'xwhmMonitoring.dashboard.countTlsCertificatesTracked', { count: formatNumber(data.certificates, locale) })}
                      {' · '}
                      <Button variant="ghost" size="sm" onClick={() => navigate('/whm/ssl')}>
                        {translate(locale, 'xwhmMonitoring.dashboard.viewSslTls')}
                      </Button>
                    </div>
                  )}
                </CardBody>
              </Card>
            </Column>

            <Card>
              <CardHeader
                title={translate(locale, 'xwhmMonitoring.dashboard.recentAuditLog')}
                actions={
                  <Button variant="ghost" size="sm" onClick={() => navigate('/whm/audit')}>
                    {translate(locale, 'xwhmMonitoring.dashboard.viewAll')}
                  </Button>
                }
              />
              <CardBody>
                {data.recentAudit.length === 0 ? (
                  <EmptyState
                    title={translate(locale, 'xwhmMonitoring.dashboard.noRecentAuditEvents')}
                    description={translate(locale, 'xwhmMonitoring.dashboard.administrativeActionsAppearHere')}
                  />
                ) : (
                  <div className="space-y-2">
                    {data.recentAudit.slice(0, 6).map((entry) => (
                      <div
                        key={String(entry.id)}
                        className="rounded-control border border-line bg-subtle px-3 py-2 grid min-w-0 grid-cols-[minmax(0,1fr)_auto] items-center gap-2"
                      >
                        <div className="min-w-0 flex-1">
                          <div className="text-[13px] leading-[20px] font-medium text-text wrap-anywhere">
                            {entry.label}
                          </div>
                          <div className="text-[12px] leading-[18px] text-muted wrap-anywhere" data-ds-ts="true">
                            <Bdi>{entry.actor}</Bdi> · <Bdi>{entry.target}</Bdi> · <Bdi>{formatDateTime(entry.at, locale)}</Bdi>
                          </div>
                        </div>
                        <StatusBadge
                          tone={entry.outcome === 'ok' ? 'ok' : entry.outcome === 'denied' ? 'warn' : 'bad'}
                          label={stateLabel(locale, entry.outcome)}
                        />
                      </div>
                    ))}
                  </div>
                )}
              </CardBody>
            </Card>
          </Columns>
        </>
      ) : null}
    </div>
  )
}
