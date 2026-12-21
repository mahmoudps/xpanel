import { Play, RefreshCw, Save } from 'lucide-react'
import { useEffect, useMemo, useRef, useState } from 'react'
import {
  Bdi,
  Button,
  Card,
  CardBody,
  CardFooter,
  CardHeader,
  CronBuilder,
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
  Switch,
  Tabs,
  useToast,
  type DataTableColumn,
  type StatItem,
} from '../../../components/index.ts'
import { apiGet, apiPost, apiPut } from '../../../lib/api-client.ts'
import { cancelJob, useJobRun, useRunningJobs, type JobStarted } from '../../../lib/jobs.ts'
import { JobProgress, RunningJobs } from '../../../components/ProgressMeter.tsx'
import { useLiveForm, useLiveResource } from '../../../lib/live-resource.ts'
import { formatBytes, formatNumber } from '../../../lib/formatters.ts'
import {
  bi,
  extractErrorInfo,
  formatCount,
  formatTimestamp,
  usePageIdentity,
  type WorkspacePageProps,
} from './shared.tsx'
import { stateLabel } from '../../../lib/state-labels.ts'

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

interface BackupRunRecord {
  readonly id: string
  readonly trigger: 'scheduled' | 'manual'
  readonly startedAt: string
  readonly finishedAt: string | null
  readonly state: 'running' | 'completed' | 'partial' | 'failed' | 'unknown'
  readonly accounts: readonly { readonly username: string; readonly archive: string | null; readonly outcome: string }[]
  /** Each destination's cleanup after the run: `applied` or `verified`, `skipped` or `failed`. */
  readonly retention: readonly { readonly destinationId: string; readonly outcome: string; readonly deleted?: number }[]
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

function runStateTone(state: BackupRunRecord['state']): 'ok' | 'warn' | 'bad' | 'info' | 'neutral' {
  if (state === 'completed') return 'ok'
  if (state === 'running') return 'info'
  if (state === 'partial' || state === 'unknown') return 'warn'
  if (state === 'failed') return 'bad'
  return 'neutral'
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
        title: bi(locale, 'Backup schedule saved', 'تم حفظ جدول النسخ الاحتياطي'),
        tone: 'ok',
      })
      await loadAll()
    } catch (err) {
      const info = extractErrorInfo(err, locale)
      pushToast({
        title: bi(locale, 'Failed to save schedule', 'تعذر حفظ الجدول'),
        description: info.message,
        tone: info.unknownOutcome ? 'warn' : 'bad',
      })
    } finally {
      setSaving(false)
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
      pushToast({ title: bi(locale, 'Could not start the backup', 'تعذر بدء النسخ الاحتياطي'), description: info.message, tone: info.unknownOutcome ? 'warn' : 'bad' })
    } finally {
      setStartingRun(false)
    }
  }

  const stopRun = async (id: string) => {
    try {
      await cancelJob(id)
    } catch (err) {
      pushToast({ title: extractErrorInfo(err, locale).message, tone: 'bad' })
    }
  }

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
        label: bi(locale, 'Schedule state', 'حالة الجدول'),
        value: draft.enabled ? t('common.enabled') : t('common.disabled'),
        badge: {
          tone: draft.enabled ? 'ok' : 'neutral',
          label: stateLabel(locale, draft.frequency),
        },
      },
      {
        id: 'destinations',
        label: bi(locale, 'Active destinations', 'الوجهات النشطة'),
        value: formatCount(enabledDests, locale),
        helper: bi(locale, `${formatCount(workspace?.destinations.length ?? 0, locale)} configured`, `${formatCount(workspace?.destinations.length ?? 0, locale)} مهيأة`),
      },
      {
        id: 'restore-points',
        label: bi(locale, 'Local archives', 'الأرشيفات المحلية'),
        value: formatCount(workspace?.restorePoints?.length ?? 0, locale),
      },
      {
        id: 'scheduler',
        label: bi(locale, 'Host timer', 'مؤقت الخادم'),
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
      header: bi(locale, 'Started', 'وقت البدء'),
      cell: row => (
        <span data-ds-ts="true">
          <Bdi>{formatTimestamp(row.startedAt, locale)}</Bdi>
        </span>
      ),
      sortValue: row => row.startedAt,
      mobileRole: 'primary',
    },
    {
      id: 'trigger',
      header: bi(locale, 'Trigger', 'المشغّل'),
      cell: row => (
        <StatusBadge
          tone="info"
          label={row.trigger === 'scheduled' ? bi(locale, 'Scheduled', 'مجدول') : bi(locale, 'Manual', 'يدوي')}
        />
      ),
      mobileRole: 'secondary',
    },
    {
      id: 'accounts',
      header: bi(locale, 'Accounts', 'الحسابات'),
      cell: row => <span className="tabular-nums">{formatNumber(row.accounts.length, locale)}</span>,
      numeric: true,
      mobileRole: 'metric',
    },
    {
      id: 'state',
      header: t('common.status'),
      cell: row => <StatusBadge tone={runStateTone(row.state)} label={stateLabel(locale, row.state)} />,
    },
    {
      id: 'retention',
      header: bi(locale, 'Remote cleanup', 'التنظيف في الوجهات'),
      cell: row => {
        if (row.retention.length === 0) return <span className="text-text-muted">{bi(locale, 'Not run', 'لم يُشغَّل')}</span>
        const failed = row.retention.filter(r => r.outcome === 'failed').length
        const skipped = row.retention.filter(r => r.outcome === 'skipped').length
        const deleted = row.retention.reduce((n, r) => n + (r.deleted ?? 0), 0)
        if (failed > 0) return <StatusBadge tone="bad" label={bi(locale, `Failed on ${formatNumber(failed, locale)} of ${formatNumber(row.retention.length, locale)}`, `فشل في ${formatNumber(failed, locale)} من ${formatNumber(row.retention.length, locale)}`)} />
        if (skipped > 0) return <StatusBadge tone="warn" label={bi(locale, 'Held: an upload failed', 'لم يُنفَّذ: فشل رفع')} />
        if (deleted === 0) return <StatusBadge tone="ok" label={bi(locale, 'Nothing due', 'لا شيء مستحق للحذف')} />
        return <StatusBadge tone="ok" label={bi(locale, `Removed ${formatNumber(deleted, locale)}`, `حُذف ${formatNumber(deleted, locale)}`)} />
      },
    },
  ], [locale, t])

  const weekdays = [
    bi(locale, 'Sunday', 'الأحد'),
    bi(locale, 'Monday', 'الاثنين'),
    bi(locale, 'Tuesday', 'الثلاثاء'),
    bi(locale, 'Wednesday', 'الأربعاء'),
    bi(locale, 'Thursday', 'الخميس'),
    bi(locale, 'Friday', 'الجمعة'),
    bi(locale, 'Saturday', 'السبت'),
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
      header: bi(locale, 'Archive file', 'ملف الأرشيف'),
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
                  {bi(locale, 'restores over', 'تُستعاد فوق')} <Bdi className="font-mono">{row.base}</Bdi>
                </>
              ) : null}
            </span>
          ) : null}
        </div>
      ),
      sortValue: row => row.file,
      mobileRole: 'secondary',
    },
    {
      id: 'bytes',
      header: bi(locale, 'Size', 'الحجم'),
      cell: row => <span className="tabular-nums">{formatBytes(row.bytes, locale)}</span>,
      sortValue: row => row.bytes,
      numeric: true,
      mobileRole: 'metric',
    },
    {
      id: 'createdAt',
      header: bi(locale, 'Created', 'تاريخ الإنشاء'),
      cell: row => (
        <span data-ds-ts="true" className="text-text-2">
          <Bdi>{formatTimestamp(row.createdAt, locale)}</Bdi>
        </span>
      ),
      sortValue: row => row.createdAt,
    },
  ], [locale, t])

  return (
    <div className="space-y-6">
      <PageHeader
        title={pageTitle}
        breadcrumbs={breadcrumbs}
        statusPill={<LiveReadState state={capabilityState} />}
        primaryAction={{
          label: bi(locale, 'Save schedule', 'حفظ الجدول'),
          icon: <Save className="size-4" />,
          disabled: saving || loading || !workspace,
          onClick: () => {
            void handleSave()
          },
        }}
        secondaryActions={[
          {
            id: 'run-now',
            label: bi(locale, 'Run backup now', 'تشغيل النسخ الآن'),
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
      {followedRun && <JobProgress job={followedRun} onCancel={() => void stopRun(followedRun.id)} />}
      <RunningJobs kindPrefix="backup.run" except={followedRun?.id} onCancel={job => void stopRun(job.id)} />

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
            defaultValue="schedule"
            items={[
              {
                value: 'schedule',
                label: bi(locale, 'Schedule & Retention', 'الجدول والاحتفاظ'),
                content: (
                  <div className="grid grid-cols-1 lg:grid-cols-12 gap-6 items-start">
                    <Card className="lg:col-span-8">
                      <CardHeader
                        title={bi(locale, 'Backup policy', 'سياسة النسخ الاحتياطي')}
                        subtitle={bi(locale, 'Configure automatic backup cadence, retention, and payload scope.', 'اضبط وتيرة النسخ الاحتياطي التلقائي وسياسة الاحتفاظ ونطاق البيانات.')}
                      />
                      <CardBody>
                        <div className="ds-form">
                          <LiveFormNotice form={scheduleForm} />
                          <Switch
                            checked={draft.enabled}
                            onCheckedChange={(checked) => setDraft(prev => ({ ...prev, enabled: checked }))}
                            label={bi(locale, 'Enable scheduled backups', 'تفعيل النسخ الاحتياطي المجدول')}
                            description={bi(locale, 'Runs automatically via the host backup timer.', 'يعمل تلقائياً عبر مؤقت النسخ الاحتياطي على الخادم.')}
                          />

                          <div className="grid grid-cols-1 sm:grid-cols-2 gap-4">
                            <Field
                              label={bi(locale, 'Backup type', 'نوع النسخ')}
                              hint={draft.kind === 'incremental'
                                ? bi(locale, 'One full archive a week, then each run saves only what changed since it. A restore reads at most two archives.', 'نسخة كاملة كل أسبوع، ثم يحفظ كل تشغيل ما تغيّر منذها فقط. تقرأ الاستعادة أرشيفين على الأكثر.')
                                : draft.kind === 'uncompressed'
                                  ? bi(locale, 'Each run saves a whole archive of every account without compression: larger, but quicker to make and restore.', 'يحفظ كل تشغيل أرشيفاً كاملاً لكل حساب دون ضغط: أكبر حجماً، لكنه أسرع في الإنشاء والاستعادة.')
                                  : bi(locale, 'Each run saves a whole compressed archive of every account.', 'يحفظ كل تشغيل أرشيفاً مضغوطاً كاملاً لكل حساب.')}
                            >
                              {({ id, describedBy }) => (
                                <Select
                                  id={id}
                                  ariaDescribedBy={describedBy}
                                  value={draft.kind}
                                  onValueChange={(val) => setDraft(prev => ({ ...prev, kind: val as BackupSchedule['kind'] }))}
                                  options={[
                                    { value: 'compressed', label: bi(locale, 'Compressed', 'مضغوط') },
                                    { value: 'uncompressed', label: bi(locale, 'Uncompressed', 'غير مضغوط') },
                                    { value: 'incremental', label: bi(locale, 'Incremental', 'تزايدي') },
                                  ]}
                                />
                              )}
                            </Field>

                            {draft.kind === 'incremental' ? (
                              <Field
                                label={bi(locale, 'Full archive day', 'يوم النسخة الكاملة')}
                                hint={bi(locale, 'UTC. A missed day makes the full on the next run.', 'بتوقيت UTC. إذا فات اليوم تُنشأ النسخة الكاملة في التشغيل التالي.')}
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
                            <Field label={bi(locale, 'Frequency', 'التكرار')}>
                              {({ id }) => (
                                <Select
                                  id={id}
                                  value={draft.frequency}
                                  onValueChange={(val) => setDraft(prev => ({ ...prev, frequency: val as BackupSchedule['frequency'] }))}
                                  options={[
                                    { value: 'daily', label: bi(locale, 'Daily', 'يومي') },
                                    { value: 'weekly', label: bi(locale, 'Weekly', 'أسبوعي') },
                                    { value: 'monthly', label: bi(locale, 'Monthly', 'شهري') },
                                  ]}
                                />
                              )}
                            </Field>

                            {draft.kind === 'uncompressed' ? null : (
                              <Field label={bi(locale, 'Compression', 'الضغط')}>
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
                            label={bi(locale, 'Run at an exact UTC time', 'التشغيل في وقت محدد بتوقيت UTC')}
                            description={bi(locale, 'Off: the frequency alone decides when backups run.', 'عند الإيقاف: يحدد التكرار وحده موعد النسخ الاحتياطي.')}
                          />

                          {draft.cron !== null ? (
                            <CronBuilder
                              value={draft.cron}
                              onChange={(cron) => setDraft(prev => ({ ...prev, cron }))}
                            />
                          ) : null}

                          <div className="grid grid-cols-1 sm:grid-cols-3 gap-4">
                            <Field label={bi(locale, 'Daily copies', 'النسخ اليومية')}>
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
                            <Field label={bi(locale, 'Weekly copies', 'النسخ الأسبوعية')}>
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
                            <Field label={bi(locale, 'Monthly copies', 'النسخ الشهرية')}>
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
                            label={bi(locale, 'Strict retention', 'احتفاظ صارم')}
                            description={bi(locale, 'Remove old archives after every run, even when a backup or upload failed. Off: only after the account was backed up and sent everywhere.', 'حذف الأرشيفات القديمة بعد كل تشغيل حتى إذا فشل النسخ أو الرفع. عند الإيقاف: فقط بعد نسخ الحساب وإرساله إلى كل الوجهات.')}
                          />
                        </div>
                      </CardBody>
                      <CardFooter>
                        <Button variant="primary" loading={saving} onClick={() => void handleSave()}>
                          {t('common.save')}
                        </Button>
                      </CardFooter>
                    </Card>

                    <div className="lg:col-span-4 space-y-6">
                      <Card>
                        <CardHeader title={bi(locale, 'Target destinations', 'وجهات النسخ')} />
                        <CardBody>
                          {(workspace?.destinations.length ?? 0) === 0 ? (
                            <p className="text-[13px] text-muted">
                              {bi(locale, 'No remote destinations configured; local archives remain active.', 'لا توجد وجهات بعيدة؛ سيتم حفظ الأرشيفات محلياً.')}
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
                        <CardHeader title={bi(locale, 'Account selection', 'اختيار الحسابات')} />
                        <CardBody>
                          <div className="space-y-3">
                            <Switch
                              checked={draft.selectedAccounts === 'all'}
                              onCheckedChange={(all) =>
                                setDraft(prev => ({
                                  ...prev,
                                  selectedAccounts: all ? 'all' : workspace?.accounts.map(a => a.username) ?? [],
                                }))
                              }
                              label={bi(locale, 'Back up all accounts', 'نسخ جميع الحسابات')}
                            />
                            {draft.selectedAccounts !== 'all' && (
                              <div className="max-h-56 overflow-y-auto space-y-2 border-t border-line pt-3">
                                {workspace?.accounts.map(acct => (
                                  <Switch
                                    key={acct.id}
                                    checked={Array.isArray(draft.selectedAccounts) && draft.selectedAccounts.includes(acct.username)}
                                    onCheckedChange={(c) => toggleAccount(acct.username, c)}
                                    label={acct.username}
                                    description={acct.primaryDomain}
                                  />
                                ))}
                              </div>
                            )}
                          </div>
                        </CardBody>
                      </Card>

                      <Card>
                        <CardHeader title={bi(locale, 'Backup content', 'محتوى النسخ الاحتياطي')} />
                        <CardBody>
                          <div className="space-y-3">
                            <Switch
                              checked={draft.includeDatabases}
                              onCheckedChange={(v) => setDraft(prev => ({ ...prev, includeDatabases: v }))}
                              label={bi(locale, 'Include databases', 'تضمين قواعد البيانات')}
                            />
                            <Switch
                              checked={draft.includeMail}
                              onCheckedChange={(v) => setDraft(prev => ({ ...prev, includeMail: v }))}
                              label={bi(locale, 'Include mailboxes', 'تضمين صناديق البريد')}
                            />
                            <Switch
                              checked={draft.includeDns}
                              onCheckedChange={(v) => setDraft(prev => ({ ...prev, includeDns: v }))}
                              label={bi(locale, 'Include DNS zones', 'تضمين مناطق DNS')}
                            />
                            <Switch
                              checked={draft.includeControl}
                              onCheckedChange={(v) => setDraft(prev => ({ ...prev, includeControl: v }))}
                              label={bi(locale, 'Include panel state', 'تضمين حالة اللوحة')}
                            />
                          </div>
                        </CardBody>
                      </Card>
                    </div>
                  </div>
                ),
              },
              {
                value: 'runs',
                label: bi(locale, 'Run history', 'سجل التشغيل'),
                content: runsUnavailableReason ? (
                  <ErrorState message={runsUnavailableReason} onRetry={() => void loadAll()} />
                ) : (
                  <DataTable
                    rows={runsData?.runs ?? []}
                    columns={runColumns}
                    getRowId={r => r.id}
                    getRowLabel={r => r.startedAt}
                    emptyTitle={bi(locale, 'No backup runs recorded', 'لا توجد عمليات نسخ مسجلة')}
                    emptyDescription={bi(locale, 'Trigger a manual backup run or wait for the scheduled timer.', 'قم بتشغيل نسخة يدوية أو انتظر الموعد المجدول.')}
                  />
                ),
              },
              {
                value: 'archives',
                label: bi(locale, 'Local restore points', 'نقاط الاستعادة المحلية'),
                content: (
                  <DataTable
                    rows={workspace?.restorePoints ?? []}
                    columns={archiveColumns}
                    getRowId={r => `${r.username}:${r.file}`}
                    getRowLabel={r => r.file}
                    emptyTitle={bi(locale, 'No local archives discovered', 'لم يتم العثور على أرشيفات محلية')}
                    emptyDescription={bi(locale, 'Completed account backups appear here once stored on disk.', 'تظهر نسخ الحسابات المكتملة هنا بعد حفظها على القرص.')}
                  />
                ),
              },
            ]}
          />
        </>
      )}
    </div>
  )
}
