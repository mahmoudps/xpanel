import { Copy, Plus, RefreshCw, ShieldAlert } from 'lucide-react'
import { useCallback, useMemo, useState } from 'react'
import { Bdi } from '../../../components/Bdi.tsx'
import { Button } from '../../../components/Button.tsx'
import { Card, CardBody, CardHeader } from '../../../components/Card.tsx'
import { ConfirmDialog } from '../../../components/ConfirmDialog.tsx'
import { DataTable, type DataTableColumn } from '../../../components/DataTable.tsx'
import { Field } from '../../../components/Field.tsx'
import { Input } from '../../../components/Input.tsx'
import { LiveFormNotice } from '../../../components/LiveFormNotice.tsx'
import { LiveReadState } from '../../../components/LiveReadState.tsx'
import { PageHeader } from '../../../components/PageHeader.tsx'
import { Select } from '../../../components/Select.tsx'
import { TableSkeleton } from '../../../components/Skeleton.tsx'
import { StatStrip, type StatItem } from '../../../components/StatStrip.tsx'
import { StatusBadge } from '../../../components/StatusBadge.tsx'
import { Switch } from '../../../components/Switch.tsx'
import { Tabs } from '../../../components/Tabs.tsx'
import { useToast } from '../../../components/Toast.tsx'
import { apiDelete, apiGet, apiPost, apiPut } from '../../../lib/api-client.ts'
import { formatDuration, formatNumber } from '../../../lib/formatters.ts'
import { useLiveForm, useLiveResource } from '../../../lib/live-resource.ts'
import type { CapabilityState } from '../../../lib/types.ts'
import {
  ApiErrorBanner,
  FactGrid,
  JobReceiptBanner,
  parseApiFailure,
  stateTone,
  Tech,
  TimestampCell,
  useWhmPageMeta,
  type ParsedApiFailure,
  type WorkspacePageProps,
} from './shared.tsx'
import { bi, biTpl } from './shared.tsx'
import { stateLabel } from '../../../lib/state-labels.ts'

interface FpmSettings {
  readonly mode: 'ondemand' | 'dynamic' | 'static'
  readonly maxChildren: number
  readonly startServers: number
  readonly minSpareServers: number
  readonly maxSpareServers: number
  readonly maxRequests: number
  readonly processIdleTimeoutSec: number
}

interface PhpFpmSummaryPayload {
  readonly fpmPoolDefaults: FpmSettings | null
  readonly fpmPoolCount: number
}

interface PhpInventoryVersion {
  readonly version: string
  readonly supported: boolean
  readonly packages: readonly { readonly name: string; readonly version: string; readonly component: string }[]
  readonly binary: { readonly state: 'read' | 'unavailable'; readonly version?: string }
}

interface PhpInventoryPayload {
  readonly state: 'read' | 'unavailable'
  readonly source: 'dpkg' | 'rpm' | null
  readonly observedAt: string
  readonly versions: readonly PhpInventoryVersion[]
}

interface PhpManageExtension {
  readonly module: string
  readonly package: string | null
  readonly installed: boolean
  readonly enabled: boolean | null
}

interface PhpManageVersion {
  readonly version: string
  readonly fpmInstalled: boolean
  readonly ini: Record<string, string> | null
  readonly extensions: readonly PhpManageExtension[]
  readonly lifecycle: { readonly state: string; readonly activeUntil: string | null; readonly securityUntil: string | null }
  readonly domainCount: number
  readonly accountCount: number
}

interface PhpDomainRow {
  readonly name: string
  readonly account: string | null
  readonly version: string
  readonly handler: string
  readonly inherited: boolean
}

interface PhpExceptionRow {
  readonly account: string
  readonly functions: readonly string[]
  readonly reason: string
  readonly grantedAt: string
  readonly grantedBy: string
}

interface PhpManagePayload {
  readonly state: 'read' | 'unavailable'
  readonly revision: string | null
  readonly defaultVersion: string
  readonly versions: readonly PhpManageVersion[]
  readonly installable: readonly string[]
  readonly domains?: readonly PhpDomainRow[]
  readonly exceptions: readonly PhpExceptionRow[]
  readonly exceptionsRevision: string
  readonly capabilities?: { readonly extensions?: boolean }
  readonly actions?: { readonly manage?: boolean }
  readonly poolDefaults?: {
    readonly pool: FpmSettings
    readonly revision: string
    readonly updatedAt: string | null
    readonly poolCount: number
  }
}

interface PhpIniPayload {
  readonly version: string | null
  readonly ini: Record<string, string>
  readonly previewText: string
  readonly revision: string
  readonly updatedAt: string | null
}

const INI_KEYS = [
  'memory_limit',
  'upload_max_filesize',
  'post_max_size',
  'max_execution_time',
  'max_input_vars',
  'display_errors',
] as const

const DANGEROUS_FUNCTIONS = ['exec', 'shell_exec', 'system', 'passthru', 'proc_open', 'popen'] as const

export function PhpPage(props: WorkspacePageProps) {
  const { locale, pageTitle, breadcrumbs } = useWhmPageMeta(props)
  const { pushToast } = useToast()

  const [busy, setBusy] = useState(false)
  const [actionError, setError] = useState<ParsedApiFailure | null>(null)
  const [jobReceipt, setJobReceipt] = useState<{ id: string; referenceCode?: string | null } | null>(null)

  const { data, loading, error: loadError, reload } = useLiveResource(
    async (signal) => {
      const [fpmRes, invRes, mngRes, iniRes] = await Promise.all([
        apiGet<PhpFpmSummaryPayload>('/api/server/php/fpm-summary', { signal }).catch(() => null),
        apiGet<PhpInventoryPayload>('/api/server/php/inventory', { signal }).catch(() => null),
        apiGet<PhpManagePayload>('/api/server/php/manage', { signal }).catch(() => null),
        apiGet<PhpIniPayload>('/api/server/php/ini', { signal }).catch(() => null),
      ])
      return { fpmSummary: fpmRes, inventory: invRes, manage: mngRes, iniData: iniRes }
    },
    { topics: ['state', 'job', 'host:services'] },
  )
  const fpmSummary = data?.fpmSummary ?? null
  const inventory = data?.inventory ?? null
  const manage = data?.manage ?? null
  const iniData = data?.iniData ?? null
  const error = actionError ?? (loadError ? parseApiFailure(loadError, locale) : null)
  const load = useCallback(async () => {
    setError(null)
    await reload()
  }, [reload])

  const [chosenVersion, setSelectedVersion] = useState('')
  const [chosenCandidate, setInstallCandidate] = useState('')
  const selectedVersion =
    !manage || manage.versions.some(v => v.version === chosenVersion)
      ? chosenVersion
      : (manage.defaultVersion || manage.versions[0]?.version || '')
  const installCandidate =
    !manage || manage.installable.includes(chosenCandidate) ? chosenCandidate : (manage.installable[0] ?? '')

  // INI form
  const savedIni = useMemo(() => (iniData ? { ini: iniData.ini ?? {}, revision: iniData.revision } : null), [iniData])
  const iniForm = useLiveForm<{ ini: Record<string, string>; revision: string }>(savedIni, { ini: {}, revision: '' })
  const iniValues = iniForm.values.ini
  const setIniValues = (update: (prev: Record<string, string>) => Record<string, string>) =>
    iniForm.setValues(current => ({ ...current, ini: update(current.ini) }))
  const [iniPreviewOverride, setIniPreviewText] = useState<string | null>(null)
  const iniPreviewText = iniPreviewOverride ?? iniData?.previewText ?? ''

  // FPM pool form
  const savedPool = useMemo(() => {
    const pool = manage?.poolDefaults?.pool ?? fpmSummary?.fpmPoolDefaults
    if (!pool) return null
    return {
      poolMode: pool.mode,
      poolMaxChildren: String(pool.maxChildren),
      poolIdleTimeout: String(pool.processIdleTimeoutSec),
      poolStartServers: String(pool.startServers),
      poolMinSpare: String(pool.minSpareServers),
      poolMaxSpare: String(pool.maxSpareServers),
      poolMaxRequests: String(pool.maxRequests),
      revision: manage?.poolDefaults?.revision ?? '',
    }
  }, [fpmSummary, manage])
  const poolForm = useLiveForm(savedPool, {
    poolMode: 'ondemand' as 'ondemand' | 'dynamic' | 'static',
    poolMaxChildren: '5',
    poolIdleTimeout: '10',
    poolStartServers: '2',
    poolMinSpare: '1',
    poolMaxSpare: '3',
    poolMaxRequests: '500',
    revision: '',
  })
  const { poolMode, poolMaxChildren, poolIdleTimeout, poolStartServers, poolMinSpare, poolMaxSpare, poolMaxRequests } =
    poolForm.values
  const setPoolMode = (value: 'ondemand' | 'dynamic' | 'static') => poolForm.set('poolMode', value)
  const setPoolMaxChildren = (value: string) => poolForm.set('poolMaxChildren', value)
  const setPoolIdleTimeout = (value: string) => poolForm.set('poolIdleTimeout', value)
  const setPoolStartServers = (value: string) => poolForm.set('poolStartServers', value)
  const setPoolMinSpare = (value: string) => poolForm.set('poolMinSpare', value)
  const setPoolMaxSpare = (value: string) => poolForm.set('poolMaxSpare', value)
  const setPoolMaxRequests = (value: string) => poolForm.set('poolMaxRequests', value)

  // Account bulk assign
  const [assignAccount, setAssignAccount] = useState('')
  const [chosenAssignVersion, setAssignVersion] = useState('')
  const assignVersion =
    !manage || manage.versions.some(v => v.version === chosenAssignVersion && v.fpmInstalled)
      ? chosenAssignVersion
      : (manage.defaultVersion || '')

  // Exception grant
  const [excAccount, setExcAccount] = useState('')
  const [excReason, setExcReason] = useState('')
  const [excFunctions, setExcFunctions] = useState<Record<string, boolean>>({})

  const [confirmState, setConfirmState] = useState<{
    readonly title: string
    readonly description: string
    readonly targetLabel?: string
    readonly destructive?: boolean
    readonly onConfirm: () => Promise<void>
  } | null>(null)

  const capState: CapabilityState = useMemo(() => {
    if (!manage && !inventory && !fpmSummary) return error ? 'unavailable' : 'verified'
    if (manage?.state === 'unavailable' || inventory?.state === 'unavailable') return 'host-gated'
    return 'verified'
  }, [error, fpmSummary, inventory, manage])

  const stats = useMemo<StatItem[]>(() => {
    const poolCount = manage?.poolDefaults?.poolCount ?? fpmSummary?.fpmPoolCount
    const poolModeLabel = manage?.poolDefaults?.pool.mode ?? fpmSummary?.fpmPoolDefaults?.mode
    return [
      {
        id: 'default-php',
        label: bi(locale, 'Default PHP version', 'إصدار PHP الافتراضي'),
        value: manage?.defaultVersion ? <Tech>{`PHP ${manage.defaultVersion}`}</Tech> : '—',
        helper: bi(locale, 'Applies to new domains', 'يُطبق على النطاقات الجديدة'),
      },
      {
        id: 'fpm-pools',
        label: bi(locale, 'Active FPM pools', 'تجمعات FPM النشطة'),
        value: poolCount !== undefined ? formatNumber(poolCount, locale) : '—',
        helper: poolModeLabel ? biTpl(locale, 'Mode: {mode}', 'الوضع: {mode}', { mode: poolModeLabel }) : undefined,
      },
      {
        id: 'installed-versions',
        label: bi(locale, 'Installed versions', 'الإصدارات المثبتة'),
        value: manage ? formatNumber(manage.versions.length, locale) : inventory ? formatNumber(inventory.versions.length, locale) : '—',
        helper: inventory?.source ? `${inventory.source}` : undefined,
      },
      {
        id: 'php-domains',
        label: bi(locale, 'PHP domains', 'نطاقات PHP'),
        value: manage?.domains ? formatNumber(manage.domains.length, locale) : '—',
        helper: manage?.exceptions
          ? biTpl(locale, '{n} function exceptions', '{n} استثناءات دوال', { n: formatNumber(manage.exceptions.length, locale) })
          : undefined,
      },
    ]
  }, [fpmSummary, inventory, locale, manage])

  const submitManageOp = useCallback(
    async (payload: Record<string, unknown>, successMsg: string) => {
      if (!manage?.revision) return
      setBusy(true)
      setError(null)
      try {
        const body = { ...payload, expectedRevision: manage.revision }
        const preview = await apiPost<{ preview?: { state?: string; reason?: string | null } }>(
          '/api/server/php/manage/preview',
          body,
        )
        if (preview.preview?.state !== 'ready') {
          throw new Error(
            biTpl(locale, 'Operation refused by preflight: {reason}', 'تم رفض العملية في الفحص المسبق: {reason}', {
              reason: preview.preview?.reason ?? 'unavailable',
            }),
          )
        }
        const applied = await apiPost<{ job?: { id?: string; referenceCode?: string | null } }>(
          '/api/server/php/manage/apply',
          body,
        )
        if (applied.job?.id) {
          setJobReceipt({ id: applied.job.id, referenceCode: applied.job.referenceCode })
        }
        pushToast({ title: successMsg, tone: 'ok' })
        await load()
      } catch (err) {
        setError(parseApiFailure(err, locale))
      } finally {
        setBusy(false)
      }
    },
    [load, locale, manage, pushToast],
  )

  const versionColumns = useMemo<DataTableColumn<PhpManageVersion>[]>(() => [
    {
      id: 'version',
      header: bi(locale, 'Version', 'الإصدار'),
      cell: r => (
        <div className="flex flex-wrap items-center gap-2">
          <Tech>{`PHP ${r.version}`}</Tech>
          {manage?.defaultVersion === r.version && (
            <StatusBadge tone="info" label={bi(locale, 'Default', 'افتراضي')} />
          )}
        </div>
      ),
      sortValue: r => r.version,
      mobileRole: 'primary',
    },
    {
      id: 'lifecycle',
      header: bi(locale, 'Support lifecycle', 'دورة الدعم'),
      cell: r => (
        <div className="space-y-1">
          <StatusBadge tone={stateTone(r.lifecycle.state)} label={stateLabel(locale, r.lifecycle.state)} />
          {r.lifecycle.securityUntil && (
            <div className="text-[12px] text-muted">
              <Bdi>{r.lifecycle.securityUntil}</Bdi>
            </div>
          )}
        </div>
      ),
      mobileRole: 'secondary',
    },
    {
      id: 'fpm',
      header: 'PHP-FPM',
      cell: r =>
        r.fpmInstalled ? (
          <StatusBadge tone="ok" label={bi(locale, 'Installed', 'مثبت')} />
        ) : (
          <StatusBadge tone="warn" label={bi(locale, 'Missing', 'غير مثبت')} />
        ),
    },
    {
      id: 'usage',
      header: bi(locale, 'Usage', 'الاستخدام'),
      numeric: true,
      cell: r => (
        <Bdi className="tabular-nums">
          {biTpl(locale, '{d} domains / {a} accounts', '{d} نطاق / {a} حساب', {
            d: formatNumber(r.domainCount, locale),
            a: formatNumber(r.accountCount, locale),
          })}
        </Bdi>
      ),
      sortValue: r => r.domainCount,
      mobileRole: 'metric',
    },
    {
      id: 'actions',
      header: bi(locale, 'Actions', 'الإجراءات'),
      align: 'end',
      mobileRole: 'actions',
      cell: r => {
        const isDefault = manage?.defaultVersion === r.version
        const canWrite = manage?.actions?.manage === true
        return (
          <div className="flex flex-wrap justify-end gap-2">
            <Button
              size="sm"
              variant="secondary"
              disabled={busy || !canWrite || isDefault || !r.fpmInstalled || r.lifecycle.state === 'end-of-life'}
              onClick={async () => {
                if (!manage?.revision) return
                setBusy(true)
                setError(null)
                try {
                  await apiPut('/api/server/php/default-version', {
                    defaultPhpVersion: r.version,
                  })
                  pushToast({
                    title: biTpl(locale, 'PHP {v} is now default.', 'أصبح PHP {v} الافتراضي.', { v: r.version }),
                    tone: 'ok',
                  })
                  await load()
                } catch (err) {
                  setError(parseApiFailure(err, locale))
                } finally {
                  setBusy(false)
                }
              }}
            >
              {bi(locale, 'Set default', 'تعيين كافتراضي')}
            </Button>
            <Button
              size="sm"
              variant="danger"
              disabled={busy || !canWrite || isDefault || r.domainCount > 0}
              onClick={() =>
                setConfirmState({
                  title: biTpl(locale, 'Remove PHP {v}?', 'إزالة PHP {v}؟', { v: r.version }),
                  description: bi(
                    locale,
                    'Removes runtime and FPM packages for this PHP version.',
                    'يزيل حزم التشغيل وFPM لإصدار PHP هذا.',
                  ),
                  targetLabel: `PHP ${r.version}`,
                  destructive: true,
                  onConfirm: () =>
                    submitManageOp(
                      { operation: 'remove-version', version: r.version },
                      biTpl(locale, 'Removal job submitted for PHP {v}.', 'تم إرسال مهمة إزالة PHP {v}.', { v: r.version }),
                    ),
                })
              }
            >
              {bi(locale, 'Remove', 'إزالة')}
            </Button>
          </div>
        )
      },
    },
  ], [busy, load, locale, manage, pushToast, submitManageOp])

  const activeManageVersion = manage?.versions.find(v => v.version === selectedVersion)

  const extensionColumns = useMemo<DataTableColumn<PhpManageExtension>[]>(() => [
    {
      id: 'module',
      header: bi(locale, 'Extension', 'الإضافة'),
      cell: r => <Tech>{r.module}</Tech>,
      sortValue: r => r.module,
      mobileRole: 'primary',
    },
    {
      id: 'package',
      header: bi(locale, 'Package', 'الحزمة'),
      cell: r =>
        r.package ? (
          <Tech>{`php${selectedVersion}-${r.package}`}</Tech>
        ) : (
          <span className="text-muted">—</span>
        ),
      mobileRole: 'secondary',
    },
    {
      id: 'installed',
      header: bi(locale, 'Package state', 'حالة الحزمة'),
      cell: r =>
        r.installed ? (
          <StatusBadge tone="ok" label={bi(locale, 'Installed', 'مثبت')} />
        ) : (
          <StatusBadge tone="neutral" label={bi(locale, 'Not installed', 'غير مثبت')} />
        ),
    },
    {
      id: 'enabled',
      header: bi(locale, 'Enabled', 'مفعل'),
      align: 'end',
      mobileRole: 'actions',
      cell: r => (
        <Switch
          checked={r.enabled === true}
          disabled={
            busy ||
            !manage?.actions?.manage ||
            !manage?.capabilities?.extensions ||
            r.enabled === null ||
            (!r.installed && !r.package)
          }
          label={r.enabled === true ? bi(locale, 'On', 'مفعل') : r.enabled === false ? bi(locale, 'Off', 'معطل') : bi(locale, 'Unavailable', 'غير متاح')}
          onCheckedChange={checked => {
            setConfirmState({
              title: checked
                ? biTpl(locale, 'Enable {ext} on PHP {v}?', 'تفعيل {ext} على PHP {v}؟', { ext: r.module, v: selectedVersion })
                : biTpl(locale, 'Disable {ext} on PHP {v}?', 'تعطيل {ext} على PHP {v}؟', { ext: r.module, v: selectedVersion }),
              description: bi(
                locale,
                'Account FPM pools on this version will test config and reload.',
                'سيتم اختبار الإعدادات وإعادة تحميل تجمعات FPM للحسابات على هذا الإصدار.',
              ),
              targetLabel: `${r.module} (PHP ${selectedVersion})`,
              onConfirm: () =>
                submitManageOp(
                  { operation: 'set-extension', version: selectedVersion, extension: r.module, enabled: checked },
                  bi(locale, 'Extension update job submitted.', 'تم إرسال مهمة تحديث الإضافة.'),
                ),
            })
          }}
        />
      ),
    },
  ], [busy, locale, manage, selectedVersion, submitManageOp])

  const domainColumns = useMemo<DataTableColumn<PhpDomainRow>[]>(() => [
    {
      id: 'name',
      header: bi(locale, 'Domain', 'النطاق'),
      cell: r => <Tech>{r.name}</Tech>,
      sortValue: r => r.name,
      mobileRole: 'primary',
    },
    {
      id: 'account',
      header: bi(locale, 'Account', 'الحساب'),
      cell: r => (r.account ? <Tech>{r.account}</Tech> : <span className="text-muted">—</span>),
      sortValue: r => r.account ?? '',
      mobileRole: 'secondary',
    },
    {
      id: 'version',
      header: bi(locale, 'PHP version', 'إصدار PHP'),
      cell: r => <Tech>{`PHP ${r.version}`}</Tech>,
      sortValue: r => r.version,
      mobileRole: 'metric',
    },
    {
      id: 'handler',
      header: bi(locale, 'Handler', 'المعالج'),
      cell: r => <Tech>{r.handler}</Tech>,
    },
    {
      id: 'pool',
      header: bi(locale, 'FPM pool', 'تجمع FPM'),
      cell: r =>
        r.inherited ? (
          <StatusBadge tone="neutral" label={bi(locale, 'Global defaults', 'الافتراضي العام')} />
        ) : (
          <StatusBadge tone="info" label={bi(locale, 'Custom', 'مخصص')} />
        ),
    },
  ], [locale])

  const exceptionColumns = useMemo<DataTableColumn<PhpExceptionRow>[]>(() => [
    {
      id: 'account',
      header: bi(locale, 'Account', 'الحساب'),
      cell: r => <Tech>{r.account}</Tech>,
      sortValue: r => r.account,
      mobileRole: 'primary',
    },
    {
      id: 'functions',
      header: bi(locale, 'Allowed functions', 'الدوال المسموحة'),
      cell: r => <Tech>{r.functions.join(', ')}</Tech>,
      mobileRole: 'secondary',
    },
    {
      id: 'reason',
      header: bi(locale, 'Reason', 'السبب'),
      cell: r => r.reason,
    },
    {
      id: 'grantedAt',
      header: bi(locale, 'Granted', 'تاريخ المنح'),
      cell: r => <TimestampCell value={r.grantedAt} locale={locale} />,
      mobileRole: 'metric',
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
          disabled={busy || !manage?.actions?.manage}
          onClick={() =>
            setConfirmState({
              title: biTpl(locale, 'Revoke exception for {account}?', 'إلغاء الاستثناء للحساب {account}؟', { account: r.account }),
              description: bi(locale, 'Account pools reload with all restricted functions disabled.', 'تُعاد تحميل التجمعات مع تعطيل جميع الدوال المقيدة.'),
              targetLabel: r.account,
              destructive: true,
              onConfirm: async () => {
                if (!manage) return
                await apiDelete(`/api/server/php/exceptions/${encodeURIComponent(r.account)}`, {
                  expectedRevision: manage.exceptionsRevision,
                })
                pushToast({ title: bi(locale, 'Function exception revoked.', 'تم إلغاء استثناء الدوال.'), tone: 'ok' })
                await load()
              },
            })
          }
        >
          {bi(locale, 'Revoke', 'إلغاء')}
        </Button>
      ),
    },
  ], [busy, load, locale, manage, pushToast])

  return (
    <div className="space-y-4">
      <PageHeader
        title={pageTitle}
        breadcrumbs={breadcrumbs}
        statusPill={<LiveReadState state={capState} />}
        primaryAction={{
          label: bi(locale, 'Refresh', 'تحديث'),
          icon: <RefreshCw className="size-4" />,
          disabled: loading || busy,
          onClick: () => void load(),
        }}
      />

      <ApiErrorBanner error={error} onRetry={() => void load()} locale={locale} />
      {jobReceipt && (
        <JobReceiptBanner jobId={jobReceipt.id} referenceCode={jobReceipt.referenceCode} locale={locale} />
      )}

      {loading && !manage && !fpmSummary ? (
        <TableSkeleton rows={6} columns={5} />
      ) : (
        <div className="space-y-4">

          <Tabs
            items={[
              {
                value: 'versions',
                label: bi(locale, 'Versions', 'الإصدارات'),
                content: (
                  <div className="space-y-4">
                    <DataTable
                      rows={manage?.versions ?? []}
                      columns={versionColumns}
                      getRowId={r => r.version}
                      getRowLabel={r => `PHP ${r.version}`}
                      searchable={false}
                      toolbarExtra={
                        manage && manage.installable.length > 0 ? (
                          <div className="flex flex-wrap items-center gap-2">
                            <Select
                              ariaLabel={bi(locale, 'Installable PHP version', 'إصدار PHP القابل للتثبيت')}
                              value={installCandidate}
                              onValueChange={setInstallCandidate}
                              className="w-36"
                              options={manage.installable.map(v => ({ value: v, label: `PHP ${v}` }))}
                            />
                            <Button
                              size="sm"
                              variant="primary"
                              leadingIcon={<Plus className="size-4" />}
                              disabled={busy || !installCandidate || !manage.actions?.manage}
                              onClick={() =>
                                setConfirmState({
                                  title: biTpl(locale, 'Install PHP {v}?', 'تثبيت PHP {v}؟', { v: installCandidate }),
                                  description: bi(
                                    locale,
                                    'Installs PHP side by side without changing existing domain assignments.',
                                    'يثبت PHP بشكل متوازٍ دون تغيير إعدادات النطاقات الحالية.',
                                  ),
                                  targetLabel: `PHP ${installCandidate}`,
                                  onConfirm: () =>
                                    submitManageOp(
                                      { operation: 'install-version', version: installCandidate },
                                      biTpl(locale, 'Install job submitted for PHP {v}.', 'تم إرسال مهمة تثبيت PHP {v}.', { v: installCandidate }),
                                    ),
                                })
                              }
                            >
                              {bi(locale, 'Install version', 'تثبيت إصدار')}
                            </Button>
                          </div>
                        ) : null
                      }
                    />
                  </div>
                ),
              },
              {
                value: 'extensions',
                label: bi(locale, 'Extensions', 'الإضافات'),
                content: (
                  <DataTable
                    rows={activeManageVersion?.extensions ?? []}
                    columns={extensionColumns}
                    getRowId={r => r.module}
                    getRowLabel={r => r.module}
                    searchMatcher={(r, q) => r.module.toLowerCase().includes(q)}
                    toolbarExtra={
                      <Select
                        ariaLabel={bi(locale, 'PHP version', 'إصدار PHP')}
                        value={selectedVersion}
                        onValueChange={setSelectedVersion}
                        className="w-36"
                        options={(manage?.versions ?? []).map(v => ({ value: v.version, label: `PHP ${v.version}` }))}
                      />
                    }
                  />
                ),
              },
              {
                value: 'ini',
                label: bi(locale, 'Global php.ini', 'إعدادات php.ini العامة'),
                content: (
                  <div className="grid grid-cols-1 lg:grid-cols-12 gap-6 items-start">
                    <Card className="lg:col-span-7">
                      <CardHeader title={bi(locale, 'Managed PHP directives', 'توجيهات PHP المدارة')} />
                      <CardBody className="space-y-4">
                        <LiveFormNotice form={iniForm} />
                        <div className="grid grid-cols-1 sm:grid-cols-2 gap-4">
                          {INI_KEYS.map(key => (
                            <Field key={key} label={key}>
                              {({ id }) => (
                                <Input
                                  id={id}
                                  technicalLtr
                                  value={iniValues[key] ?? ''}
                                  onChange={e => setIniValues(prev => ({ ...prev, [key]: e.target.value }))}
                                  disabled={busy || !iniData}
                                />
                              )}
                            </Field>
                          ))}
                        </div>
                        <div className="flex flex-wrap gap-2">
                          <Button
                            size="sm"
                            variant="secondary"
                            disabled={busy || !iniData}
                            onClick={async () => {
                              setBusy(true)
                              setError(null)
                              try {
                                const res = await apiPost<{ previewText: string }>('/api/server/php/ini/preview', {
                                  version: selectedVersion || iniData?.version || '8.3',
                                  ini: iniValues,
                                })
                                setIniPreviewText(res.previewText)
                              } catch (err) {
                                setError(parseApiFailure(err, locale))
                              } finally {
                                setBusy(false)
                              }
                            }}
                          >
                            {bi(locale, 'Preview php.ini', 'معاينة php.ini')}
                          </Button>
                          <Button
                            size="sm"
                            variant="primary"
                            disabled={busy || !iniData}
                            onClick={() =>
                              setConfirmState({
                                title: bi(locale, 'Save global php.ini overrides?', 'حفظ تجاوزات php.ini العامة؟'),
                                description: bi(
                                  locale,
                                  'Applies directives across managed pools and verifies configuration syntax.',
                                  'يطبق التوجيهات على التجمعات المدارة ويتحقق من صحة الإعدادات.',
                                ),
                                onConfirm: async () => {
                                  if (!iniData) return
                                  await apiPost<PhpIniPayload>('/api/server/php/ini/apply', {
                                    version: selectedVersion || iniData.version || '8.3',
                                    ini: iniValues,
                                    expectedRevision: iniForm.values.revision,
                                  })
                                  iniForm.markSaved()
                                  setIniPreviewText(null)
                                  await reload()
                                  pushToast({ title: bi(locale, 'Global php.ini saved.', 'تم حفظ php.ini العام.'), tone: 'ok' })
                                },
                              })
                            }
                          >
                            {bi(locale, 'Save INI overrides', 'حفظ الإعدادات')}
                          </Button>
                        </div>
                      </CardBody>
                    </Card>

                    <Card className="lg:col-span-5">
                      <CardHeader
                        title={bi(locale, 'Preview', 'معاينة')}
                        actions={
                          <Button
                            size="sm"
                            variant="ghost"
                            leadingIcon={<Copy className="size-4" />}
                            disabled={!iniPreviewText}
                            onClick={async () => {
                              try {
                                await navigator.clipboard.writeText(iniPreviewText)
                                pushToast({ title: bi(locale, 'Copied to clipboard.', 'تم النسخ إلى الحافظة.'), tone: 'info' })
                              } catch {
                                pushToast({ title: bi(locale, 'Clipboard unavailable.', 'الحافظة غير متاحة.'), tone: 'warn' })
                              }
                            }}
                          >
                            {bi(locale, 'Copy', 'نسخ')}
                          </Button>
                        }
                      />
                      <CardBody>
                        <pre dir="ltr" className="rounded-control border border-line bg-code text-code-text p-4 text-[13px] leading-[20px] font-mono overflow-x-auto whitespace-pre-wrap">
                          {iniPreviewText || '—'}
                        </pre>
                      </CardBody>
                    </Card>
                  </div>
                ),
              },
              {
                value: 'fpm',
                label: bi(locale, 'FPM pool defaults', 'إعدادات تجمعات FPM'),
                content: (
                  <Card>
                    <CardHeader
                      title={bi(locale, 'PHP-FPM global pool defaults', 'الإعدادات العامة لتجمعات PHP-FPM')}
                      subtitle={biTpl(locale, 'Active pools reported by server: {count}', 'التجمعات النشطة على الخادم: {count}', {
                        count: formatNumber(manage?.poolDefaults?.poolCount ?? fpmSummary?.fpmPoolCount ?? 0, locale),
                      })}
                    />
                    <CardBody className="space-y-4">
                      <LiveFormNotice form={poolForm} />
                      {fpmSummary?.fpmPoolDefaults && (
                        <FactGrid
                          columns={4}
                          items={[
                            { id: 'pm-mode', label: 'pm', value: fpmSummary.fpmPoolDefaults.mode, technical: true },
                            { id: 'pm-max', label: 'pm.max_children', value: formatNumber(fpmSummary.fpmPoolDefaults.maxChildren, locale), technical: true },
                            { id: 'pm-idle', label: 'pm.process_idle_timeout', value: formatDuration(fpmSummary.fpmPoolDefaults.processIdleTimeoutSec, locale), technical: true },
                            { id: 'pm-req', label: 'pm.max_requests', value: formatNumber(fpmSummary.fpmPoolDefaults.maxRequests, locale), technical: true },
                          ]}
                        />
                      )}
                      <div className="grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-4 gap-4 pt-2">
                        <Field label="pm">
                          {({ id }) => (
                            <Select
                              id={id}
                              value={poolMode}
                              onValueChange={val => setPoolMode(val as 'ondemand' | 'dynamic' | 'static')}
                              disabled={busy || !manage?.poolDefaults}
                              options={[
                                { value: 'ondemand', label: 'ondemand' },
                                { value: 'dynamic', label: 'dynamic' },
                                { value: 'static', label: 'static' },
                              ]}
                            />
                          )}
                        </Field>
                        <Field label="pm.max_children">
                          {({ id }) => <Input id={id} type="number" technicalLtr value={poolMaxChildren} onChange={e => setPoolMaxChildren(e.target.value)} disabled={busy || !manage?.poolDefaults} />}
                        </Field>
                        <Field label="pm.process_idle_timeout (s)">
                          {({ id }) => <Input id={id} type="number" technicalLtr value={poolIdleTimeout} onChange={e => setPoolIdleTimeout(e.target.value)} disabled={busy || !manage?.poolDefaults} />}
                        </Field>
                        <Field label="pm.start_servers">
                          {({ id }) => <Input id={id} type="number" technicalLtr value={poolStartServers} onChange={e => setPoolStartServers(e.target.value)} disabled={busy || !manage?.poolDefaults} />}
                        </Field>
                        <Field label="pm.min_spare_servers">
                          {({ id }) => <Input id={id} type="number" technicalLtr value={poolMinSpare} onChange={e => setPoolMinSpare(e.target.value)} disabled={busy || !manage?.poolDefaults} />}
                        </Field>
                        <Field label="pm.max_spare_servers">
                          {({ id }) => <Input id={id} type="number" technicalLtr value={poolMaxSpare} onChange={e => setPoolMaxSpare(e.target.value)} disabled={busy || !manage?.poolDefaults} />}
                        </Field>
                        <Field label="pm.max_requests">
                          {({ id }) => <Input id={id} type="number" technicalLtr value={poolMaxRequests} onChange={e => setPoolMaxRequests(e.target.value)} disabled={busy || !manage?.poolDefaults} />}
                        </Field>
                      </div>
                      <Button
                        size="sm"
                        variant="primary"
                        disabled={busy || !manage?.poolDefaults || !manage.actions?.manage}
                        onClick={() =>
                          setConfirmState({
                            title: bi(locale, 'Save global PHP-FPM pool defaults?', 'حفظ الإعدادات العامة لتجمعات PHP-FPM؟'),
                            description: bi(
                              locale,
                              'Inherited account pools test php-fpm -t and reload. Previous defaults are restored automatically on failure.',
                              'يتم اختبار تجمعات الحسابات الموروثة وإعادة تحميلها، وتُستعاد القيم السابقة تلقائياً عند الفشل.',
                            ),
                            onConfirm: async () => {
                              if (!manage?.poolDefaults) return
                              await apiPut('/api/server/php/pool-defaults', {
                                mode: poolMode,
                                maxChildren: Number(poolMaxChildren),
                                startServers: Number(poolStartServers),
                                minSpareServers: Number(poolMinSpare),
                                maxSpareServers: Number(poolMaxSpare),
                                maxRequests: Number(poolMaxRequests),
                                processIdleTimeoutSec: Number(poolIdleTimeout),
                                expectedRevision: poolForm.values.revision,
                              })
                              poolForm.markSaved()
                              pushToast({ title: bi(locale, 'FPM pool defaults saved.', 'تم حفظ إعدادات FPM الافتراضية.'), tone: 'ok' })
                              await load()
                            },
                          })
                        }
                      >
                        {bi(locale, 'Test and apply pool defaults', 'اختبار وتطبيق الإعدادات')}
                      </Button>
                    </CardBody>
                  </Card>
                ),
              },
              {
                value: 'assignments',
                label: bi(locale, 'Domain assignments', 'تعيينات النطاقات'),
                content: (
                  <div className="space-y-4">
                    <Card>
                      <CardHeader title={bi(locale, 'Assign PHP version to all domains of an account', 'تعيين إصدار PHP لجميع نطاقات حساب')} />
                      <CardBody className="flex flex-wrap items-end gap-4">
                        <Field label={bi(locale, 'Account username', 'اسم المستخدم')} className="min-w-[200px]">
                          {({ id }) => <Input id={id} technicalLtr value={assignAccount} onChange={e => setAssignAccount(e.target.value)} disabled={busy} />}
                        </Field>
                        <Field label={bi(locale, 'PHP version', 'إصدار PHP')} className="w-40">
                          {({ id }) => (
                            <Select
                              id={id}
                              value={assignVersion}
                              onValueChange={setAssignVersion}
                              disabled={busy}
                              options={(manage?.versions ?? []).filter(v => v.fpmInstalled).map(v => ({ value: v.version, label: `PHP ${v.version}` }))}
                            />
                          )}
                        </Field>
                        <Button
                          size="sm"
                          variant="primary"
                          disabled={busy || !assignAccount.trim() || !assignVersion || !manage?.revision}
                          onClick={async () => {
                            if (!manage?.revision) return
                            setBusy(true)
                            setError(null)
                            try {
                              const res = await apiPost<{ changed: readonly string[] }>('/api/server/php/assign', {
                                account: assignAccount.trim(),
                                version: assignVersion,
                                expectedRevision: manage.revision,
                              })
                              pushToast({
                                title: biTpl(locale, 'Updated {n} domain(s) to PHP {v}.', 'تم تحديث {n} نطاقات إلى PHP {v}.', {
                                  n: res.changed.length,
                                  v: assignVersion,
                                }),
                                tone: 'ok',
                              })
                              await load()
                            } catch (err) {
                              setError(parseApiFailure(err, locale))
                            } finally {
                              setBusy(false)
                            }
                          }}
                        >
                          {bi(locale, 'Assign account', 'تعيين الحساب')}
                        </Button>
                      </CardBody>
                    </Card>

                    <DataTable
                      rows={manage?.domains ?? []}
                      columns={domainColumns}
                      getRowId={r => r.name}
                      getRowLabel={r => r.name}
                      searchMatcher={(r, q) =>
                        r.name.toLowerCase().includes(q) || (r.account?.toLowerCase().includes(q) ?? false)
                      }
                    />
                  </div>
                ),
              },
              {
                value: 'exceptions',
                label: bi(locale, 'Function exceptions', 'استثناءات الدوال'),
                content: (
                  <div className="space-y-4">
                    <Card>
                      <CardHeader title={bi(locale, 'Grant per-account function exception', 'منح استثناء دوال لحساب')} />
                      <CardBody className="space-y-4">
                        <div className="grid grid-cols-1 sm:grid-cols-2 gap-4">
                          <Field label={bi(locale, 'Account username', 'اسم المستخدم')}>
                            {({ id }) => <Input id={id} technicalLtr value={excAccount} onChange={e => setExcAccount(e.target.value)} disabled={busy} />}
                          </Field>
                          <Field label={bi(locale, 'Justification', 'السبب')}>
                            {({ id }) => <Input id={id} value={excReason} onChange={e => setExcReason(e.target.value)} disabled={busy} />}
                          </Field>
                        </div>
                        <div className="grid grid-cols-2 sm:grid-cols-3 lg:grid-cols-6 gap-2">
                          {DANGEROUS_FUNCTIONS.map(fn => (
                            <Switch
                              key={fn}
                              checked={excFunctions[fn] === true}
                              onCheckedChange={v => setExcFunctions(prev => ({ ...prev, [fn]: v }))}
                              disabled={busy}
                              label={fn}
                            />
                          ))}
                        </div>
                        <Button
                          size="sm"
                          variant="primary"
                          leadingIcon={<ShieldAlert className="size-4" />}
                          disabled={
                            busy ||
                            !manage ||
                            !excAccount.trim() ||
                            !excReason.trim() ||
                            !DANGEROUS_FUNCTIONS.some(fn => excFunctions[fn])
                          }
                          onClick={() => {
                            const fns = DANGEROUS_FUNCTIONS.filter(fn => excFunctions[fn])
                            setConfirmState({
                              title: biTpl(locale, 'Allow {fns} for {account}?', 'السماح بـ {fns} للحساب {account}؟', {
                                fns: fns.join(', '),
                                account: excAccount.trim(),
                              }),
                              description: bi(
                                locale,
                                'Recorded in the audit log. Account pools reload after php-fpm -t passes.',
                                'يُوثق في سجل التدقيق وتُعاد تحميل تجمعات الحساب بعد اجتياز php-fpm -t.',
                              ),
                              targetLabel: excAccount.trim(),
                              destructive: true,
                              onConfirm: async () => {
                                if (!manage) return
                                await apiPost('/api/server/php/exceptions', {
                                  account: excAccount.trim(),
                                  functions: fns,
                                  reason: excReason.trim(),
                                  expectedRevision: manage.exceptionsRevision,
                                })
                                setExcAccount('')
                                setExcReason('')
                                setExcFunctions({})
                                pushToast({ title: bi(locale, 'Function exception granted.', 'تم منح استثناء الدوال.'), tone: 'ok' })
                                await load()
                              },
                            })
                          }}
                        >
                          {bi(locale, 'Grant exception', 'منح استثناء')}
                        </Button>
                      </CardBody>
                    </Card>

                    <DataTable
                      rows={manage?.exceptions ?? []}
                      columns={exceptionColumns}
                      getRowId={r => r.account}
                      getRowLabel={r => r.account}
                      emptyTitle={bi(locale, 'No exceptions', 'لا توجد استثناءات')}
                      emptyDescription={bi(locale, 'All six restricted functions remain disabled for every account.', 'جميع الدوال الست المقيدة معطلة لكل الحسابات.')}
                    />
                  </div>
                ),
              },
            ]}
          />
          <StatStrip items={stats} />
        </div>
      )}

      <ConfirmDialog
        open={confirmState !== null}
        onOpenChange={open => {
          if (!open) setConfirmState(null)
        }}
        title={confirmState?.title ?? ''}
        description={confirmState?.description ?? ''}
        targetLabel={confirmState?.targetLabel}
        destructive={confirmState?.destructive}
        onConfirm={async () => {
          if (!confirmState) return
          setBusy(true)
          setError(null)
          try {
            await confirmState.onConfirm()
          } catch (err) {
            setError(parseApiFailure(err, locale))
          } finally {
            setBusy(false)
          }
        }}
      />
    </div>
  )
}
