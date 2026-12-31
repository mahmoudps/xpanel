import { Plus, RefreshCw, ShieldAlert } from 'lucide-react'
import { useCallback, useMemo, useState } from 'react'
import { Bdi } from '../../../components/Bdi.tsx'
import { Button } from '../../../components/Button.tsx'
import { Card, CardBody, CardHeader } from '../../../components/Card.tsx'
import { Columns } from '../../../components/Columns.tsx'
import { CodeBlock } from '../../../components/index.ts'
import { ConfirmDialog } from '../../../components/ConfirmDialog.tsx'
import { DataTable, type DataTableColumn, type RowAction } from '../../../components/DataTable.tsx'
import { ErrorState } from '../../../components/ErrorState.tsx'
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
import { FREEABLE_PHP_FUNCTIONS, phpFunctionMeaning } from '../../../lib/php-functions.ts'
import { apiDelete, apiGet, apiPost, apiPut } from '../../../lib/api-client.ts'
import { changedPhpIni, shownPhpIni } from '../../../lib/form-rules.ts'
import { formatNumber } from '../../../lib/formatters.ts'
import { useLiveForm, useLiveResource } from '../../../lib/live-resource.ts'
import type { CapabilityState } from '../../../lib/types.ts'
import { LargestUpload } from '../LargestUpload.tsx'
import { PhpGuardian } from '../server/HostWatch.tsx'
import {
  ApiErrorBanner,
  JobReceiptBanner,
  parseActionFailure,
  parseApiFailure,
  stateTone,
  Tech,
  TimestampCell,
  useWhmPageMeta,
  type ParsedApiFailure,
  type WorkspacePageProps,
} from './shared.tsx'
import { PhpDomainAssignments, type PhpDomainRow } from './php-domain-assignments.tsx'
import { reasonLabel, stateLabel } from '../../../lib/state-labels.ts'
import { phpVersionLabel, type PhpLifecycle, type PhpVersionChoice } from '../../../lib/php-versions.ts'
import { translate } from '../../../lib/i18n.tsx'
import './messages.ts'

interface FpmSettings {
  readonly mode: 'ondemand' | 'dynamic' | 'static'
  readonly maxChildren: number
  readonly startServers: number
  readonly minSpareServers: number
  readonly maxSpareServers: number
  readonly maxRequests: number
  readonly processIdleTimeoutSec: number
}

interface PhpInventoryVersion {
  readonly version: string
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
  readonly lifecycle: PhpLifecycle | null
  readonly domainCount: number
  readonly accountCount: number
}

interface PhpExceptionRow {
  readonly account: string
  readonly functions: readonly string[]
  readonly reason: string
  readonly grantedAt: string
  readonly grantedBy: string
}

interface PhpBuildableVersion extends PhpVersionChoice {
  readonly fromSource?: boolean
}

interface PhpManagePayload {
  readonly state: 'read' | 'unavailable'
  readonly revision: string | null
  readonly defaultVersion: string
  readonly versions: readonly PhpManageVersion[]
  readonly installable: readonly string[]
  readonly buildable?: readonly PhpBuildableVersion[]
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
  readonly version: string
  readonly ini: Record<string, string>
  /** What PHP itself runs with where the server sets no value. */
  readonly defaults?: Readonly<Record<string, string>>
  /** The web server's largest upload, which every pool takes for both upload sizes. */
  readonly clientMaxBodyMb: number
  readonly previewText: string
  readonly revision: string
  readonly updatedAt: string | null
}

const INI_KEYS = [
  'memory_limit',
  'max_execution_time',
  'max_input_vars',
  'display_errors',
] as const

/** What an exception can free for the account: what its old server kept from its sites, too. */
export function freeableFunctions(domains: readonly PhpDomainRow[], account: string): readonly string[] {
  const own = domains.filter(d => d.account === account).flatMap(d => d.disabledFunctions)
  return [...FREEABLE_PHP_FUNCTIONS, ...[...new Set(own)].sort()]
}

/** The text that says what the account's sites can do once these functions are freed. */
export function grantEffect(names: readonly string[]) {
  const freed = FREEABLE_PHP_FUNCTIONS.filter(name => names.includes(name))
  if (freed.some(name => name !== 'symlink' && name !== 'link')) return 'xwhmSoftware.php.sitesAccountRunCommandsServer'
  return freed.length > 0 ? 'xwhmSoftware.php.sitesAccountCreateLinks' : 'xwhmSoftware.php.sitesAccountCallAgain'
}

export function PhpPage(props: WorkspacePageProps) {
  const { locale, t, pageTitle, breadcrumbs } = useWhmPageMeta(props)
  const { pushToast } = useToast()

  const [busy, setBusy] = useState(false)
  const [actionError, setError] = useState<ParsedApiFailure | null>(null)
  const [jobReceipt, setJobReceipt] = useState<{ id: string; referenceCode?: string | null } | null>(null)

  const [chosenVersion, setChosenVersion] = useState('')
  const { data, loading, error: loadError, reload } = useLiveResource(
    async (signal) => {
      const [invRes, mngRes, iniRes] = await Promise.allSettled([
        apiGet<PhpInventoryPayload>('/api/server/php/inventory', { signal }),
        apiGet<PhpManagePayload>('/api/server/php/manage', { signal }),
        apiGet<PhpIniPayload>(chosenVersion ? `/api/server/php/ini?version=${chosenVersion}` : '/api/server/php/ini', { signal }),
      ])
      const failed = [mngRes, invRes, iniRes].filter(r => r.status === 'rejected')
      const partFailure: unknown = failed[0]?.reason
      if (failed.length === 3) throw partFailure
      return {
        inventory: invRes.status === 'fulfilled' ? invRes.value : null,
        manage: mngRes.status === 'fulfilled' ? mngRes.value : null,
        iniData: iniRes.status === 'fulfilled' ? iniRes.value : null,
        partFailure,
      }
    },
    { topics: ['state', 'job', 'host:services'], deps: [chosenVersion] },
  )
  const inventory = data?.inventory ?? null
  const manage = data?.manage ?? null
  const iniData = data?.iniData ?? null
  const error = actionError ?? (loadError ? parseApiFailure(loadError, locale) : null)
  const partError = data?.partFailure ? parseApiFailure(data.partFailure, locale) : null
  const load = useCallback(async () => {
    setError(null)
    await reload()
  }, [reload])

  const [chosenCandidate, setInstallCandidate] = useState('')
  const selectedVersion =
    !manage || manage.versions.some(v => v.version === chosenVersion)
      ? chosenVersion
      : (manage.defaultVersion || manage.versions[0]?.version || '')
  // A chosen version that was removed is no choice any more: every tab shows the default one again.
  if (chosenVersion && selectedVersion !== chosenVersion) setChosenVersion('')
  const installCandidate =
    !manage || manage.installable.includes(chosenCandidate) ? chosenCandidate : (manage.installable[0] ?? '')
  const isFromSource = (version: string) => manage?.buildable?.some(b => b.version === version && b.fromSource) === true

  // INI form
  const savedIni = useMemo(() => (iniData ? { ini: shownPhpIni(iniData.ini, iniData.defaults), revision: iniData.revision } : null), [iniData])
  const iniForm = useLiveForm<{ ini: Record<string, string>; revision: string }>(savedIni, { ini: {}, revision: '' })
  const iniValues = iniForm.values.ini
  const iniToSave = changedPhpIni(iniValues, iniData?.ini ?? {}, iniData?.defaults)
  // The values of the version chosen before stand in the form until the next ones are read.
  const iniReady = iniData !== null && (!chosenVersion || iniData.version === chosenVersion)
  const setIniValues = (update: (prev: Record<string, string>) => Record<string, string>) =>
    iniForm.setValues(current => ({ ...current, ini: update(current.ini) }))
  const [iniPreviewOverride, setIniPreviewText] = useState<string | null>(null)
  const iniPreviewText = iniPreviewOverride ?? iniData?.previewText ?? ''
  const setSelectedVersion = (version: string) => {
    iniForm.discard()
    setIniPreviewText(null)
    setChosenVersion(version)
  }

  // FPM pool form
  const savedPool = useMemo(() => {
    const pool = manage?.poolDefaults?.pool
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
  }, [manage])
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

  // Exception grant
  const [excAccount, setExcAccount] = useState('')
  const [excReason, setExcReason] = useState('')
  const [excFunctions, setExcFunctions] = useState<Record<string, boolean>>({})
  const freeable = freeableFunctions(manage?.domains ?? [], excAccount.trim())

  const [confirmState, setConfirmState] = useState<{
    readonly title: string
    readonly description: string
    readonly targetLabel: string
    readonly reversible: boolean
    readonly destructive?: boolean
    readonly onConfirm: () => Promise<void>
  } | null>(null)

  const capState: CapabilityState = useMemo(() => {
    // A failed read is unavailable, never verified; only a first load in progress has neither.
    if (!manage || !inventory) return data || loadError ? 'unavailable' : 'verified'
    if (manage.state === 'unavailable' || inventory.state === 'unavailable') return 'host-gated'
    return 'verified'
  }, [data, inventory, loadError, manage])

  const stats = useMemo<StatItem[]>(() => {
    const poolCount = manage?.poolDefaults?.poolCount
    const poolModeLabel = manage?.poolDefaults?.pool.mode
    return [
      {
        id: 'default-php',
        label: translate(locale, 'xwhmSoftware.php.defaultPhpVersion'),
        value: manage?.defaultVersion ? <Tech>{`PHP ${manage.defaultVersion}`}</Tech> : '—',
        helper: translate(locale, 'xwhmSoftware.php.appliesNewDomains'),
      },
      {
        id: 'fpm-pools',
        label: translate(locale, 'xwhmSoftware.php.activeFpmPools'),
        value: poolCount !== undefined ? formatNumber(poolCount, locale) : '—',
        helper: poolModeLabel ? translate(locale, 'xwhmSoftware.php.modeMode', { mode: poolModeLabel }) : undefined,
      },
      {
        id: 'installed-versions',
        label: translate(locale, 'xwhmSoftware.php.installedVersions'),
        value: manage ? formatNumber(manage.versions.length, locale) : inventory ? formatNumber(inventory.versions.length, locale) : '—',
        helper: inventory?.source ? `${inventory.source}` : undefined,
      },
      {
        id: 'php-domains',
        label: translate(locale, 'xwhmSoftware.php.phpDomains'),
        value: manage?.domains ? formatNumber(manage.domains.length, locale) : '—',
        helper: manage?.exceptions
          ? translate(locale, 'xwhmSoftware.php.nFunctionExceptions', { n: formatNumber(manage.exceptions.length, locale) })
          : undefined,
      },
    ]
  }, [inventory, locale, manage])

  const runChange = async (work: () => Promise<void>) => {
    setBusy(true)
    setError(null)
    try {
      await work()
    } catch (err) {
      setError(parseActionFailure(err, locale))
    } finally {
      setBusy(false)
    }
  }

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
            translate(locale, 'xwhmSoftware.php.operationRefusedPreflightReason', {
              reason: reasonLabel(locale, preview.preview?.reason) ?? t('common.unavailable'),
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
        setError(parseActionFailure(err, locale))
      } finally {
        setBusy(false)
      }
    },
    [load, locale, manage, pushToast],
  )

  const versionColumns = useMemo<DataTableColumn<PhpManageVersion>[]>(() => [
    {
      id: 'version',
      header: translate(locale, 'xwhmSoftware.common.version'),
      cell: r => (
        <div className="flex flex-wrap items-center gap-2">
          <Tech>{`PHP ${r.version}`}</Tech>
          {manage?.defaultVersion === r.version && (
            <StatusBadge tone="info" label={translate(locale, 'xwhmSoftware.php.default')} />
          )}
        </div>
      ),
      sortValue: r => r.version,
      mobileRole: 'primary',
    },
    {
      id: 'lifecycle',
      header: translate(locale, 'xwhmSoftware.php.supportLifecycle'),
      cell: r => (
        <div className="space-y-1">
          {r.lifecycle && (
            <StatusBadge tone={stateTone(r.lifecycle.state)} label={stateLabel(locale, r.lifecycle.state)} />
          )}
          {r.lifecycle?.securityUntil && (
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
          <StatusBadge tone="ok" label={translate(locale, 'xwhmSoftware.common.installedState')} />
        ) : (
          <StatusBadge tone="warn" label={translate(locale, 'xwhmSoftware.php.missing')} />
        ),
    },
    {
      id: 'usage',
      header: translate(locale, 'xwhmSoftware.php.usage'),
      numeric: true,
      cell: r => (
        <Bdi className="tabular-nums">
          {translate(locale, 'xwhmSoftware.php.dDomainsAccounts', {
            d: formatNumber(r.domainCount, locale),
            a: formatNumber(r.accountCount, locale),
          })}
        </Bdi>
      ),
      sortValue: r => r.domainCount,
      mobileRole: 'metric',
    },
  ], [locale, manage])

  const canWrite = manage?.actions?.manage === true

  const versionActions: readonly RowAction<PhpManageVersion>[] = [
    {
      id: 'default',
      action: r => (
        <Button
          size="sm"
          variant="secondary"
          disabled={busy || !canWrite || r.version === manage?.defaultVersion || !r.fpmInstalled || isFromSource(r.version)}
          onClick={async () => {
            if (!manage?.revision) return
            setBusy(true)
            setError(null)
            try {
              await apiPut('/api/server/php/default-version', {
                defaultPhpVersion: r.version,
              })
              pushToast({
                title: translate(locale, 'xwhmSoftware.php.phpVNowDefault', { v: r.version }),
                tone: 'ok',
              })
              await load()
            } catch (err) {
              setError(parseActionFailure(err, locale, translate(locale, 'xwhmSoftware.php.setDefault')))
            } finally {
              setBusy(false)
            }
          }}
        >
          {translate(locale, 'xwhmSoftware.php.setDefault')}
        </Button>
      ),
    },
    {
      id: 'remove',
      action: r => (
        <Button
          size="sm"
          variant="danger"
          disabled={busy || !canWrite || r.version === manage?.defaultVersion || r.domainCount > 0}
          onClick={() =>
            setConfirmState({
              title: translate(locale, 'xwhmSoftware.php.removePhpV', { v: r.version }),
              reversible: true,
              description: translate(locale, 'xwhmSoftware.php.packagesPhpVersionRemovedNo'),
              targetLabel: `PHP ${r.version}`,
              destructive: true,
              onConfirm: () =>
                submitManageOp(
                  { operation: 'remove-version', version: r.version },
                  translate(locale, 'xwhmSoftware.php.removalJobSubmittedPhpV', { v: r.version }),
                ),
            })
          }
        >
          {translate(locale, 'xwhmSoftware.common.remove')}
        </Button>
      ),
    },
  ]

  const activeManageVersion = manage?.versions.find(v => v.version === selectedVersion)

  const extensionColumns = useMemo<DataTableColumn<PhpManageExtension>[]>(() => [
    {
      id: 'module',
      header: translate(locale, 'xwhmSoftware.php.extension'),
      cell: r => <Tech>{r.module}</Tech>,
      sortValue: r => r.module,
      mobileRole: 'primary',
    },
    {
      id: 'package',
      header: translate(locale, 'xwhmSoftware.common.package'),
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
      header: translate(locale, 'xwhmSoftware.php.packageState'),
      cell: r =>
        r.installed ? (
          <StatusBadge tone="ok" label={translate(locale, 'xwhmSoftware.common.installedState')} />
        ) : (
          <StatusBadge tone="neutral" label={translate(locale, 'xwhmSoftware.common.notInstalled')} />
        ),
    },
    {
      id: 'enabled',
      header: translate(locale, 'xwhmSoftware.common.enabled'),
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
          label={r.enabled === true ? translate(locale, 'xwhmSoftware.php.on') : r.enabled === false ? translate(locale, 'xwhmSoftware.php.off') : translate(locale, 'common.unavailable')}
          onCheckedChange={checked => {
            const apply = () =>
              submitManageOp(
                { operation: 'set-extension', version: selectedVersion, extension: r.module, enabled: checked },
                translate(locale, 'xwhmSoftware.php.extensionUpdateJobSubmitted'),
              )
            if (checked) {
              void apply()
              return
            }
            setConfirmState({
              title: translate(locale, 'xwhmSoftware.php.disableExtPhpV', { ext: r.module, v: selectedVersion }),
              reversible: true,
              description: translate(locale, 'xwhmSoftware.php.sitesPhpVersionNeedExtension'),
              targetLabel: `${r.module} (PHP ${selectedVersion})`,
              onConfirm: apply,
            })
          }}
        />
      ),
    },
  ], [busy, locale, manage, selectedVersion, submitManageOp])

  const exceptionColumns = useMemo<DataTableColumn<PhpExceptionRow>[]>(() => [
    {
      id: 'account',
      header: translate(locale, 'xwhmSoftware.common.account'),
      cell: r => <Tech>{r.account}</Tech>,
      sortValue: r => r.account,
      mobileRole: 'primary',
    },
    {
      id: 'functions',
      header: translate(locale, 'xwhmSoftware.php.allowedFunctions'),
      cell: r => <Tech>{r.functions.join(', ')}</Tech>,
      mobileRole: 'secondary',
    },
    {
      id: 'reason',
      header: translate(locale, 'xwhmSoftware.php.note'),
      cell: r => r.reason,
    },
    {
      id: 'grantedAt',
      header: translate(locale, 'xwhmSoftware.php.granted'),
      cell: r => <TimestampCell value={r.grantedAt} locale={locale} />,
      mobileRole: 'metric',
    },
  ], [locale])

  const exceptionActions: readonly RowAction<PhpExceptionRow>[] = [
    {
      id: 'revoke',
      action: r => (
        <Button
          size="sm"
          variant="danger"
          disabled={busy || !manage?.actions?.manage}
          onClick={() =>
            setConfirmState({
              title: translate(locale, 'xwhmSoftware.php.revokeExceptionAccount', { account: r.account }),
              reversible: true,
              description: translate(locale, 'xwhmSoftware.php.restrictedFunctionsOffAgainAccount'),
              targetLabel: r.account,
              destructive: true,
              onConfirm: async () => {
                if (!manage) return
                await apiDelete(`/api/server/php/exceptions/${encodeURIComponent(r.account)}`, {
                  expectedRevision: manage.exceptionsRevision,
                })
                pushToast({ title: translate(locale, 'xwhmSoftware.php.functionExceptionRevoked'), tone: 'ok' })
                await load()
              },
            })
          }
        >
          {translate(locale, 'xwhmSoftware.php.revoke')}
        </Button>
      ),
    },
  ]

  const versionSelect = manage !== null && manage.versions.length > 0 && (
    <Select
      ariaLabel={translate(locale, 'xwhmSoftware.common.phpVersion')}
      value={selectedVersion}
      onValueChange={setSelectedVersion}
      className="w-36"
      options={manage.versions.map(v => ({ value: v.version, label: `PHP ${v.version}` }))}
    />
  )

  return (
    <div className="space-y-4">
      <PageHeader
        title={pageTitle}
        breadcrumbs={breadcrumbs}
        statusPill={<LiveReadState state={capState} />}
        primaryAction={{
          label: translate(locale, 'common.refresh'),
          icon: <RefreshCw className="size-4" />,
          disabled: loading || busy,
          onClick: () => void load(),
        }}
      />

      <ApiErrorBanner error={error} onRetry={() => void load()} locale={locale} />
      {partError && (
        <ErrorState
          tone="warn"
          title={t('states.partialDataTitle')}
          message={partError.message}
          unknownOutcome={partError.unknownOutcome}
          onRetry={() => void load()}
        />
      )}
      {jobReceipt && (
        <JobReceiptBanner jobId={jobReceipt.id} referenceCode={jobReceipt.referenceCode} locale={locale} />
      )}

      {loading && !manage ? (
        <TableSkeleton rows={6} columns={5} />
      ) : (
        <div className="space-y-6">
          <Tabs
            items={[
              {
                value: 'versions',
                label: translate(locale, 'xwhmSoftware.php.versions'),
                content: (
                  <div className="space-y-4">
                    {isFromSource(installCandidate) && (
                      <p role="status" className="text-[14px] text-text-2">
                        {translate(locale, 'xwhmSoftware.php.versionBuiltHere', { v: installCandidate })}
                      </p>
                    )}
                    <DataTable
                      rows={manage?.versions ?? []}
                      columns={versionColumns}
                      rowActions={versionActions}
                      getRowId={r => r.version}
                      getRowLabel={r => `PHP ${r.version}`}
                      searchable={false}
                      toolbarExtra={
                        manage && manage.installable.length > 0 ? (
                          <div className="flex flex-wrap items-center gap-2">
                            <Select
                              ariaLabel={translate(locale, 'xwhmSoftware.php.installablePhpVersion')}
                              value={installCandidate}
                              onValueChange={setInstallCandidate}
                              className="w-56"
                              options={manage.installable.map(v => ({
                                value: v,
                                label: phpVersionLabel(locale, v, manage.buildable?.find(b => b.version === v)?.lifecycle),
                              }))}
                            />
                            <Button
                              size="sm"
                              variant="primary"
                              leadingIcon={<Plus className="size-4" />}
                              disabled={busy || !installCandidate || !manage.actions?.manage}
                              onClick={() =>
                                void submitManageOp(
                                  { operation: 'install-version', version: installCandidate },
                                  translate(locale, 'xwhmSoftware.php.installJobSubmittedPhpV', { v: installCandidate }),
                                )
                              }
                            >
                              {translate(locale, 'xwhmSoftware.php.installVersion')}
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
                label: translate(locale, 'xwhmSoftware.php.extensions'),
                content: (
                  <DataTable
                    rows={activeManageVersion?.extensions ?? []}
                    columns={extensionColumns}
                    getRowId={r => r.module}
                    getRowLabel={r => r.module}
                    searchMatcher={(r, q) => r.module.toLowerCase().includes(q)}
                    toolbarExtra={versionSelect}
                  />
                ),
              },
              {
                value: 'ini',
                label: translate(locale, 'xwhmSoftware.php.globalPhpIni'),
                content: (
                  <Columns split="7:5">
                    <Card>
                      <CardHeader
                        title={translate(locale, 'xwhmSoftware.php.managedPhpDirectives')}
                        actions={versionSelect}
                      />
                      <CardBody className="space-y-4">
                        <LiveFormNotice form={iniForm} />
                        <div className="grid grid-cols-1 sm:grid-cols-3 gap-4">
                          {INI_KEYS.map(key => (
                            <Field key={key} label={key}>
                              {({ id }) => (
                                <Input
                                  id={id}
                                  technicalLtr
                                  value={iniValues[key] ?? ''}
                                  onChange={e => setIniValues(prev => ({ ...prev, [key]: e.target.value }))}
                                  disabled={busy || !iniReady}
                                />
                              )}
                            </Field>
                          ))}
                          <LargestUpload
                            mb={iniData?.clientMaxBodyMb}
                            label="upload_max_filesize, post_max_size"
                            className="sm:col-span-2"
                          />
                        </div>
                        <div className="flex flex-wrap gap-2">
                          <Button
                            size="sm"
                            variant="secondary"
                            disabled={busy || !iniReady}
                            onClick={async () => {
                              setBusy(true)
                              setError(null)
                              try {
                                const res = await apiPost<{ previewText: string }>('/api/server/php/ini/preview', {
                                  version: iniData?.version,
                                  ini: iniToSave,
                                })
                                setIniPreviewText(res.previewText)
                              } catch (err) {
                                setError(parseActionFailure(err, locale, translate(locale, 'xwhmSoftware.php.previewPhpIni')))
                              } finally {
                                setBusy(false)
                              }
                            }}
                          >
                            {translate(locale, 'xwhmSoftware.php.previewPhpIni')}
                          </Button>
                          <Button
                            size="sm"
                            variant="primary"
                            disabled={busy || !iniReady}
                            onClick={() =>
                              void runChange(async () => {
                                if (!iniData) return
                                await apiPost<PhpIniPayload>('/api/server/php/ini/apply', {
                                  version: iniData.version,
                                  ini: iniToSave,
                                  expectedRevision: iniForm.values.revision,
                                })
                                iniForm.markSaved()
                                setIniPreviewText(null)
                                await reload()
                                pushToast({ title: translate(locale, 'xwhmSoftware.php.globalPhpIniSaved'), tone: 'ok' })
                              })
                            }
                          >
                            {translate(locale, 'xwhmSoftware.php.saveIniOverrides')}
                          </Button>
                        </div>
                      </CardBody>
                    </Card>

                    <CodeBlock title={translate(locale, 'xwhmSoftware.php.iniPreview')} language="INI" code={iniPreviewText} />
                  </Columns>
                ),
              },
              {
                value: 'fpm',
                label: translate(locale, 'xwhmSoftware.php.fpmPoolDefaults'),
                content: (
                  <Card>
                    <CardHeader
                      title={translate(locale, 'xwhmSoftware.php.phpfpmGlobalPoolDefaults')}
                      subtitle={translate(locale, 'xwhmSoftware.php.activePoolsReportedServerCount', {
                        count: formatNumber(manage?.poolDefaults?.poolCount ?? 0, locale),
                      })}
                    />
                    <CardBody className="space-y-4">
                      <LiveFormNotice form={poolForm} />
                      <div className="grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-4 gap-4">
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
                          void runChange(async () => {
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
                            pushToast({ title: translate(locale, 'xwhmSoftware.php.fpmPoolDefaultsSaved'), tone: 'ok' })
                            await load()
                          })
                        }
                      >
                        {translate(locale, 'xwhmSoftware.php.testApplyPoolDefaults')}
                      </Button>
                    </CardBody>
                  </Card>
                ),
              },
              {
                value: 'assignments',
                label: translate(locale, 'xwhmSoftware.php.domainAssignments'),
                content: (
                  <PhpDomainAssignments
                    domains={manage?.domains ?? []}
                    versions={manage?.versions ?? []}
                    defaultVersion={manage?.defaultVersion ?? ''}
                    revision={manage?.revision ?? null}
                    onChanged={load}
                  />
                ),
              },
              { value: 'guardian', label: translate(locale, 'xwhmSoftware.php.workerGuardian'), content: <PhpGuardian /> },
              {
                value: 'exceptions',
                label: translate(locale, 'xwhmSoftware.php.functionExceptions'),
                content: (
                  <div className="space-y-6">
                    <Card>
                      <CardHeader title={translate(locale, 'xwhmSoftware.php.grantPeraccountFunctionException')} />
                      <CardBody className="space-y-4">
                        <div className="grid grid-cols-1 sm:grid-cols-2 gap-4">
                          <Field label={translate(locale, 'xwhmSoftware.php.accountUsername')}>
                            {({ id }) => <Input id={id} technicalLtr value={excAccount} onChange={e => setExcAccount(e.target.value)} disabled={busy} />}
                          </Field>
                          <Field label={translate(locale, 'xwhmSoftware.php.noteOptional')}>
                            {({ id }) => <Input id={id} value={excReason} maxLength={500} onChange={e => setExcReason(e.target.value)} disabled={busy} />}
                          </Field>
                        </div>
                        <div className="grid grid-cols-1 items-start gap-x-8 gap-y-4 md:grid-cols-2">
                          {freeable.map(fn => (
                            <Switch
                              key={fn}
                              checked={excFunctions[fn] === true}
                              onCheckedChange={v => setExcFunctions(prev => ({ ...prev, [fn]: v }))}
                              disabled={busy}
                              label={fn}
                              description={phpFunctionMeaning(locale, fn)}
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
                            !freeable.some(fn => excFunctions[fn])
                          }
                          onClick={() => {
                            const fns = freeable.filter(fn => excFunctions[fn])
                            setConfirmState({
                              title: translate(locale, 'xwhmSoftware.php.allowFnsAccount', {
                                fns: fns.join(', '),
                                account: excAccount.trim(),
                              }),
                              reversible: true,
                              description: translate(locale, grantEffect(fns)),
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
                                pushToast({ title: translate(locale, 'xwhmSoftware.php.functionExceptionGranted'), tone: 'ok' })
                                await load()
                              },
                            })
                          }}
                        >
                          {translate(locale, 'xwhmSoftware.php.grantException')}
                        </Button>
                      </CardBody>
                    </Card>

                    <DataTable
                      rows={manage?.exceptions ?? []}
                      columns={exceptionColumns}
                      rowActions={exceptionActions}
                      getRowId={r => r.account}
                      getRowLabel={r => r.account}
                      emptyTitle={translate(locale, 'xwhmSoftware.php.noExceptions')}
                      emptyDescription={translate(locale, 'xwhmSoftware.php.allRestrictedFunctionsRemain')}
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
        targetLabel={confirmState?.targetLabel ?? ''}
        reversible={confirmState?.reversible ?? false}
        destructive={confirmState?.destructive}
        onConfirm={async () => {
          if (confirmState) await runChange(confirmState.onConfirm)
        }}
      />
    </div>
  )
}
