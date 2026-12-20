import { PackageCheck, Plus, RefreshCw, Trash2, Upload } from 'lucide-react'
import { useCallback, useMemo, useState } from 'react'
import { Bdi } from '../../../components/Bdi.tsx'
import { Button } from '../../../components/Button.tsx'
import { Card, CardBody, CardHeader } from '../../../components/Card.tsx'
import { ConfirmDialog } from '../../../components/ConfirmDialog.tsx'
import { DataTable, type DataTableColumn } from '../../../components/DataTable.tsx'
import { Dialog } from '../../../components/Dialog.tsx'
import { ErrorState } from '../../../components/ErrorState.tsx'
import { Field } from '../../../components/Field.tsx'
import { Input } from '../../../components/Input.tsx'
import { LiveReadState } from '../../../components/LiveReadState.tsx'
import { PageHeader } from '../../../components/PageHeader.tsx'
import { Select } from '../../../components/Select.tsx'
import { TableSkeleton } from '../../../components/Skeleton.tsx'
import { StatusBadge } from '../../../components/StatusBadge.tsx'
import { Switch } from '../../../components/Switch.tsx'
import { Tabs } from '../../../components/Tabs.tsx'
import { useToast } from '../../../components/Toast.tsx'
import { apiGet, apiPost, apiPut } from '../../../lib/api-client.ts'
import { formatBytes, formatNumber } from '../../../lib/formatters.ts'
import { useI18n } from '../../../lib/i18n.tsx'
import { useLiveResource } from '../../../lib/live-resource.ts'
import type { CapabilityState } from '../../../lib/types.ts'
import {
  ApiErrorBanner,
  FactGrid,
  JobReceiptBanner,
  parseApiFailure,
  ServiceStateBadge,
  Tech,
  TimestampCell,
  useWhmPageMeta,
  type ParsedApiFailure,
  type WorkspacePageProps,
} from './shared.tsx'
import { bi, biTpl } from './shared.tsx'
import {
  BundlePackages, PackageControls, PackageLogs, PackageProgress, PackageResult, usePackageRefresh,
  type PackageJob, type ReviewChange,
} from './package-jobs.tsx'
import { stateLabel } from '../../../lib/state-labels.ts'
import { PearPackages } from './PearPackages.tsx'

/** Catalog categories as the server codes them; runtimes keep their product names. */
const CATEGORY_LABELS: Record<string, readonly [string, string]> = {
  cache: ['Caching', 'التخزين المؤقت'],
  developer: ['Developer tools', 'أدوات المطورين'],
  go: ['Go', 'Go'],
  java: ['Java', 'Java'],
  media: ['Media', 'الوسائط'],
  nodejs: ['Node.js', 'Node.js'],
  perl: ['Perl', 'Perl'],
  php: ['PHP', 'PHP'],
  python: ['Python', 'Python'],
  security: ['Security', 'الأمان'],
  utilities: ['Utilities', 'أدوات مساعدة'],
}

function categoryLabel(locale: 'en' | 'ar', code: string): string {
  const label = CATEGORY_LABELS[code]
  return label ? bi(locale, label[0], label[1]) : stateLabel(locale, code)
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
  readonly activeJob: PackageJob | null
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
  const [logId, setLogId] = useState<string | null>(null)
  const [busy, setBusy] = useState(false)
  const [actionError, setError] = useState<ParsedApiFailure | null>(null)
  const [preview, setPreview] = useState<SoftwarePreviewPayload['preview'] | null>(null)
  const [acceptExtras, setAcceptExtras] = useState(false)
  const [jobReceipt, setJobReceipt] = useState<{ id: string } | null>(null)

  // The catalog and OS tabs share one package revision, including live transactions.
  const path = kind === 'catalog' ? '/api/server/software-center' : `/api/server/software-center?page=${kind}`
  const { data: view, loading, error: loadError, stale, reload } = useLiveResource(
    (signal) => apiGet<SoftwareCenterView>(path, { signal }),
    { topics: ['state', 'job', 'host:services'], deps: [kind, locale] },
  )
  const active = view?.components.some(row => row.activeJob) ?? false
  usePackageRefresh(active || stale || (Boolean(jobReceipt) && view?.state === 'unavailable'), reload)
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
      setAcceptExtras(false)
      try {
        const res = await apiPost<SoftwarePreviewPayload>('/api/server/software-center/preview', {
          action,
          componentIds: [componentId],
          packageNames,
          expectedRevision: view.revision,
        })
        setPreview(res.preview)
      } catch (err) {
        setError(parseApiFailure(err, locale))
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
        const res = await apiPost<{ job: { id: string } }>('/api/server/software-center/apply', {
          action: preview.action,
          componentIds: preview.componentIds,
          packageNames: preview.packageNames,
          expectedRevision: preview.revision,
          ...(preview.extraRemovalsFingerprint ? { acceptExtraRemovals: preview.extraRemovalsFingerprint } : {}),
        })
        setJobReceipt({ id: res.job.id })
        await reload()
      } catch (err) {
        setError(parseApiFailure(err, locale))
        await reload()
      } finally {
        setPreview(null)
        setPendingId(null)
        setBusy(false)
      }
    },
    [reload, locale, preview, stale, view],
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
    acceptExtras,
    setAcceptExtras,
    load,
    applyPreview,
    table: {
      busy,
      pendingId,
      canManage: view?.actions.manage === true && !stale,
      canCancel: view?.actions.cancel === true && !stale,
      onAction: openPreview,
      onLog: setLogId,
      reload,
    },
    feedback: (
      <>
        {stale && <ErrorState message={t('softwareCenter.stale')} onRetry={() => void reload()} />}
        {view?.state === 'unavailable' && <ErrorState hostGated message={view.reason || t('common.unavailable')} />}
        {jobReceipt && !view?.components.some(row => row.activeJob?.id === jobReceipt.id) && (
          <PackageResult key={jobReceipt.id} id={jobReceipt.id} onLog={setLogId} />
        )}
        {logId && <PackageLogs key={logId} id={logId} onClose={() => setLogId(null)} />}
      </>
    ),
  }
}

function ComponentTable({
  rows,
  locale,
  busy,
  canManage,
  canCancel,
  onAction,
  pendingId,
  onLog,
  reload,
  toolbarExtra,
}: {
  readonly rows: readonly SoftwareComponentRow[]
  readonly locale: 'en' | 'ar'
  readonly busy: boolean
  readonly canManage: boolean
  readonly canCancel: boolean
  readonly pendingId: string | null
  readonly onAction: ReviewChange
  readonly onLog: (jobId: string) => void
  readonly reload: () => Promise<void>
  readonly toolbarExtra?: React.ReactNode
}) {
  const { t } = useI18n()
  const columns = useMemo<DataTableColumn<SoftwareComponentRow>[]>(() => [
    {
      id: 'name',
      header: bi(locale, 'Component', 'المكوّن'),
      cell: r => (
        <div className="space-y-0.5">
          <div className="font-medium text-text">{r.name}</div>
          <div className="text-[12px] text-muted wrap-anywhere">
            <Tech>{r.packages.map(name => {
              const installed = r.installed.find(pkg => pkg.name === name)
              return installed ? `${name} ${installed.versions.join(', ')}` : name
            }).join(' · ')}</Tech>
          </div>
        </div>
      ),
      sortValue: r => r.name,
      mobileRole: 'primary',
    },
    {
      id: 'category',
      header: bi(locale, 'Category', 'الفئة'),
      cell: r => (r.phpVersion ? <Tech>{`PHP ${r.phpVersion}`}</Tech> : categoryLabel(locale, r.category)),
      sortValue: r => r.category,
      mobileRole: 'secondary',
    },
    {
      id: 'state',
      header: bi(locale, 'State', 'الحالة'),
      cell: r => r.activeJob ? <PackageProgress job={r.activeJob} /> :
        pendingId === r.id ? <StatusBadge label={t('common.pending')} tone="info" /> :
        <ServiceStateBadge state={r.state} locale={locale} />,
      sortValue: r => r.activeJob?.phase ?? r.state,
      mobileRole: 'metric',
    },
    {
      id: 'estimate',
      header: bi(locale, 'Footprint', 'الاستهلاك المقدر'),
      align: 'end',
      className: 'max-sm:col-start-2 max-sm:row-start-1',
      cell: r => (
        <Bdi className="tabular-nums text-[13px] text-text-2">
          {formatBytes(r.estimate.diskMb * 1048576, locale)}
        </Bdi>
      ),
    },
    {
      id: 'actions',
      header: bi(locale, 'Actions', 'الإجراءات'),
      align: 'end',
      mobileRole: 'actions',
      cell: r => {
        if (r.activeJob) return (
          <PackageControls key={r.activeJob.id} job={r.activeJob} name={r.name} disabled={!canCancel} onLog={onLog} reload={reload} />
        )
        if (r.state === 'partial') return (
          <BundlePackages key={JSON.stringify(r.installed)} row={r} disabled={busy || !canManage} review={onAction} />
        )
        const canInstall = r.state === 'absent'
        const canRemove = r.state === 'installed'
        return (
          <div className="flex flex-wrap justify-end gap-2">
            {canInstall && (
              <Button
                size="sm"
                variant="primary"
                disabled={busy || !canManage}
                onClick={() => onAction('install', r.id)}
              >
                {bi(locale, 'Install', 'تثبيت')}
              </Button>
            )}
            {canRemove && (
              <Button
                size="sm"
                variant="danger"
                disabled={busy || !canManage}
                onClick={() => onAction('remove', r.id)}
              >
                {bi(locale, 'Remove', 'إزالة')}
              </Button>
            )}
          </div>
        )
      },
    },
  ], [busy, canManage, canCancel, locale, onAction, pendingId, onLog, reload, t])

  return (
    <DataTable
      rows={rows}
      columns={columns}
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
  acceptExtras,
  onAcceptExtrasChange,
  onConfirm,
  busy,
  stale,
  locale,
}: {
  readonly preview: SoftwarePreviewPayload['preview'] | null
  readonly onClose: () => void
  readonly acceptExtras: boolean
  readonly onAcceptExtrasChange: (val: boolean) => void
  readonly onConfirm: () => void
  readonly busy: boolean
  readonly stale: boolean
  readonly locale: 'en' | 'ar'
}) {
  const { t } = useI18n()
  const needsExtraAck = Boolean(preview && preview.extraRemovals.length > 0)
  return (
    <Dialog
      open={preview !== null}
      onOpenChange={open => {
        if (!open && !busy) onClose()
      }}
      title={bi(locale, 'Package change preview', 'معاينة تغييرات الحزم')}
      description={
        preview?.state === 'ready'
          ? bi(locale, 'Review the package transaction before submitting the host job.', 'راجع معاملة الحزم قبل إرسال مهمة الخادم.')
          : biTpl(locale, 'Transaction refused: {reason}', 'تم رفض المعاملة: {reason}', {
              reason: preview?.reason ?? 'unavailable',
            })
      }
      footer={
        <>
          <Button variant="secondary" onClick={onClose} disabled={busy}>
            {bi(locale, 'Cancel', 'إلغاء')}
          </Button>
          <Button
            variant={preview?.action === 'remove' ? 'danger' : 'primary'}
            loading={busy}
            disabled={busy || stale || preview?.state !== 'ready' || (needsExtraAck && !acceptExtras)}
            onClick={onConfirm}
          >
            {preview?.action === 'remove' ? t('softwareCenter.remove') : t('softwareCenter.install')}
          </Button>
        </>
      }
    >
      {preview && (
        <div className="space-y-6">
          {stale && <ErrorState message={t('softwareCenter.stale')} />}
          <FactGrid
            columns={2}
            items={[
              {
                id: 'mem',
                label: bi(locale, 'Estimated memory', 'الذاكرة المقدرة'),
                value: formatBytes(preview.estimate.memoryMb * 1048576, locale),
              },
              {
                id: 'disk',
                label: bi(locale, 'Estimated disk', 'المساحة المقدرة'),
                value: formatBytes(preview.estimate.diskMb * 1048576, locale),
              },
            ]}
          />

          <p className="wrap-anywhere">{t('softwareCenter.reviewed')} <Tech>{preview.packageNames.join(', ')}</Tech></p>
          {preview.packages.upgrade.length > 0 && (
            <div className="space-y-2">
              <p className="text-[13px] font-semibold text-text">{t('softwareCenter.upgrades')}</p>
              <ul className="ps-5 text-[13px] text-text-2">
                {preview.packages.upgrade.map(p => (
                  <li key={p.name}><Tech>{`${p.name} ${p.from ?? '—'} → ${p.to ?? '—'}`}</Tech></li>
                ))}
              </ul>
            </div>
          )}

          {preview.packages.install.length > 0 && (
            <div className="space-y-1">
              <p className="text-[13px] font-semibold text-text">{bi(locale, 'Packages to install', 'حزم للتثبيت')}</p>
              <ul className="ps-5 text-[13px] text-text-2">
                {preview.packages.install.map(p => (
                  <li key={p.name}><Tech>{`${p.name} ${p.to ?? ''}`}</Tech></li>
                ))}
              </ul>
            </div>
          )}

          {preview.packages.remove.length > 0 && (
            <div className="space-y-1">
              <p className="text-[13px] font-semibold text-text">{bi(locale, 'Packages to remove', 'حزم للإزالة')}</p>
              <ul className="ps-5 text-[13px] text-text-2">
                {preview.packages.remove.map(p => (
                  <li key={p.name}><Tech>{p.name}</Tech></li>
                ))}
              </ul>
            </div>
          )}

          {needsExtraAck && (
            <div className="rounded-control border border-warn-line bg-warn-soft p-3 space-y-2">
              <p className="text-[13px] font-semibold text-text">
                {bi(locale, 'Additional packages will also be removed:', 'ستُزال حزم إضافية أيضاً:')}
              </p>
              <p className="text-[13px] font-mono text-text-2">
                <Tech>{preview.extraRemovals.join(', ')}</Tech>
              </p>
              <Switch
                checked={acceptExtras}
                onCheckedChange={onAcceptExtrasChange}
                label={bi(locale, 'I reviewed these extra removals', 'راجعت عمليات الإزالة الإضافية')}
              />
            </div>
          )}
        </div>
      )}
    </Dialog>
  )
}

export function SoftwareCatalogPage(props: WorkspacePageProps) {
  const { locale, pageTitle, breadcrumbs } = useWhmPageMeta(props)
  const { pushToast } = useToast()
  const sc = useSoftwareCenter('catalog', locale)
  const [categoryFilter, setCategoryFilter] = useState('')

  // Distro packages tab
  const [distroPageFilter, setDistroPageFilter] = useState('')

  // Plugin import
  const [pluginFile, setPluginFile] = useState<File | null>(null)
  const [pluginOverwrite, setPluginOverwrite] = useState(false)

  const filteredCatalog = (sc.view?.components ?? []).filter(c =>
    c.page === 'catalog' && (!categoryFilter || c.category === categoryFilter))
  const distroRows = (sc.view?.components ?? []).filter(c => !distroPageFilter || c.page === distroPageFilter)

  const importPlugin = async () => {
    if (!pluginFile) return
    sc.setBusy(true)
    sc.setError(null)
    try {
      const parsed = JSON.parse(await pluginFile.text()) as unknown
      await apiPost('/api/server/plugins', { package: parsed, overwrite: pluginOverwrite })
      setPluginFile(null)
      pushToast({ title: bi(locale, 'Plugin package imported.', 'تم استيراد حزمة الإضافة.'), tone: 'ok' })
    } catch (err) {
      sc.setError(parseApiFailure(err, locale))
    } finally {
      sc.setBusy(false)
    }
  }

  const capState: CapabilityState =
    !sc.stale && sc.view?.state === 'read' ? 'verified' : sc.view?.state === 'unavailable' ? 'host-gated' : 'unavailable'

  return (
    <div className="space-y-4">
      <PageHeader
        title={pageTitle}
        breadcrumbs={breadcrumbs}
        statusPill={<LiveReadState state={capState} />}
        primaryAction={{
          label: bi(locale, 'Refresh', 'تحديث'),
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
              label: bi(locale, 'Software center', 'مركز البرمجيات'),
              content: (
                <ComponentTable
                  rows={filteredCatalog}
                  locale={locale}
                  {...sc.table}
                  toolbarExtra={
                    <Select
                      ariaLabel={bi(locale, 'Category', 'الفئة')}
                      value={categoryFilter}
                      onValueChange={setCategoryFilter}
                      className="w-44"
                      options={[
                        { value: '', label: bi(locale, 'All categories', 'جميع الفئات') },
                        ...CATALOG_FILTER_CATEGORIES.map(value => ({ value, label: categoryLabel(locale, value) })),
                      ]}
                    />
                  }
                />
              ),
            },
            {
              value: 'distro',
              label: bi(locale, 'OS distribution packages', 'حزم توزيعة النظام'),
              content: (
                <ComponentTable
                  rows={distroRows}
                  locale={locale}
                  {...sc.table}
                  toolbarExtra={
                    <Select
                      ariaLabel={bi(locale, 'Scope', 'النطاق')}
                      value={distroPageFilter}
                      onValueChange={setDistroPageFilter}
                      className="w-44"
                      options={[
                        { value: '', label: bi(locale, 'All scopes', 'جميع النطاقات') },
                        { value: 'catalog', label: bi(locale, 'Catalog', 'الدليل') },
                        { value: 'runtime', label: bi(locale, 'Runtimes', 'بيئات التشغيل') },
                        { value: 'module', label: bi(locale, 'Modules', 'الوحدات') },
                      ]}
                    />
                  }
                />
              ),
            },
            {
              value: 'plugin',
              label: bi(locale, 'Import plugin', 'استيراد إضافة'),
              content: (
                <Card>
                  <CardHeader
                    title={bi(locale, 'Import panel plugin package', 'استيراد حزمة إضافة للوحة')}
                    subtitle={bi(
                      locale,
                      'Registers links and icons on the account home page; no third-party code executes.',
                      'يسجل الروابط والأيقونات في الصفحة الرئيسية للحساب؛ لا يتم تنفيذ أي شيفرة خارجية.',
                    )}
                  />
                  <CardBody className="space-y-4">
                    <input
                      type="file"
                      accept="application/json,.json"
                      disabled={sc.busy}
                      onChange={e => setPluginFile(e.target.files?.[0] ?? null)}
                      aria-label={bi(locale, 'Plugin package file', 'ملف حزمة الإضافة')}
                      className="ds-input max-w-md"
                    />
                    <Switch
                      checked={pluginOverwrite}
                      onCheckedChange={setPluginOverwrite}
                      disabled={sc.busy}
                      label={bi(locale, 'Replace existing plugin of the same name', 'استبدال الإضافة الموجودة بنفس الاسم')}
                    />
                    <Button
                      size="sm"
                      variant="primary"
                      leadingIcon={<Upload className="size-4" />}
                      disabled={sc.busy || !pluginFile}
                      onClick={() => void importPlugin()}
                    >
                      {bi(locale, 'Import plugin', 'استيراد الإضافة')}
                    </Button>
                  </CardBody>
                </Card>
              ),
            },
          ]}
        />
      )}

      <PreviewChangeDialog
        preview={sc.preview}
        onClose={() => sc.setPreview(null)}
        acceptExtras={sc.acceptExtras}
        onAcceptExtrasChange={sc.setAcceptExtras}
        onConfirm={() => void sc.applyPreview()}
        busy={sc.busy}
        stale={sc.stale}
        locale={locale}
      />
    </div>
  )
}

export function AppRuntimesPage(props: WorkspacePageProps) {
  const { locale, pageTitle, breadcrumbs } = useWhmPageMeta(props)
  const { pushToast } = useToast()
  const sc = useSoftwareCenter('runtime', locale)
  const [runtimeFilter, setRuntimeFilter] = useState('')

  const [chosenPyAccount, setPyAccount] = useState('')
  const [chosenPyVersion, setPyVersion] = useState('')
  const [pyName, setPyName] = useState('')
  const [confirmRemoveEnv, setConfirmRemoveEnv] = useState<{ account: string; name: string; revision: string } | null>(null)

  const { data: pyData, reload: loadPython } = useLiveResource((signal) =>
    apiGet<PythonProjectsView>('/api/server/application-projects', { signal }).catch(() => null),
  )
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
      header: bi(locale, 'Environment', 'البيئة'),
      cell: r => <Tech>{r.name}</Tech>,
      sortValue: r => r.name,
      mobileRole: 'primary',
    },
    {
      id: 'account',
      header: bi(locale, 'Account', 'الحساب'),
      cell: r => <Tech>{r.account}</Tech>,
      sortValue: r => r.account,
      mobileRole: 'secondary',
    },
    {
      id: 'version',
      header: bi(locale, 'Python', 'إصدار Python'),
      cell: r => <Tech>{`Python ${r.version}`}</Tech>,
      mobileRole: 'metric',
    },
    {
      id: 'state',
      header: bi(locale, 'State', 'الحالة'),
      cell: r => <ServiceStateBadge state={r.state === 'failed' ? 'failed' : r.state === 'running' ? 'queued' : 'ready'} locale={locale} />,
    },
    {
      id: 'actions',
      header: bi(locale, 'Actions', 'الإجراءات'),
      align: 'end',
      mobileRole: 'actions',
      cell: r => (
        <Button
          size="sm"
          variant="danger"
          disabled={sc.busy || !pyData?.available}
          onClick={() => setConfirmRemoveEnv({ account: r.account, name: r.name, revision: r.revision })}
        >
          <Trash2 className="size-4" aria-hidden="true" />
        </Button>
      ),
    },
  ], [locale, pyData?.available, sc.busy])

  const capState: CapabilityState =
    !sc.stale && sc.view?.state === 'read' ? 'verified' : sc.view?.state === 'unavailable' ? 'host-gated' : 'unavailable'

  return (
    <div className="space-y-4">
      <PageHeader
        title={pageTitle}
        breadcrumbs={breadcrumbs}
        statusPill={<LiveReadState state={capState} />}
        primaryAction={{
          label: bi(locale, 'Refresh', 'تحديث'),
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
              label: bi(locale, 'System runtimes', 'بيئات تشغيل النظام'),
              content: (
                <ComponentTable
                  rows={filtered}
                  locale={locale}
                  {...sc.table}
                  toolbarExtra={
                    <Select
                      ariaLabel={bi(locale, 'Runtime family', 'عائلة التشغيل')}
                      value={runtimeFilter}
                      onValueChange={setRuntimeFilter}
                      className="w-40"
                      options={[
                        { value: '', label: bi(locale, 'All runtimes', 'الكل') },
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
              label: bi(locale, 'Python virtual environments', 'بيئات Python الافتراضية'),
              content: (
                <div className="space-y-4">
                  <Card>
                    <CardHeader title={bi(locale, 'Create Python environment', 'إنشاء بيئة Python')} />
                    <CardBody className="flex flex-wrap items-end gap-4">
                      <Field label={bi(locale, 'Account', 'الحساب')} className="min-w-[180px]">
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
                      <Field label={bi(locale, 'Python version', 'إصدار Python')} className="w-40">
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
                      <Field label={bi(locale, 'Environment name', 'اسم البيئة')} className="min-w-[200px]">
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
                            pushToast({ title: bi(locale, 'Python environment created.', 'تم إنشاء بيئة Python.'), tone: 'ok' })
                            await loadPython()
                          } catch (err) {
                            sc.setError(parseApiFailure(err, locale))
                          } finally {
                            sc.setBusy(false)
                          }
                        }}
                      >
                        {bi(locale, 'Create environment', 'إنشاء البيئة')}
                      </Button>
                    </CardBody>
                  </Card>

                  <DataTable
                    rows={pyEnvs}
                    columns={envColumns}
                    getRowId={r => `${r.account}/${r.name}`}
                    getRowLabel={r => r.name}
                    emptyTitle={bi(locale, 'No virtual environments', 'لا توجد بيئات افتراضية')}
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
        acceptExtras={sc.acceptExtras}
        onAcceptExtrasChange={sc.setAcceptExtras}
        onConfirm={() => void sc.applyPreview()}
        busy={sc.busy}
        stale={sc.stale}
        locale={locale}
      />

      <ConfirmDialog
        open={confirmRemoveEnv !== null}
        onOpenChange={open => {
          if (!open) setConfirmRemoveEnv(null)
        }}
        title={bi(locale, 'Remove Python environment?', 'إزالة بيئة Python؟')}
        description={bi(locale, 'The environment folder will be deleted from the account home.', 'سيتم حذف مجلد البيئة من منزل الحساب.')}
        targetLabel={confirmRemoveEnv ? `${confirmRemoveEnv.account}/${confirmRemoveEnv.name}` : undefined}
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
          pushToast({ title: bi(locale, 'Environment removed.', 'تمت إزالة البيئة.'), tone: 'ok' })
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
          label: bi(locale, 'Refresh', 'تحديث'),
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
            label: bi(locale, 'Modules', 'الوحدات'),
            content: sc.loading && !sc.view ? (
                <TableSkeleton rows={6} columns={5} />
              ) : (
                <ComponentTable
                  rows={filtered}
                  locale={locale}
                  {...sc.table}
                  toolbarExtra={
                    <Select
                      ariaLabel={bi(locale, 'Module group', 'مجموعة الوحدات')}
                      value={groupFilter}
                      onValueChange={setGroupFilter}
                      className="w-44"
                      options={[
                        { value: '', label: bi(locale, 'All modules', 'جميع الوحدات') },
                        ...(sc.view?.phpVersions ?? []).map(v => ({ value: v, label: `PHP ${v}` })),
                        { value: 'perl', label: bi(locale, 'Perl modules', 'وحدات Perl') },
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
        acceptExtras={sc.acceptExtras}
        onAcceptExtrasChange={sc.setAcceptExtras}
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
  const { locale, pageTitle, breadcrumbs } = useWhmPageMeta(props)
  const { pushToast } = useToast()

  const [busy, setBusy] = useState(false)
  const [actionError, setError] = useState<ParsedApiFailure | null>(null)
  const [jobReceipt, setJobReceipt] = useState<{ id: string } | null>(null)

  const { data, loading, error: loadError, reload } = useLiveResource(
    async (signal) => {
      const [sv, inst, oc] = await Promise.all([
        apiGet<SiteSoftwareView>('/api/server/site-software', { signal }),
        apiGet<{ instances: readonly SiteInstanceRow[] }>('/api/server/site-software/instances', { signal }).catch(() => ({ instances: [] })),
        apiGet<OneClickData>('/api/server/software/one-click', { signal }).catch(() => null),
      ])
      return { siteView: sv, instances: inst.instances, oneClick: oc }
    },
  )
  const siteView = data?.siteView ?? null
  const instances = data?.instances ?? []
  const oneClick = data?.oneClick ?? null
  const error = actionError ?? (loadError ? parseApiFailure(loadError, locale) : null)
  const load = async () => {
    setError(null)
    await reload()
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
      pushToast({ title: bi(locale, 'Catalog offer updated.', 'تم تحديث عروض الدليل.'), tone: 'ok' })
    } catch (err) {
      setError(parseApiFailure(err, locale))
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
            ? bi(locale, 'Signed catalog imported.', 'تم استيراد الدليل الموقع.')
            : biTpl(locale, 'Catalog import refused: {reason}', 'تم رفض استيراد الدليل: {reason}', {
                reason: res.import?.reason ?? 'invalid',
              }),
        tone: res.import?.outcome === 'imported' ? 'ok' : 'bad',
      })
    } catch (err) {
      setError(parseApiFailure(err, locale))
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
      pushToast({ title: bi(locale, 'Release artifact verified and stored.', 'تم التحقق من حزمة الإصدار وحفظها.'), tone: 'ok' })
      await load()
    } catch (err) {
      setError(parseApiFailure(err, locale))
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
        throw new Error(bi(locale, 'Target domain is not ready for deployment.', 'النطاق المحدد غير جاهز للنشر.'))
      }
      const res = await apiPost<{ job: { id: string } }>('/api/server/software/one-click/deploy', {
        domainId: deployDomainId,
        appId: deployAppId,
        version: deployVersion,
        path: deployPath.trim(),
        expectedRevision: targetInfo.target.revision,
        expectedCatalogRevision: catalogRev,
      })
      setJobReceipt(res.job)
      pushToast({ title: bi(locale, 'One-click deployment job submitted.', 'تم إرسال مهمة النشر السريع.'), tone: 'ok' })
      await load()
    } catch (err) {
      setError(parseApiFailure(err, locale))
    } finally {
      setBusy(false)
    }
  }

  const catalogColumns = useMemo<DataTableColumn<SiteCatalogApp>[]>(() => [
    {
      id: 'name',
      header: bi(locale, 'Application', 'التطبيق'),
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
      header: bi(locale, 'Versions (stored)', 'الإصدارات (المخزنة)'),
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
      header: bi(locale, 'Offered to accounts', 'متاح للحسابات'),
      align: 'end',
      mobileRole: 'actions',
      cell: r => (
        <Switch
          checked={offeredSet.has(r.id)}
          disabled={busy || siteView?.host?.catalog.state !== 'read'}
          label={offeredSet.has(r.id) ? bi(locale, 'Offered', 'معروض') : bi(locale, 'Hidden', 'مخفي')}
          onCheckedChange={val => void toggleOffer(r.id, val)}
        />
      ),
    },
  ], [busy, locale, offeredSet, siteView?.host?.catalog.state])

  const instanceColumns = useMemo<DataTableColumn<SiteInstanceRow>[]>(() => [
    {
      id: 'account',
      header: bi(locale, 'Account', 'الحساب'),
      cell: r => <Tech>{r.username}</Tech>,
      sortValue: r => r.username,
      mobileRole: 'secondary',
    },
    {
      id: 'site',
      header: bi(locale, 'Site', 'الموقع'),
      cell: r => <Tech>{r.path ? `${r.domain}/${r.path}` : r.domain}</Tech>,
      sortValue: r => r.domain,
      mobileRole: 'primary',
    },
    {
      id: 'app',
      header: bi(locale, 'Application', 'التطبيق'),
      cell: r => apps.find(a => a.id === r.appId)?.name ?? r.appId,
    },
    {
      id: 'version',
      header: bi(locale, 'Version', 'الإصدار'),
      cell: r => <Tech>{r.version}</Tech>,
      mobileRole: 'metric',
    },
    {
      id: 'updated',
      header: bi(locale, 'Updated', 'التحديث'),
      cell: r => <TimestampCell value={r.updatedAt} locale={locale} />,
    },
    {
      id: 'actions',
      header: bi(locale, 'Actions', 'الإجراءات'),
      align: 'end',
      mobileRole: 'actions',
      cell: r => {
        const latest = apps.find(a => a.id === r.appId)?.versions[0]
        const canUpdate = latest && latest !== r.version
        return (
          <div className="flex flex-wrap justify-end gap-2">
            {canUpdate && (
              <Button
                size="sm"
                variant="secondary"
                disabled={busy || !siteView?.actions.runJobs || r.accountStatus !== 'active'}
                onClick={() => setConfirmInstance({ row: r, action: 'update', nextVersion: latest })}
              >
                {biTpl(locale, 'Update to {v}', 'ترقية إلى {v}', { v: latest })}
              </Button>
            )}
            <Button
              size="sm"
              variant="danger"
              disabled={busy || !siteView?.actions.runJobs || r.accountStatus !== 'active'}
              onClick={() => setConfirmInstance({ row: r, action: 'remove' })}
            >
              {bi(locale, 'Uninstall', 'إلغاء التثبيت')}
            </Button>
          </div>
        )
      },
    },
  ], [apps, busy, locale])

  const releaseOptions = useMemo(
    () =>
      apps.flatMap(app =>
        app.versions.map(ver => ({
          value: `${app.id}|${ver}`,
          label: `${app.name} ${ver}${app.stored.includes(ver) ? ` (${bi(locale, 'Stored', 'مخزن')})` : ''}`,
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
        statusPill={
          <LiveReadState
            state={siteView?.host?.catalog.state === 'read' ? 'verified' : 'host-gated'}
          />
        }
        primaryAction={{
          label: bi(locale, 'Refresh', 'تحديث'),
          icon: <RefreshCw className="size-4" />,
          disabled: loading || busy,
          onClick: () => void load(),
        }}
      />

      <ApiErrorBanner error={error} onRetry={() => void load()} locale={locale} />
      {jobReceipt && <JobReceiptBanner jobId={jobReceipt.id} locale={locale} />}

      {loading && !siteView ? (
        <TableSkeleton rows={5} columns={4} />
      ) : (
        <Tabs
          items={[
            {
              value: 'catalog',
              label: bi(locale, 'Catalog & offers', 'الدليل والعروض'),
              content: (
                <div className="space-y-6">
                  <DataTable
                    rows={apps}
                    columns={catalogColumns}
                    getRowId={r => r.id}
                    getRowLabel={r => r.name}
                    emptyTitle={bi(locale, 'No signed catalog loaded', 'لم يتم تحميل دليل موقع')}
                  />

                  <Card>
                    <CardBody>
                      <FactGrid
                        columns={4}
                        items={[
                          {
                            id: 'trust',
                            label: bi(locale, 'Signing trust', 'ثقة التوقيع'),
                            value: <ServiceStateBadge state={siteView?.host?.trust.state ?? 'unavailable'} locale={locale} />,
                          },
                          {
                            id: 'keys',
                            label: bi(locale, 'Key IDs', 'معرفات المفاتيح'),
                            value: siteView?.host?.trust.keyIds.join(', ') || '—',
                            technical: true,
                          },
                          {
                            id: 'seq',
                            label: bi(locale, 'Catalog sequence', 'تسلسل الدليل'),
                            value: siteView?.host?.catalog.sequence !== null && siteView?.host?.catalog.sequence !== undefined
                              ? formatNumber(siteView.host.catalog.sequence, locale)
                              : '—',
                          },
                          {
                            id: 'expires',
                            label: bi(locale, 'Expires', 'تاريخ الانتهاء'),
                            value: <TimestampCell value={siteView?.host?.catalog.expiresAt} locale={locale} />,
                          },
                        ]}
                      />
                    </CardBody>
                  </Card>

                  <Card>
                    <CardHeader title={bi(locale, 'Import signed catalog envelope', 'استيراد ملف الدليل الموقع')} />
                    <CardBody className="flex flex-wrap items-center gap-4">
                      {siteView && !siteView.actions.importCatalog && (
                        <p role="note" className="w-full text-sm text-muted">
                          {bi(
                            locale,
                            'This server has no catalog trust key, so it cannot import catalogs, upload releases or install applications.',
                            'لا يملك هذا الخادم مفتاح ثقة للدليل، لذا لا يستطيع استيراد الأدلة أو رفع الإصدارات أو تثبيت التطبيقات.',
                          )}
                        </p>
                      )}
                      <input
                        type="file"
                        accept="application/json,.json"
                        disabled={busy}
                        onChange={e => setCatalogFile(e.target.files?.[0] ?? null)}
                        aria-label={bi(locale, 'Signed catalog file', 'ملف الدليل الموقع')}
                        className="ds-input max-w-md"
                      />
                      <Button size="sm" variant="primary" disabled={busy || !siteView?.actions.importCatalog || !catalogFile} onClick={() => void importCatalog()}>
                        {bi(locale, 'Import catalog', 'استيراد الدليل')}
                      </Button>
                    </CardBody>
                  </Card>
                </div>
              ),
            },
            {
              value: 'instances',
              label: bi(locale, 'Installed copies & releases', 'النسخ المثبتة والإصدارات'),
              content: (
                <div className="space-y-6">
                  <DataTable
                    rows={instances}
                    columns={instanceColumns}
                    getRowId={r => r.revision}
                    getRowLabel={r => `${r.username} ${r.domain}`}
                    emptyTitle={bi(locale, 'No installed applications', 'لا توجد تطبيقات مثبتة')}
                  />

                  <Card>
                    <CardHeader title={bi(locale, 'Upload signed release archive', 'رفع أرشيف إصدار موقع')} />
                    <CardBody className="flex flex-wrap items-end gap-4">
                      <Field label={bi(locale, 'Release', 'الإصدار')} className="min-w-[240px]">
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
                        aria-label={bi(locale, 'Release file', 'ملف الإصدار')}
                        className="ds-input max-w-md"
                      />
                      <Button size="sm" variant="primary" disabled={busy || !siteView?.actions.uploadRelease || !releaseKey || !releaseFile} onClick={() => void uploadRelease()}>
                        {uploadProgress !== null
                          ? biTpl(locale, 'Uploading {pct}%', 'جارٍ الرفع {pct}%', { pct: uploadProgress })
                          : bi(locale, 'Upload release', 'رفع الإصدار')}
                      </Button>
                    </CardBody>
                  </Card>
                </div>
              ),
            },
            {
              value: 'deploy',
              label: bi(locale, 'One-click deploy', 'النشر بنقرة واحدة'),
              content: (
                <Card>
                  <CardHeader
                    title={bi(locale, 'Deploy signed application onto domain', 'نشر تطبيق موقع على نطاق')}
                    subtitle={bi(
                      locale,
                      'Select an active domain, offered application, and optional subdirectory.',
                      'اختر نطاقاً نشطاً وتطبيقاً معروضاً ومساراً فرعياً اختيارياً.',
                    )}
                  />
                  <CardBody className="space-y-4">
                    <div className="grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-4 gap-4">
                      <Field label={bi(locale, 'Target domain', 'النطاق المستهدف')}>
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
                      <Field label={bi(locale, 'Application', 'التطبيق')}>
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
                      <Field label={bi(locale, 'Version', 'الإصدار')}>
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
                      <Field label={bi(locale, 'Subdirectory (optional)', 'المجلد الفرعي (اختياري)')}>
                        {({ id }) => (
                          <Input
                            id={id}
                            technicalLtr
                            placeholder="blog"
                            value={deployPath}
                            onChange={e => setDeployPath(e.target.value)}
                            disabled={busy}
                          />
                        )}
                      </Field>
                    </div>
                    {oneClick && !oneClick.actions.deploy && (
                      <p role="note" className="text-sm text-muted">
                        {bi(
                          locale,
                          'This server cannot deploy applications: it has no verified release to install.',
                          'لا يستطيع هذا الخادم نشر التطبيقات: لا يوجد لديه إصدار موثّق للتثبيت.',
                        )}
                      </p>
                    )}
                    <Button
                      size="sm"
                      variant="primary"
                      leadingIcon={<PackageCheck className="size-4" />}
                      disabled={busy || !oneClick?.actions.deploy || !deployDomainId || !deployAppId || !deployVersion}
                      onClick={() => void deployOneClick()}
                    >
                      {bi(locale, 'Deploy application', 'نشر التطبيق')}
                    </Button>
                  </CardBody>
                </Card>
              ),
            },
          ]}
        />
      )}

      <ConfirmDialog
        open={confirmInstance !== null}
        onOpenChange={open => {
          if (!open) setConfirmInstance(null)
        }}
        title={
          confirmInstance?.action === 'update'
            ? bi(locale, 'Update installed application?', 'تحديث التطبيق المثبت؟')
            : bi(locale, 'Uninstall application?', 'إلغاء تثبيت التطبيق؟')
        }
        description={
          confirmInstance?.action === 'update'
            ? bi(locale, 'Creates a recovery copy first and verifies files after update.', 'ينشئ نسخة استرداد أولاً ويتحقق من الملفات بعد التحديث.')
            : bi(locale, 'Removes managed application files and moves its database to trash.', 'يزيل ملفات التطبيق المدارة وينقل قاعدة بياناته إلى السلة.')
        }
        targetLabel={confirmInstance ? `${confirmInstance.row.domain} (${confirmInstance.row.appId})` : undefined}
        destructive={confirmInstance?.action === 'remove'}
        onConfirm={async () => {
          if (!confirmInstance) return
          const { row, action, nextVersion } = confirmInstance
          const res = await apiPost<{ job: { id: string } }>('/api/server/site-software/instances/jobs', {
            username: row.username,
            domainId: row.domainId,
            path: row.path,
            action,
            expectedRecord: row.revision,
            ...(action === 'update' && nextVersion ? { version: nextVersion } : {}),
          })
          setJobReceipt(res.job)
          pushToast({ title: bi(locale, 'Application job submitted.', 'تم إرسال مهمة التطبيق.'), tone: 'ok' })
          await load()
        }}
      />
    </div>
  )
}
