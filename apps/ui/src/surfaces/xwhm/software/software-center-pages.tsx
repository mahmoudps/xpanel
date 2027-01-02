import { Plus, RefreshCw, Trash2 } from 'lucide-react'
import { useCallback, useMemo, useState } from 'react'
import { Bdi } from '../../../components/Bdi.tsx'
import { Button } from '../../../components/Button.tsx'
import { Card, CardBody, CardHeader } from '../../../components/Card.tsx'
import { ConfirmDialog } from '../../../components/ConfirmDialog.tsx'
import { DataTable, type DataTableColumn, type RowAction } from '../../../components/DataTable.tsx'
import { Dialog } from '../../../components/Dialog.tsx'
import { ErrorState } from '../../../components/ErrorState.tsx'
import { Field } from '../../../components/Field.tsx'
import { Input } from '../../../components/Input.tsx'
import { LiveReadState } from '../../../components/LiveReadState.tsx'
import { PageHeader } from '../../../components/PageHeader.tsx'
import { Select } from '../../../components/Select.tsx'
import { TableSkeleton } from '../../../components/Skeleton.tsx'
import { StatusBadge } from '../../../components/StatusBadge.tsx'
import { Tabs } from '../../../components/Tabs.tsx'
import { useToast } from '../../../components/Toast.tsx'
import { apiGet, apiPost } from '../../../lib/api-client.ts'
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
  useWhmPageMeta,
  type ParsedApiFailure,
  type WorkspacePageProps,
} from './shared.tsx'
import { BundlePackages, neededByPanel, type ReviewChange } from './package-jobs.tsx'
import { JobProgress, RunningJobs } from '../../../components/ProgressMeter.tsx'
import { useJobRun } from '../../../lib/jobs.ts'
import { PluginsSection } from './plugins-section.tsx'
import { reasonLabel, stateLabel } from '../../../lib/state-labels.ts'
import { LanguageVersions } from './LanguageVersions.tsx'
import { PearPackages } from './PearPackages.tsx'
import './messages.ts'

/** Catalog categories as the server codes them; runtimes keep their product names. */
const CATEGORY_LABELS: Record<string, string> = {
  cache: 'xwhmSoftware.softwareCenter.categoryLabels.cache',
  developer: 'xwhmSoftware.softwareCenter.categoryLabels.developer',
  media: 'xwhmSoftware.softwareCenter.categoryLabels.media',
  security: 'xwhmSoftware.softwareCenter.categoryLabels.security',
  server: 'xwhmSoftware.softwareCenter.categoryLabels.server',
  utilities: 'xwhmSoftware.softwareCenter.categoryLabels.utilities',
}
const RUNTIME_NAMES: Record<string, string> = { go: 'Go', java: 'Java', nodejs: 'Node.js', perl: 'Perl', php: 'PHP', python: 'Python' }

function categoryLabel(locale: 'en' | 'ar', code: string): string {
  const key = CATEGORY_LABELS[code]
  return key ? translate(locale, key) : RUNTIME_NAMES[code] ?? stateLabel(locale, code)
}

const CATALOG_FILTER_CATEGORIES = ['server', 'cache', 'media', 'security', 'developer', 'utilities'] as const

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
  /** A part of the panel once it is installed: no removal. */
  readonly permanent: boolean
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
        return r.state === 'installed' && !r.permanent && (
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
              value: 'versions',
              label: translate(locale, 'xwhmSoftware.languageVersions.nodePythonVersions'),
              content: <LanguageVersions />,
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
