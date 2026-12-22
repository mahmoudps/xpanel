import { RefreshCw } from 'lucide-react'
import { useMemo, useState } from 'react'
import { Card, CardBody, CardHeader } from '../../../components/Card.tsx'
import { ConfirmDialog } from '../../../components/ConfirmDialog.tsx'
import { DataTable, type DataTableColumn } from '../../../components/DataTable.tsx'
import { LiveReadState } from '../../../components/LiveReadState.tsx'
import { PageHeader } from '../../../components/PageHeader.tsx'
import { Skeleton } from '../../../components/Skeleton.tsx'
import { StatusBadge } from '../../../components/StatusBadge.tsx'
import { useToast } from '../../../components/Toast.tsx'
import { Wizard } from '../../../components/Wizard.tsx'
import { apiGet, apiPost } from '../../../lib/api-client.ts'
import { useLiveResource } from '../../../lib/live-resource.ts'
import { formatNumber } from '../../../lib/formatters.ts'
import { DbServicePanel } from './db-service-panel.tsx'
import {
  ApiErrorBanner,
  FactGrid,
  JobReceiptBanner,
  parseActionFailure,
  parseApiFailure,
  ServiceStateBadge,
  Tech,
  TimestampCell,
  useWhmPageMeta,
  type ParsedApiFailure,
  type WorkspacePageProps,
} from './shared.tsx'
import { translate } from '../../../lib/i18n.tsx'
import './messages.ts'

interface UpgradePackageRow {
  readonly name: string
  readonly current: string | null
  readonly candidate: string
  readonly origin: string
  readonly security: boolean
  readonly kernel: boolean
  readonly held: boolean
  readonly newInstall: boolean
}

interface DbUpgradePayload {
  readonly state: 'read' | 'unavailable'
  readonly reason: string | null
  readonly observedAt: string
  readonly revision: string | null
  readonly family: 'debian' | 'rhel' | null
  readonly installed: { readonly name: string; readonly version: string } | null
  readonly running: string | null
  readonly unit: { readonly unit: string; readonly active: string } | null
  readonly packages: readonly UpgradePackageRow[]
  readonly blocked: readonly string[]
  readonly backupDirectory: string
  readonly canApply: boolean
}

export function DatabaseUpgradePage(props: WorkspacePageProps) {
  const { locale, pageTitle, breadcrumbs } = useWhmPageMeta(props)
  const { pushToast } = useToast()

  const [busy, setBusy] = useState(false)
  const [actionError, setError] = useState<ParsedApiFailure | null>(null)
  const [confirmOpen, setConfirmOpen] = useState(false)
  const [jobReceipt, setJobReceipt] = useState<{ id: string; referenceCode?: string | null } | null>(null)

  const { data, loading, error: loadError, reload } = useLiveResource(
    (signal) => apiGet<DbUpgradePayload>('/api/server/databases/upgrade', { signal }),
    { topics: ['state', 'job', 'host:services'] },
  )
  const error = actionError ?? (loadError ? parseApiFailure(loadError, locale) : null)
  const load = async () => {
    setError(null)
    await reload()
  }

  const submitUpgrade = async () => {
    if (!data?.revision) return
    setBusy(true)
    setError(null)
    try {
      const res = await apiPost<{ job: { id: string; referenceCode?: string | null } }>(
        '/api/server/databases/upgrade/apply',
        {
          expectedRevision: data.revision,
        },
      )
      setJobReceipt(res.job)
      pushToast({
        title: translate(locale, 'xwhmSoftware.dbEngine.mariadbUpgradeJobSubmitted'),
        tone: 'ok',
      })
    } catch (err) {
      setError(parseActionFailure(err, locale, translate(locale, 'xwhmSoftware.dbEngine.startUpgrade')))
    } finally {
      setBusy(false)
    }
  }

  const columns = useMemo<DataTableColumn<UpgradePackageRow>[]>(() => [
    {
      id: 'name',
      header: translate(locale, 'xwhmSoftware.common.package'),
      cell: r => <Tech>{r.name}</Tech>,
      sortValue: r => r.name,
      mobileRole: 'primary',
    },
    {
      id: 'current',
      header: translate(locale, 'xwhmSoftware.common.installed'),
      cell: r => (r.current ? <Tech>{r.current}</Tech> : <span className="text-muted">—</span>),
      mobileRole: 'secondary',
    },
    {
      id: 'candidate',
      header: translate(locale, 'xwhmSoftware.dbEngine.available'),
      cell: r => <Tech>{r.candidate}</Tech>,
      mobileRole: 'metric',
    },
    {
      id: 'origin',
      header: translate(locale, 'xwhmSoftware.common.origin'),
      cell: r => r.origin || <span className="text-muted">—</span>,
    },
    {
      id: 'security',
      header: translate(locale, 'xwhmSoftware.common.security'),
      cell: r =>
        r.security ? (
          <StatusBadge tone="warn" label={translate(locale, 'xwhmSoftware.common.security')} />
        ) : (
          <span className="text-muted">{translate(locale, 'xwhmSoftware.common.regular')}</span>
        ),
    },
  ], [locale])

  const ready = Boolean(data?.canApply) && !jobReceipt

  return (
    <div className="space-y-6">
      <PageHeader
        title={pageTitle}
        breadcrumbs={breadcrumbs}
        statusPill={
          <LiveReadState state={data?.state === 'read' ? 'verified' : 'host-gated'} />
        }
        primaryAction={{
          label: translate(locale, 'xwhmSoftware.dbEngine.refreshPlan'),
          icon: <RefreshCw className="size-4" />,
          disabled: loading || busy,
          onClick: () => void load(),
        }}
      />

      <ApiErrorBanner error={error} onRetry={() => void load()} locale={locale} />
      {jobReceipt && (
        <JobReceiptBanner
          jobId={jobReceipt.id}
          referenceCode={jobReceipt.referenceCode}
          message={translate(locale, 'xwhmSoftware.dbEngine.upgradeJobSubmittedCompletionRequires')}
          locale={locale}
        />
      )}

      {loading && !data ? (
        <Card>
          <Skeleton heightClass="h-48" />
        </Card>
      ) : (
        <Wizard
          submitLabel={translate(locale, 'xwhmSoftware.dbEngine.startUpgrade')}
          submitting={busy}
          submitDisabled={!ready}
          onSubmit={() => setConfirmOpen(true)}
          summaryItems={[
            {
              label: translate(locale, 'xwhmSoftware.dbEngine.installedPackage'),
              value: data?.installed ? <Tech>{`${data.installed.name} ${data.installed.version}`}</Tech> : '—',
            },
            {
              label: translate(locale, 'xwhmSoftware.dbEngine.runningVersion'),
              value: data?.running ? <Tech>{data.running}</Tech> : '—',
            },
            {
              label: translate(locale, 'xwhmSoftware.dbEngine.pendingPackages'),
              value: formatNumber(data?.packages.length ?? 0, locale),
            },
            {
              label: translate(locale, 'xwhmSoftware.dbEngine.backupPath'),
              value: <Tech>{data?.backupDirectory ?? '/var/backups/xpanel/mariadb-upgrade'}</Tech>,
            },
          ]}
          dryRunPlan={[
            translate(locale, 'xwhmSoftware.dbEngine.runFullLogicalBackupBefore'),
            translate(locale, 'xwhmSoftware.dbEngine.applyReviewedMariadbRepositoryPackage'),
            translate(locale, 'xwhmSoftware.dbEngine.verifyServiceRestartDatabaseResponsiveness'),
          ]}
          steps={[
            {
              id: 'review',
              title: translate(locale, 'xwhmSoftware.dbEngine.reviewInstalledServer'),
              content: (
                <div className="space-y-4">
                  <FactGrid
                    columns={3}
                    items={[
                      {
                        id: 'installed',
                        label: translate(locale, 'xwhmSoftware.dbEngine.installedPackage'),
                        value: data?.installed ? `${data.installed.name} ${data.installed.version}` : '—',
                        technical: Boolean(data?.installed),
                      },
                      {
                        id: 'unit',
                        label: translate(locale, 'xwhmSoftware.dbEngine.serviceUnit'),
                        value: data?.unit ? <ServiceStateBadge state={data.unit.active} locale={locale} /> : '—',
                      },
                      {
                        id: 'observedAt',
                        label: translate(locale, 'xwhmSoftware.common.observed'),
                        value: <TimestampCell value={data?.observedAt} locale={locale} />,
                      },
                    ]}
                  />
                  {data && data.blocked.length > 0 && (
                    <div className="rounded-control border border-warn-line bg-warn-soft p-3 text-[13px] text-text">
                      {translate(locale, 'xwhmSoftware.dbEngine.blockedHeldPackagesNames', {
                        names: data.blocked.join(', '),
                      })}
                    </div>
                  )}
                  <DataTable
                    rows={data?.packages ?? []}
                    columns={columns}
                    getRowId={r => r.name}
                    getRowLabel={r => r.name}
                    searchable={false}
                    emptyTitle={translate(locale, 'xwhmSoftware.dbEngine.noPendingUpgrades')}
                    emptyDescription={translate(locale, 'xwhmSoftware.dbEngine.mariadbUpDateConfiguredRepositories')}
                  />
                </div>
              ),
            },
            {
              id: 'backup',
              title: translate(locale, 'xwhmSoftware.dbEngine.backupPolicy'),
              content: (
                <div className="space-y-4">
                  <p className="text-[14px] leading-[22px] text-text-2">
                    {translate(locale, 'xwhmSoftware.dbEngine.completeLogicalBackupCapturedBefore')}
                  </p>
                  <FactGrid
                    columns={2}
                    items={[
                      {
                        id: 'dir',
                        label: translate(locale, 'xwhmSoftware.dbEngine.backupDirectory'),
                        value: data?.backupDirectory ?? '/var/backups/xpanel/mariadb-upgrade',
                        technical: true,
                      },
                      {
                        id: 'family',
                        label: translate(locale, 'xwhmSoftware.dbEngine.packageManager'),
                        value: data?.family === 'debian' ? 'apt' : data?.family === 'rhel' ? 'dnf' : '—',
                        technical: Boolean(data?.family),
                      },
                    ]}
                  />
                </div>
              ),
            },
          ]}
        />
      )}

      <ConfirmDialog
        targetLabel={data?.packages.map(row => `${row.name} ${row.candidate}`).join('\n') ?? ''}
        reversible={false}
        open={confirmOpen}
        onOpenChange={setConfirmOpen}
        title={translate(locale, 'xwhmSoftware.dbEngine.startMariadbUpgrade')}
        description={translate(locale, 'xwhmSoftware.dbEngine.allDatabasesBackedUpFirst')}
        destructive
        confirmLabel={translate(locale, 'xwhmSoftware.dbEngine.startUpgrade')}
        onConfirm={submitUpgrade}
      />
    </div>
  )
}

interface EnginesPayload {
  readonly observedAt: string
  readonly packages: 'read' | 'unavailable'
  readonly products: Record<string, {
    readonly installed: boolean | null
    readonly package: { readonly name: string; readonly version: string } | null
    readonly service: { readonly unit: string; readonly active: string; readonly enabled: string } | null | 'unavailable'
  }>
  /** The configuration file the host has, when it has one. */
  readonly redisConfig: { readonly path: string } | null
  readonly mongodbConfig: { readonly path: string } | null
}

function EngineSummaryPage({
  props,
  engine,
}: {
  readonly props: WorkspacePageProps
  readonly engine: 'redis' | 'mongodb'
}) {
  const { locale, pageTitle, breadcrumbs } = useWhmPageMeta(props)
  const { data: enginesData, loading, error: loadError, reload: load } = useLiveResource(
    (signal) => apiGet<EnginesPayload>('/api/server/databases/engines', { signal }),
    { topics: ['state', 'job', 'host:services'] },
  )
  const error = loadError ? parseApiFailure(loadError, locale) : null

  const product = enginesData?.products[engine]
  const cfg = engine === 'redis' ? enginesData?.redisConfig : enginesData?.mongodbConfig
  const svc = product?.service && product.service !== 'unavailable' ? product.service : null
  const pending = loading && !enginesData
  const valueSkeleton = <Skeleton heightClass="h-6" widthClass="w-32" />

  return (
    <div className="space-y-6">
      <PageHeader
        title={pageTitle}
        breadcrumbs={breadcrumbs}
        statusPill={
          <LiveReadState
            state={
              enginesData?.packages === 'unavailable'
                ? 'host-gated'
                : product?.installed === false
                  ? 'unavailable'
                  : 'verified'
            }
          />
        }
        primaryAction={{
          label: translate(locale, 'common.refresh'),
          icon: <RefreshCw className="size-4" />,
          disabled: loading,
          onClick: () => void load(),
        }}
      />

      <ApiErrorBanner error={error} onRetry={() => void load()} locale={locale} />

      {/* The card keeps its shape while loading (a skeleton per value), so the panel below never moves. */}
      <Card aria-busy={pending || undefined}>
        <CardHeader title={translate(locale, 'xwhmSoftware.dbEngine.packageConfigurationSummary')} />
        <CardBody>
          <FactGrid
            columns={4}
            items={[
              {
                id: 'pkg',
                label: translate(locale, 'xwhmSoftware.common.package'),
                value: pending ? valueSkeleton : product?.package ? `${product.package.name} (${product.package.version})` : translate(locale, 'xwhmSoftware.common.notInstalled'),
                technical: Boolean(product?.package),
              },
              {
                id: 'svc',
                label: translate(locale, 'xwhmSoftware.common.service'),
                value: pending ? valueSkeleton : <ServiceStateBadge state={svc?.active ?? (product?.installed ? 'unavailable' : 'not-installed')} locale={locale} />,
              },
              {
                id: 'cfg',
                label: translate(locale, 'xwhmSoftware.dbEngine.configFile'),
                value: pending ? valueSkeleton : (cfg?.path ?? '—'),
                technical: Boolean(cfg?.path),
              },
              {
                id: 'observedAt',
                label: translate(locale, 'xwhmSoftware.common.observed'),
                value: pending ? valueSkeleton : <TimestampCell value={enginesData?.observedAt} locale={locale} />,
              },
            ]}
          />
        </CardBody>
      </Card>

      <DbServicePanel engine={engine} locale={locale} onChanged={() => void load()} />
    </div>
  )
}

export function RedisPage(props: WorkspacePageProps) {
  return <EngineSummaryPage props={props} engine="redis" />
}

export function MongodbPage(props: WorkspacePageProps) {
  return <EngineSummaryPage props={props} engine="mongodb" />
}
