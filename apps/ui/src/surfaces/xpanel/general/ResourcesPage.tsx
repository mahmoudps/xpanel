import { FolderSearch, RefreshCw } from 'lucide-react'
import { useCallback, useEffect, useMemo, useState } from 'react'
import { Link } from 'react-router'
import { Bdi } from '../../../components/Bdi.tsx'
import { Button } from '../../../components/Button.tsx'
import { Card, CardBody, CardHeader } from '../../../components/Card.tsx'
import { DataTable, type DataTableColumn } from '../../../components/DataTable.tsx'
import { ErrorState } from '../../../components/ErrorState.tsx'
import { LiveReadState } from '../../../components/LiveReadState.tsx'
import { PageHeader } from '../../../components/PageHeader.tsx'
import { Skeleton, TableSkeleton } from '../../../components/Skeleton.tsx'
import { StatStrip, type StatItem } from '../../../components/StatStrip.tsx'
import { StatusBadge } from '../../../components/StatusBadge.tsx'
import { Tabs } from '../../../components/Tabs.tsx'
import { ApiError, apiGet } from '../../../lib/api-client.ts'
import { useAuth } from '../../../lib/auth-context.tsx'
import { formatBytes, formatDateTime, formatNumber, formatPercent, formatRate } from '../../../lib/formatters.ts'
import { translate, useI18n } from '../../../lib/i18n.tsx'
import { useLiveResource } from '../../../lib/live-resource.ts'
import { findRouteMatch } from '../../manifests.ts'
import {
  buildBreadcrumbs,
  computeQuotaPercent,
  extractErrorMessage,
  formatLimitValue,
  formatMibLimit,
  QuotaMeter,
  type AccountHomePayload,
  type AccountUsageObservation,
  type PlanCaps,
  type PlanResources,
  type WorkspacePageProps,
} from './shared.tsx'
import './messages.ts'

interface LiveResourcesSnapshot {
  readonly observedAt: string
  readonly state: 'read' | 'unavailable'
  readonly account: {
    readonly username: string
    readonly primaryDomain: string
    readonly configuredSlice: string
  }
  readonly plan: {
    readonly name: string
    readonly resources: PlanResources
    readonly caps: PlanCaps
  } | null
  readonly usage: AccountUsageObservation | null
  readonly limits: readonly LiveLimitRow[] | null
  readonly counts: {
    readonly addonDomains: number
    readonly mailboxes: number
    readonly mariadbDatabases: number
  }
}

/** One resource of the account: the plan's limit, the one the kernel holds and the use now. */
interface LiveLimitRow {
  readonly id: 'cpu' | 'memory' | 'processes' | 'io-read-bps' | 'io-write-bps' | 'io-read-iops' | 'io-write-iops' | 'disk'
  readonly enforcement: 'match' | 'drift' | 'unavailable'
  readonly usage: number | null
}

interface FolderUsageRow {
  readonly path: string
  readonly sizeBytes: number
  readonly sharePercent: number
  readonly itemCount: number
}

interface FolderUsageResponse {
  readonly observedAt: string
  readonly state: 'read' | 'unavailable'
  readonly totalBytes: number | null
  readonly truncated: boolean
  readonly folders: readonly FolderUsageRow[]
}

interface ResourceTableRow {
  readonly id: string
  readonly group: string
  readonly name: string
  readonly planLimit: string
  readonly currentReading: string
  readonly readState: 'verified' | 'host-gated' | 'unavailable'
}

export function ResourcesPage({ surface, section, page }: WorkspacePageProps) {
  const { locale, t, tPage, tSection } = useI18n()

  const { canAccessPage } = useAuth()
  const manager = findRouteMatch(surface, '/files/manager')
  const { data, loading, stale, error: loadError, reload } = useLiveResource(async (signal) => {
    const [homeRes, liveRes] = await Promise.all([
      apiGet<AccountHomePayload>('/api/account/home', { signal }),
      apiGet<LiveResourcesSnapshot>('/api/account/resources/live', { signal }).catch((error: unknown) => {
        if (signal.aborted) throw error
        return error instanceof ApiError && error.hostGated ? 'host-gated' as const : null
      }),
    ])
    return { home: homeRes, live: liveRes }
  })
  const home = stale ? null : data?.home ?? null
  const live = stale || data?.live === 'host-gated' ? null : data?.live ?? null
  const error = stale ? { message: t('states.stale'), unknownOutcome: false }
    : loadError ? extractErrorMessage(loadError, locale) : null
  const [refreshing, setRefreshing] = useState(false)
  const loadResources = async () => {
    setRefreshing(true)
    await reload()
    setRefreshing(false)
  }

  const [folders, setFolders] = useState<FolderUsageResponse | null>(null)
  const [foldersLoading, setFoldersLoading] = useState(false)
  const [foldersError, setFoldersError] = useState<string | null>(null)
  const [activeTab, setActiveTab] = useState('meters')

  const pageTitle = tPage(surface, page.id, page.name)
  const sectionTitle = tSection(surface, section.id, section.name)
  const breadcrumbs = useMemo(
    () => buildBreadcrumbs(surface, sectionTitle, pageTitle, page.route),
    [surface, sectionTitle, pageTitle, page.route],
  )

  const loadFolders = useCallback(async () => {
    setFoldersLoading(true)
    setFoldersError(null)
    try {
      const res = await apiGet<FolderUsageResponse>('/api/account/resources/folders')
      if (!res || !['read', 'unavailable'].includes(res.state) || (res.state === 'read' && !Array.isArray(res.folders))) {
        throw new Error(t('states.errorDefaultBody'))
      }
      setFolders(res)
    } catch (err) {
      setFoldersError(extractErrorMessage(err, locale).message)
    } finally {
      setFoldersLoading(false)
    }
  }, [locale, t])

  useEffect(() => {
    if (activeTab === 'folders' && folders === null && !foldersLoading && !foldersError) {
      void loadFolders()
    }
  }, [activeTab, folders, foldersError, foldersLoading, loadFolders])

  const planResources = live?.plan?.resources ?? home?.plan.resources
  const planCaps = live?.plan?.caps ?? home?.plan.caps
  const usage = live?.usage ?? home?.usage ?? null

  const addonCount = live?.counts.addonDomains ?? (home?.domains.filter(d => d.kind === 'addon').length ?? 0)
  const mailboxCount = live?.counts.mailboxes ?? (home?.serviceUsers.filter(u => u.services.email).length ?? 0)
  const dbCount = live?.counts.mariadbDatabases ?? (home?.databases.filter(db => db.engine === 'mariadb' && db.trashedAt === null).length ?? 0)

  const diskLimitBytes = typeof planResources?.diskMb === 'number' ? planResources.diskMb * 1024 * 1024 : undefined
  const memoryLimitBytes = typeof planResources?.memoryMb === 'number' ? planResources.memoryMb * 1024 * 1024 : undefined
  const bandwidthLimitBytes = typeof planResources?.bandwidthMbMonth === 'number' ? planResources.bandwidthMbMonth * 1024 * 1024 : undefined

  const missingState = live || data?.live === 'host-gated' ? 'host-gated' : 'unavailable'
  const limitRow = (id: LiveLimitRow['id']) => live?.limits?.find(row => row.id === id)
  const cpuUsage = limitRow('cpu')?.usage
  const ioRead = limitRow('io-read-bps')
  const ioWrite = limitRow('io-write-bps')
  const ioEnforced = ioRead?.enforcement === 'match' && ioWrite?.enforcement === 'match'
    ? true
    : ioRead?.enforcement === 'drift' || ioWrite?.enforcement === 'drift' ? false : null
  const missingLabel = missingState === 'host-gated' ? t('states.hostGated') : t('common.unavailable')
  const stats = useMemo<StatItem[]>(() => {
    const diskBytes = usage?.diskBytes
    const memBytes = usage?.memoryBytes
    const procs = usage?.processCount

    return [
      {
        id: 'cpu',
        label: translate(locale, 'xpanelGeneral.resources.processor'),
        value: typeof cpuUsage === 'number' ? formatPercent(cpuUsage, locale, 1) : t('common.unavailable'),
        helper: (
          <span>
            {translate(locale, 'xpanelGeneral.common.cap')}: {formatLimitValue(planResources?.cpuPercent, locale, '%')}
          </span>
        ),
        badge: typeof cpuUsage === 'number'
          ? { tone: 'ok', label: t('states.verified') }
          : { tone: 'neutral', label: missingLabel },
      },
      {
        id: 'memory',
        label: translate(locale, 'xpanelGeneral.common.memory'),
        value: typeof memBytes === 'number' ? formatBytes(memBytes, locale) : t('common.unavailable'),
        helper: (
          <span>
            {translate(locale, 'xpanelGeneral.common.cap')}: {formatMibLimit(planResources?.memoryMb, locale)}
          </span>
        ),
        badge: typeof memBytes === 'number'
          ? { tone: 'ok', label: t('states.verified') }
          : { tone: 'neutral', label: missingLabel },
      },
      {
        id: 'disk',
        label: translate(locale, 'xpanelGeneral.resources.diskUsage'),
        value: typeof diskBytes === 'number' ? formatBytes(diskBytes, locale) : t('common.unavailable'),
        helper: (
          <span>
            {translate(locale, 'xpanelGeneral.resources.quota')}: {formatMibLimit(planResources?.diskMb, locale)}
          </span>
        ),
        badge: typeof diskBytes === 'number'
          ? { tone: 'ok', label: t('states.verified') }
          : { tone: 'neutral', label: missingLabel },
      },
      {
        id: 'processes',
        label: translate(locale, 'xpanelGeneral.resources.processes'),
        value: typeof procs === 'number' ? formatNumber(procs, locale) : t('common.unavailable'),
        helper: (
          <span>
            {translate(locale, 'xpanelGeneral.resources.max')}: {formatLimitValue(planResources?.maxProcesses, locale)}
          </span>
        ),
        badge: typeof procs === 'number'
          ? { tone: 'ok', label: t('states.verified') }
          : { tone: 'neutral', label: missingLabel },
      },
    ]
  }, [cpuUsage, locale, missingLabel, planResources, t, usage])

  const limitRows = useMemo<ResourceTableRow[]>(() => {
    const sliceGroup = translate(locale, 'xpanelGeneral.resources.cgroupSliceLimits')
    const capGroup = translate(locale, 'xpanelGeneral.resources.accountCapacities')

    const mState = (measured: boolean) => measured ? 'verified' : missingState
    const bwUsed = usage?.bandwidthMonth?.totalBytes

    return [
      {
        id: 'disk',
        group: sliceGroup,
        name: translate(locale, 'xpanelGeneral.common.diskSpace'),
        planLimit: formatMibLimit(planResources?.diskMb, locale),
        currentReading: typeof usage?.diskBytes === 'number' ? formatBytes(usage.diskBytes, locale) : t('common.unavailable'),
        readState: mState(typeof usage?.diskBytes === 'number'),
      },
      {
        id: 'bandwidth',
        group: sliceGroup,
        name: translate(locale, 'xpanelGeneral.common.monthlyBandwidth'),
        planLimit: formatMibLimit(planResources?.bandwidthMbMonth, locale),
        currentReading: typeof bwUsed === 'number' ? formatBytes(bwUsed, locale) : translate(locale, 'xpanelGeneral.common.unmeasured'),
        readState: mState(typeof bwUsed === 'number'),
      },
      {
        id: 'memory',
        group: sliceGroup,
        name: translate(locale, 'xpanelGeneral.common.memory'),
        planLimit: formatMibLimit(planResources?.memoryMb, locale),
        currentReading: typeof usage?.memoryBytes === 'number' ? formatBytes(usage.memoryBytes, locale) : t('common.unavailable'),
        readState: mState(typeof usage?.memoryBytes === 'number'),
      },
      {
        id: 'processes',
        group: sliceGroup,
        name: translate(locale, 'xpanelGeneral.resources.processes'),
        planLimit: formatLimitValue(planResources?.maxProcesses, locale),
        currentReading: typeof usage?.processCount === 'number' ? formatNumber(usage.processCount, locale) : t('common.unavailable'),
        readState: mState(typeof usage?.processCount === 'number'),
      },
      {
        id: 'cpu',
        group: sliceGroup,
        name: translate(locale, 'xpanelGeneral.resources.cpuQuota'),
        planLimit: formatLimitValue(planResources?.cpuPercent, locale, '%'),
        currentReading: typeof cpuUsage === 'number' ? formatPercent(cpuUsage, locale, 1) : t('common.unavailable'),
        readState: mState(typeof cpuUsage === 'number'),
      },
      {
        id: 'io-read',
        group: sliceGroup,
        name: translate(locale, 'xpanelGeneral.resources.diskReadCap'),
        planLimit: typeof planResources?.ioReadBps === 'number'
          ? formatRate(planResources.ioReadBps, locale)
          : formatLimitValue(planResources?.ioReadBps, locale),
        currentReading: typeof ioRead?.usage === 'number' ? formatRate(ioRead.usage, locale) : t('common.unavailable'),
        readState: mState(typeof ioRead?.usage === 'number'),
      },
      {
        id: 'io-write',
        group: sliceGroup,
        name: translate(locale, 'xpanelGeneral.resources.diskWriteCap'),
        planLimit: typeof planResources?.ioWriteBps === 'number'
          ? formatRate(planResources.ioWriteBps, locale)
          : formatLimitValue(planResources?.ioWriteBps, locale),
        currentReading: typeof ioWrite?.usage === 'number' ? formatRate(ioWrite.usage, locale) : t('common.unavailable'),
        readState: mState(typeof ioWrite?.usage === 'number'),
      },
      {
        id: 'addon-domains',
        group: capGroup,
        name: translate(locale, 'xpanelGeneral.common.addonDomains'),
        planLimit: formatLimitValue(planCaps?.addonDomains, locale),
        currentReading: formatNumber(addonCount, locale),
        readState: 'verified',
      },
      {
        id: 'mailboxes',
        group: capGroup,
        name: translate(locale, 'xpanelGeneral.common.mailboxes'),
        planLimit: formatLimitValue(planCaps?.mailboxes, locale),
        currentReading: formatNumber(mailboxCount, locale),
        readState: 'verified',
      },
      {
        id: 'databases',
        group: capGroup,
        name: translate(locale, 'xpanelGeneral.resources.mariadbDatabases'),
        planLimit: formatLimitValue(planCaps?.databases, locale),
        currentReading: formatNumber(dbCount, locale),
        readState: 'verified',
      },
    ]
  }, [addonCount, cpuUsage, dbCount, ioRead, ioWrite, live, locale, mailboxCount, missingState, planCaps, planResources, t, usage])

  const limitColumns = useMemo<DataTableColumn<ResourceTableRow>[]>(() => [
    {
      id: 'name',
      header: translate(locale, 'xpanelGeneral.resources.resource'),
      sortValue: row => row.name,
      mobileRole: 'primary',
      cell: row => (
        <div>
          <span className="font-medium text-text">{row.name}</span>
          <p className="text-[12px] leading-[18px] text-muted">{row.group}</p>
        </div>
      ),
    },
    {
      id: 'planLimit',
      header: translate(locale, 'xpanelGeneral.resources.planLimit'),
      sortValue: row => row.planLimit,
      mobileRole: 'secondary',
      cell: row => (
        <span className="font-mono text-[13px] leading-[20px] tabular-nums">
          <Bdi>{row.planLimit}</Bdi>
        </span>
      ),
    },
    {
      id: 'currentReading',
      header: translate(locale, 'xpanelGeneral.resources.currentReading'),
      sortValue: row => row.currentReading,
      mobileRole: 'metric',
      cell: row => (
        <span className="font-mono text-[13px] leading-[20px] font-semibold text-text tabular-nums">
          <Bdi>{row.currentReading}</Bdi>
        </span>
      ),
    },
    {
      id: 'state',
      header: translate(locale, 'xpanelGeneral.resources.readingState'),
      cell: row => <LiveReadState state={row.readState} />,
    },
  ], [locale])

  const folderColumns = useMemo<DataTableColumn<FolderUsageRow>[]>(() => [
    {
      id: 'path',
      header: translate(locale, 'xpanelGeneral.resources.folderPath'),
      sortValue: row => row.path,
      mobileRole: 'primary',
      cell: row => (
        <span className="font-mono text-[13px] leading-(--ds-lh-13) text-text wrap-anywhere">
          <Bdi>{row.path}</Bdi>
        </span>
      ),
    },
    {
      id: 'items',
      header: translate(locale, 'xpanelGeneral.resources.items'),
      numeric: true,
      sortValue: row => row.itemCount,
      mobileRole: 'secondary',
      cell: row => <Bdi>{formatNumber(row.itemCount, locale)}</Bdi>,
    },
    {
      id: 'size',
      header: translate(locale, 'xpanelGeneral.resources.size'),
      numeric: true,
      sortValue: row => row.sizeBytes,
      mobileRole: 'metric',
      cell: row => <span className="font-semibold tabular-nums"><Bdi>{formatBytes(row.sizeBytes, locale)}</Bdi></span>,
    },
    {
      id: 'share',
      header: translate(locale, 'xpanelGeneral.resources.share'),
      numeric: true,
      sortValue: row => row.sharePercent,
      cell: row => <Bdi>{formatPercent(row.sharePercent, locale, 1)}</Bdi>,
    },
  ], [locale])

  const headerCapability = error ? 'unavailable' : live?.state === 'read' && live.usage ? 'verified'
    : data?.live === 'host-gated' || live?.state === 'unavailable' ? 'host-gated' : 'unavailable'

  return (
    <div className="space-y-6">
      <PageHeader
        title={pageTitle}
        breadcrumbs={breadcrumbs}
        statusPill={!loading && <LiveReadState state={headerCapability} />}
        primaryAction={{
          label: refreshing ? translate(locale, 'xpanelGeneral.common.refreshing') : t('common.refresh'),
          icon: <RefreshCw className={refreshing ? 'size-4 motion-safe:animate-spin' : 'size-4'} aria-hidden="true" />,
          disabled: refreshing || loading,
          onClick: () => { void loadResources() },
        }}
      />

      {loading && !home && !live ? (
        <div className="space-y-6" aria-busy="true">
          <div className="grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-4 gap-4">
            <Skeleton heightClass="h-28" />
            <Skeleton heightClass="h-28" />
            <Skeleton heightClass="h-28" />
            <Skeleton heightClass="h-28" />
          </div>
          <TableSkeleton rows={6} columns={4} />
        </div>
      ) : error && !home ? (
        <ErrorState
          message={error.message}
          unknownOutcome={error.unknownOutcome}
          onRetry={reload}
        />
      ) : (
        <>
          <StatStrip items={stats} />

          <Tabs
            value={activeTab}
            onValueChange={setActiveTab}
            items={[
              {
                value: 'meters',
                label: translate(locale, 'xpanelGeneral.resources.liveMetersSlice'),
                content: (
                  // Stacked full-width cards: the meters and the isolation facts differ too much in height to sit side by side.
                  <div className="space-y-6">
                    <Card>
                      <CardHeader
                        title={translate(locale, 'xpanelGeneral.resources.quotaMeters')}
                        subtitle={live?.plan?.name ?? home?.plan.name}
                        actions={<LiveReadState state={usage ? 'verified' : missingState} />}
                      />
                      <CardBody className="grid gap-x-6 gap-y-4 sm:grid-cols-2 lg:grid-cols-3">
                        <QuotaMeter
                          label={translate(locale, 'xpanelGeneral.common.diskSpace')}
                          usedLabel={typeof usage?.diskBytes === 'number' ? formatBytes(usage.diskBytes, locale) : t('common.unavailable')}
                          limitLabel={formatMibLimit(planResources?.diskMb, locale)}
                          percent={computeQuotaPercent(usage?.diskBytes, diskLimitBytes)}
                          locale={locale}
                          badge={<LiveReadState state={typeof usage?.diskBytes === 'number' ? 'verified' : missingState} />}
                        />
                        <QuotaMeter
                          label={translate(locale, 'xpanelGeneral.common.memory')}
                          usedLabel={typeof usage?.memoryBytes === 'number' ? formatBytes(usage.memoryBytes, locale) : t('common.unavailable')}
                          limitLabel={formatMibLimit(planResources?.memoryMb, locale)}
                          percent={computeQuotaPercent(usage?.memoryBytes, memoryLimitBytes)}
                          locale={locale}
                          badge={<LiveReadState state={typeof usage?.memoryBytes === 'number' ? 'verified' : missingState} />}
                        />
                        <QuotaMeter
                          label={translate(locale, 'xpanelGeneral.common.monthlyBandwidth')}
                          usedLabel={typeof usage?.bandwidthMonth?.totalBytes === 'number' ? formatBytes(usage.bandwidthMonth.totalBytes, locale) : translate(locale, 'xpanelGeneral.common.unmeasured')}
                          limitLabel={formatMibLimit(planResources?.bandwidthMbMonth, locale)}
                          percent={computeQuotaPercent(usage?.bandwidthMonth?.totalBytes, bandwidthLimitBytes)}
                          locale={locale}
                          badge={<LiveReadState state={typeof usage?.bandwidthMonth?.totalBytes === 'number' ? 'verified' : missingState} />}
                        />
                        <QuotaMeter
                          label={translate(locale, 'xpanelGeneral.resources.processes')}
                          usedLabel={typeof usage?.processCount === 'number' ? formatNumber(usage.processCount, locale) : t('common.unavailable')}
                          limitLabel={formatLimitValue(planResources?.maxProcesses, locale)}
                          percent={computeQuotaPercent(usage?.processCount, planResources?.maxProcesses)}
                          locale={locale}
                          badge={<LiveReadState state={typeof usage?.processCount === 'number' ? 'verified' : missingState} />}
                        />
                        <QuotaMeter
                          label={translate(locale, 'xpanelGeneral.common.addonDomains')}
                          usedLabel={formatNumber(addonCount, locale)}
                          limitLabel={formatLimitValue(planCaps?.addonDomains, locale)}
                          percent={computeQuotaPercent(addonCount, planCaps?.addonDomains)}
                          locale={locale}
                        />
                        <QuotaMeter
                          label={translate(locale, 'xpanelGeneral.common.mailboxes')}
                          usedLabel={formatNumber(mailboxCount, locale)}
                          limitLabel={formatLimitValue(planCaps?.mailboxes, locale)}
                          percent={computeQuotaPercent(mailboxCount, planCaps?.mailboxes)}
                          locale={locale}
                        />
                        <QuotaMeter
                          label={translate(locale, 'xpanelGeneral.resources.mariadbDatabases')}
                          usedLabel={formatNumber(dbCount, locale)}
                          limitLabel={formatLimitValue(planCaps?.databases, locale)}
                          percent={computeQuotaPercent(dbCount, planCaps?.databases)}
                          locale={locale}
                        />
                      </CardBody>
                    </Card>

                    <Card>
                      <CardHeader title={translate(locale, 'xpanelGeneral.resources.isolationTelemetry')} />
                      <CardBody>
                        <dl className="grid min-w-0 grid-cols-2 lg:grid-cols-4 gap-4 wrap-anywhere">
                          <div>
                            <dt className="text-[12px] leading-[18px] text-muted">{translate(locale, 'xpanelGeneral.resources.configuredCgroupSlice')}</dt>
                            <dd className="mt-2 text-[14px] leading-(--ds-lh-14) text-text">
                              {live?.account.configuredSlice ? <Bdi className="font-mono">{live.account.configuredSlice}</Bdi> : t('common.unavailable')}
                            </dd>
                          </div>
                          <div>
                            <dt className="text-[12px] leading-[18px] text-muted">{translate(locale, 'xpanelGeneral.common.defaultPhp')}</dt>
                            <dd className="mt-2 text-[14px] leading-(--ds-lh-14) text-text">
                              {usage?.phpVersion ? <Bdi className="font-mono">{usage.phpVersion}</Bdi> : t('common.unavailable')}
                            </dd>
                          </div>
                          <div>
                            <dt className="text-[12px] leading-[18px] text-muted">{translate(locale, 'xpanelGeneral.resources.ioCapEnforcement')}</dt>
                            <dd className="mt-2">
                              <StatusBadge
                                tone={ioEnforced === true ? 'ok' : ioEnforced === false ? 'warn' : 'neutral'}
                                label={
                                  ioEnforced === true
                                    ? translate(locale, 'xpanelGeneral.resources.verified')
                                    : ioEnforced === false
                                      ? translate(locale, 'xpanelGeneral.resources.mismatch')
                                      : t('common.unknown')
                                }
                              />
                            </dd>
                          </div>
                          <div>
                            <dt className="text-[12px] leading-[18px] text-muted">{translate(locale, 'xpanelGeneral.resources.observed')}</dt>
                            <dd className="mt-2 text-[13px] leading-(--ds-lh-13) text-text-2 tabular-nums">
                              {live?.observedAt ? <Bdi>{formatDateTime(live.observedAt, locale)}</Bdi> : '—'}
                            </dd>
                          </div>
                        </dl>
                      </CardBody>
                    </Card>
                  </div>
                ),
              },
              {
                value: 'limits',
                label: translate(locale, 'xpanelGeneral.resources.planLimitsTable'),
                content: (
                  <DataTable
                    rows={limitRows}
                    columns={limitColumns}
                    getRowId={row => row.id}
                    getRowLabel={row => row.name}
                    searchable
                    searchPlaceholder={translate(locale, 'xpanelGeneral.resources.filterResources')}
                    searchMatcher={(row, q) => row.name.toLowerCase().includes(q) || row.group.toLowerCase().includes(q)}
                    pageSize={25}
                  />
                ),
              },
              {
                value: 'folders',
                label: translate(locale, 'xpanelGeneral.resources.diskUsageFolder'),
                content: (
                  <div className="space-y-4">
                    {foldersLoading || (!folders && !foldersError) ? (
                      <TableSkeleton rows={5} columns={4} />
                    ) : foldersError ? (
                      <ErrorState message={foldersError} onRetry={loadFolders} />
                    ) : folders?.state !== 'read' ? (
                      <ErrorState hostGated message={translate(locale, 'xpanelGeneral.resources.noFolderBreakdownAvailable')} />
                    ) : (
                      <DataTable
                        rows={folders?.folders ?? []}
                        columns={folderColumns}
                        getRowId={row => row.path}
                        getRowLabel={row => row.path}
                        searchable={folders.folders.length > 1}
                        searchPlaceholder={translate(locale, 'xpanelGeneral.resources.filterFolders')}
                        searchMatcher={(row, q) => row.path.toLowerCase().includes(q)}
                        pageSize={25}
                        toolbarExtra={
                          <div className="flex flex-wrap items-center gap-2">
                            {folders.truncated ? (
                              <StatusBadge tone="warn" label={t('states.partialDataTitle')} />
                            ) : folders.totalBytes !== null && folders.totalBytes !== undefined && (
                              <span className="text-[13px] leading-[20px] text-text-2 tabular-nums">
                                {translate(locale, 'xpanelGeneral.resources.total')}: <Bdi>{formatBytes(folders.totalBytes, locale)}</Bdi>
                              </span>
                            )}
                            <Button
                              variant="secondary"
                              size="sm"
                              leadingIcon={<FolderSearch className="size-4" aria-hidden="true" />}
                              onClick={() => { void loadFolders() }}
                              disabled={foldersLoading}
                            >
                              {translate(locale, 'xpanelGeneral.resources.scanFolders')}
                            </Button>
                            {manager && canAccessPage(manager.page) && <Link to="/files/manager" className="ds-btn ds-btn--ghost ds-btn--sm">
                              {translate(locale, 'xpanelGeneral.common.fileManager')}
                            </Link>}
                          </div>
                        }
                        emptyTitle={translate(locale, 'xpanelGeneral.resources.noFolderBreakdownAvailable')}
                        emptyDescription={translate(locale, 'xpanelGeneral.resources.runFolderScanInspectDisk')}
                      />
                    )}
                  </div>
                ),
              },
            ]}
          />
        </>
      )}
    </div>
  )
}

export default ResourcesPage
