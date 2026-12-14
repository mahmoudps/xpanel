import { ArrowUpCircle, CheckCircle2, RefreshCw, RotateCcw, Save } from 'lucide-react'
import { useCallback, useEffect, useMemo, useState } from 'react'
import {
  Bdi,
  Button,
  Card,
  CardBody,
  CardFooter,
  CardHeader,
  ConfirmDialog,
  DataTable,
  ErrorState,
  Field,
  Input,
  LiveReadState,
  PageHeader,
  Select,
  Skeleton,
  StatStrip,
  StatusBadge,
  Switch,
  Tabs,
  useToast,
  type DataTableColumn,
} from '../../../components/index.ts'
import { apiGet, apiPost, apiPut } from '../../../lib/api-client.ts'
import {
  bi,
  extractErrorInfo,
  formatCount,
  formatTimestamp,
  usePageIdentity,
  type WorkspacePageProps,
} from './shared.tsx'

type UpdateTier = 'long-term' | 'stable' | 'release' | 'current' | 'edge'

interface UpdatePreferencesResponse {
  readonly revision: string
  readonly tier: UpdateTier
  readonly updates: 'automatic' | 'manual'
  readonly securityPatches: boolean
  readonly majorDelayDays: number
}

interface UpgradePlanResponse {
  readonly currentVersion?: string
  readonly targetVersion?: string | null
  readonly revision?: string
  readonly available?: boolean
  readonly reason?: string | null
  readonly channels?: readonly { readonly tier: string; readonly version: string }[]
}

interface UpgradeStatusResponse {
  readonly state?: string
  readonly targetVersion?: string | null
  readonly progress?: number
  readonly message?: string | null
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
  readonly currentGeneration: number | null
  readonly canRollback: boolean
  readonly rollbackEligibleGenerationIds: readonly number[]
}

interface ReleasePackagesResponse {
  readonly state?: string
  readonly missing?: readonly string[]
  readonly revision?: string
}

export default function UpgradePage(props: WorkspacePageProps) {
  const { locale, t, pageTitle, breadcrumbs, capabilityState } = usePageIdentity(props)
  const { pushToast } = useToast()

  const [loading, setLoading] = useState(true)
  const [error, setError] = useState<{ message: string; unknownOutcome: boolean } | null>(null)
  const [prefs, setPrefs] = useState<UpdatePreferencesResponse | null>(null)
  const [upgradePlan, setUpgradePlan] = useState<UpgradePlanResponse | null>(null)
  const [upgradeStatus, setUpgradeStatus] = useState<UpgradeStatusResponse | null>(null)
  const [generations, setGenerations] = useState<GenerationsResponse | null>(null)
  const [packagesInfo, setPackagesInfo] = useState<ReleasePackagesResponse | null>(null)

  const [tier, setTier] = useState<UpdateTier>('release')
  const [updatesMode, setUpdatesMode] = useState<'automatic' | 'manual'>('manual')
  const [securityPatches, setSecurityPatches] = useState(true)
  const [majorDelayDays, setMajorDelayDays] = useState('0')
  const [targetVersion, setTargetVersion] = useState('')

  const [savingPrefs, setSavingPrefs] = useState(false)
  const [runningPreflight, setRunningPreflight] = useState(false)
  const [preflightOutput, setPreflightOutput] = useState<string | null>(null)
  const [confirmStartOpen, setConfirmStartOpen] = useState(false)
  const [rollbackTarget, setRollbackTarget] = useState<GenerationRow | null>(null)
  const [reconciling, setReconciling] = useState(false)
  const [retryingPackages, setRetryingPackages] = useState(false)

  const loadAll = useCallback(async () => {
    setLoading(true)
    setError(null)
    try {
      const [prefsRes, planRes, statusRes, genRes, pkgRes] = await Promise.all([
        apiGet<UpdatePreferencesResponse>('/api/server/update-preferences'),
        apiGet<UpgradePlanResponse>('/api/server/upgrade').catch(() => null),
        apiGet<UpgradeStatusResponse>('/api/server/upgrade/status').catch(() => null),
        apiGet<GenerationsResponse>('/api/generations').catch(() => null),
        apiGet<ReleasePackagesResponse>('/api/server/upgrade/packages').catch(() => null),
      ])
      setPrefs(prefsRes)
      setUpgradePlan(planRes)
      setUpgradeStatus(statusRes)
      setGenerations(genRes)
      setPackagesInfo(pkgRes)

      setTier(prefsRes.tier)
      setUpdatesMode(prefsRes.updates)
      setSecurityPatches(prefsRes.securityPatches)
      setMajorDelayDays(String(prefsRes.majorDelayDays))
      setTargetVersion(planRes?.targetVersion ?? '')
    } catch (err) {
      setError(extractErrorInfo(err, locale))
    } finally {
      setLoading(false)
    }
  }, [locale])

  useEffect(() => {
    void loadAll()
  }, [loadAll])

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
      const res = await apiPut<UpdatePreferencesResponse>('/api/server/update-preferences', {
        tier,
        updates: updatesMode,
        securityPatches,
        majorDelayDays: delay,
        expectedRevision: prefs.revision,
      })
      setPrefs(res)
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
      setPreflightOutput(parsed.message)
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
    await apiPost('/api/server/upgrade/start', {
      targetVersion: version,
      expectedRevision: upgradePlan?.revision ?? prefs?.revision ?? '',
      confirm: `upgrade ${version}`,
    })
    pushToast({
      tone: 'ok',
      title: bi(locale, 'Upgrade job queued', 'تمت جدولة عملية الترقية'),
      description: version,
    })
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
      await apiPost('/api/server/upgrade/packages/retry', {
        expectedRevision: packagesInfo?.revision ?? prefs?.revision ?? '',
      })
      pushToast({
        tone: 'ok',
        title: bi(locale, 'Package repair queued', 'تمت جدولة إعادة تثبيت الحزم'),
      })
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
            {generations?.currentGeneration === row.id ? (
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
            label={row.status}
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
          const eligible = generations?.rollbackEligibleGenerationIds.includes(row.id) ?? false
          return (
            <Button
              size="sm"
              variant="ghost"
              disabled={!eligible || generations?.currentGeneration === row.id}
              onClick={() => setRollbackTarget(row)}
            >
              <RotateCcw className="size-4 me-1" />
              {bi(locale, 'Rollback', 'تراجع')}
            </Button>
          )
        },
      },
    ],
    [generations, locale, t],
  )

  return (
    <div className="space-y-6">
      <PageHeader
        title={pageTitle}
        breadcrumbs={breadcrumbs}
        statusPill={<LiveReadState state={capabilityState} />}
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
                id: 'tier',
                label: bi(locale, 'Release tier', 'قناة الإصدار'),
                value: tier.toUpperCase(),
                helper: updatesMode === 'automatic'
                  ? bi(locale, 'Automatic updates', 'تحديثات تلقائية')
                  : bi(locale, 'Manual approval', 'موافقة يدوية'),
              },
              {
                id: 'current-gen',
                label: bi(locale, 'Active generation', 'الجيل النشط'),
                value: generations?.currentGeneration != null ? `#${formatCount(generations.currentGeneration, locale)}` : '—',
                helper: upgradePlan?.currentVersion ?? undefined,
              },
              {
                id: 'upgrade-state',
                label: bi(locale, 'Upgrade status', 'حالة الترقية'),
                value: upgradeStatus?.state ?? bi(locale, 'Idle', 'خامل'),
                badge: {
                  tone: upgradeStatus?.state === 'failed' ? 'bad' : upgradeStatus?.state === 'running' ? 'info' : 'neutral',
                  label: upgradeStatus?.state ?? 'idle',
                },
              },
              {
                id: 'missing-packages',
                label: bi(locale, 'Missing release packages', 'حزم الإصدار الناقصة'),
                value: formatCount(packagesInfo?.missing?.length ?? 0, locale),
              },
            ]}
          />

          <Tabs
            defaultValue="channel"
            items={[
              {
                value: 'channel',
                label: bi(locale, 'Release tier & policy', 'قناة الإصدار والسياسة'),
                content: (
                  <Card>
                    <CardHeader
                      title={bi(locale, 'Panel release channel', 'قناة إصدار اللوحة')}
                      subtitle={bi(
                        locale,
                        'Control how panel releases, security patches, and major version transitions are staged.',
                        'تحكم في آلية تلقي إصدارات اللوحة وتصحيحات الأمان والترقيات الرئيسية.',
                      )}
                    />
                    <CardBody className="ds-form">
                      <Field label={bi(locale, 'Release tier', 'قناة الإصدار')}>
                        {({ id }) => (
                          <Select
                            id={id}
                            value={tier}
                            onValueChange={(v) => setTier(v as UpdateTier)}
                            options={[
                              { value: 'long-term', label: bi(locale, 'Long-Term Support (LTS)', 'دعم طويل الأمد (LTS)') },
                              { value: 'stable', label: bi(locale, 'Stable', 'مستقر') },
                              { value: 'release', label: bi(locale, 'Release (Recommended)', 'الإصدار القياسي (موصى به)') },
                              { value: 'current', label: bi(locale, 'Current', 'حالي') },
                              { value: 'edge', label: bi(locale, 'Edge', 'تجريبي متقدم') },
                            ]}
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
                              { value: 'manual', label: bi(locale, 'Manual approval before upgrade', 'موافقة يدوية قبل الترقية') },
                              { value: 'automatic', label: bi(locale, 'Automatic during maintenance window', 'تلقائي خلال نافذة الصيانة') },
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

                      <Switch
                        checked={securityPatches}
                        onCheckedChange={setSecurityPatches}
                        label={bi(locale, 'Install security patches automatically', 'تثبيت تصحيحات الأمان تلقائياً')}
                      />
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

                      {preflightOutput ? (
                        <pre dir="ltr" className="ds-code text-[12px] max-h-[240px] overflow-auto whitespace-pre-wrap">
                          {preflightOutput}
                        </pre>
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
            ]}
          />
        </div>
      )}

      <ConfirmDialog
        open={confirmStartOpen}
        onOpenChange={setConfirmStartOpen}
        title={bi(locale, 'Confirm system upgrade', 'تأكيد ترقية النظام')}
        description={bi(
          locale,
          `Start upgrading xPanel to version ${targetVersion.trim()}? Host services may restart during activation.`,
          `هل تريد بدء ترقية xPanel إلى الإصدار ${targetVersion.trim()}؟ قد تُعاد تشغيل خدمات الخادم أثناء التفعيل.`,
        )}
        targetLabel={targetVersion.trim()}
        requireTypedTarget
        confirmLabel={bi(locale, 'Start upgrade', 'بدء الترقية')}
        destructive
        onConfirm={handleStartUpgrade}
      />

      <ConfirmDialog
        open={rollbackTarget !== null}
        onOpenChange={(open) => {
          if (!open) setRollbackTarget(null)
        }}
        title={bi(locale, 'Rollback to generation', 'التراجع إلى الجيل')}
        description={bi(
          locale,
          `Roll back the host control generation to #${rollbackTarget?.id ?? ''}?`,
          `هل تريد التراجع إلى الجيل رقم #${rollbackTarget?.id ?? ''}؟`,
        )}
        confirmLabel={bi(locale, 'Rollback', 'تراجع')}
        destructive
        onConfirm={handleRollback}
      />
    </div>
  )
}
