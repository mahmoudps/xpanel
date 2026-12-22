import { ArrowUpCircle, CheckCircle2, RefreshCw, RotateCcw, Save } from 'lucide-react'
import { useMemo, useState } from 'react'
import {
  Bdi,
  Button,
  Card,
  CardBody,
  CardFooter,
  CardHeader,
  CodeBlock,
  ConfirmDialog,
  DataTable,
  ErrorState,
  Field,
  Input,
  LiveFormNotice,
  LiveReadState,
  PageHeader,
  Select,
  Skeleton,
  StatStrip,
  StatusBadge,
  Tabs,
  useToast,
  type DataTableColumn,
} from '../../../components/index.ts'
import { apiGet, apiPost, apiPut } from '../../../lib/api-client.ts'
import { useLiveForm, useLiveResource } from '../../../lib/live-resource.ts'
import { useJobRun } from '../../../lib/jobs.ts'
import { JobProgress, RunningJobs } from '../../../components/ProgressMeter.tsx'
import {
  bi,
  extractErrorInfo,
  formatCount,
  formatTimestamp,
  usePageIdentity,
  type ParsedErrorInfo,
  type WorkspacePageProps,
} from './shared.tsx'
import type { LocaleCode } from '../../../lib/types.ts'
import { ChangeLog, InstalledFiles } from './ReleaseReview.tsx'
import { stateLabel } from '../../../lib/state-labels.ts'

type UpdateTier = 'long-term' | 'stable' | 'current'

const VALID_TIERS = new Set<UpdateTier>(['long-term', 'stable', 'current'])

interface UpdatePreferencesFields {
  readonly revision?: string
  readonly tier?: UpdateTier
  readonly updates?: 'automatic' | 'manual'
  readonly majorDelayDays?: number
}

interface UpdatePreferencesResponse extends UpdatePreferencesFields {
  readonly ok?: boolean
  readonly op?: string
  readonly data?: UpdatePreferencesFields
}

function normalizeUpdatePreferences(raw: UpdatePreferencesResponse | null | undefined): {
  readonly revision: string | undefined
  readonly tier: UpdateTier
  readonly updates: 'automatic' | 'manual'
  readonly majorDelayDays: number
} {
  const src = raw && typeof raw.data === 'object' && raw.data !== null ? raw.data : raw
  const tier = src?.tier && VALID_TIERS.has(src.tier) ? src.tier : 'stable'
  const updates = src?.updates === 'automatic' ? 'automatic' : 'manual'
  const majorDelayDays =
    typeof src?.majorDelayDays === 'number' && Number.isFinite(src.majorDelayDays) ? src.majorDelayDays : 0
  const revision = typeof src?.revision === 'string' && src.revision.length > 0 ? src.revision : undefined
  return { revision, tier, updates, majorDelayDays }
}

interface UpgradePlanResponse {
  readonly currentVersion?: string
  readonly current?: { readonly version?: string; readonly revision?: string }
  readonly lastUpgrade?: { readonly toVersion?: string | null; readonly status?: string } | null
  readonly revision?: string
  readonly available?: boolean
  readonly reason?: string | null
  /** Releases extracted on this server that are newer than the running one, newest first. */
  readonly staged?: readonly string[]
  readonly updater?: {
    readonly checkedAt?: string | null
    readonly lastResult?: UpdaterResult | null
  } | null
}

interface UpdaterResult {
  readonly at: string
  readonly outcome: 'nothing-due' | 'refused' | 'started' | 'updated' | 'failed'
  readonly version: string | null
  readonly reason: string | null
}

function updaterResultText(locale: LocaleCode, result: UpdaterResult): string {
  const version = result.version ?? ''
  switch (result.outcome) {
    case 'nothing-due': return bi(locale, 'No staged release was due', 'لا يوجد إصدار مجهّز حان موعده')
    case 'refused': return bi(locale, `The update to ${version} could not start`, `تعذر بدء التحديث إلى ${version}`)
    case 'started': return bi(locale, `The update to ${version} started`, `بدأ التحديث إلى ${version}`)
    case 'updated': return bi(locale, `Updated to ${version}`, `تم التحديث إلى ${version}`)
    case 'failed': return bi(locale, `The update to ${version} did not finish`, `لم يكتمل التحديث إلى ${version}`)
  }
}

interface UpgradeStatusResponse {
  readonly state?: string
  readonly targetVersion?: string | null
  readonly message?: string | null
  readonly lock?: { readonly locked?: boolean; readonly targetVersion?: string | null }
  readonly maintenance?: { readonly active?: boolean }
  readonly latest?: { readonly status?: string; readonly toVersion?: string | null } | null
}

interface GenerationRow {
  readonly id: number
  readonly status: string
  readonly createdAt: string
  readonly activatedAt?: string | null
  readonly checksum?: string
}

interface GenerationsResponse {
  readonly generations: readonly GenerationRow[]
  readonly currentGeneration?: number | null
  readonly canRollback?: boolean
  readonly rollbackEligibleGenerationIds?: readonly number[]
}

interface ReleasePackagesResponse {
  readonly state?: string
  readonly missing?: readonly string[]
  readonly staged?: readonly unknown[]
  readonly revision?: string
}

export default function UpgradePage(props: WorkspacePageProps) {
  const { locale, t, pageTitle, breadcrumbs, capabilityState } = usePageIdentity(props)
  const tierOptions = useMemo(
    () => [
      { value: 'long-term', label: bi(locale, 'Patches of the running minor version', 'تصحيحات الإصدار الفرعي الحالي فقط') },
      { value: 'stable', label: bi(locale, 'Releases of the running major version', 'إصدارات الإصدار الرئيسي الحالي') },
      { value: 'current', label: bi(locale, 'Every newer release', 'كل إصدار أحدث') },
    ],
    [locale],
  )
  const { pushToast } = useToast()

  const { data, loading, error: loadError, reload: loadAll } = useLiveResource(async (signal) => {
    const prefsRes = await apiGet<UpdatePreferencesResponse>('/api/server/update-preferences', { signal })
    const [planRes, statusRes, genRes, pkgRes] = await Promise.allSettled([
      apiGet<UpgradePlanResponse>('/api/server/upgrade', { signal }),
      apiGet<UpgradeStatusResponse>('/api/server/upgrade/status', { signal }),
      apiGet<GenerationsResponse>('/api/generations', { signal }),
      apiGet<ReleasePackagesResponse>('/api/server/upgrade/packages', { signal }),
    ])
    return {
      prefs: prefsRes,
      upgradePlan: planRes.status === 'fulfilled' ? planRes.value : null,
      upgradeStatus: statusRes.status === 'fulfilled' ? statusRes.value : null,
      generations: genRes.status === 'fulfilled' ? genRes.value : null,
      packagesInfo: pkgRes.status === 'fulfilled' ? pkgRes.value : null,
      hostProbeUnavailable:
        planRes.status === 'rejected' || statusRes.status === 'rejected' || pkgRes.status === 'rejected',
    }
  })
  const prefs = data?.prefs ?? null
  const upgradePlan = data?.upgradePlan ?? null
  const upgradeStatus = data?.upgradeStatus ?? null
  const generations = data?.generations ?? null
  const packagesInfo = data?.packagesInfo ?? null
  const hostProbeUnavailable = data?.hostProbeUnavailable ?? false
  const error = loadError ? extractErrorInfo(loadError, locale) : null

  const savedPrefs = useMemo(() => {
    if (!prefs) return null
    const normalized = normalizeUpdatePreferences(prefs)
    return {
      tier: normalized.tier,
      updatesMode: normalized.updates,
      majorDelayDays: String(normalized.majorDelayDays),
      revision: normalized.revision ?? '',
    }
  }, [prefs])
  const prefsForm = useLiveForm(savedPrefs, {
    tier: 'stable' as UpdateTier,
    updatesMode: 'manual' as 'automatic' | 'manual',
    majorDelayDays: '0',
    revision: '',
  })
  const { tier, updatesMode, majorDelayDays } = prefsForm.values
  const setTier = (value: UpdateTier) => prefsForm.set('tier', value)
  const setUpdatesMode = (value: 'automatic' | 'manual') => prefsForm.set('updatesMode', value)
  const setMajorDelayDays = (value: string) => prefsForm.set('majorDelayDays', value)

  const stagedReleases = upgradePlan?.staged ?? []
  const updaterResult = upgradePlan?.updater?.lastResult ?? null

  const savedTarget = useMemo(
    () => (data ? { targetVersion: data.upgradePlan?.staged?.[0] ?? '' } : null),
    [data],
  )
  const targetForm = useLiveForm(savedTarget, { targetVersion: '' })
  const { targetVersion } = targetForm.values
  const setTargetVersion = (value: string) => targetForm.set('targetVersion', value)

  const [savingPrefs, setSavingPrefs] = useState(false)
  const [runningPreflight, setRunningPreflight] = useState(false)
  const [preflightOutput, setPreflightOutput] = useState<string | ParsedErrorInfo | null>(null)
  const [confirmStartOpen, setConfirmStartOpen] = useState(false)
  const [rollbackTarget, setRollbackTarget] = useState<GenerationRow | null>(null)
  const [reconciling, setReconciling] = useState(false)
  const [retryingPackages, setRetryingPackages] = useState(false)
  // The upgrade and the package repair run as jobs; their meters show how they go and end.
  const upgradeJob = useJobRun()
  const packagesJob = useJobRun()

  const handleSavePrefs = async () => {
    if (!prefs) return
    const delay = Number.parseInt(majorDelayDays, 10)
    if (!Number.isSafeInteger(delay) || delay < 0 || delay > 365) {
      pushToast({
        tone: 'bad',
        title: bi(locale, 'Major upgrade delay must be between 0 and 365 days', 'يجب أن يكون تأخير الترقية الرئيسية بين 0 و 365 يوماً'),
      })
      return
    }
    setSavingPrefs(true)
    try {
      const editedRevision = prefsForm.values.revision
      await apiPut<UpdatePreferencesResponse>('/api/server/update-preferences', {
        tier,
        updates: updatesMode,
        majorDelayDays: delay,
        ...(editedRevision ? { expectedRevision: editedRevision } : {}),
      })
      prefsForm.markSaved()
      await loadAll()
      pushToast({
        tone: 'ok',
        title: bi(locale, 'Update preferences saved', 'تم حفظ تفضيلات التحديث'),
      })
    } catch (err) {
      const parsed = extractErrorInfo(err, locale)
      pushToast({
        tone: parsed.unknownOutcome ? 'warn' : 'bad',
        title: bi(locale, 'Failed to save preferences', 'تعذر حفظ التفضيلات'),
        description: parsed.message,
      })
    } finally {
      setSavingPrefs(false)
    }
  }

  const handlePreflight = async () => {
    if (!targetVersion.trim()) {
      pushToast({
        tone: 'bad',
        title: bi(locale, 'Target version is required', 'الإصدار المستهدف مطلوب'),
      })
      return
    }
    setRunningPreflight(true)
    try {
      const res = await apiPost<Record<string, unknown>>('/api/server/upgrade/preflight', {
        targetVersion: targetVersion.trim(),
        expectedRevision: upgradePlan?.revision ?? prefs?.revision ?? '',
      })
      setPreflightOutput(JSON.stringify(res, null, 2))
      pushToast({
        tone: 'ok',
        title: bi(locale, 'Upgrade preflight completed', 'اكتمل الفحص التمهيدي للترقية'),
      })
    } catch (err) {
      const parsed = extractErrorInfo(err, locale)
      setPreflightOutput(parsed)
      pushToast({
        tone: parsed.unknownOutcome ? 'warn' : 'bad',
        title: bi(locale, 'Preflight failed', 'فشل الفحص التمهيدي'),
        description: parsed.message,
      })
    } finally {
      setRunningPreflight(false)
    }
  }

  const handleStartUpgrade = async () => {
    const version = targetVersion.trim()
    if (!version) return
    const reply = await apiPost<{ readonly job: { readonly id: string } }>('/api/server/upgrade/start', {
      targetVersion: version,
      expectedRevision: upgradePlan?.revision ?? prefs?.revision ?? '',
    })
    void upgradeJob.follow(Promise.resolve(reply)).catch(() => {}).finally(() => void loadAll())
    await loadAll()
  }

  const handleRollback = async () => {
    if (!rollbackTarget) return
    await apiPost(`/api/generations/${encodeURIComponent(String(rollbackTarget.id))}/rollback`)
    pushToast({
      tone: 'ok',
      title: bi(locale, 'Generation rollback started', 'بدأ التراجع إلى الجيل المحدد'),
    })
    await loadAll()
  }

  const handleReconcile = async () => {
    setReconciling(true)
    try {
      await apiPost('/api/reconcile', { force: false })
      pushToast({
        tone: 'ok',
        title: bi(locale, 'Host reconciliation triggered', 'تم تشغيل مزامنة الخادم'),
      })
      await loadAll()
    } catch (err) {
      const parsed = extractErrorInfo(err, locale)
      pushToast({
        tone: parsed.unknownOutcome ? 'warn' : 'bad',
        title: bi(locale, 'Reconcile failed', 'فشلت المزامنة'),
        description: parsed.message,
      })
    } finally {
      setReconciling(false)
    }
  }

  const handleRetryPackages = async () => {
    setRetryingPackages(true)
    try {
      await packagesJob.follow(apiPost<{ readonly job: { readonly id: string } }>('/api/server/upgrade/packages/retry', {
        expectedRevision: packagesInfo?.revision ?? prefs?.revision ?? '',
      }))
      await loadAll()
    } catch (err) {
      const parsed = extractErrorInfo(err, locale)
      pushToast({
        tone: parsed.unknownOutcome ? 'warn' : 'bad',
        title: bi(locale, 'Retry failed', 'فشلت إعادة المحاولة'),
        description: parsed.message,
      })
    } finally {
      setRetryingPackages(false)
    }
  }

  const activeGenerationId = useMemo(
    () => generations?.currentGeneration ?? generations?.generations?.find((g) => g.status === 'active')?.id ?? null,
    [generations],
  )

  const resolvedUpgradeState = useMemo(() => {
    if (!upgradeStatus) return 'unavailable'
    if (typeof upgradeStatus.state === 'string' && upgradeStatus.state.length > 0) {
      return upgradeStatus.state
    }
    if (upgradeStatus.lock?.locked || upgradeStatus.maintenance?.active) return 'running'
    if (upgradeStatus.latest?.status === 'failed') return 'failed'
    return 'idle'
  }, [upgradeStatus])

  const generationColumns = useMemo<DataTableColumn<GenerationRow>[]>(
    () => [
      {
        id: 'id',
        header: bi(locale, 'Generation', 'الجيل'),
        mobileRole: 'primary',
        sortValue: (row) => row.id,
        cell: (row) => (
          <div className="flex items-center gap-2">
            <span className="font-mono font-medium"><Bdi>#{formatCount(row.id, locale)}</Bdi></span>
            {activeGenerationId === row.id ? (
              <StatusBadge tone="ok" label={bi(locale, 'Active', 'نشط')} />
            ) : null}
          </div>
        ),
      },
      {
        id: 'status',
        header: bi(locale, 'Status', 'الحالة'),
        mobileRole: 'metric',
        cell: (row) => (
          <StatusBadge
            tone={row.status === 'active' || row.status === 'succeeded' ? 'ok' : row.status === 'failed' ? 'bad' : 'neutral'}
            label={stateLabel(locale, row.status)}
          />
        ),
      },
      {
        id: 'createdAt',
        header: bi(locale, 'Created', 'تاريخ الإنشاء'),
        mobileRole: 'secondary',
        sortValue: (row) => row.createdAt,
        cell: (row) => <Bdi>{formatTimestamp(row.createdAt, locale)}</Bdi>,
      },
      {
        id: 'actions',
        header: t('common.actions'),
        align: 'end',
        mobileRole: 'actions',
        cell: (row) => {
          const eligible = Array.isArray(generations?.rollbackEligibleGenerationIds)
            ? generations.rollbackEligibleGenerationIds.includes(row.id)
            : row.id !== activeGenerationId && (row.status === 'tested' || row.status === 'retired' || row.status === 'succeeded')
          return (
            <Button
              size="sm"
              variant="ghost"
              disabled={!eligible || activeGenerationId === row.id}
              onClick={() => setRollbackTarget(row)}
            >
              <RotateCcw className="size-4 me-1" />
              {bi(locale, 'Rollback', 'تراجع')}
            </Button>
          )
        },
      },
    ],
    [activeGenerationId, generations, locale, t],
  )

  return (
    <div className="space-y-6">
      <PageHeader
        title={pageTitle}
        breadcrumbs={breadcrumbs}
        statusPill={<LiveReadState state={hostProbeUnavailable ? 'host-gated' : capabilityState} />}
        primaryAction={{
          label: bi(locale, 'Save update preferences', 'حفظ تفضيلات التحديث'),
          icon: <Save className="size-4" />,
          onClick: () => void handleSavePrefs(),
          disabled: loading || savingPrefs || !prefs,
        }}
        secondaryActions={[
          {
            id: 'reconcile',
            label: bi(locale, 'Reconcile host state', 'مزامنة حالة الخادم'),
            onSelect: () => void handleReconcile(),
            disabled: loading || reconciling,
          },
          {
            id: 'refresh',
            label: t('common.refresh'),
            icon: <RefreshCw className="size-4" />,
            onSelect: () => void loadAll(),
          },
        ]}
      />

      {upgradeJob.job && <JobProgress job={upgradeJob.job} />}
      {packagesJob.job && <JobProgress job={packagesJob.job} />}
      <RunningJobs kindPrefix="panel.upgrade" except={upgradeJob.job?.id} />

      {loading ? (
        <Skeleton heightClass="h-60" />
      ) : error ? (
        <ErrorState
          message={error.message}
          unknownOutcome={error.unknownOutcome}
          onRetry={() => void loadAll()}
        />
      ) : (
        <div className="space-y-6">
          <StatStrip
            items={[
              {
                id: 'staged',
                label: bi(locale, 'Newest staged release', 'أحدث إصدار مجهّز'),
                value: upgradePlan
                  ? <Bdi>{stagedReleases[0] ?? bi(locale, 'None', 'لا يوجد')}</Bdi>
                  : '—',
                helper: savedPrefs?.updatesMode === 'automatic'
                  ? bi(locale, 'Automatic updates', 'تحديثات تلقائية')
                  : bi(locale, 'Manual updates', 'تحديثات يدوية'),
              },
              {
                id: 'current-gen',
                label: bi(locale, 'Active generation', 'الجيل النشط'),
                value: activeGenerationId != null ? `#${formatCount(activeGenerationId, locale)}` : '—',
                helper: upgradePlan?.currentVersion ?? upgradePlan?.current?.version ?? undefined,
              },
              {
                id: 'upgrade-state',
                label: bi(locale, 'Upgrade status', 'حالة الترقية'),
                value:
                  resolvedUpgradeState === 'unavailable'
                    ? t('states.unavailable')
                    : stateLabel(locale, resolvedUpgradeState),
                badge: {
                  tone:
                    resolvedUpgradeState === 'failed'
                      ? 'bad'
                      : resolvedUpgradeState === 'running'
                        ? 'info'
                        : resolvedUpgradeState === 'unavailable'
                          ? 'warn'
                          : 'neutral',
                  label:
                    resolvedUpgradeState === 'unavailable'
                      ? t('states.unavailable')
                      : stateLabel(locale, resolvedUpgradeState),
                },
              },
              {
                id: 'missing-packages',
                label: bi(locale, 'Missing release packages', 'حزم الإصدار الناقصة'),
                value:
                  packagesInfo === null
                    ? '—'
                    : formatCount(Array.isArray(packagesInfo.missing) ? packagesInfo.missing.length : 0, locale),
                helper: packagesInfo === null ? t('states.unavailable') : undefined,
              },
            ]}
          />

          <Tabs
            defaultValue="channel"
            items={[
              {
                value: 'channel',
                label: bi(locale, 'Update policy', 'سياسة التحديث'),
                content: (
                  <Card>
                    <CardHeader
                      title={bi(locale, 'Update policy', 'سياسة التحديث')}
                      subtitle={bi(
                        locale,
                        'An automatic update takes a signed release already staged on this server. Nothing is downloaded.',
                        'يأخذ التحديث التلقائي إصداراً موقّعاً مجهّزاً مسبقاً على هذا الخادم. لا يُنزَّل أي شيء.',
                      )}
                    />
                    <CardBody className="ds-form">
                      <LiveFormNotice form={prefsForm} />
                      <Field label={bi(locale, 'Releases to take automatically', 'الإصدارات التي تُؤخذ تلقائياً')}>
                        {({ id }) => (
                          <Select
                            id={id}
                            value={tier}
                            onValueChange={(v) => setTier(v as UpdateTier)}
                            options={tierOptions}
                          />
                        )}
                      </Field>

                      <Field label={bi(locale, 'Update delivery mode', 'وضع تسليم التحديثات')}>
                        {({ id }) => (
                          <Select
                            id={id}
                            value={updatesMode}
                            onValueChange={(v) => setUpdatesMode(v as 'automatic' | 'manual')}
                            options={[
                              { value: 'manual', label: bi(locale, 'Manual: you start each upgrade', 'يدوي: تبدأ كل ترقية بنفسك') },
                              { value: 'automatic', label: bi(locale, 'Automatic at the updater time', 'تلقائي في وقت المحدّث') },
                            ]}
                          />
                        )}
                      </Field>

                      <Field
                        label={bi(locale, 'Major upgrade delay (days)', 'تأخير الترقية الرئيسية (بالأيام)')}
                        hint={bi(locale, '0 to 365 days before taking a new major release automatically.', 'من 0 إلى 365 يوماً قبل اعتماد إصدار رئيسي جديد تلقائياً.')}
                      >
                        {({ id }) => (
                          <Input
                            id={id}
                            technicalLtr
                            type="number"
                            min={0}
                            max={365}
                            value={majorDelayDays}
                            onChange={(e) => setMajorDelayDays(e.target.value)}
                          />
                        )}
                      </Field>

                      {updaterResult ? (
                        <p className="text-[13px] text-text-2">
                          {bi(locale, 'Last automatic run', 'آخر تشغيل تلقائي')}{' '}
                          <Bdi>{formatTimestamp(updaterResult.at, locale)}</Bdi>: {updaterResultText(locale, updaterResult)}
                          {updaterResult.reason ? <>. <Bdi>{updaterResult.reason}</Bdi></> : null}
                        </p>
                      ) : null}
                    </CardBody>
                    <CardFooter>
                      <Button
                        variant="primary"
                        leadingIcon={<Save className="size-4" />}
                        loading={savingPrefs}
                        onClick={() => void handleSavePrefs()}
                      >
                        {bi(locale, 'Save update preferences', 'حفظ التفضيلات')}
                      </Button>
                    </CardFooter>
                  </Card>
                ),
              },
              {
                value: 'upgrade',
                label: bi(locale, 'Version upgrade & packages', 'ترقية الإصدار والحزم'),
                content: (
                  <Card>
                    <CardHeader
                      title={bi(locale, 'Execute panel upgrade', 'تنفيذ ترقية اللوحة')}
                      actions={
                        packagesInfo?.missing?.length ? (
                          <Button
                            size="sm"
                            variant="secondary"
                            loading={retryingPackages}
                            onClick={() => void handleRetryPackages()}
                          >
                            {bi(locale, 'Retry missing packages', 'إعادة محاولة الحزم الناقصة')}
                          </Button>
                        ) : undefined
                      }
                    />
                    <CardBody className="ds-form">
                      <LiveFormNotice form={targetForm} />
                      <Field label={bi(locale, 'Target version', 'الإصدار المستهدف')}>
                        {({ id }) => (
                          <Input
                            id={id}
                            technicalLtr
                            value={targetVersion}
                            onChange={(e) => setTargetVersion(e.target.value)}
                            placeholder="0.1.72"
                          />
                        )}
                      </Field>

                      {upgradePlan?.reason ? (
                        <p className="text-[13px] text-text-2">{upgradePlan.reason}</p>
                      ) : null}

                      {typeof preflightOutput === 'string' ? (
                        <CodeBlock title={bi(locale, 'Upgrade preflight', 'فحص ما قبل الترقية')} language="JSON" code={preflightOutput} />
                      ) : preflightOutput ? (
                        <ErrorState message={preflightOutput.message} unknownOutcome={preflightOutput.unknownOutcome} />
                      ) : null}
                    </CardBody>
                    <CardFooter className="flex flex-wrap items-center gap-3">
                      <Button
                        variant="secondary"
                        leadingIcon={<CheckCircle2 className="size-4" />}
                        loading={runningPreflight}
                        onClick={() => void handlePreflight()}
                      >
                        {bi(locale, 'Run preflight check', 'تشغيل الفحص التمهيدي')}
                      </Button>
                      <Button
                        variant="primary"
                        leadingIcon={<ArrowUpCircle className="size-4" />}
                        disabled={!targetVersion.trim()}
                        onClick={() => setConfirmStartOpen(true)}
                      >
                        {bi(locale, 'Start upgrade', 'بدء الترقية')}
                      </Button>
                    </CardFooter>
                  </Card>
                ),
              },
              {
                value: 'generations',
                label: bi(locale, 'Rollback generations', 'أجيال التراجع'),
                content: (
                  <DataTable
                    rows={[...(generations?.generations ?? [])]}
                    columns={generationColumns}
                    getRowId={(r) => String(r.id)}
                    getRowLabel={(r) => `#${r.id}`}
                    emptyTitle={bi(locale, 'No generations recorded', 'لا توجد أجيال مسجلة')}
                    emptyDescription={bi(
                      locale,
                      'Generations track reversible control-plane and package snapshots.',
                      'تتبع الأجيال لقطات النظام القابلة للتراجع.',
                    )}
                  />
                ),
              },
              { value: 'changes', label: bi(locale, 'Change log', 'سجل التغييرات'), content: <ChangeLog installed={upgradePlan?.currentVersion} /> },
              { value: 'files', label: bi(locale, 'Installed files', 'الملفات المثبّتة'), content: <InstalledFiles /> },
            ]}
          />
        </div>
      )}

      <ConfirmDialog
        reversible={false}
        open={confirmStartOpen}
        onOpenChange={setConfirmStartOpen}
        title={bi(locale, 'Upgrade xPanel?', 'ترقية xPanel؟')}
        description={bi(
          locale,
          'The panel restarts and server services may restart while the new version starts. This page cannot undo the upgrade; returning to the previous version is done from the server command line.',
          'يُعاد تشغيل اللوحة وقد تُعاد تشغيل خدمات الخادم أثناء بدء الإصدار الجديد. لا يمكن التراجع عن الترقية من هذه الصفحة؛ العودة إلى الإصدار السابق تتم من سطر أوامر الخادم.',
        )}
        targetLabel={targetVersion.trim()}
        confirmLabel={bi(locale, 'Start upgrade', 'بدء الترقية')}
        destructive
        onConfirm={handleStartUpgrade}
      />

      <ConfirmDialog
        reversible
        open={rollbackTarget !== null}
        onOpenChange={(open) => {
          if (!open) setRollbackTarget(null)
        }}
        title={bi(locale, 'Rollback to generation', 'التراجع إلى الجيل')}
        description={bi(
          locale,
          'The server settings return to this generation and replace the current ones. Services may restart. You can return to the current generation the same way.',
          'تعود إعدادات الخادم إلى هذا الجيل وتحل محل الإعدادات الحالية. قد تُعاد تشغيل الخدمات. يمكنك العودة إلى الجيل الحالي بالطريقة نفسها.',
        )}
        targetLabel={rollbackTarget ? `#${rollbackTarget.id}` : ''}
        confirmLabel={bi(locale, 'Rollback', 'تراجع')}
        destructive
        onConfirm={handleRollback}
      />
    </div>
  )
}
