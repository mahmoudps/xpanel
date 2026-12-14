import { Clock, FileText, Play, Plus, RefreshCw, Save, Trash2 } from 'lucide-react'
import { useCallback, useEffect, useMemo, useState } from 'react'
import {
  Bdi,
  Button,
  Card,
  CardBody,
  CardFooter,
  CardHeader,
  ConfirmDialog,
  CronBuilder,
  DataTable,
  Dialog,
  Drawer,
  ErrorState,
  Field,
  Input,
  LiveReadState,
  PageHeader,
  Skeleton,
  StatusBadge,
  Switch,
  Tabs,
  useToast,
  type DataTableColumn,
} from '../../../components/index.ts'
import { apiDelete, apiGet, apiPost, apiPut } from '../../../lib/api-client.ts'
import {
  bi,
  extractErrorInfo,
  formatCount,
  formatTimestamp,
  usePageIdentity,
  type WorkspacePageProps,
} from './shared.tsx'

interface RootCronTask {
  readonly id: string
  readonly name: string
  readonly schedule: string
  readonly command: string
  readonly enabled: boolean
  readonly comment?: string
}

interface TaskRunInfo {
  readonly at?: string
  readonly ok?: boolean
  readonly exitCode?: number
}

interface HostTasksResponse {
  readonly revision: string
  readonly rows: readonly RootCronTask[]
  readonly runs: Record<string, TaskRunInfo>
}

interface TimersObservationResponse {
  readonly observedAt: string
  readonly timers: {
    readonly state: string
    readonly items: readonly {
      readonly unit: string
      readonly activates: string
      readonly next: string | null
      readonly last: string | null
      readonly owner: string | null
    }[]
  }
  readonly cronDirectory: {
    readonly state: string
    readonly items: readonly { readonly name: string; readonly kind: string }[]
  }
}

interface MaintenanceScheduleResponse {
  readonly revision: string
  readonly updater: string
  readonly backup: string | null
  readonly moreThanDaily?: {
    readonly updater?: boolean
    readonly backup?: boolean
  }
}

export default function ScheduledTasksPage(props: WorkspacePageProps) {
  const { locale, t, pageTitle, breadcrumbs, capabilityState } = usePageIdentity(props)
  const { pushToast } = useToast()

  const [loading, setLoading] = useState(true)
  const [error, setError] = useState<{ message: string; unknownOutcome: boolean } | null>(null)
  const [tasksData, setTasksData] = useState<HostTasksResponse | null>(null)
  const [timersData, setTimersData] = useState<TimersObservationResponse | null>(null)
  const [maintData, setMaintData] = useState<MaintenanceScheduleResponse | null>(null)

  const [drawerOpen, setDrawerOpen] = useState(false)
  const [editingTask, setEditingTask] = useState<RootCronTask | null>(null)
  const [taskName, setTaskName] = useState('')
  const [taskSchedule, setTaskSchedule] = useState('0 2 * * *')
  const [taskCommand, setTaskCommand] = useState('')
  const [taskComment, setTaskComment] = useState('')
  const [taskEnabled, setTaskEnabled] = useState(true)
  const [savingTask, setSavingTask] = useState(false)

  const [deleteTarget, setDeleteTarget] = useState<RootCronTask | null>(null)
  const [logDialog, setLogDialog] = useState<{ task: RootCronTask; content: string; loading: boolean } | null>(null)
  const [runningTaskId, setRunningTaskId] = useState<string | null>(null)

  const [updaterCron, setUpdaterCron] = useState('30 3 * * *')
  const [savingMaint, setSavingMaint] = useState(false)

  const loadAll = useCallback(async () => {
    setLoading(true)
    setError(null)
    try {
      const [tasksRes, timersRes, maintRes] = await Promise.all([
        apiGet<HostTasksResponse>('/api/server/host-tools/tasks'),
        apiGet<TimersObservationResponse>('/api/server/server-observation/timers').catch(() => null),
        apiGet<MaintenanceScheduleResponse>('/api/server/maintenance-schedule').catch(() => null),
      ])
      setTasksData(tasksRes)
      setTimersData(timersRes)
      setMaintData(maintRes)
      if (maintRes?.updater) {
        setUpdaterCron(maintRes.updater)
      }
    } catch (err) {
      setError(extractErrorInfo(err, locale))
    } finally {
      setLoading(false)
    }
  }, [locale])

  useEffect(() => {
    void loadAll()
  }, [loadAll])

  const openCreateDrawer = () => {
    setEditingTask(null)
    setTaskName('')
    setTaskSchedule('0 2 * * *')
    setTaskCommand('')
    setTaskComment('')
    setTaskEnabled(true)
    setDrawerOpen(true)
  }

  const openEditDrawer = (row: RootCronTask) => {
    setEditingTask(row)
    setTaskName(row.name)
    setTaskSchedule(row.schedule)
    setTaskCommand(row.command)
    setTaskComment(row.comment ?? '')
    setTaskEnabled(row.enabled)
    setDrawerOpen(true)
  }

  const handleSaveTask = async () => {
    if (!tasksData) return
    if (!taskName.trim() || !taskCommand.trim() || !taskSchedule.trim()) {
      pushToast({
        tone: 'bad',
        title: bi(locale, 'Name, schedule, and command are required', 'الاسم والجدولة والأمر حقول مطلوبة'),
      })
      return
    }
    setSavingTask(true)
    try {
      const payload = {
        expectedRevision: tasksData.revision,
        name: taskName.trim(),
        schedule: taskSchedule.trim(),
        command: taskCommand.trim(),
        enabled: taskEnabled,
        ...(taskComment.trim() ? { comment: taskComment.trim() } : {}),
      }
      if (editingTask) {
        await apiPut(`/api/server/host-tools/tasks/${encodeURIComponent(editingTask.id)}`, payload)
      } else {
        await apiPost('/api/server/host-tools/tasks', payload)
      }
      setDrawerOpen(false)
      pushToast({
        tone: 'ok',
        title: editingTask
          ? bi(locale, 'Scheduled task updated', 'تم تحديث المهمة المجدولة')
          : bi(locale, 'Scheduled task created', 'تم إنشاء المهمة المجدولة'),
      })
      await loadAll()
    } catch (err) {
      const parsed = extractErrorInfo(err, locale)
      pushToast({
        tone: parsed.unknownOutcome ? 'warn' : 'bad',
        title: bi(locale, 'Failed to save task', 'تعذر حفظ المهمة'),
        description: parsed.message,
      })
    } finally {
      setSavingTask(false)
    }
  }

  const handleDeleteTask = async () => {
    if (!deleteTarget || !tasksData) return
    await apiDelete(`/api/server/host-tools/tasks/${encodeURIComponent(deleteTarget.id)}`, {
      expectedRevision: tasksData.revision,
    })
    pushToast({
      tone: 'ok',
      title: bi(locale, 'Task deleted', 'تم حذف المهمة'),
    })
    await loadAll()
  }

  const handleRunNow = async (row: RootCronTask) => {
    setRunningTaskId(row.id)
    try {
      await apiPost(`/api/server/host-tools/tasks/${encodeURIComponent(row.id)}/run`)
      pushToast({
        tone: 'ok',
        title: bi(locale, 'Task execution started', 'بدأ تنفيذ المهمة'),
        description: row.name,
      })
      await loadAll()
    } catch (err) {
      const parsed = extractErrorInfo(err, locale)
      pushToast({
        tone: parsed.unknownOutcome ? 'warn' : 'bad',
        title: bi(locale, 'Execution failed', 'فشل التنفيذ'),
        description: parsed.message,
      })
    } finally {
      setRunningTaskId(null)
    }
  }

  const handleOpenLog = async (row: RootCronTask) => {
    setLogDialog({ task: row, content: '', loading: true })
    try {
      const res = await apiGet<{ log?: string; text?: string; output?: string }>(
        `/api/server/host-tools/tasks/${encodeURIComponent(row.id)}/log`,
      )
      setLogDialog({
        task: row,
        content: res.log ?? res.text ?? res.output ?? JSON.stringify(res, null, 2),
        loading: false,
      })
    } catch (err) {
      const parsed = extractErrorInfo(err, locale)
      setLogDialog({ task: row, content: parsed.message, loading: false })
    }
  }

  const handleClearLog = async () => {
    if (!logDialog) return
    try {
      await apiDelete(`/api/server/host-tools/tasks/${encodeURIComponent(logDialog.task.id)}/log`)
      setLogDialog((prev) => (prev ? { ...prev, content: '' } : null))
      pushToast({
        tone: 'ok',
        title: bi(locale, 'Task log cleared', 'تم مسح سجل المهمة'),
      })
    } catch (err) {
      const parsed = extractErrorInfo(err, locale)
      pushToast({
        tone: parsed.unknownOutcome ? 'warn' : 'bad',
        title: bi(locale, 'Could not clear log', 'تعذر مسح السجل'),
        description: parsed.message,
      })
    }
  }

  const handleSaveMaintenance = async () => {
    if (!maintData) return
    setSavingMaint(true)
    try {
      const res = await apiPut<MaintenanceScheduleResponse>('/api/server/maintenance-schedule', {
        updater: updaterCron.trim(),
        expectedRevision: maintData.revision,
      })
      setMaintData(res)
      pushToast({
        tone: 'ok',
        title: bi(locale, 'Maintenance schedule updated', 'تم تحديث جدول الصيانة'),
      })
    } catch (err) {
      const parsed = extractErrorInfo(err, locale)
      pushToast({
        tone: parsed.unknownOutcome ? 'warn' : 'bad',
        title: bi(locale, 'Failed to save schedule', 'تعذر حفظ الجدول'),
        description: parsed.message,
      })
    } finally {
      setSavingMaint(false)
    }
  }

  const taskColumns = useMemo<DataTableColumn<RootCronTask>[]>(
    () => [
      {
        id: 'name',
        header: bi(locale, 'Task', 'المهمة'),
        mobileRole: 'primary',
        sortValue: (row) => row.name,
        cell: (row) => (
          <div>
            <div className="font-medium text-text-1">{row.name}</div>
            {row.comment ? <div className="text-[12px] text-text-2">{row.comment}</div> : null}
          </div>
        ),
      },
      {
        id: 'schedule',
        header: bi(locale, 'Cron schedule', 'الجدولة'),
        mobileRole: 'secondary',
        sortValue: (row) => row.schedule,
        cell: (row) => <span className="font-mono text-[13px]"><Bdi>{row.schedule}</Bdi></span>,
      },
      {
        id: 'command',
        header: bi(locale, 'Command', 'الأمر'),
        cell: (row) => (
          <span className="font-mono text-[12px] text-text-2 break-all"><Bdi>{row.command}</Bdi></span>
        ),
      },
      {
        id: 'state',
        header: bi(locale, 'Status', 'الحالة'),
        mobileRole: 'metric',
        cell: (row) => {
          const run = tasksData?.runs?.[row.id]
          return (
            <div className="space-y-1">
              <StatusBadge
                tone={row.enabled ? 'ok' : 'neutral'}
                label={row.enabled ? bi(locale, 'Enabled', 'مفعلة') : bi(locale, 'Paused', 'متوقفة')}
              />
              {run?.at ? (
                <div className="text-[12px] text-text-2">
                  {run.ok ? bi(locale, 'Last OK', 'نجح') : bi(locale, 'Last failed', 'فشل')} · {formatTimestamp(run.at, locale)}
                </div>
              ) : null}
            </div>
          )
        },
      },
      {
        id: 'actions',
        header: t('common.actions'),
        align: 'end',
        mobileRole: 'actions',
        cell: (row) => (
          <div className="flex items-center justify-end gap-1">
            <Button
              size="sm"
              variant="ghost"
              loading={runningTaskId === row.id}
              aria-label={bi(locale, 'Run now', 'تشغيل الآن')}
              onClick={() => void handleRunNow(row)}
            >
              <Play className="size-4" />
            </Button>
            <Button
              size="sm"
              variant="ghost"
              aria-label={bi(locale, 'View log', 'عرض السجل')}
              onClick={() => void handleOpenLog(row)}
            >
              <FileText className="size-4" />
            </Button>
            <Button
              size="sm"
              variant="ghost"
              onClick={() => openEditDrawer(row)}
            >
              {t('common.edit')}
            </Button>
            <Button
              size="sm"
              variant="ghost"
              aria-label={t('common.delete')}
              onClick={() => setDeleteTarget(row)}
            >
              <Trash2 className="size-4" />
            </Button>
          </div>
        ),
      },
    ],
    [locale, runningTaskId, t, tasksData],
  )

  const timerColumns = useMemo<DataTableColumn<TimersObservationResponse['timers']['items'][number]>[]>(
    () => [
      {
        id: 'unit',
        header: bi(locale, 'Systemd unit', 'وحدة النظام'),
        mobileRole: 'primary',
        sortValue: (row) => row.unit,
        cell: (row) => <span className="font-mono"><Bdi>{row.unit}</Bdi></span>,
      },
      {
        id: 'activates',
        header: bi(locale, 'Activates', 'يُفعّل'),
        mobileRole: 'secondary',
        cell: (row) => <span className="font-mono text-[13px]"><Bdi>{row.activates}</Bdi></span>,
      },
      {
        id: 'next',
        header: bi(locale, 'Next run', 'التشغيل القادم'),
        cell: (row) => <Bdi>{formatTimestamp(row.next, locale)}</Bdi>,
      },
      {
        id: 'last',
        header: bi(locale, 'Last run', 'آخر تشغيل'),
        mobileRole: 'metric',
        cell: (row) => <Bdi>{formatTimestamp(row.last, locale)}</Bdi>,
      },
    ],
    [locale],
  )

  const rows = tasksData?.rows ?? []

  return (
    <div className="space-y-6">
      <PageHeader
        title={pageTitle}
        breadcrumbs={breadcrumbs}
        statusPill={<LiveReadState state={capabilityState} />}
        primaryAction={{
          label: bi(locale, 'Add root task', 'إضافة مهمة جذرية'),
          icon: <Plus className="size-4" />,
          onClick: openCreateDrawer,
          disabled: loading,
        }}
        secondaryActions={[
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
        <Tabs
          defaultValue="tasks"
          items={[
            {
              value: 'tasks',
              label: bi(locale, `Root tasks (${formatCount(rows.length, locale)})`, `المهام الجذرية (${formatCount(rows.length, locale)})`),
              content: (
                <DataTable
                  rows={[...rows]}
                  columns={taskColumns}
                  getRowId={(r) => r.id}
                  getRowLabel={(r) => r.name}
                  searchable
                  searchPlaceholder={bi(locale, 'Filter scheduled tasks…', 'تصفية المهام المجدولة…')}
                  searchMatcher={(r, q) =>
                    r.name.toLowerCase().includes(q)
                    || r.command.toLowerCase().includes(q)
                    || r.schedule.toLowerCase().includes(q)
                  }
                  emptyTitle={bi(locale, 'No scheduled root tasks', 'لا توجد مهام جذرية مجدولة')}
                  emptyDescription={bi(
                    locale,
                    'Create recurring system maintenance tasks managed by the host scheduler.',
                    'أنشئ مهام صيانة نظام متكررة يديرها مجدول الخادم.',
                  )}
                  emptyAction={
                    <Button variant="primary" onClick={openCreateDrawer}>
                      {bi(locale, 'Add root task', 'إضافة مهمة جذرية')}
                    </Button>
                  }
                />
              ),
            },
            {
              value: 'timers',
              label: bi(locale, 'System timers & cron.d', 'مؤقتات النظام و cron.d'),
              content: (
                <div className="space-y-6">
                  <DataTable
                    rows={[...(timersData?.timers.items ?? [])]}
                    columns={timerColumns}
                    getRowId={(r) => r.unit}
                    getRowLabel={(r) => r.unit}
                    searchable
                    emptyTitle={bi(locale, 'No host timers reported', 'لا توجد مؤقتات نظام مرصودة')}
                    emptyDescription={bi(
                      locale,
                      'Systemd timer visibility depends on host observation privileges.',
                      'تعتمد رؤية مؤقتات النظام على صلاحيات المراقبة على الخادم.',
                    )}
                  />
                  {timersData?.cronDirectory.items.length ? (
                    <Card>
                      <CardHeader title={bi(locale, 'Host cron directory entries', 'ملفات مجلد cron على الخادم')} />
                      <CardBody>
                        <div className="flex flex-wrap gap-2">
                          {timersData.cronDirectory.items.map((item) => (
                            <StatusBadge
                              key={`${item.kind}:${item.name}`}
                              tone="neutral"
                              label={`${item.kind}: ${item.name}`}
                            />
                          ))}
                        </div>
                      </CardBody>
                    </Card>
                  ) : null}
                </div>
              ),
            },
            {
              value: 'maintenance',
              label: bi(locale, 'Maintenance schedule', 'جدول الصيانة'),
              content: (
                <Card>
                  <CardHeader
                    title={bi(locale, 'Automatic updater schedule', 'جدول التحديث التلقائي')}
                    subtitle={bi(
                      locale,
                      'Configure when daily xPanel package and security maintenance runs.',
                      'حدد وقت تشغيل التحديث اليومي وصيانة الأمان للوحة.',
                    )}
                  />
                  <CardBody className="space-y-6">
                    <CronBuilder value={updaterCron} onChange={setUpdaterCron} />
                    {maintData?.backup ? (
                      <div className="flex items-center justify-between text-[14px] border-t border-border-1 pt-4">
                        <span className="text-text-2">{bi(locale, 'Backup schedule (configured in Backups)', 'جدول النسخ الاحتياطي')}</span>
                        <span className="font-mono"><Bdi>{maintData.backup}</Bdi></span>
                      </div>
                    ) : null}
                  </CardBody>
                  <CardFooter>
                    <Button
                      variant="primary"
                      leadingIcon={<Save className="size-4" />}
                      loading={savingMaint}
                      disabled={!maintData}
                      onClick={() => void handleSaveMaintenance()}
                    >
                      {bi(locale, 'Save maintenance schedule', 'حفظ جدول الصيانة')}
                    </Button>
                  </CardFooter>
                </Card>
              ),
            },
          ]}
        />
      )}

      <Drawer
        open={drawerOpen}
        onOpenChange={setDrawerOpen}
        title={editingTask
          ? bi(locale, 'Edit scheduled task', 'تعديل المهمة المجدولة')
          : bi(locale, 'New root scheduled task', 'مهمة جذرية مجدولة جديدة')}
        footer={
          <div className="flex items-center justify-end gap-2">
            <Button variant="ghost" onClick={() => setDrawerOpen(false)}>{t('common.cancel')}</Button>
            <Button variant="primary" loading={savingTask} onClick={() => void handleSaveTask()}>
              {t('common.save')}
            </Button>
          </div>
        }
      >
        <div className="ds-form">
          <Field label={bi(locale, 'Task name', 'اسم المهمة')} required>
            {({ id }) => (
              <Input
                id={id}
                value={taskName}
                onChange={(e) => setTaskName(e.target.value)}
                placeholder={bi(locale, 'Nightly log cleanup', 'تنظيف السجلات الليلي')}
              />
            )}
          </Field>

          <Field label={bi(locale, 'Command', 'الأمر')} required>
            {({ id }) => (
              <Input
                id={id}
                technicalLtr
                value={taskCommand}
                onChange={(e) => setTaskCommand(e.target.value)}
                placeholder="/usr/local/bin/cleanup.sh"
              />
            )}
          </Field>

          <div className="space-y-2">
            <div className="flex items-center gap-2 text-[14px] font-medium">
              <Clock className="size-4" />
              <span>{bi(locale, 'Cron expression', 'تعبير الجدولة')}</span>
            </div>
            <CronBuilder value={taskSchedule} onChange={setTaskSchedule} />
          </div>

          <Field label={bi(locale, 'Notes (optional)', 'ملاحظات (اختياري)')}>
            {({ id }) => (
              <Input
                id={id}
                value={taskComment}
                onChange={(e) => setTaskComment(e.target.value)}
              />
            )}
          </Field>

          <Switch
            checked={taskEnabled}
            onCheckedChange={setTaskEnabled}
            label={bi(locale, 'Task enabled', 'تفعيل المهمة')}
            description={bi(locale, 'Disable to pause execution without deleting the task.', 'عطّلها لإيقاف التشغيل مؤقتاً دون حذفها.')}
          />
        </div>
      </Drawer>

      <Dialog
        open={logDialog !== null}
        onOpenChange={(open) => {
          if (!open) setLogDialog(null)
        }}
        title={logDialog ? `${logDialog.task.name} — ${bi(locale, 'Execution log', 'سجل التنفيذ')}` : ''}
        footer={
          <div className="flex items-center justify-between w-full gap-2">
            <Button variant="ghost" onClick={() => void handleClearLog()}>
              {bi(locale, 'Clear log', 'مسح السجل')}
            </Button>
            <Button variant="secondary" onClick={() => setLogDialog(null)}>
              {t('common.close')}
            </Button>
          </div>
        }
      >
        {logDialog?.loading ? (
          <Skeleton heightClass="h-40" />
        ) : (
          <pre dir="ltr" className="ds-code text-[12px] max-h-[360px] overflow-auto whitespace-pre-wrap">
            {logDialog?.content || bi(locale, 'No recorded output yet.', 'لا توجد مخرجات مسجلة بعد.')}
          </pre>
        )}
      </Dialog>

      <ConfirmDialog
        open={deleteTarget !== null}
        onOpenChange={(open) => {
          if (!open) setDeleteTarget(null)
        }}
        title={bi(locale, 'Delete scheduled task', 'حذف المهمة المجدولة')}
        description={bi(
          locale,
          `Remove "${deleteTarget?.name ?? ''}" from the host root task schedule?`,
          `هل تريد إزالة "${deleteTarget?.name ?? ''}" من جدول المهام الجذرية؟`,
        )}
        confirmLabel={t('common.delete')}
        destructive
        onConfirm={handleDeleteTask}
      />
    </div>
  )
}
