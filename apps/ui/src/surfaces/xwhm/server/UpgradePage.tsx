import { ArrowUpCircle, CheckCircle2, RefreshCw, RotateCcw, Save } from 'lucide-react'
import { useMemo, useState } from 'react'
import {
  Bdi,
  Button,
  Card,
  CardBody,
  CardFooter,
  CardHeader,
  ConfirmDialog,
  DataTable,
  DateCell,
  ErrorState,
  Field,
  Input,
  LiveFormNotice,
  PageHeader,
  Select,
  Skeleton,
  StatStrip,
  StatusBadge,
  Tabs,
  useForm,
  useToast,
  type DataTableColumn,
  type RowAction,
  type ToastInput,
} from '../../../components/index.ts'
import { apiGet, apiPost, apiPut } from '../../../lib/api-client.ts'
import { useLiveForm, useLiveResource } from '../../../lib/live-resource.ts'
import { useJobRun } from '../../../lib/jobs.ts'
import { JobProgress, RunningJobs } from '../../../components/ProgressMeter.tsx'
import {
  extractErrorInfo,
  formatCount,
  formatTimestamp,
  reconcileResult,
  usePageIdentity,
  type ParsedErrorInfo,
  type ReconcileOutcome,
  type WorkspacePageProps,
} from './shared.tsx'
import type { LocaleCode } from '../../../lib/types.ts'
import { newerReleases, ReleaseList, type ReleaseChannelView } from './ReleaseChannel.tsx'
import { ChangeLog, InstalledFiles } from './ReleaseReview.tsx'
import { reasonLabel, stateLabel } from '../../../lib/state-labels.ts'
import { translate } from '../../../lib/i18n.tsx'
import './messages.ts'

type UpdateTier = 'long-term' | 'stable' | 'current'
type UpdateMode = 'automatic' | 'security' | 'manual'

const VALID_TIERS = new Set<UpdateTier>(['long-term', 'stable', 'current'])

interface UpdatePreferencesFields {
  readonly revision?: string
  readonly tier?: UpdateTier
  readonly updates?: UpdateMode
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
  readonly updates: UpdateMode
  readonly majorDelayDays: number
} {
  const src = raw && typeof raw.data === 'object' && raw.data !== null ? raw.data : raw
  const tier = src?.tier && VALID_TIERS.has(src.tier) ? src.tier : 'stable'
  const updates = src?.updates ?? 'manual'
  const majorDelayDays =
    typeof src?.majorDelayDays === 'number' && Number.isFinite(src.majorDelayDays) ? src.majorDelayDays : 0
  const revision = typeof src?.revision === 'string' && src.revision.length > 0 ? src.revision : undefined
  return { revision, tier, updates, majorDelayDays }
}

/** A change of the release, wherever it was asked for: an upgrade, or a way back to an older one. */
interface ReleaseChange {
  readonly id: string
  readonly fromVersion: string
  readonly toVersion: string
  readonly status: string
  readonly error: string | null
  readonly actor: string | null
  readonly createdAt: string
  readonly finishedAt: string | null
}

interface UpgradePlanResponse {
  readonly current?: { readonly version?: string; readonly revision?: string }
  readonly lastUpgrade?: ReleaseChange | null
  readonly revision?: string
  /** Whether the service that installs a release answers, and why not. */
  readonly availability: { readonly available: boolean; readonly reason?: string | null }
  /** The key a release's signature is checked against. */
  readonly trust: { readonly publicKeyPresent: boolean }
  /** Releases extracted on this server that are newer than the running one, newest first. */
  readonly staged?: readonly string[]
  readonly channel?: ReleaseChannelView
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
    case 'nothing-due': return translate(locale, 'xwhmServer.upgrade.noStagedReleaseDue')
    case 'refused': return translate(locale, 'xwhmServer.upgrade.updateVersionCouldNotStart', { version })
    case 'started': return translate(locale, 'xwhmServer.upgrade.updateVersionStarted', { version })
    case 'updated': return translate(locale, 'xwhmServer.upgrade.updatedVersion', { version })
    case 'failed': return translate(locale, 'xwhmServer.upgrade.updateVersionDidNotFinish', { version })
  }
}

interface UpgradePreflight {
  readonly ok: boolean
  readonly targetVersion: string
  readonly start: { readonly enabled: boolean; readonly reasons: readonly { readonly message: string }[] }
}

/** What the check before an upgrade found: whether it can start now, and every reason it cannot. */
export function preflightResult({ ok, targetVersion, start }: UpgradePreflight, locale: LocaleCode): ToastInput & { readonly tone: 'ok' | 'warn' } {
  return ok
    ? { tone: 'ok', title: translate(locale, 'xwhmServer.upgrade.upgradeCanStart', { version: targetVersion }) }
    : { tone: 'warn', title: translate(locale, 'xwhmServer.upgrade.upgradeCannotStart'), description: start.reasons.map(({ message }) => message).join('. ') }
}

export function PreflightAnswer({ answer, locale }: { readonly answer: UpgradePreflight; readonly locale: LocaleCode }) {
  const { tone, title, description } = preflightResult(answer, locale)
  return tone === 'ok'
    ? <StatusBadge tone="ok" label={title} />
    : <ErrorState tone="warn" title={title} message={description} />
}

interface UpgradeStatusResponse {
  readonly state?: string
  readonly targetVersion?: string | null
  readonly message?: string | null
  readonly lock?: { readonly locked?: boolean; readonly targetVersion?: string | null }
  readonly maintenance?: { readonly active?: boolean }
  readonly latest?: ReleaseChange | null
  readonly history?: readonly ReleaseChange[]
}

/** The last change of the release in words: its versions, when it ended and how. */
function lastChange(change: ReleaseChange, locale: LocaleCode): string {
  return translate(locale, 'xwhmServer.upgrade.lastChange', {
    from: change.fromVersion,
    to: change.toVersion,
    date: formatTimestamp(change.finishedAt ?? change.createdAt, locale),
    result: stateLabel(locale, change.status),
  })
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
}

interface ReleasePackagesResponse {
  readonly state?: string
  readonly missing?: readonly string[]
  readonly staged?: readonly unknown[]
  readonly revision?: string
}

export default function UpgradePage(props: WorkspacePageProps) {
  const { locale, t, pageTitle, breadcrumbs } = usePageIdentity(props)
  const tierOptions = useMemo(
    () => [
      { value: 'long-term', label: translate(locale, 'xwhmServer.upgrade.patchesRunningMinorVersion') },
      { value: 'stable', label: translate(locale, 'xwhmServer.upgrade.releasesRunningMajorVersion') },
      { value: 'current', label: translate(locale, 'xwhmServer.upgrade.everyNewerRelease') },
    ],
    [locale],
  )
  const updateModes = useMemo(
    () => [
      { value: 'manual', label: translate(locale, 'xwhmServer.upgrade.manualStartEachUpgrade'), short: translate(locale, 'xwhmServer.upgrade.manualUpdates') },
      { value: 'security', label: translate(locale, 'xwhmServer.upgrade.automaticSecurityOnly'), short: translate(locale, 'xwhmServer.upgrade.automaticSecurityOnly') },
      { value: 'automatic', label: translate(locale, 'xwhmServer.upgrade.automaticUpdaterTime'), short: translate(locale, 'xwhmServer.upgrade.automaticUpdates') },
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
    }
  })
  const prefs = data?.prefs ?? null
  const upgradePlan = data?.upgradePlan ?? null
  const upgradeStatus = data?.upgradeStatus ?? null
  const generations = data?.generations ?? null
  const packagesInfo = data?.packagesInfo ?? null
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
    updatesMode: 'manual' as UpdateMode,
    majorDelayDays: '0',
    revision: '',
  })
  const { tier, updatesMode, majorDelayDays } = prefsForm.values
  const setTier = (value: UpdateTier) => prefsForm.set('tier', value)
  const setUpdatesMode = (value: UpdateMode) => prefsForm.set('updatesMode', value)
  const setMajorDelayDays = (value: string) => prefsForm.set('majorDelayDays', value)

  const releases = useMemo(() => newerReleases(upgradePlan?.channel, upgradePlan?.staged ?? []), [upgradePlan])
  const updaterResult = upgradePlan?.updater?.lastResult ?? null

  const savedTarget = useMemo(
    () => (data ? { targetVersion: data.upgradePlan?.staged?.[0] ?? '' } : null),
    [data],
  )
  const targetForm = useLiveForm(savedTarget, { targetVersion: '' })
  const { targetVersion } = targetForm.values
  const setTargetVersion = (value: string) => targetForm.set('targetVersion', value)

  const [tab, setTab] = useState('releases')
  const [savingPrefs, setSavingPrefs] = useState(false)
  const [runningPreflight, setRunningPreflight] = useState(false)
  const [preflightOutput, setPreflightOutput] = useState<UpgradePreflight | ParsedErrorInfo | null>(null)
  const [confirmStartOpen, setConfirmStartOpen] = useState(false)
  const [rollbackTarget, setRollbackTarget] = useState<GenerationRow | null>(null)
  const [reconciling, setReconciling] = useState(false)
  const [retryingPackages, setRetryingPackages] = useState(false)
  // The upgrade and the package repair run as jobs; their meters show how they go and end.
  const upgradeJob = useJobRun()
  const prefsCheck = useForm()
  const targetCheck = useForm()
  const packagesJob = useJobRun()
  const fetchJob = useJobRun()
  const [fetching, setFetching] = useState(false)

  const handleSavePrefs = async () => {
    if (!prefs || !prefsCheck.check()) return
    const delay = Number(majorDelayDays)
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
        title: translate(locale, 'xwhmServer.upgrade.updatePreferencesSaved'),
      })
    } catch (err) {
      const parsed = extractErrorInfo(err, locale)
      pushToast({
        tone: parsed.unknownOutcome ? 'warn' : 'bad',
        title: translate(locale, 'xwhmServer.common.failedSavePreferences'),
        description: parsed.message,
      })
    } finally {
      setSavingPrefs(false)
    }
  }

  const handlePreflight = async () => {
    if (!targetCheck.check()) return
    setRunningPreflight(true)
    try {
      const answer = await apiPost<UpgradePreflight>('/api/server/upgrade/preflight', {
        targetVersion: targetVersion.trim(),
        expectedRevision: upgradePlan?.revision ?? prefs?.revision ?? '',
      })
      setPreflightOutput(answer)
      pushToast(preflightResult(answer, locale))
    } catch (err) {
      const parsed = extractErrorInfo(err, locale)
      setPreflightOutput(parsed)
      pushToast({
        tone: parsed.unknownOutcome ? 'warn' : 'bad',
        title: translate(locale, 'xwhmServer.upgrade.preflightFailed'),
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
    const outcome = await apiPost<ReconcileOutcome>(`/api/generations/${encodeURIComponent(String(rollbackTarget.id))}/rollback`)
    pushToast(reconcileResult(translate(locale, 'xwhmServer.upgrade.generationRollbackFinished'), outcome, locale))
    await loadAll()
  }

  const handleReconcile = async () => {
    setReconciling(true)
    try {
      const outcome = await apiPost<ReconcileOutcome>('/api/reconcile', { force: false })
      pushToast(reconcileResult(translate(locale, 'xwhmServer.upgrade.hostReconciliationFinished'), outcome, locale))
      await loadAll()
    } catch (err) {
      const parsed = extractErrorInfo(err, locale)
      pushToast({
        tone: parsed.unknownOutcome ? 'warn' : 'bad',
        title: translate(locale, 'xwhmServer.upgrade.reconcileFailed'),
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
        title: translate(locale, 'xwhmServer.upgrade.retryFailed'),
        description: parsed.message,
      })
    } finally {
      setRetryingPackages(false)
    }
  }

  const handleFetch = async (version: string) => {
    setFetching(true)
    try {
      await fetchJob.follow(apiPost<{ readonly job: { readonly id: string } }>('/api/server/upgrade/fetch', { version }))
      await loadAll()
    } catch (err) {
      const parsed = extractErrorInfo(err, locale)
      pushToast({
        tone: parsed.unknownOutcome ? 'warn' : 'bad',
        title: translate(locale, 'xwhmServer.upgrade.fetchFailed'),
        description: parsed.message,
      })
    } finally {
      setFetching(false)
    }
  }

  const activeGenerationId = useMemo(
    () => generations?.generations?.find((g) => g.status === 'active')?.id ?? null,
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

  // Whether an upgrade can run now, as the server reports it.
  const readiness = useMemo(() => {
    if (!upgradePlan) return { ready: false, read: false, label: translate(locale, 'xwhmServer.upgrade.readinessUnread'), reason: null }
    if (!upgradePlan.trust.publicKeyPresent) {
      return {
        ready: false, read: true, label: translate(locale, 'xwhmServer.upgrade.noPublisherKey'),
        reason: translate(locale, 'xwhmServer.upgrade.noPublisherKeyReason'),
      }
    }
    if (!upgradePlan.availability.available) {
      return {
        ready: false, read: true, label: translate(locale, 'xwhmServer.upgrade.upgradesCannotRun'),
        reason: upgradePlan.availability.reason ?? null,
      }
    }
    return { ready: true, read: true, label: translate(locale, 'xwhmServer.upgrade.upgradesReady'), reason: null }
  }, [upgradePlan, locale])

  const generationColumns = useMemo<DataTableColumn<GenerationRow>[]>(
    () => [
      {
        id: 'id',
        header: translate(locale, 'xwhmServer.upgrade.generation'),
        mobileRole: 'primary',
        sortValue: (row) => row.id,
        cell: (row) => (
          <div className="flex items-center gap-2">
            <span className="font-mono font-medium"><Bdi>#{row.id}</Bdi></span>
            {activeGenerationId === row.id ? (
              <StatusBadge tone="ok" label={translate(locale, 'common.active')} />
            ) : null}
          </div>
        ),
      },
      {
        id: 'status',
        header: translate(locale, 'common.status'),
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
        header: translate(locale, 'xwhmServer.common.created'),
        mobileRole: 'secondary',
        sortValue: (row) => row.createdAt,
        cell: (row) => <DateCell>{formatTimestamp(row.createdAt, locale)}</DateCell>,
      },
    ],
    [activeGenerationId, locale],
  )

  const generationActions: readonly RowAction<GenerationRow>[] = [
    {
      id: 'rollback',
      // Only settings that were live and then replaced: the others were never live, or were taken back.
      action: (row) => (
        <Button size="sm" variant="ghost" disabled={row.status !== 'superseded'} onClick={() => setRollbackTarget(row)}>
          <RotateCcw className="size-4 me-1" />
          {translate(locale, 'xwhmServer.upgrade.rollback')}
        </Button>
      ),
    },
  ]

  const releaseList = (
    <ReleaseList
      channel={upgradePlan?.channel}
      releases={releases}
      canStart={readiness.ready}
      fetching={fetching}
      onFetch={(version) => void handleFetch(version)}
      onStart={(version) => {
        setTargetVersion(version)
        setConfirmStartOpen(true)
      }}
      onChecked={loadAll}
    />
  )

  return (
    <div className="space-y-6">
      <PageHeader
        title={pageTitle}
        breadcrumbs={breadcrumbs}
        statusPill={!loading && (
          <span role="status" className="inline-flex min-w-0 max-w-full flex-wrap items-center gap-x-2 gap-y-1">
            <StatusBadge tone={readiness.ready ? 'ok' : readiness.read ? 'bad' : 'warn'} label={readiness.label} />
            {readiness.reason && (
              <span className="min-w-0 wrap-anywhere text-[13px] leading-(--ds-lh-13) text-text-2"><bdi>{reasonLabel(locale, readiness.reason)}</bdi></span>
            )}
          </span>
        )}
        primaryAction={tab === 'channel' ? {
          label: translate(locale, 'xwhmServer.upgrade.saveUpdatePreferences'),
          icon: <Save className="size-4" />,
          onClick: () => void handleSavePrefs(),
          disabled: loading || savingPrefs || !prefs,
        } : undefined}
        secondaryActions={[
          {
            id: 'reconcile',
            label: translate(locale, 'xwhmServer.upgrade.reconcileHostState'),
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
      {fetchJob.job && <JobProgress job={fetchJob.job} />}
      <RunningJobs kindPrefix="panel.upgrade" except={upgradeJob.job?.id} />
      <RunningJobs kindPrefix="panel.release.fetch" except={fetchJob.job?.id} />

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
          <div className="space-y-4">
            <StatStrip
              items={[
                {
                  id: 'newest',
                  label: translate(locale, 'xwhmServer.upgrade.newestRelease'),
                  value: upgradePlan
                    ? <Bdi>{releases[0]?.version ?? translate(locale, 'xwhmServer.common.none')}</Bdi>
                    : '—',
                  badge: releases.some((release) => release.security)
                    ? { tone: 'warn', label: translate(locale, 'xwhmServer.upgrade.securityFix') }
                    : undefined,
                  helper: updateModes.find(({ value }) => value === savedPrefs?.updatesMode)?.short,
                },
                {
                  id: 'current-gen',
                  label: translate(locale, 'xwhmServer.upgrade.activeGeneration'),
                  value: activeGenerationId != null ? `#${activeGenerationId}` : '—',
                  helper: upgradePlan?.current?.version,
                },
                {
                  id: 'upgrade-state',
                  label: translate(locale, 'xwhmServer.upgrade.upgradeStatus'),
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
                  helper: upgradeStatus?.latest ? lastChange(upgradeStatus.latest, locale) : undefined,
                },
                {
                  id: 'missing-packages',
                  label: translate(locale, 'xwhmServer.upgrade.missingReleasePackages'),
                  value:
                    packagesInfo === null
                      ? '—'
                      : formatCount(Array.isArray(packagesInfo.missing) ? packagesInfo.missing.length : 0, locale),
                  helper: packagesInfo === null ? t('states.unavailable') : undefined,
                },
              ]}
            />
            {upgradeStatus?.latest?.error && (
              <p className="flex min-w-0 flex-wrap items-baseline gap-2 text-[13px] leading-(--ds-lh-13) text-text-2">
                <StatusBadge tone="bad" label={stateLabel(locale, upgradeStatus.latest.status)} />
                <bdi className="min-w-0 flex-1 basis-60 wrap-anywhere">{upgradeStatus.latest.error}</bdi>
              </p>
            )}
          </div>

          <Tabs
            value={tab}
            onValueChange={setTab}
            items={[
              { value: 'releases', label: translate(locale, 'xwhmServer.upgrade.newerReleases'), content: releaseList },
              {
                value: 'channel',
                label: translate(locale, 'xwhmServer.upgrade.updatePolicy'),
                content: (
                  <Card form={prefsCheck}>
                    <CardHeader
                      title={translate(locale, 'xwhmServer.upgrade.updatePolicy')}
                      subtitle={translate(locale, 'xwhmServer.upgrade.automaticUpdateTakesSignedRelease')}
                    />
                    <CardBody className="ds-form">
                      <LiveFormNotice form={prefsForm} />
                      <div className="grid grid-cols-1 items-start gap-4 sm:grid-cols-2 @min-[60rem]/page:grid-cols-3">
                        <Field label={translate(locale, 'xwhmServer.upgrade.releasesTakeAutomatically')}>
                          {({ id }) => (
                            <Select
                              id={id}
                              value={tier}
                              onValueChange={(v) => setTier(v as UpdateTier)}
                              options={tierOptions}
                            />
                          )}
                        </Field>
                        <Field label={translate(locale, 'xwhmServer.upgrade.updateDeliveryMode')}>
                          {({ id }) => (
                            <Select
                              id={id}
                              value={updatesMode}
                              onValueChange={(v) => setUpdatesMode(v as UpdateMode)}
                              options={updateModes}
                            />
                          )}
                        </Field>
                        <Field
                          label={translate(locale, 'xwhmServer.upgrade.majorUpgradeDelayDays')}
                          required
                          hint={translate(locale, 'xwhmServer.upgrade.0365DaysBeforeTaking')}
                        >
                          {({ id }) => (
                            <Input
                              id={id}
                              technicalLtr
                              type="number"
                              min={0}
                              max={365}
                              step={1}
                              value={majorDelayDays}
                              onChange={(e) => setMajorDelayDays(e.target.value)}
                            />
                          )}
                        </Field>
                      </div>

                      {updaterResult ? (
                        <p className="text-[13px] text-text-2">
                          {translate(locale, 'xwhmServer.upgrade.lastAutomaticRun')}{' '}
                          <Bdi>{formatTimestamp(updaterResult.at, locale)}</Bdi>: {updaterResultText(locale, updaterResult)}
                          {updaterResult.reason ? <>. <bdi>{reasonLabel(locale, updaterResult.reason)}</bdi></> : null}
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
                        {translate(locale, 'xwhmServer.upgrade.saveUpdatePreferencesButton')}
                      </Button>
                    </CardFooter>
                  </Card>
                ),
              },
              {
                value: 'upgrade',
                label: translate(locale, 'xwhmServer.upgrade.versionUpgradePackages'),
                content: (
                  <Card form={targetCheck}>
                    <CardHeader
                      title={translate(locale, 'xwhmServer.upgrade.executePanelUpgrade')}
                      actions={
                        packagesInfo?.missing?.length ? (
                          <Button
                            size="sm"
                            variant="secondary"
                            loading={retryingPackages}
                            onClick={() => void handleRetryPackages()}
                          >
                            {translate(locale, 'xwhmServer.upgrade.retryMissingPackages')}
                          </Button>
                        ) : undefined
                      }
                    />
                    <CardBody className="ds-form">
                      <LiveFormNotice form={targetForm} />
                      <Field label={translate(locale, 'xwhmServer.upgrade.targetVersion')} required>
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

                      {preflightOutput && 'ok' in preflightOutput ? (
                        <PreflightAnswer answer={preflightOutput} locale={locale} />
                      ) : preflightOutput ? (
                        <ErrorState failedAction={translate(locale, 'xwhmServer.upgrade.upgradePreflight')} message={preflightOutput.message} unknownOutcome={preflightOutput.unknownOutcome} />
                      ) : null}
                    </CardBody>
                    <CardFooter className="flex flex-wrap items-center gap-3">
                      <Button
                        variant="secondary"
                        leadingIcon={<CheckCircle2 className="size-4" />}
                        loading={runningPreflight}
                        onClick={() => void handlePreflight()}
                      >
                        {translate(locale, 'xwhmServer.upgrade.runPreflightCheck')}
                      </Button>
                      <Button
                        variant="primary"
                        leadingIcon={<ArrowUpCircle className="size-4" />}
                        disabled={!targetVersion.trim() || !readiness.ready}
                        onClick={() => setConfirmStartOpen(true)}
                      >
                        {translate(locale, 'xwhmServer.upgrade.startUpgrade')}
                      </Button>
                    </CardFooter>
                  </Card>
                ),
              },
              {
                value: 'generations',
                label: translate(locale, 'xwhmServer.upgrade.rollbackGenerations'),
                content: (
                  <DataTable
                    rows={[...(generations?.generations ?? [])]}
                    columns={generationColumns}
                    rowActions={generationActions}
                    getRowId={(r) => String(r.id)}
                    getRowLabel={(r) => `#${r.id}`}
                    emptyTitle={translate(locale, 'xwhmServer.upgrade.noGenerationsRecorded')}
                    emptyDescription={translate(locale, 'xwhmServer.upgrade.generationsTrackReversibleControlplanePackage')}
                  />
                ),
              },
              { value: 'changes', label: translate(locale, 'xwhmServer.upgrade.changeLog'), content: <ChangeLog installed={upgradePlan?.current?.version} /> },
              { value: 'files', label: translate(locale, 'xwhmServer.upgrade.installedFiles'), content: <InstalledFiles /> },
            ]}
          />
        </div>
      )}

      <ConfirmDialog
        reversible={false}
        open={confirmStartOpen}
        onOpenChange={setConfirmStartOpen}
        title={translate(locale, 'xwhmServer.upgrade.upgradeXpanel')}
        description={translate(locale, 'xwhmServer.upgrade.panelRestartsServerServicesMay')}
        targetLabel={targetVersion.trim()}
        confirmLabel={translate(locale, 'xwhmServer.upgrade.startUpgrade')}
        destructive
        onConfirm={handleStartUpgrade}
      />

      <ConfirmDialog
        reversible
        open={rollbackTarget !== null}
        onOpenChange={(open) => {
          if (!open) setRollbackTarget(null)
        }}
        title={translate(locale, 'xwhmServer.upgrade.rollbackGeneration')}
        description={translate(locale, 'xwhmServer.upgrade.serverSettingsReturnGenerationReplace')}
        targetLabel={rollbackTarget ? `#${rollbackTarget.id}` : ''}
        confirmLabel={translate(locale, 'xwhmServer.upgrade.rollback')}
        destructive
        onConfirm={handleRollback}
      />
    </div>
  )
}
