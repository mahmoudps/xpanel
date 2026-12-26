import { Play, RefreshCw, Save } from 'lucide-react'
import { useEffect, useMemo, useRef, useState } from 'react'
import {
  Bdi,
  Button,
  Card,
  CardBody,
  CardFooter,
  CardHeader,
  Column,
  Columns,
  CronBuilder,
  DataTable,
  DateCell,
  Dialog,
  ErrorState,
  Field,
  Input,
  LiveFormNotice,
  LiveReadState,
  PageHeader,
  ScrollRegion,
  Select,
  Skeleton,
  StatStrip,
  StatusBadge,
  Switch,
  Tabs,
  useToast,
  type DataTableColumn,
  type StatItem,
} from '../../../components/index.ts'
import { apiGet, apiPost, apiPut } from '../../../lib/api-client.ts'
import { useJobRun, useRunningJobs, type JobStarted } from '../../../lib/jobs.ts'
import { JobProgress, RunningJobs } from '../../../components/ProgressMeter.tsx'
import { useLiveForm, useLiveResource } from '../../../lib/live-resource.ts'
import { formatBytes, formatNumber, isolate } from '../../../lib/formatters.ts'
import type { LocaleCode } from '../../../lib/types.ts'
import {
  extractErrorInfo,
  formatCount,
  formatTimestamp,
  usePageIdentity,
  type WorkspacePageProps,
} from './shared.tsx'
import { reasonLabel, stateLabel } from '../../../lib/state-labels.ts'
import { translate } from '../../../lib/i18n.tsx'
import './messages.ts'

interface BackupDestinationItem {
  readonly id: string
  readonly name: string
  readonly kind: string
  readonly enabled: boolean
}

interface BackupSchedule {
  readonly enabled: boolean
  readonly frequency: 'daily' | 'weekly' | 'monthly'
  /** `uncompressed`: plain `.tar` archives. `incremental`: a full archive on `fullWeekday` (UTC, 0 Sunday), then differentials of what changed. */
  readonly kind: 'compressed' | 'uncompressed' | 'incremental'
  readonly fullWeekday: number
  /** Prune after every run, even one whose archive or upload failed. */
  readonly strictRetention: boolean
  /** Five UTC cron fields; null when the frequency alone decides when the schedule runs. */
  readonly cron: string | null
  readonly retentionCount: number
  readonly retentionWeekly: number
  readonly retentionMonthly: number
  readonly compress: 'zstd' | 'gzip'
  readonly includeDatabases: boolean
  readonly includeMail: boolean
  readonly includeDns: boolean
  readonly includeControl: boolean
  readonly selectedAccounts: readonly string[] | 'all'
  readonly destinationIds: readonly string[]
  readonly updatedAt: string
}

interface BackupAccountSummary {
  readonly id: string
  readonly username: string
  readonly primaryDomain: string
  readonly status: string
}

interface BackupRestorePoint {
  readonly username: string
  readonly file: string
  readonly bytes: number
  readonly createdAt: string
  readonly kind: 'standalone' | 'full' | 'differential'
  /** The full archive a differential restores over. */
  readonly base: string | null
  /** Why the archive cannot be restored, when that is known. */
  readonly problem: string | null
}

interface BackupWorkspaceResponse {
  readonly destinations: readonly BackupDestinationItem[]
  readonly schedule: BackupSchedule | null
  readonly revision: string
  readonly accounts: readonly BackupAccountSummary[]
  readonly restorePoints?: readonly BackupRestorePoint[]
  readonly application?: {
    readonly status: string
    readonly nativeApplied: boolean
    readonly schedulerVerified: boolean
    readonly schedulerReason: string | null
  }
}

interface ArchiveOutcome {
  readonly outcome: 'created' | 'upload_failed' | 'failed' | 'cancelled' | 'interrupted'
  readonly error?: string
  readonly uploads?: readonly { readonly destinationId: string; readonly outcome: 'sent' | 'failed'; readonly error: string | null }[]
}

interface BackupRunRecord {
  readonly id: string
  readonly trigger: 'scheduled' | 'manual'
  readonly startedAt: string
  readonly finishedAt: string | null
  readonly state: 'succeeded' | 'partial' | 'failed' | 'cancelled' | 'interrupted'
  readonly accountCount: number
  readonly failedCount: number
  /** The first accounts whose archive failed; one run read by its id has them all. */
  readonly accounts: readonly (ArchiveOutcome & { readonly username: string })[]
  /** The archive of the server settings, or null when the run made none. */
  readonly control: ArchiveOutcome | null
  /** Each destination's cleanup after the run: `applied` or `verified`, `skipped` or `failed`. */
  readonly retention: readonly { readonly destinationId: string; readonly outcome: string; readonly deleted?: number; readonly error?: string }[]
}

interface RunFailure {
  readonly id: string
  /** The account, or null for the archive of the server settings and for a destination. */
  readonly username: string | null
  readonly what: string
  readonly reason: string | null
}

/** Everything a finished run left undone, with its reason. */
export function runFailures(
  { accounts, control, retention }: Pick<BackupRunRecord, 'accounts' | 'control' | 'retention'>,
  destinations: readonly Pick<BackupDestinationItem, 'id' | 'name'>[],
  locale: LocaleCode,
): readonly RunFailure[] {
  const destination = (id: string) => isolate(destinations.find(item => item.id === id)?.name ?? id, locale)
  const rows = accounts.flatMap(({ username, outcome, error, uploads = [] }): RunFailure[] => {
    if (outcome === 'upload_failed') {
      return uploads.filter(upload => upload.outcome !== 'sent').map(upload => ({
        id: `${username}:${upload.destinationId}`,
        username,
        what: translate(locale, 'xwhmServer.backups.notSentDestination', { destination: destination(upload.destinationId) }),
        reason: upload.error,
      }))
    }
    if (outcome === 'created') return []
    return [{
      id: username,
      username,
      what: outcome === 'cancelled' || outcome === 'interrupted' ? stateLabel(locale, outcome) : translate(locale, 'xwhmServer.backups.archiveNotMade'),
      reason: error ?? null,
    }]
  })
  if (control && control.outcome !== 'created') {
    rows.push({
      id: 'server-settings',
      username: null,
      what: translate(locale, 'xwhmServer.backups.settingsArchiveFailed'),
      reason: control.error ?? control.uploads?.find(upload => upload.outcome !== 'sent')?.error ?? null,
    })
  }
  return [...rows, ...retention.filter(({ outcome }) => outcome === 'failed').map(({ destinationId, error }) => ({
    id: `cleanup:${destinationId}`,
    username: null,
    what: translate(locale, 'xwhmServer.backups.cleanupFailedDestination', { destination: destination(destinationId) }),
    reason: error ?? null,
  }))]
}

export function RunFailures({ rows, locale }: { readonly rows: readonly RunFailure[]; readonly locale: LocaleCode }) {
  return (
    <DataTable
      rows={rows}
      columns={[
        {
          id: 'account',
          header: translate(locale, 'xwhmServer.common.account'),
          cell: row => row.username ? <Bdi className="font-mono">{row.username}</Bdi> : '—',
          mobileRole: 'primary',
        },
        { id: 'what', header: translate(locale, 'xwhmServer.backups.whatFailed'), cell: row => row.what, mobileRole: 'secondary' },
        { id: 'reason', header: translate(locale, 'xwhmServer.backups.reason'), cell: row => <bdi>{reasonLabel(locale, row.reason) ?? '—'}</bdi> },
      ]}
      getRowId={row => row.id}
      searchable={rows.length > 10}
    />
  )
}

interface BackupRunsResponse {
  readonly revision: string
  readonly lastScheduledAt: string | null
  readonly runs: readonly BackupRunRecord[]
}

const DEFAULT_SCHEDULE: BackupSchedule = {
  enabled: false,
  frequency: 'daily',
  kind: 'compressed',
  fullWeekday: 0,
  strictRetention: false,
  cron: null,
  retentionCount: 7,
  retentionWeekly: 4,
  retentionMonthly: 0,
  compress: 'gzip',
  includeDatabases: true,
  includeMail: true,
  includeDns: true,
  includeControl: true,
  selectedAccounts: 'all',
  destinationIds: [],
  updatedAt: '',
}

const RUN_TONE: Readonly<Record<BackupRunRecord['state'], 'ok' | 'warn' | 'bad' | 'neutral'>> = {
  succeeded: 'ok', partial: 'warn', failed: 'bad', cancelled: 'neutral', interrupted: 'bad',
}

export default function BackupsPage(props: WorkspacePageProps) {
  const { locale, t, pageTitle, breadcrumbs, capabilityState } = usePageIdentity(props)
  const { pushToast } = useToast()

  const { data, loading, error: loadError, reload: loadAll } = useLiveResource(async (signal) => {
    const ws = await apiGet<BackupWorkspaceResponse>('/api/backups/workspace', { signal })
    try {
      const runs = await apiGet<BackupRunsResponse>('/api/backups/workspace/runs', { signal })
      return { ws, runs, runsError: null }
    } catch (runsErr) {
      return { ws, runs: null, runsError: runsErr }
    }
  }, { topics: ['state'] })
  // Runs in progress, the scheduler's included; the ledger is read again when one ends.
  const runJob = useJobRun()
  const [failedRun, setFailedRun] = useState<BackupRunRecord | null>(null)
  const followedRun = runJob.job
  const runningIds = useRunningJobs('backup.run').map(job => job.id).join(',')
  const seenRuns = useRef<string | null>(null)
  useEffect(() => {
    if (seenRuns.current !== null && seenRuns.current !== runningIds) void loadAll()
    seenRuns.current = runningIds
  }, [runningIds, loadAll])
  const workspace = data?.ws ?? null
  const runsData = data?.runs ?? null
  const runsUnavailableReason = data?.runsError ? extractErrorInfo(data.runsError, locale).message : null
  const error = loadError ? extractErrorInfo(loadError, locale) : null

  const savedSchedule = useMemo(
    () => (workspace ? { ...(workspace.schedule ?? DEFAULT_SCHEDULE), revision: workspace.revision } : null),
    [workspace],
  )
  const scheduleForm = useLiveForm(savedSchedule, { ...DEFAULT_SCHEDULE, revision: '' })
  const draft = scheduleForm.values
  const setDraft = scheduleForm.setValues
  const [tab, setTab] = useState('schedule')
  const [accountQuery, setAccountQuery] = useState('')
  const [saving, setSaving] = useState(false)
  const [startingRun, setStartingRun] = useState(false)

  const handleSave = async () => {
    if (!workspace) return
    setSaving(true)
    try {
      await apiPut('/api/backups/workspace/schedule', {
        expectedRevision: draft.revision,
        enabled: draft.enabled,
        frequency: draft.frequency,
        kind: draft.kind,
        fullWeekday: draft.fullWeekday,
        strictRetention: draft.strictRetention,
        cron: draft.cron,
        retentionCount: Number(draft.retentionCount),
        retentionWeekly: Number(draft.retentionWeekly),
        retentionMonthly: Number(draft.retentionMonthly),
        compress: draft.compress,
        includeDatabases: draft.includeDatabases,
        includeMail: draft.includeMail,
        includeDns: draft.includeDns,
        includeControl: draft.includeControl,
        selectedAccounts: draft.selectedAccounts,
        destinationIds: draft.destinationIds,
      })
      scheduleForm.markSaved()
      pushToast({
        title: translate(locale, 'xwhmServer.backups.backupScheduleSaved'),
        tone: 'ok',
      })
      await loadAll()
    } catch (err) {
      const info = extractErrorInfo(err, locale)
      pushToast({
        title: translate(locale, 'xwhmServer.common.failedSaveSchedule'),
        description: info.message,
        tone: info.unknownOutcome ? 'warn' : 'bad',
      })
    } finally {
      setSaving(false)
    }
  }

  // The list names the first failed accounts of a run; the run read by its id names all of them.
  const openFailures = async (row: BackupRunRecord) => {
    setFailedRun(row)
    if (row.failedCount <= row.accounts.length) return
    try {
      const { run } = await apiGet<{ run: BackupRunRecord }>(`/api/backups/workspace/runs/${encodeURIComponent(row.id)}`)
      setFailedRun(shown => shown?.id === row.id ? { ...row, ...run } : shown)
    } catch (err) {
      pushToast({ title: translate(locale, 'table.onlyFirstShown', { count: formatNumber(row.accounts.length, locale) }), description: extractErrorInfo(err, locale).message, tone: 'warn' })
    }
  }

  const handleRunNow = async () => {
    if (!workspace || !runsData) return
    setStartingRun(true)
    try {
      const started = apiPost<JobStarted>('/api/backups/workspace/runs', {
        expectedRevision: workspace.revision,
        expectedRunsRevision: runsData.revision,
      })
      await started
      // The run's outcome shows in its progress and in the runs list.
      void runJob.follow(started).catch(() => undefined)
    } catch (err) {
      const info = extractErrorInfo(err, locale)
      pushToast({ title: translate(locale, 'xwhmServer.backups.couldNotStartBackup'), description: info.message, tone: info.unknownOutcome ? 'warn' : 'bad' })
    } finally {
      setStartingRun(false)
    }
  }

  const wanted = accountQuery.trim().toLowerCase()
  const foundAccounts = (workspace?.accounts ?? []).filter(acct => `${acct.username} ${acct.primaryDomain}`.toLowerCase().includes(wanted))

  const toggleAccount = (username: string, checked: boolean) => {
    setDraft(prev => {
      const allUsers = workspace?.accounts.map(a => a.username) ?? []
      const currentList = prev.selectedAccounts === 'all' ? allUsers : [...prev.selectedAccounts]
      const next = checked
        ? Array.from(new Set([...currentList, username]))
        : currentList.filter(u => u !== username)
      return { ...prev, selectedAccounts: next }
    })
  }

  const toggleDestination = (id: string, checked: boolean) => {
    setDraft(prev => ({
      ...prev,
      destinationIds: checked
        ? Array.from(new Set([...prev.destinationIds, id]))
        : prev.destinationIds.filter(item => item !== id),
    }))
  }

  const stats = useMemo<StatItem[]>(() => {
    const enabledDests = workspace?.destinations.filter(d => d.enabled).length ?? 0
    return [
      {
        id: 'schedule',
        label: translate(locale, 'xwhmServer.backups.scheduleState'),
        value: draft.enabled ? t('common.enabled') : t('common.disabled'),
        badge: {
          tone: draft.enabled ? 'ok' : 'neutral',
          label: stateLabel(locale, draft.frequency),
        },
      },
      {
        id: 'destinations',
        label: translate(locale, 'xwhmServer.backups.activeDestinations'),
        value: formatCount(enabledDests, locale),
        helper: translate(locale, 'xwhmServer.backups.destinationscountConfigured', { destinationsCount: formatCount(workspace?.destinations.length ?? 0, locale) }),
      },
      {
        id: 'restore-points',
        label: translate(locale, 'xwhmServer.backups.localArchives'),
        value: formatCount(workspace?.restorePoints?.length ?? 0, locale),
      },
      {
        id: 'scheduler',
        label: translate(locale, 'xwhmServer.backups.hostTimer'),
        value: workspace?.application?.schedulerVerified ? t('states.verified') : t('states.hostGated'),
        // The reason is a sentence: it wraps as helper text, never inside the one-line badge.
        helper: workspace?.application?.schedulerReason ?? undefined,
        badge: {
          tone: workspace?.application?.schedulerVerified ? 'ok' : 'warn',
          label: stateLabel(locale, workspace?.application?.schedulerVerified ? 'ok' : 'pending'),
        },
      },
    ]
  }, [workspace, draft.enabled, draft.frequency, locale, t])

  const runColumns = useMemo<DataTableColumn<BackupRunRecord>[]>(() => [
    {
      id: 'startedAt',
      header: translate(locale, 'xwhmServer.backups.started'),
      cell: row => <DateCell>{formatTimestamp(row.startedAt, locale)}</DateCell>,
      sortValue: row => row.startedAt,
      mobileRole: 'primary',
    },
    {
      id: 'trigger',
      header: translate(locale, 'xwhmServer.backups.trigger'),
      cell: row => (
        <StatusBadge
          tone="info"
          label={row.trigger === 'scheduled' ? translate(locale, 'xwhmServer.backups.scheduled') : translate(locale, 'xwhmServer.backups.manual')}
        />
      ),
      mobileRole: 'secondary',
    },
    {
      id: 'accounts',
      header: translate(locale, 'xwhmServer.common.accounts'),
      cell: row => <span className="tabular-nums">{formatNumber(row.accountCount, locale)}</span>,
      numeric: true,
      mobileRole: 'metric',
    },
    {
      id: 'state',
      header: t('common.status'),
      cell: row => <StatusBadge tone={RUN_TONE[row.state] ?? 'neutral'} label={stateLabel(locale, row.state)} />,
    },
    {
      id: 'retention',
      header: translate(locale, 'xwhmServer.backups.remoteCleanup'),
      cell: row => {
        if (row.retention.length === 0) return <span className="text-muted">{translate(locale, 'xwhmServer.common.notRun')}</span>
        const failed = row.retention.filter(r => r.outcome === 'failed').length
        const skipped = row.retention.filter(r => r.outcome === 'skipped').length
        const deleted = row.retention.reduce((n, r) => n + (r.deleted ?? 0), 0)
        if (failed > 0) return <StatusBadge tone="bad" label={translate(locale, 'xwhmServer.backups.failedFailedRetentioncount', { failed: formatNumber(failed, locale), retentionCount: formatNumber(row.retention.length, locale) })} />
        if (skipped > 0) return <StatusBadge tone="warn" label={translate(locale, 'xwhmServer.backups.heldUploadFailed')} />
        if (deleted === 0) return <StatusBadge tone="ok" label={translate(locale, 'xwhmServer.backups.nothingDue')} />
        return <StatusBadge tone="ok" label={translate(locale, 'xwhmServer.backups.removedDeleted', { deleted: formatNumber(deleted, locale) })} />
      },
    },
  ], [locale, t])

  const weekdays = [
    translate(locale, 'xwhmServer.common.sunday'),
    translate(locale, 'xwhmServer.common.monday'),
    translate(locale, 'xwhmServer.common.tuesday'),
    translate(locale, 'xwhmServer.common.wednesday'),
    translate(locale, 'xwhmServer.common.thursday'),
    translate(locale, 'xwhmServer.common.friday'),
    translate(locale, 'xwhmServer.common.saturday'),
  ]

  const archiveColumns = useMemo<DataTableColumn<BackupRestorePoint>[]>(() => [
    {
      id: 'username',
      header: t('auth.usernameLabel'),
      cell: row => (
        <span className="font-mono font-medium text-text">
          <Bdi>{row.username}</Bdi>
        </span>
      ),
      sortValue: row => row.username,
      mobileRole: 'primary',
    },
    {
      id: 'file',
      header: translate(locale, 'xwhmServer.backups.archiveFile'),
      cell: row => (
        <div className="min-w-0">
          <span className="font-mono text-[13px] text-text-2">
            <Bdi>{row.file}</Bdi>
          </span>
          {row.kind !== 'standalone' ? (
            <span className="mt-1 block text-[12px] text-muted">
              {stateLabel(locale, row.kind)}
              {row.base ? (
                <>
                  {' · '}
                  {translate(locale, 'xwhmServer.backups.restoresOver')} <Bdi className="font-mono">{row.base}</Bdi>
                </>
              ) : null}
            </span>
          ) : null}
          {row.problem ? <span className="mt-1 block text-[12px] text-bad">{stateLabel(locale, row.problem)}</span> : null}
        </div>
      ),
      sortValue: row => row.file,
      mobileRole: 'secondary',
    },
    {
      id: 'bytes',
      header: translate(locale, 'xwhmServer.common.size'),
      cell: row => <span className="tabular-nums">{formatBytes(row.bytes, locale)}</span>,
      sortValue: row => row.bytes,
      numeric: true,
      mobileRole: 'metric',
    },
    {
      id: 'createdAt',
      header: translate(locale, 'xwhmServer.common.created'),
      cell: row => <DateCell>{formatTimestamp(row.createdAt, locale)}</DateCell>,
      sortValue: row => row.createdAt,
    },
  ], [locale, t])

  return (
    <div className="space-y-6">
      <PageHeader
        title={pageTitle}
        breadcrumbs={breadcrumbs}
        statusPill={<LiveReadState state={capabilityState} />}
        primaryAction={tab === 'schedule' ? {
          label: translate(locale, 'xwhmServer.backups.saveSchedule'),
          icon: <Save className="size-4" />,
          disabled: saving || loading || !workspace,
          onClick: () => {
            void handleSave()
          },
        } : undefined}
        secondaryActions={[
          {
            id: 'run-now',
            label: translate(locale, 'xwhmServer.backups.runBackupNow'),
            icon: <Play className="size-4" />,
            disabled: !workspace || !runsData || startingRun,
            onSelect: () => void handleRunNow(),
          },
          {
            id: 'refresh',
            label: t('common.refresh'),
            icon: <RefreshCw className="size-4" />,
            onSelect: () => {
              void loadAll()
            },
          },
        ]}
      />
      {followedRun && <JobProgress job={followedRun} />}
      <RunningJobs kindPrefix="backup.run" except={followedRun?.id} />

      {error ? (
        <ErrorState message={error.message} unknownOutcome={error.unknownOutcome} onRetry={() => void loadAll()} />
      ) : loading ? (
        <div className="space-y-4">
          <Skeleton heightClass="h-28" />
          <Skeleton heightClass="h-64" />
        </div>
      ) : (
        <>
          <StatStrip items={stats} />

          <Tabs
            value={tab}
            onValueChange={setTab}
            items={[
              {
                value: 'schedule',
                label: translate(locale, 'xwhmServer.backups.scheduleRetention'),
                content: (
                  <Columns split="8:4">
                    <Card>
                      <CardHeader
                        title={translate(locale, 'xwhmServer.backups.backupPolicy')}
                        subtitle={translate(locale, 'xwhmServer.backups.configureAutomaticBackupCadenceRetention')}
                      />
                      <CardBody>
                        <div className="ds-form">
                          <LiveFormNotice form={scheduleForm} />
                          <Switch
                            checked={draft.enabled}
                            onCheckedChange={(checked) => setDraft(prev => ({ ...prev, enabled: checked }))}
                            label={translate(locale, 'xwhmServer.backups.enableScheduledBackups')}
                            description={translate(locale, 'xwhmServer.backups.runsAutomaticallyViaHostBackup')}
                          />

                          <div className="grid grid-cols-1 sm:grid-cols-2 gap-4">
                            <Field
                              label={translate(locale, 'xwhmServer.backups.backupType')}
                              hint={draft.kind === 'incremental'
                                ? translate(locale, 'xwhmServer.backups.oneFullArchiveWeekEach')
                                : draft.kind === 'uncompressed'
                                  ? translate(locale, 'xwhmServer.backups.eachRunSavesWholeArchive')
                                  : translate(locale, 'xwhmServer.backups.eachRunSavesWholeCompressed')}
                            >
                              {({ id, describedBy }) => (
                                <Select
                                  id={id}
                                  ariaDescribedBy={describedBy}
                                  value={draft.kind}
                                  onValueChange={(val) => setDraft(prev => ({ ...prev, kind: val as BackupSchedule['kind'] }))}
                                  options={[
                                    { value: 'compressed', label: translate(locale, 'xwhmServer.backups.compressed') },
                                    { value: 'uncompressed', label: translate(locale, 'xwhmServer.backups.uncompressed') },
                                    { value: 'incremental', label: translate(locale, 'xwhmServer.backups.incremental') },
                                  ]}
                                />
                              )}
                            </Field>

                            {draft.kind === 'incremental' ? (
                              <Field
                                label={translate(locale, 'xwhmServer.backups.fullArchiveDay')}
                                hint={translate(locale, 'xwhmServer.backups.utcMissedDayMakesFull')}
                              >
                                {({ id, describedBy }) => (
                                  <Select
                                    id={id}
                                    ariaDescribedBy={describedBy}
                                    value={String(draft.fullWeekday)}
                                    onValueChange={(val) => setDraft(prev => ({ ...prev, fullWeekday: Number(val) }))}
                                    options={weekdays.map((label, day) => ({ value: String(day), label }))}
                                  />
                                )}
                              </Field>
                            ) : null}
                          </div>

                          <div className="grid grid-cols-1 sm:grid-cols-2 gap-4">
                            <Field label={translate(locale, 'xwhmServer.backups.frequency')}>
                              {({ id }) => (
                                <Select
                                  id={id}
                                  value={draft.frequency}
                                  onValueChange={(val) => setDraft(prev => ({ ...prev, frequency: val as BackupSchedule['frequency'] }))}
                                  options={[
                                    { value: 'daily', label: translate(locale, 'xwhmServer.backups.daily') },
                                    { value: 'weekly', label: translate(locale, 'xwhmServer.backups.weekly') },
                                    { value: 'monthly', label: translate(locale, 'xwhmServer.backups.monthly') },
                                  ]}
                                />
                              )}
                            </Field>

                            {draft.kind === 'uncompressed' ? null : (
                              <Field label={translate(locale, 'xwhmServer.backups.compression')}>
                                {({ id }) => (
                                  <Select
                                    id={id}
                                    value={draft.compress}
                                    onValueChange={(val) => setDraft(prev => ({ ...prev, compress: val as BackupSchedule['compress'] }))}
                                    options={[
                                      { value: 'gzip', label: 'gzip' },
                                      { value: 'zstd', label: 'zstd' },
                                    ]}
                                  />
                                )}
                              </Field>
                            )}
                          </div>

                          <Switch
                            checked={draft.cron !== null}
                            onCheckedChange={(checked) => setDraft(prev => ({ ...prev, cron: checked ? '0 2 * * *' : null }))}
                            label={translate(locale, 'xwhmServer.backups.runExactUtcTime')}
                            description={translate(locale, 'xwhmServer.backups.offFrequencyAloneDecidesWhen')}
                          />

                          {draft.cron !== null ? (
                            <CronBuilder
                              value={draft.cron}
                              onChange={(cron) => setDraft(prev => ({ ...prev, cron }))}
                            />
                          ) : null}

                          <div className="grid grid-cols-1 sm:grid-cols-3 gap-4">
                            <Field label={translate(locale, 'xwhmServer.backups.dailyCopies')}>
                              {({ id }) => (
                                <Input
                                  id={id}
                                  type="number"
                                  min={1}
                                  max={3650}
                                  technicalLtr
                                  value={String(draft.retentionCount)}
                                  onChange={(e) => setDraft(prev => ({ ...prev, retentionCount: Number(e.target.value) || 1 }))}
                                />
                              )}
                            </Field>
                            <Field label={translate(locale, 'xwhmServer.backups.weeklyCopies')}>
                              {({ id }) => (
                                <Input
                                  id={id}
                                  type="number"
                                  min={0}
                                  max={520}
                                  technicalLtr
                                  value={String(draft.retentionWeekly)}
                                  onChange={(e) => setDraft(prev => ({ ...prev, retentionWeekly: Number(e.target.value) || 0 }))}
                                />
                              )}
                            </Field>
                            <Field label={translate(locale, 'xwhmServer.backups.monthlyCopies')}>
                              {({ id }) => (
                                <Input
                                  id={id}
                                  type="number"
                                  min={0}
                                  max={240}
                                  technicalLtr
                                  value={String(draft.retentionMonthly)}
                                  onChange={(e) => setDraft(prev => ({ ...prev, retentionMonthly: Number(e.target.value) || 0 }))}
                                />
                              )}
                            </Field>
                          </div>

                          <Switch
                            checked={draft.strictRetention}
                            onCheckedChange={(v) => setDraft(prev => ({ ...prev, strictRetention: v }))}
                            label={translate(locale, 'xwhmServer.backups.strictRetention')}
                            description={translate(locale, 'xwhmServer.backups.removeOldArchivesAfterEvery')}
                          />
                        </div>
                      </CardBody>
                      <CardFooter>
                        <Button variant="primary" loading={saving} onClick={() => void handleSave()}>
                          {t('common.save')}
                        </Button>
                      </CardFooter>
                    </Card>

                    <Column>
                      <Card>
                        <CardHeader title={translate(locale, 'xwhmServer.backups.targetDestinations')} />
                        <CardBody>
                          {(workspace?.destinations.length ?? 0) === 0 ? (
                            <p className="text-[13px] text-muted">
                              {translate(locale, 'xwhmServer.backups.noRemoteDestinationsConfiguredLocal')}
                            </p>
                          ) : (
                            <div className="space-y-3">
                              {workspace?.destinations.map(dest => (
                                <Switch
                                  key={dest.id}
                                  checked={draft.destinationIds.includes(dest.id)}
                                  disabled={!dest.enabled}
                                  onCheckedChange={(c) => toggleDestination(dest.id, c)}
                                  label={dest.name}
                                  description={`${dest.kind.toUpperCase()} · ${dest.enabled ? t('common.enabled') : t('common.disabled')}`}
                                />
                              ))}
                            </div>
                          )}
                        </CardBody>
                      </Card>

                      <Card>
                        <CardHeader title={translate(locale, 'xwhmServer.backups.accountSelection')} />
                        <CardBody className="space-y-3">
                          <Switch
                            checked={draft.selectedAccounts === 'all'}
                            onCheckedChange={(all) =>
                              setDraft(prev => ({
                                ...prev,
                                selectedAccounts: all ? 'all' : workspace?.accounts.map(a => a.username) ?? [],
                              }))
                            }
                            label={translate(locale, 'xwhmServer.backups.backUpAllAccounts')}
                          />
                          {draft.selectedAccounts !== 'all' && (
                            <ScrollRegion
                              label={translate(locale, 'xwhmServer.backups.accountSelection')}
                              count={foundAccounts.length}
                              query={accountQuery}
                              onQuery={setAccountQuery}
                            >
                              <div className="space-y-2">
                                {foundAccounts.map(acct => (
                                  <Switch
                                    key={acct.id}
                                    checked={Array.isArray(draft.selectedAccounts) && draft.selectedAccounts.includes(acct.username)}
                                    onCheckedChange={(c) => toggleAccount(acct.username, c)}
                                    label={acct.username}
                                    description={acct.primaryDomain}
                                  />
                                ))}
                              </div>
                            </ScrollRegion>
                          )}
                        </CardBody>
                      </Card>

                      <Card>
                        <CardHeader title={translate(locale, 'xwhmServer.backups.backupContent')} />
                        <CardBody>
                          <div className="space-y-3">
                            <Switch
                              checked={draft.includeDatabases}
                              onCheckedChange={(v) => setDraft(prev => ({ ...prev, includeDatabases: v }))}
                              label={translate(locale, 'xwhmServer.backups.includeDatabases')}
                            />
                            <Switch
                              checked={draft.includeMail}
                              onCheckedChange={(v) => setDraft(prev => ({ ...prev, includeMail: v }))}
                              label={translate(locale, 'xwhmServer.backups.includeMailboxes')}
                            />
                            <Switch
                              checked={draft.includeDns}
                              onCheckedChange={(v) => setDraft(prev => ({ ...prev, includeDns: v }))}
                              label={translate(locale, 'xwhmServer.backups.includeDnsZones')}
                            />
                            <Switch
                              checked={draft.includeControl}
                              onCheckedChange={(v) => setDraft(prev => ({ ...prev, includeControl: v }))}
                              label={translate(locale, 'xwhmServer.backups.includePanelState')}
                            />
                          </div>
                        </CardBody>
                      </Card>
                    </Column>
                  </Columns>
                ),
              },
              {
                value: 'runs',
                label: translate(locale, 'xwhmServer.backups.runHistory'),
                content: runsUnavailableReason ? (
                  <ErrorState message={runsUnavailableReason} onRetry={() => void loadAll()} />
                ) : (
                  <DataTable
                    rows={runsData?.runs ?? []}
                    columns={runColumns}
                    rowActions={[{
                      id: 'failures',
                      action: row => runFailures(row, workspace?.destinations ?? [], locale).length > 0 && (
                        <Button size="sm" onClick={() => void openFailures(row)}>
                          {translate(locale, 'xwhmServer.backups.showFailures')}
                        </Button>
                      ),
                    }]}
                    getRowId={r => r.id}
                    getRowLabel={r => r.startedAt}
                    emptyTitle={translate(locale, 'xwhmServer.backups.noBackupRunsRecorded')}
                    emptyDescription={translate(locale, 'xwhmServer.backups.triggerManualBackupRunWait')}
                  />
                ),
              },
              {
                value: 'archives',
                label: translate(locale, 'xwhmServer.backups.localRestorePoints'),
                content: (
                  <DataTable
                    rows={workspace?.restorePoints ?? []}
                    columns={archiveColumns}
                    getRowId={r => `${r.username}:${r.file}`}
                    getRowLabel={r => r.file}
                    emptyTitle={translate(locale, 'xwhmServer.backups.noLocalArchivesDiscovered')}
                    emptyDescription={translate(locale, 'xwhmServer.backups.completedAccountBackupsAppearHere')}
                  />
                ),
              },
            ]}
          />
        </>
      )}
      <Dialog
        open={failedRun !== null}
        onOpenChange={open => { if (!open) setFailedRun(null) }}
        title={translate(locale, 'xwhmServer.backups.failuresRun', { started: failedRun ? isolate(formatTimestamp(failedRun.startedAt, locale), locale) : '' })}
      >
        {failedRun && <RunFailures rows={runFailures(failedRun, workspace?.destinations ?? [], locale)} locale={locale} />}
      </Dialog>
    </div>
  )
}
