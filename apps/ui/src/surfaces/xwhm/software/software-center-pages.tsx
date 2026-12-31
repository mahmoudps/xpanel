import { PackageCheck, Plus, RefreshCw, Trash2 } from 'lucide-react'
import { useCallback, useMemo, useState } from 'react'
import { Bdi } from '../../../components/Bdi.tsx'
import { Button } from '../../../components/Button.tsx'
import { Card, CardBody, CardHeader } from '../../../components/Card.tsx'
import { Columns } from '../../../components/Columns.tsx'
import { ConfirmDialog } from '../../../components/ConfirmDialog.tsx'
import { DataTable, type DataTableColumn, type RowAction } from '../../../components/DataTable.tsx'
import { Dialog } from '../../../components/Dialog.tsx'
import { ErrorState } from '../../../components/ErrorState.tsx'
import { Field } from '../../../components/Field.tsx'
import { FolderPathField } from '../../xpanel/files/FolderPathField.tsx'
import { Input } from '../../../components/Input.tsx'
import { LiveReadState } from '../../../components/LiveReadState.tsx'
import { PageHeader } from '../../../components/PageHeader.tsx'
import { Select } from '../../../components/Select.tsx'
import { TableSkeleton } from '../../../components/Skeleton.tsx'
import { StatusBadge } from '../../../components/StatusBadge.tsx'
import { Switch } from '../../../components/Switch.tsx'
import { Tabs } from '../../../components/Tabs.tsx'
import { useToast } from '../../../components/Toast.tsx'
import { apiGet, apiPost, apiPut, readIfAllowed } from '../../../lib/api-client.ts'
import { formatBytes } from '../../../lib/formatters.ts'
import { translate, useI18n } from '../../../lib/i18n.tsx'
import { useLiveResource } from '../../../lib/live-resource.ts'
import type { CapabilityState } from '../../../lib/types.ts'
import {
  ApiErrorBanner,
  FactGrid,
  parseActionFailure,
  parseApiFailure,
  ServiceStateBadge,
  Tech,
  TimestampCell,
  useWhmPageMeta,
  type ParsedApiFailure,
  type WorkspacePageProps,
} from './shared.tsx'
import { BundlePackages, neededByPanel, type ReviewChange } from './package-jobs.tsx'
import { JobProgress, RunningJobs } from '../../../components/ProgressMeter.tsx'
import { useJobRun } from '../../../lib/jobs.ts'
import { PluginsSection } from './plugins-section.tsx'
import { reasonLabel, stateLabel } from '../../../lib/state-labels.ts'
import { PearPackages } from './PearPackages.tsx'
import './messages.ts'

/** Catalog categories as the server codes them; runtimes keep their product names. */
const CATEGORY_LABELS: Record<string, string> = {
  cache: 'xwhmSoftware.softwareCenter.categoryLabels.cache',
  developer: 'xwhmSoftware.softwareCenter.categoryLabels.developer',
  media: 'xwhmSoftware.softwareCenter.categoryLabels.media',
  security: 'xwhmSoftware.softwareCenter.categoryLabels.security',
  utilities: 'xwhmSoftware.softwareCenter.categoryLabels.utilities',
}
const RUNTIME_NAMES: Record<string, string> = { go: 'Go', java: 'Java', nodejs: 'Node.js', perl: 'Perl', php: 'PHP', python: 'Python' }

function categoryLabel(locale: 'en' | 'ar', code: string): string {
  const key = CATEGORY_LABELS[code]
  return key ? translate(locale, key) : RUNTIME_NAMES[code] ?? stateLabel(locale, code)
}

const CATALOG_FILTER_CATEGORIES = ['cache', 'media', 'security', 'developer', 'utilities'] as const

type CenterPageKind = 'catalog' | 'runtime' | 'module'

interface SoftwareComponentRow {
  readonly id: string
  readonly page: CenterPageKind
  readonly category: string
  readonly name: string
  readonly description: string
  readonly phpVersion: string | null
  readonly packages: readonly string[]
  readonly state: 'installed' | 'partial' | 'absent' | 'unavailable'
  // The package job working on the row now; its meter shows above the table.
  readonly activeJob: { readonly id: string; readonly phase: string } | null
  readonly installed: readonly { readonly name: string; readonly versions: readonly string[] }[]
  readonly candidates: readonly { readonly name: string; readonly version: string | null }[] | null
  readonly services: readonly string[]
  readonly requires: readonly string[]
  readonly conflicts: readonly string[]
  readonly requiredBy: readonly string[]
  readonly estimate: { readonly memoryMb: number; readonly diskMb: number }
}

interface SoftwareCenterView {
  readonly state: 'read' | 'unavailable'
  readonly page: CenterPageKind
  readonly observedAt: string
  readonly reason: string | null
  readonly family: 'debian' | 'rhel' | null
  readonly revision: string | null
  readonly phpVersions: readonly string[]
  readonly components: readonly SoftwareComponentRow[]
  readonly actions: { readonly manage: boolean; readonly cancel: boolean }
}

interface SoftwarePreviewPayload {
  readonly preview: {
    readonly state: 'ready' | 'refused' | 'unavailable'
    readonly reason: string | null
    readonly message: string | null
    readonly blockers: readonly string[]
    readonly action: 'install' | 'remove'
    readonly revision: string
    readonly componentIds: readonly string[]
    readonly packageNames: readonly string[]
    readonly packages: {
      readonly install: readonly { readonly name: string; readonly from: string | null; readonly to: string | null }[]
      readonly upgrade: readonly { readonly name: string; readonly from: string | null; readonly to: string | null }[]
      readonly remove: readonly { readonly name: string; readonly from: string | null; readonly to: string | null }[]
    }
    readonly extraRemovals: readonly string[]
    readonly extraRemovalsFingerprint: string | null
    readonly estimate: { readonly memoryMb: number; readonly diskMb: number }
  }
}

interface PythonProjectsView {
  readonly available: boolean
  readonly python: readonly { readonly version: string; readonly installed: boolean; readonly full?: string | null }[]
  readonly accounts: readonly {
    readonly account: string
    readonly revision: string
    readonly environments: readonly { readonly name: string; readonly version: string; readonly state: string }[]
  }[]
}

function useSoftwareCenter(kind: CenterPageKind, locale: 'en' | 'ar') {
  const { t } = useI18n()
  const [pendingId, setPendingId] = useState<string | null>(null)
  const [busy, setBusy] = useState(false)
  const [actionError, setError] = useState<ParsedApiFailure | null>(null)
  const [preview, setPreview] = useState<SoftwarePreviewPayload['preview'] | null>(null)
  const run = useJobRun()

  // The catalog and OS tabs share one package revision, including live transactions.
  const path = kind === 'catalog' ? '/api/server/software-center' : `/api/server/software-center?page=${kind}`
  const { data: view, loading, error: loadError, stale, reload } = useLiveResource(
    (signal) => apiGet<SoftwareCenterView>(path, { signal }),
    { topics: ['state', 'job', 'host:services'], deps: [kind, locale] },
  )
  const error = actionError ?? (loadError ? parseApiFailure(loadError, locale) : null)
  const load = useCallback(async () => {
    setError(null)
    await reload()
  }, [reload])

  const openPreview = useCallback(
    async (action: 'install' | 'remove', componentId: string, packageNames?: readonly string[]) => {
      if (!view?.revision || !view.actions.manage || stale) return
      setPendingId(componentId)
      setBusy(true)
      setError(null)
      try {
        const res = await apiPost<SoftwarePreviewPayload>('/api/server/software-center/preview', {
          action,
          componentIds: [componentId],
          packageNames,
          expectedRevision: view.revision,
        })
        setPreview(res.preview)
      } catch (err) {
        setError(parseActionFailure(err, locale))
      } finally {
        setPendingId(null)
        setBusy(false)
      }
    },
    [locale, view, stale],
  )

  const applyPreview = useCallback(
    async () => {
      if (!preview || preview.state !== 'ready' || !view?.actions.manage || stale) return
      setPendingId(preview.componentIds[0] ?? null)
      setBusy(true)
      setError(null)
      try {
        const reply = await apiPost<{ readonly job: { readonly id: string } }>('/api/server/software-center/apply', {
          action: preview.action,
          componentIds: preview.componentIds,
          packageNames: preview.packageNames,
          expectedRevision: preview.revision,
          ...(preview.extraRemovalsFingerprint ? { acceptExtraRemovals: preview.extraRemovalsFingerprint } : {}),
        })
        // The meter shows how the job goes and why it failed; the table reads the outcome after.
        void run.follow(Promise.resolve(reply)).catch(() => {}).finally(() => void reload())
        await reload()
      } catch (err) {
        setError(parseActionFailure(err, locale))
        await reload()
      } finally {
        setPreview(null)
        setPendingId(null)
        setBusy(false)
      }
    },
    [reload, locale, preview, stale, view, run],
  )

  return {
    loading,
    busy,
    stale: stale || !view?.actions.manage,
    setBusy,
    error,
    setError,
    view,
    preview,
    setPreview,
    load,
    applyPreview,
    table: {
      busy,
      pendingId,
      canManage: view?.actions.manage === true && !stale,
      onAction: openPreview,
    },
    feedback: (
      <>
        {stale && <ErrorState message={t('xwhmSoftware.softwareCenter.stale')} onRetry={() => void reload()} />}
        {view?.state === 'unavailable' && <ErrorState hostGated message={reasonLabel(locale, view.reason) ?? t('common.unavailable')} />}
        {run.job && <JobProgress job={run.job} />}
        <RunningJobs kindPrefix="packages." except={run.job?.id} />
      </>
    ),
  }
}

export function ComponentTable({
  rows,
  locale,
  busy,
  canManage,
  onAction,
  pendingId,
  toolbarExtra,
}: {
  readonly rows: readonly SoftwareComponentRow[]
  readonly locale: 'en' | 'ar'
  readonly busy: boolean
  readonly canManage: boolean
  readonly pendingId: string | null
  readonly onAction: ReviewChange
  readonly toolbarExtra?: React.ReactNode
}) {
  const { t } = useI18n()
  const columns = useMemo<DataTableColumn<SoftwareComponentRow>[]>(() => [
    {
      id: 'name',
      header: translate(locale, 'xwhmSoftware.softwareCenter.component'),
      cell: r => (
        <div className="space-y-0.5">
          <div className="font-medium text-text">{r.name}</div>
          <div className="text-[12px] text-muted wrap-anywhere">
            {r.packages.length === 0 ? translate(locale, 'xwhmSoftware.softwareCenter.notOffered') : (
              <Tech>{r.packages.map(name => {
                const installed = r.installed.find(pkg => pkg.name === name)
                return installed ? `${name} ${installed.versions.join(', ')}` : name
              }).join(' · ')}</Tech>
            )}
          </div>
        </div>
      ),
      sortValue: r => r.name,
      mobileRole: 'primary',
    },
    {
      id: 'category',
      header: translate(locale, 'xwhmSoftware.softwareCenter.category'),
      cell: r => (r.phpVersion ? <Tech>{`PHP ${r.phpVersion}`}</Tech> : categoryLabel(locale, r.category)),
      sortValue: r => r.category,
      mobileRole: 'secondary',
    },
    {
      id: 'state',
      header: translate(locale, 'xwhmSoftware.common.state'),
      cell: r => r.activeJob ? <StatusBadge label={t('progress.status.running')} tone="info" /> :
        pendingId === r.id ? <StatusBadge label={t('common.pending')} tone="info" /> :
        <ServiceStateBadge state={r.state} locale={locale} />,
      sortValue: r => r.activeJob?.phase ?? r.state,
      mobileRole: 'metric',
    },
    {
      id: 'estimate',
      header: translate(locale, 'xwhmSoftware.softwareCenter.footprint'),
      align: 'end',
      className: 'max-sm:col-start-2 max-sm:row-start-1',
      cell: r => (
        <Bdi className="tabular-nums text-[13px] text-text-2">
          {formatBytes(r.estimate.diskMb * 1048576, locale)}
        </Bdi>
      ),
    },
  ], [locale, pendingId, t])

  const rowActions: readonly RowAction<SoftwareComponentRow>[] = [
    {
      id: 'change',
      action: (r) => {
        if (r.activeJob) return null
        if (r.state === 'partial') return (
          <BundlePackages key={JSON.stringify(r.installed)} row={r} disabled={busy || !canManage} review={onAction} />
        )
        if (r.state === 'absent') return (
          <Button size="sm" variant="primary" disabled={busy || !canManage} onClick={() => onAction('install', r.id)}>
            {translate(locale, 'xwhmSoftware.common.install')}
          </Button>
        )
        return r.state === 'installed' && (
          <Button size="sm" variant="danger" disabled={busy || !canManage} onClick={() => onAction('remove', r.id)}>
            {translate(locale, 'xwhmSoftware.common.remove')}
          </Button>
        )
      },
    },
  ]

  return (
    <DataTable
      rows={rows}
      columns={columns}
      rowActions={rowActions}
      getRowId={r => r.id}
      getRowLabel={r => r.name}
      searchMatcher={(r, q) =>
        r.id.toLowerCase().includes(q) ||
        r.name.toLowerCase().includes(q) ||
        r.packages.some(p => p.toLowerCase().includes(q))
      }
      toolbarExtra={toolbarExtra}
    />
  )
}

function PreviewChangeDialog({
  preview,
  onClose,
  onConfirm,
  busy,
  stale,
  locale,
}: {
  readonly preview: SoftwarePreviewPayload['preview'] | null
  readonly onClose: () => void
  readonly onConfirm: () => void
  readonly busy: boolean
  readonly stale: boolean
  readonly locale: 'en' | 'ar'
}) {
  const { t } = useI18n()
  const needed = preview ? neededByPanel(preview) : []
  return (
    <Dialog
      open={preview !== null}
      onOpenChange={open => {
        if (!open && !busy) onClose()
      }}
      title={translate(locale, 'xwhmSoftware.softwareCenter.packageChangePreview')}
      description={
        preview?.state === 'ready'
          ? translate(locale, 'xwhmSoftware.softwareCenter.reviewPackageTransactionBeforeSubmitting')
          : translate(locale, 'xwhmSoftware.softwareCenter.transactionRefusedReason', {
              reason: preview?.message ?? reasonLabel(locale, preview?.reason) ?? t('common.unavailable'),
            })
      }
      footer={
        <>
          <Button variant="secondary" onClick={onClose} disabled={busy}>
            {translate(locale, 'common.cancel')}
          </Button>
          <Button
            variant={preview?.action === 'remove' ? 'danger' : 'primary'}
            loading={busy}
            disabled={busy || stale || preview?.state !== 'ready'}
            onClick={onConfirm}
          >
            {preview?.action === 'remove' ? t('xwhmSoftware.softwareCenter.remove') : t('xwhmSoftware.softwareCenter.install')}
          </Button>
        </>
      }
    >
      {preview && (
        <div className="space-y-6">
          {stale && <ErrorState title={t('xwhmSoftware.softwareCenter.stale')} />}
          {needed.length > 0 && (
            <p className="wrap-anywhere">{t('xwhmSoftware.softwareCenter.neededByPanel')} <Tech>{needed.join(', ')}</Tech></p>
          )}
          <FactGrid
            columns={2}
            items={[
              {
                id: 'mem',
                label: translate(locale, 'xwhmSoftware.softwareCenter.estimatedMemory'),
                value: formatBytes(preview.estimate.memoryMb * 1048576, locale),
              },
              {
                id: 'disk',
                label: translate(locale, 'xwhmSoftware.softwareCenter.estimatedDisk'),
                value: formatBytes(preview.estimate.diskMb * 1048576, locale),
              },
            ]}
          />

          <p className="wrap-anywhere">{t('xwhmSoftware.softwareCenter.reviewed')} <Tech>{preview.packageNames.join(', ')}</Tech></p>
          {preview.packages.upgrade.length > 0 && (
            <div className="space-y-2">
              <p className="text-[13px] font-semibold text-text">{t('xwhmSoftware.softwareCenter.upgrades')}</p>
              <ul className="ps-5 text-[13px] text-text-2">
                {preview.packages.upgrade.map(p => (
                  <li key={p.name}><Tech>{`${p.name} ${p.from ?? '—'} → ${p.to ?? '—'}`}</Tech></li>
                ))}
              </ul>
            </div>
          )}

          {preview.packages.install.length > 0 && (
            <div className="space-y-1">
              <p className="text-[13px] font-semibold text-text">{translate(locale, 'xwhmSoftware.softwareCenter.packagesInstall')}</p>
              <ul className="ps-5 text-[13px] text-text-2">
                {preview.packages.install.map(p => (
                  <li key={p.name}><Tech>{`${p.name} ${p.to ?? ''}`}</Tech></li>
                ))}
              </ul>
            </div>
          )}

          {preview.packages.remove.length > 0 && (
            <div className="space-y-1">
              <p className="text-[13px] font-semibold text-text">{translate(locale, 'xwhmSoftware.softwareCenter.packagesRemove')}</p>
              <ul className="ps-5 text-[13px] text-text-2">
                {preview.packages.remove.map(p => (
                  <li key={p.name}><Tech>{p.name}</Tech></li>
                ))}
              </ul>
            </div>
          )}

          {preview.extraRemovals.length > 0 && (
            <div className="rounded-control border border-warn-line bg-warn-soft p-3 space-y-2">
              <p className="text-[13px] font-semibold text-text">
                {translate(locale, 'xwhmSoftware.softwareCenter.additionalPackagesAlsoRemoved')}
              </p>
              <p className="text-[13px] font-mono text-text-2">
                <Tech>{preview.extraRemovals.join(', ')}</Tech>
              </p>
            </div>
          )}
        </div>
      )}
    </Dialog>
  )
}

export function SoftwareCatalogPage(props: WorkspacePageProps) {
  const { locale, pageTitle, breadcrumbs } = useWhmPageMeta(props)
  const sc = useSoftwareCenter('catalog', locale)
  const [categoryFilter, setCategoryFilter] = useState('')

  // Distro packages tab
  const [distroPageFilter, setDistroPageFilter] = useState('')

  const filteredCatalog = (sc.view?.components ?? []).filter(c =>
    c.page === 'catalog' && (!categoryFilter || c.category === categoryFilter))
  const distroRows = (sc.view?.components ?? []).filter(c => !distroPageFilter || c.page === distroPageFilter)

  const capState: CapabilityState =
    !sc.stale && sc.view?.state === 'read' ? 'verified' : sc.view?.state === 'unavailable' ? 'host-gated' : 'unavailable'

  return (
    <div className="space-y-4">
      <PageHeader
        title={pageTitle}
        breadcrumbs={breadcrumbs}
        statusPill={<LiveReadState state={capState} />}
        primaryAction={{
          label: translate(locale, 'common.refresh'),
          icon: <RefreshCw className="size-4" />,
          disabled: sc.loading || sc.busy,
          onClick: () => void sc.load(),
        }}
      />

      <ApiErrorBanner error={sc.error} onRetry={() => void sc.load()} locale={locale} />
      {sc.feedback}

      {sc.loading && !sc.view ? (
        <TableSkeleton rows={6} columns={5} />
      ) : (
        <Tabs
          items={[
            {
              value: 'catalog',
              label: translate(locale, 'xwhmSoftware.common.softwareCenter'),
              content: (
                <ComponentTable
                  rows={filteredCatalog}
                  locale={locale}
                  {...sc.table}
                  toolbarExtra={
                    <Select
                      ariaLabel={translate(locale, 'xwhmSoftware.softwareCenter.category')}
                      value={categoryFilter}
                      onValueChange={setCategoryFilter}
                      className="w-44"
                      options={[
                        { value: '', label: translate(locale, 'xwhmSoftware.softwareCenter.allCategories') },
                        ...CATALOG_FILTER_CATEGORIES.map(value => ({ value, label: categoryLabel(locale, value) })),
                      ]}
                    />
                  }
                />
              ),
            },
            {
              value: 'distro',
              label: translate(locale, 'xwhmSoftware.softwareCenter.osDistributionPackages'),
              content: (
                <ComponentTable
                  rows={distroRows}
                  locale={locale}
                  {...sc.table}
                  toolbarExtra={
                    <Select
                      ariaLabel={translate(locale, 'xwhmSoftware.softwareCenter.scope')}
                      value={distroPageFilter}
                      onValueChange={setDistroPageFilter}
                      className="w-44"
                      options={[
                        { value: '', label: translate(locale, 'xwhmSoftware.softwareCenter.allScopes') },
                        { value: 'catalog', label: translate(locale, 'xwhmSoftware.softwareCenter.catalog') },
                        { value: 'runtime', label: translate(locale, 'xwhmSoftware.softwareCenter.runtimes') },
                        { value: 'module', label: translate(locale, 'xwhmSoftware.softwareCenter.modules') },
                      ]}
                    />
                  }
                />
              ),
            },
            {
              value: 'plugin',
              label: translate(locale, 'xwhmSoftware.softwareCenter.panelPlugins'),
              content: <PluginsSection />,
            },
          ]}
        />
      )}

      <PreviewChangeDialog
        preview={sc.preview}
        onClose={() => sc.setPreview(null)}
        onConfirm={() => void sc.applyPreview()}
        busy={sc.busy}
        stale={sc.stale}
        locale={locale}
      />
    </div>
  )
}

export function AppRuntimesPage(props: WorkspacePageProps) {
  const { locale, t, pageTitle, breadcrumbs } = useWhmPageMeta(props)
  const { pushToast } = useToast()
  const sc = useSoftwareCenter('runtime', locale)
  const [runtimeFilter, setRuntimeFilter] = useState('')

  const [chosenPyAccount, setPyAccount] = useState('')
  const [chosenPyVersion, setPyVersion] = useState('')
  const [pyName, setPyName] = useState('')
  const [confirmRemoveEnv, setConfirmRemoveEnv] = useState<{ account: string; name: string; revision: string } | null>(null)

  const { data: pyData, error: pyLoadError, reload: loadPython } = useLiveResource((signal) =>
    apiGet<PythonProjectsView>('/api/server/application-projects', { signal }),
  )
  const pyError = pyLoadError ? parseApiFailure(pyLoadError, locale) : null
  const pyAccount = chosenPyAccount || pyData?.accounts?.[0]?.account || ''
  const pyVersion = chosenPyVersion || (pyData?.python ?? []).find(p => p.installed)?.version || ''

  const filtered = useMemo(() => {
    const list = sc.view?.components ?? []
    if (!runtimeFilter) return list
    return list.filter(c => c.category === runtimeFilter)
  }, [runtimeFilter, sc.view])

  const pyEnvs = useMemo(
    () =>
      (pyData?.accounts ?? []).flatMap(acc =>
        acc.environments.map(env => ({ ...env, account: acc.account, revision: acc.revision })),
      ),
    [pyData],
  )

  const envColumns = useMemo<DataTableColumn<{ name: string; account: string; version: string; state: string; revision: string }>[]>(() => [
    {
      id: 'name',
      header: translate(locale, 'xwhmSoftware.common.environment'),
      cell: r => <Tech>{r.name}</Tech>,
      sortValue: r => r.name,
      mobileRole: 'primary',
    },
    {
      id: 'account',
      header: translate(locale, 'xwhmSoftware.common.account'),
      cell: r => <Tech>{r.account}</Tech>,
      sortValue: r => r.account,
      mobileRole: 'secondary',
    },
    {
      id: 'version',
      header: translate(locale, 'xwhmSoftware.softwareCenter.python'),
      cell: r => <Tech>{`Python ${r.version}`}</Tech>,
      mobileRole: 'metric',
    },
    {
      id: 'state',
      header: translate(locale, 'xwhmSoftware.common.state'),
      cell: r => <ServiceStateBadge state={r.state === 'failed' ? 'failed' : r.state === 'running' ? 'queued' : 'ready'} locale={locale} />,
    },
  ], [locale])

  const envActions: readonly RowAction<{ name: string; account: string; version: string; state: string; revision: string }>[] = [
    {
      id: 'delete',
      action: r => (
        <Button
          size="sm"
          variant="danger"
          iconOnly
          aria-label={`${translate(locale, 'common.delete')}: ${r.name}`}
          disabled={sc.busy || !pyData?.available}
          onClick={() => setConfirmRemoveEnv({ account: r.account, name: r.name, revision: r.revision })}
        >
          <Trash2 className="size-4" aria-hidden="true" />
        </Button>
      ),
    },
  ]

  const capState: CapabilityState =
    !sc.stale && sc.view?.state === 'read' ? 'verified' : sc.view?.state === 'unavailable' ? 'host-gated' : 'unavailable'

  return (
    <div className="space-y-4">
      <PageHeader
        title={pageTitle}
        breadcrumbs={breadcrumbs}
        statusPill={<LiveReadState state={capState} />}
        primaryAction={{
          label: translate(locale, 'common.refresh'),
          icon: <RefreshCw className="size-4" />,
          disabled: sc.loading || sc.busy,
          onClick: () => {
            void sc.load()
            void loadPython()
          },
        }}
      />

      <ApiErrorBanner error={sc.error} onRetry={() => void sc.load()} locale={locale} />
      {sc.feedback}

      {sc.loading && !sc.view ? (
        <TableSkeleton rows={6} columns={5} />
      ) : (
        <Tabs
          items={[
            {
              value: 'runtimes',
              label: translate(locale, 'xwhmSoftware.softwareCenter.systemRuntimes'),
              content: (
                <ComponentTable
                  rows={filtered}
                  locale={locale}
                  {...sc.table}
                  toolbarExtra={
                    <Select
                      ariaLabel={translate(locale, 'xwhmSoftware.softwareCenter.runtimeFamily')}
                      value={runtimeFilter}
                      onValueChange={setRuntimeFilter}
                      className="w-40"
                      options={[
                        { value: '', label: translate(locale, 'xwhmSoftware.softwareCenter.allRuntimes') },
                        { value: 'nodejs', label: 'Node.js' },
                        { value: 'python', label: 'Python' },
                        { value: 'go', label: 'Go' },
                        { value: 'java', label: 'Java' },
                      ]}
                    />
                  }
                />
              ),
            },
            {
              value: 'python-envs',
              label: translate(locale, 'xwhmSoftware.softwareCenter.pythonVirtualEnvironments'),
              content: pyError ? (
                <ErrorState
                  tone="warn"
                  title={t('states.partialDataTitle')}
                  message={pyError.message}
                  unknownOutcome={pyError.unknownOutcome}
                  onRetry={() => void loadPython()}
                />
              ) : (
                <div className="space-y-6">
                  <Card>
                    <CardHeader title={translate(locale, 'xwhmSoftware.softwareCenter.createPythonEnvironment')} />
                    <CardBody className="flex flex-wrap items-end gap-4">
                      <Field label={translate(locale, 'xwhmSoftware.common.account')} className="w-48">
                        {({ id }) => (
                          <Select
                            id={id}
                            value={pyAccount}
                            onValueChange={setPyAccount}
                            disabled={sc.busy || !pyData?.available}
                            options={(pyData?.accounts ?? []).map(a => ({ value: a.account, label: a.account }))}
                          />
                        )}
                      </Field>
                      <Field label={translate(locale, 'xwhmSoftware.softwareCenter.pythonVersion')} className="w-40">
                        {({ id }) => (
                          <Select
                            id={id}
                            value={pyVersion}
                            onValueChange={setPyVersion}
                            disabled={sc.busy || !pyData?.available}
                            options={(pyData?.python ?? []).filter(p => p.installed).map(p => ({ value: p.version, label: `Python ${p.version}` }))}
                          />
                        )}
                      </Field>
                      <Field label={translate(locale, 'xwhmSoftware.softwareCenter.environmentName')} className="w-60">
                        {({ id }) => (
                          <Input
                            id={id}
                            technicalLtr
                            value={pyName}
                            onChange={e => setPyName(e.target.value)}
                            disabled={sc.busy || !pyData?.available}
                          />
                        )}
                      </Field>
                      <Button
                        size="sm"
                        variant="primary"
                        leadingIcon={<Plus className="size-4" />}
                        disabled={sc.busy || !pyData?.available || !pyAccount || !pyVersion || !pyName.trim()}
                        onClick={async () => {
                          const acc = pyData?.accounts.find(a => a.account === pyAccount)
                          if (!acc) return
                          sc.setBusy(true)
                          sc.setError(null)
                          try {
                            await apiPost('/api/server/application-projects', {
                              account: acc.account,
                              op: {
                                op: 'pyenv.create',
                                expectedRevision: acc.revision,
                                name: pyName.trim(),
                                version: pyVersion,
                              },
                            })
                            setPyName('')
                            pushToast({ title: translate(locale, 'xwhmSoftware.softwareCenter.pythonEnvironmentCreated'), tone: 'ok' })
                            await loadPython()
                          } catch (err) {
                            sc.setError(parseActionFailure(err, locale, translate(locale, 'xwhmSoftware.softwareCenter.createEnvironment')))
                          } finally {
                            sc.setBusy(false)
                          }
                        }}
                      >
                        {translate(locale, 'xwhmSoftware.softwareCenter.createEnvironment')}
                      </Button>
                    </CardBody>
                  </Card>

                  <DataTable
                    rows={pyEnvs}
                    columns={envColumns}
                    rowActions={envActions}
                    getRowId={r => `${r.account}/${r.name}`}
                    getRowLabel={r => r.name}
                    emptyTitle={translate(locale, 'xwhmSoftware.softwareCenter.noVirtualEnvironments')}
                  />
                </div>
              ),
            },
          ]}
        />
      )}

      <PreviewChangeDialog
        preview={sc.preview}
        onClose={() => sc.setPreview(null)}
        onConfirm={() => void sc.applyPreview()}
        busy={sc.busy}
        stale={sc.stale}
        locale={locale}
      />

      <ConfirmDialog
        reversible={false}
        open={confirmRemoveEnv !== null}
        onOpenChange={open => {
          if (!open) setConfirmRemoveEnv(null)
        }}
        title={translate(locale, 'xwhmSoftware.softwareCenter.removePythonEnvironment')}
        description={translate(locale, 'xwhmSoftware.softwareCenter.environmentFolderInstalledPackagesDeleted')}
        targetLabel={confirmRemoveEnv ? `${confirmRemoveEnv.account}/${confirmRemoveEnv.name}` : ''}
        destructive
        onConfirm={async () => {
          if (!confirmRemoveEnv) return
          await apiPost('/api/server/application-projects', {
            account: confirmRemoveEnv.account,
            op: {
              op: 'pyenv.remove',
              expectedRevision: confirmRemoveEnv.revision,
              name: confirmRemoveEnv.name,
            },
          })
          pushToast({ title: translate(locale, 'xwhmSoftware.softwareCenter.environmentRemoved'), tone: 'ok' })
          await loadPython()
        }}
      />
    </div>
  )
}

export function ModuleInstallersPage(props: WorkspacePageProps) {
  const { locale, pageTitle, breadcrumbs } = useWhmPageMeta(props)
  const sc = useSoftwareCenter('module', locale)
  const [groupFilter, setGroupFilter] = useState('')

  const filtered = useMemo(() => {
    const list = sc.view?.components ?? []
    if (!groupFilter) return list
    if (groupFilter === 'perl') return list.filter(c => c.category === 'perl')
    return list.filter(c => c.phpVersion === groupFilter)
  }, [groupFilter, sc.view])

  const capState: CapabilityState =
    !sc.stale && sc.view?.state === 'read' ? 'verified' : sc.view?.state === 'unavailable' ? 'host-gated' : 'unavailable'

  return (
    <div className="space-y-4">
      <PageHeader
        title={pageTitle}
        breadcrumbs={breadcrumbs}
        statusPill={<LiveReadState state={capState} />}
        primaryAction={{
          label: translate(locale, 'common.refresh'),
          icon: <RefreshCw className="size-4" />,
          disabled: sc.loading || sc.busy,
          onClick: () => void sc.load(),
        }}
      />

      <ApiErrorBanner error={sc.error} onRetry={() => void sc.load()} locale={locale} />
      {sc.feedback}

      <Tabs
        defaultValue="modules"
        items={[
          {
            value: 'modules',
            label: translate(locale, 'xwhmSoftware.softwareCenter.modules'),
            content: sc.loading && !sc.view ? (
                <TableSkeleton rows={6} columns={5} />
              ) : (
                <ComponentTable
                  rows={filtered}
                  locale={locale}
                  {...sc.table}
                  toolbarExtra={
                    <Select
                      ariaLabel={translate(locale, 'xwhmSoftware.softwareCenter.moduleGroup')}
                      value={groupFilter}
                      onValueChange={setGroupFilter}
                      className="w-44"
                      options={[
                        { value: '', label: translate(locale, 'xwhmSoftware.softwareCenter.allModules') },
                        ...(sc.view?.phpVersions ?? []).map(v => ({ value: v, label: `PHP ${v}` })),
                        { value: 'perl', label: translate(locale, 'xwhmSoftware.softwareCenter.perlModules') },
                      ]}
                    />
                  }
                />
              ),
          },
          { value: 'pear', label: 'PEAR', content: <PearPackages /> },
        ]}
      />

      <PreviewChangeDialog
        preview={sc.preview}
        onClose={() => sc.setPreview(null)}
        onConfirm={() => void sc.applyPreview()}
        busy={sc.busy}
        stale={sc.stale}
        locale={locale}
      />
    </div>
  )
}

interface SiteCatalogApp {
  readonly id: string
  readonly name: string
  readonly versions: readonly string[]
  readonly stored: readonly string[]
}

interface SiteSoftwareView {
  readonly host: {
    readonly trust: { readonly state: string; readonly keyIds: readonly string[]; readonly reason: string | null }
    readonly catalog: {
      readonly state: 'read' | 'unavailable'
      readonly keyId: string | null
      readonly sequence: number | null
      readonly issuedAt: string | null
      readonly expiresAt: string | null
      readonly revision: string | null
      readonly applications: readonly SiteCatalogApp[]
    }
  } | null
  readonly offer: {
    readonly state: 'default' | 'saved' | 'invalid'
    readonly offered: readonly string[] | null
    readonly updatedAt: string | null
    readonly revision: string
  }
  /** This server can import a catalog, upload a release or run an installation job only with a verified signed catalog. */
  readonly actions: { readonly importCatalog: boolean; readonly uploadRelease: boolean; readonly runJobs: boolean }
}

interface SiteInstanceRow {
  readonly username: string
  readonly accountId: string
  readonly domainId: string
  readonly domain: string
  readonly path: string
  readonly appId: string
  readonly version: string
  readonly database: string | null
  readonly updatedAt: string
  readonly revision: string
  readonly accountStatus: string
}

interface OneClickData {
  readonly state: 'read' | 'unavailable'
  readonly targets: readonly {
    readonly accountId: string
    readonly username: string
    readonly domainId: string
    readonly domain: string
    readonly docRoot: string
  }[]
  readonly actions: { readonly deploy: boolean }
}

export function SiteSoftwarePage(props: WorkspacePageProps) {
  const { locale, t, pageTitle, breadcrumbs } = useWhmPageMeta(props)
  const { pushToast } = useToast()

  const [busy, setBusy] = useState(false)
  const [actionError, setError] = useState<ParsedApiFailure | null>(null)
  const run = useJobRun()

  const { data, loading, error: loadError, reload } = useLiveResource(
    async (signal) => {
      const [sv, inst, oc] = await Promise.all([
        apiGet<SiteSoftwareView>('/api/server/site-software', { signal }),
        readIfAllowed(apiGet<{ instances: readonly SiteInstanceRow[] }>('/api/server/site-software/instances', { signal }), { instances: [] }),
        apiGet<OneClickData>('/api/server/software/one-click', { signal }).then(
          value => ({ value, failure: null }),
          (failure: unknown) => ({ value: null, failure }),
        ),
      ])
      return { siteView: sv, instances: inst.instances, oneClick: oc.value, oneClickFailure: oc.failure }
    },
  )
  const siteView = data?.siteView ?? null
  const instances = data?.instances ?? []
  const oneClick = data?.oneClick ?? null
  const oneClickError = data?.oneClickFailure ? parseApiFailure(data.oneClickFailure, locale) : null
  const error = actionError ?? (loadError ? parseApiFailure(loadError, locale) : null)
  const load = async () => {
    setError(null)
    await reload()
  }
  // The request answers once the change is checked; the meter shows how its job goes and why it
  // failed, and the lists read the outcome when it ends.
  const followChange = (reply: { readonly job: { readonly id: string } }) => {
    void run.follow(Promise.resolve(reply)).catch(() => {}).finally(() => void reload())
  }

  const [catalogFile, setCatalogFile] = useState<File | null>(null)
  const [releaseKey, setReleaseKey] = useState('')
  const [releaseFile, setReleaseFile] = useState<File | null>(null)
  const [uploadProgress, setUploadProgress] = useState<number | null>(null)

  // One-click deploy
  const [chosenDomainId, setDeployDomainId] = useState('')
  const [chosenAppId, setDeployAppId] = useState('')
  const [chosenVersion, setDeployVersion] = useState('')
  const [deployPath, setDeployPath] = useState('')

  const [confirmInstance, setConfirmInstance] = useState<{
    readonly row: SiteInstanceRow
    readonly action: 'update' | 'remove'
    readonly nextVersion?: string
  } | null>(null)

  const apps = siteView?.host?.catalog.applications ?? []
  const deployDomainId = chosenDomainId || oneClick?.targets[0]?.domainId || ''
  const deployTarget = oneClick?.targets.find(target => target.domainId === deployDomainId)
  const deployAppId = chosenAppId || apps[0]?.id || ''
  const deployVersion = chosenVersion || (chosenAppId ? '' : (apps[0]?.versions[0] ?? ''))
  const offeredSet = new Set(siteView?.offer.offered ?? [])

  const toggleOffer = async (appId: string, nextOffer: boolean) => {
    if (!siteView) return
    setBusy(true)
    setError(null)
    try {
      const current = siteView.offer.offered ?? []
      const next = nextOffer ? [...new Set([...current, appId])] : current.filter(id => id !== appId)
      await apiPut<SiteSoftwareView>('/api/server/site-software', {
        offered: next,
        expectedRevision: siteView.offer.revision,
      })
      await reload()
      pushToast({ title: translate(locale, 'xwhmSoftware.softwareCenter.catalogOfferUpdated'), tone: 'ok' })
    } catch (err) {
      setError(parseActionFailure(err, locale))
    } finally {
      setBusy(false)
    }
  }

  const importCatalog = async () => {
    if (!catalogFile) return
    setBusy(true)
    setError(null)
    try {
      const envelope = await catalogFile.text()
      const res = await apiPost<SiteSoftwareView & { import?: { outcome: string; reason: string | null } }>(
        '/api/server/site-software/catalog',
        { envelope },
      )
      setCatalogFile(null)
      void reload()
      pushToast({
        title:
          res.import?.outcome === 'imported'
            ? translate(locale, 'xwhmSoftware.softwareCenter.signedCatalogImported')
            : translate(locale, 'xwhmSoftware.softwareCenter.catalogImportRefusedReason', {
                reason: reasonLabel(locale, res.import?.reason) ?? stateLabel(locale, 'invalid'),
              }),
        tone: res.import?.outcome === 'imported' ? 'ok' : 'bad',
      })
    } catch (err) {
      setError(parseActionFailure(err, locale, translate(locale, 'xwhmSoftware.softwareCenter.importCatalog')))
    } finally {
      setBusy(false)
    }
  }

  const uploadRelease = async () => {
    const [appId, version] = releaseKey.split('|')
    if (!appId || !version || !releaseFile) return
    setBusy(true)
    setError(null)
    setUploadProgress(0)
    try {
      const chunkBytes = 512 * 1024
      for (let offset = 0; offset < releaseFile.size; offset += chunkBytes) {
        const bytes = new Uint8Array(await releaseFile.slice(offset, offset + chunkBytes).arrayBuffer())
        let binary = ''
        for (let i = 0; i < bytes.length; i += 16384) {
          binary += String.fromCharCode(...bytes.subarray(i, i + 16384))
        }
        await apiPost('/api/server/site-software/artifacts', {
          appId,
          version,
          offset,
          contentBase64: btoa(binary),
        })
        setUploadProgress(Math.min(100, Math.round(((offset + bytes.length) / releaseFile.size) * 100)))
      }
      setReleaseFile(null)
      pushToast({ title: translate(locale, 'xwhmSoftware.softwareCenter.releaseArtifactVerifiedStored'), tone: 'ok' })
      await load()
    } catch (err) {
      setError(parseActionFailure(err, locale, translate(locale, 'xwhmSoftware.softwareCenter.uploadRelease')))
    } finally {
      setBusy(false)
      setUploadProgress(null)
    }
  }

  const deployOneClick = async () => {
    const catalogRev = siteView?.host?.catalog.revision
    if (!deployDomainId || !deployAppId || !deployVersion || !catalogRev) return
    setBusy(true)
    setError(null)
    try {
      const targetInfo = await apiGet<{ target: { revision: string | null; writesAvailable: boolean } }>(
        `/api/server/software/one-click?domainId=${encodeURIComponent(deployDomainId)}${deployPath.trim() ? `&path=${encodeURIComponent(deployPath.trim())}` : ''}`,
      )
      if (!targetInfo.target.revision || !targetInfo.target.writesAvailable) {
        throw new Error(translate(locale, 'xwhmSoftware.softwareCenter.targetDomainNotReadyDeployment'))
      }
      followChange(await apiPost<{ readonly job: { readonly id: string } }>('/api/server/software/one-click/deploy', {
        domainId: deployDomainId,
        appId: deployAppId,
        version: deployVersion,
        path: deployPath.trim(),
        expectedRevision: targetInfo.target.revision,
        expectedCatalogRevision: catalogRev,
      }))
    } catch (err) {
      setError(parseActionFailure(err, locale, translate(locale, 'xwhmSoftware.softwareCenter.deployApplication')))
    } finally {
      setBusy(false)
    }
  }

  const catalogColumns = useMemo<DataTableColumn<SiteCatalogApp>[]>(() => [
    {
      id: 'name',
      header: translate(locale, 'xwhmSoftware.softwareCenter.application'),
      cell: r => (
        <div>
          <div className="font-medium text-text">{r.name}</div>
          <div className="text-[12px] text-muted"><Tech>{r.id}</Tech></div>
        </div>
      ),
      sortValue: r => r.name,
      mobileRole: 'primary',
    },
    {
      id: 'versions',
      header: translate(locale, 'xwhmSoftware.softwareCenter.versionsStored'),
      cell: r => (
        <div className="flex flex-wrap gap-1.5">
          {r.versions.map(v => (
            <StatusBadge
              key={v}
              tone={r.stored.includes(v) ? 'ok' : 'neutral'}
              label={v}
            />
          ))}
        </div>
      ),
      mobileRole: 'secondary',
    },
    {
      id: 'offered',
      header: translate(locale, 'xwhmSoftware.softwareCenter.offeredAccounts'),
      align: 'end',
      mobileRole: 'actions',
      cell: r => (
        <Switch
          checked={offeredSet.has(r.id)}
          disabled={busy || siteView?.host?.catalog.state !== 'read'}
          label={offeredSet.has(r.id) ? translate(locale, 'xwhmSoftware.softwareCenter.offered') : translate(locale, 'xwhmSoftware.softwareCenter.hidden')}
          onCheckedChange={val => void toggleOffer(r.id, val)}
        />
      ),
    },
  ], [busy, locale, offeredSet, siteView?.host?.catalog.state])

  const instanceColumns = useMemo<DataTableColumn<SiteInstanceRow>[]>(() => [
    {
      id: 'account',
      header: translate(locale, 'xwhmSoftware.common.account'),
      cell: r => <Tech>{r.username}</Tech>,
      sortValue: r => r.username,
      mobileRole: 'secondary',
    },
    {
      id: 'site',
      header: translate(locale, 'xwhmSoftware.common.site'),
      cell: r => <Tech>{r.path ? `${r.domain}/${r.path}` : r.domain}</Tech>,
      sortValue: r => r.domain,
      mobileRole: 'primary',
    },
    {
      id: 'app',
      header: translate(locale, 'xwhmSoftware.softwareCenter.application'),
      cell: r => apps.find(a => a.id === r.appId)?.name ?? r.appId,
    },
    {
      id: 'version',
      header: translate(locale, 'xwhmSoftware.common.version'),
      cell: r => <Tech>{r.version}</Tech>,
      mobileRole: 'metric',
    },
    {
      id: 'updated',
      header: translate(locale, 'xwhmSoftware.softwareCenter.updated'),
      cell: r => <TimestampCell value={r.updatedAt} locale={locale} />,
    },
  ], [apps, locale])

  /** The newest release of the copy's application, when the copy has another one. */
  const newer = (row: SiteInstanceRow) => {
    const latest = apps.find(app => app.id === row.appId)?.versions[0]
    return latest === row.version ? undefined : latest
  }

  const instanceActions: readonly RowAction<SiteInstanceRow>[] = [
    {
      id: 'update',
      action: r => {
        const latest = newer(r)
        return latest && (
          <Button
            size="sm"
            variant="secondary"
            disabled={busy || !siteView?.actions.runJobs || r.accountStatus !== 'active'}
            onClick={() => setConfirmInstance({ row: r, action: 'update', nextVersion: latest })}
          >
            {translate(locale, 'xwhmSoftware.softwareCenter.updateV', { v: latest })}
          </Button>
        )
      },
    },
    {
      id: 'uninstall',
      action: r => (
        <Button
          size="sm"
          variant="danger"
          disabled={busy || !siteView?.actions.runJobs || r.accountStatus !== 'active'}
          onClick={() => setConfirmInstance({ row: r, action: 'remove' })}
        >
          {translate(locale, 'xwhmSoftware.softwareCenter.uninstall')}
        </Button>
      ),
    },
  ]

  const releaseOptions = useMemo(
    () =>
      apps.flatMap(app =>
        app.versions.map(ver => ({
          value: `${app.id}|${ver}`,
          label: `${app.name} ${ver}${app.stored.includes(ver) ? ` (${translate(locale, 'xwhmSoftware.softwareCenter.stored')})` : ''}`,
        })),
      ),
    [apps, locale],
  )

  const selectedDeployApp = apps.find(a => a.id === deployAppId)

  return (
    <div className="space-y-4">
      <PageHeader
        title={pageTitle}
        breadcrumbs={breadcrumbs}
        statusPill={siteView && <LiveReadState state={siteView.host?.catalog.state === 'read' ? 'verified' : 'host-gated'} />}
        primaryAction={{
          label: translate(locale, 'common.refresh'),
          icon: <RefreshCw className="size-4" />,
          disabled: loading || busy,
          onClick: () => void load(),
        }}
      />

      <ApiErrorBanner error={error} onRetry={() => void load()} locale={locale} />
      {run.job && <JobProgress job={run.job} />}
      <RunningJobs kindPrefix="application." except={run.job?.id} />

      {loading && !siteView ? (
        <TableSkeleton rows={5} columns={4} />
      ) : (
        <Tabs
          items={[
            {
              value: 'catalog',
              label: translate(locale, 'xwhmSoftware.softwareCenter.catalogOffers'),
              content: (
                <div className="space-y-6">
                  <DataTable
                    rows={apps}
                    columns={catalogColumns}
                    getRowId={r => r.id}
                    getRowLabel={r => r.name}
                    emptyTitle={translate(locale, 'xwhmSoftware.softwareCenter.noSignedCatalogLoaded')}
                  />

                  <Columns peers>
                    <Card>
                      <CardHeader
                        title={translate(locale, 'xwhmSoftware.softwareCenter.signingTrust')}
                        actions={<ServiceStateBadge state={siteView?.host?.trust.state ?? 'unavailable'} locale={locale} />}
                      />
                      <CardBody>
                        <FactGrid
                          columns={2}
                          items={[
                            {
                              id: 'keys',
                              label: translate(locale, 'xwhmSoftware.softwareCenter.keyIds'),
                              value: siteView?.host?.trust.keyIds.join(', ') || '—',
                              technical: true,
                            },
                            {
                              id: 'seq',
                              label: translate(locale, 'xwhmSoftware.softwareCenter.catalogSequence'),
                              value: siteView?.host?.catalog.sequence !== null && siteView?.host?.catalog.sequence !== undefined
                                ? String(siteView.host.catalog.sequence)
                                : '—',
                            },
                            {
                              id: 'expires',
                              label: translate(locale, 'xwhmSoftware.softwareCenter.expires'),
                              value: <TimestampCell value={siteView?.host?.catalog.expiresAt} locale={locale} />,
                            },
                          ]}
                        />
                      </CardBody>
                    </Card>
                    <Card>
                      <CardHeader title={translate(locale, 'xwhmSoftware.softwareCenter.importSignedCatalogEnvelope')} />
                      <CardBody className="flex flex-wrap content-start items-center gap-4">
                        {siteView && !siteView.actions.importCatalog && (
                          <p role="note" className="w-full text-sm text-muted">
                            {translate(locale, 'xwhmSoftware.softwareCenter.serverHasNoCatalogTrust')}
                          </p>
                        )}
                        <input
                          type="file"
                          accept="application/json,.json"
                          disabled={busy}
                          onChange={e => setCatalogFile(e.target.files?.[0] ?? null)}
                          aria-label={translate(locale, 'xwhmSoftware.softwareCenter.signedCatalogFile')}
                          className="ds-input max-w-md"
                        />
                        <Button size="sm" variant="primary" disabled={busy || !siteView?.actions.importCatalog || !catalogFile} onClick={() => void importCatalog()}>
                          {translate(locale, 'xwhmSoftware.softwareCenter.importCatalog')}
                        </Button>
                      </CardBody>
                    </Card>
                  </Columns>
                </div>
              ),
            },
            {
              value: 'instances',
              label: translate(locale, 'xwhmSoftware.softwareCenter.installedCopiesReleases'),
              content: (
                <div className="space-y-6">
                  <DataTable
                    rows={instances}
                    columns={instanceColumns}
                    rowActions={instanceActions}
                    getRowId={r => r.revision}
                    getRowLabel={r => `${r.username} ${r.domain}`}
                    emptyTitle={translate(locale, 'xwhmSoftware.softwareCenter.noInstalledApplications')}
                  />

                  <Card>
                    <CardHeader title={translate(locale, 'xwhmSoftware.softwareCenter.uploadSignedReleaseArchive')} />
                    <CardBody className="flex flex-wrap items-end gap-4">
                      <Field label={translate(locale, 'xwhmSoftware.softwareCenter.release')} className="w-60">
                        {({ id }) => (
                          <Select
                            id={id}
                            value={releaseKey}
                            onValueChange={setReleaseKey}
                            disabled={busy || releaseOptions.length === 0}
                            options={releaseOptions}
                          />
                        )}
                      </Field>
                      <input
                        type="file"
                        disabled={busy}
                        onChange={e => setReleaseFile(e.target.files?.[0] ?? null)}
                        aria-label={translate(locale, 'xwhmSoftware.softwareCenter.releaseFile')}
                        className="ds-input max-w-md"
                      />
                      <Button size="sm" variant="primary" disabled={busy || !siteView?.actions.uploadRelease || !releaseKey || !releaseFile} onClick={() => void uploadRelease()}>
                        {uploadProgress !== null
                          ? translate(locale, 'xwhmSoftware.common.uploadingPct', { pct: uploadProgress })
                          : translate(locale, 'xwhmSoftware.softwareCenter.uploadRelease')}
                      </Button>
                    </CardBody>
                  </Card>
                </div>
              ),
            },
            {
              value: 'deploy',
              label: translate(locale, 'xwhmSoftware.softwareCenter.oneclickDeploy'),
              content: oneClickError ? (
                <ErrorState
                  tone="warn"
                  title={t('states.partialDataTitle')}
                  message={oneClickError.message}
                  unknownOutcome={oneClickError.unknownOutcome}
                  onRetry={() => void load()}
                />
              ) : (
                <Card>
                  <CardHeader
                    title={translate(locale, 'xwhmSoftware.softwareCenter.deploySignedApplicationOntoDomain')}
                    subtitle={translate(locale, 'xwhmSoftware.softwareCenter.selectActiveDomainOfferedApplication')}
                  />
                  <CardBody className="space-y-4">
                    <div className="grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-4 gap-4">
                      <Field label={translate(locale, 'xwhmSoftware.softwareCenter.targetDomain')}>
                        {({ id }) => (
                          <Select
                            id={id}
                            value={deployDomainId}
                            onValueChange={setDeployDomainId}
                            disabled={busy || !oneClick?.targets.length}
                            options={(oneClick?.targets ?? []).map(t => ({
                              value: t.domainId,
                              label: `${t.domain} (${t.username})`,
                            }))}
                          />
                        )}
                      </Field>
                      <Field label={translate(locale, 'xwhmSoftware.softwareCenter.application')}>
                        {({ id }) => (
                          <Select
                            id={id}
                            value={deployAppId}
                            onValueChange={val => {
                              setDeployAppId(val)
                              const found = apps.find(a => a.id === val)
                              setDeployVersion(found?.versions[0] ?? '')
                            }}
                            disabled={busy || apps.length === 0}
                            options={apps.filter(a => offeredSet.has(a.id)).map(a => ({ value: a.id, label: a.name }))}
                          />
                        )}
                      </Field>
                      <Field label={translate(locale, 'xwhmSoftware.common.version')}>
                        {({ id }) => (
                          <Select
                            id={id}
                            value={deployVersion}
                            onValueChange={setDeployVersion}
                            disabled={busy || !selectedDeployApp}
                            options={(selectedDeployApp?.versions ?? []).map(v => ({ value: v, label: v }))}
                          />
                        )}
                      </Field>
                      <FolderPathField
                        label={translate(locale, 'xwhmSoftware.softwareCenter.subdirectoryOptional')}
                        value={deployPath}
                        onChange={setDeployPath}
                        expect="any"
                        account={deployTarget?.username ?? ''}
                        siteRoot={deployTarget?.docRoot}
                        placeholder="blog"
                        disabled={busy}
                      />
                    </div>
                    {oneClick && !oneClick.actions.deploy && (
                      <p role="note" className="text-sm text-muted">
                        {translate(locale, 'xwhmSoftware.softwareCenter.serverCannotDeployApplicationsHas')}
                      </p>
                    )}
                    <Button
                      size="sm"
                      variant="primary"
                      leadingIcon={<PackageCheck className="size-4" />}
                      disabled={busy || !oneClick?.actions.deploy || !deployDomainId || !deployAppId || !deployVersion}
                      onClick={() => void deployOneClick()}
                    >
                      {translate(locale, 'xwhmSoftware.softwareCenter.deployApplication')}
                    </Button>
                  </CardBody>
                </Card>
              ),
            },
          ]}
        />
      )}

      <ConfirmDialog
        reversible={false}
        open={confirmInstance !== null}
        onOpenChange={open => {
          if (!open) setConfirmInstance(null)
        }}
        title={
          confirmInstance?.action === 'update'
            ? translate(locale, 'xwhmSoftware.softwareCenter.updateInstalledApplication')
            : translate(locale, 'xwhmSoftware.softwareCenter.uninstallApplication')
        }
        description={
          confirmInstance?.action === 'update'
            ? translate(locale, 'xwhmSoftware.softwareCenter.applicationFilesReplacedNewVersion')
            : translate(locale, 'xwhmSoftware.softwareCenter.applicationFilesDeletedCannotUndone')
        }
        targetLabel={confirmInstance ? `${confirmInstance.row.domain} (${confirmInstance.row.appId})` : ''}
        destructive={confirmInstance?.action === 'remove'}
        onConfirm={async () => {
          if (!confirmInstance) return
          const { row, action, nextVersion } = confirmInstance
          followChange(await apiPost<{ readonly job: { readonly id: string } }>('/api/server/site-software/instances/jobs', {
            username: row.username,
            domainId: row.domainId,
            path: row.path,
            action,
            expectedRecord: row.revision,
            ...(action === 'update' && nextVersion ? { version: nextVersion } : {}),
          }))
        }}
      />
    </div>
  )
}
