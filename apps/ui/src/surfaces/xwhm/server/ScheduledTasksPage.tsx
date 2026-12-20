import { RefreshCw, Save } from 'lucide-react'
import { useMemo, useState, type ReactNode } from 'react'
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
  LiveFormNotice,
  LiveReadState,
  PageHeader,
  Skeleton,
  StatusBadge,
  Tabs,
  useToast,
  type DataTableColumn,
} from '../../../components/index.ts'
import { apiGet, apiPut } from '../../../lib/api-client.ts'
import { useLiveForm, useLiveResource } from '../../../lib/live-resource.ts'
import { ScriptList, TaskList, TriggerList, WebhookList } from './SchedulerLists.tsx'
import {
  bi,
  extractErrorInfo,
  formatTimestamp,
  usePageIdentity,
  type WorkspacePageProps,
} from './shared.tsx'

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

  const { data, loading, error: loadError, reload: loadAll } = useLiveResource(async (signal) => {
    const [timersData, maintData] = await Promise.all([
      apiGet<TimersObservationResponse>('/api/server/server-observation/timers', { signal }),
      apiGet<MaintenanceScheduleResponse>('/api/server/maintenance-schedule', { signal }),
    ])
    return { timersData, maintData }
  })
  const timersData = data?.timersData ?? null
  const maintData = data?.maintData ?? null
  const error = loadError ? extractErrorInfo(loadError, locale) : null

  const savedMaint = useMemo(
    () => (maintData ? { updaterCron: maintData.updater || '30 3 * * *', revision: maintData.revision } : null),
    [maintData],
  )
  const maintForm = useLiveForm(savedMaint, { updaterCron: '30 3 * * *', revision: '' })
  const { updaterCron } = maintForm.values
  const setUpdaterCron = (value: string) => maintForm.set('updaterCron', value)
  const [savingMaint, setSavingMaint] = useState(false)

  const handleSaveMaintenance = async () => {
    if (!maintData) return
    setSavingMaint(true)
    try {
      await apiPut<MaintenanceScheduleResponse>('/api/server/maintenance-schedule', {
        updater: updaterCron.trim(),
        expectedRevision: maintForm.values.revision,
      })
      maintForm.markSaved()
      await loadAll()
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

  // The saved lists load by themselves; only these two tabs wait for the host's answer.
  const observed = (content: ReactNode) => loading
    ? <Skeleton heightClass="h-60" />
    : error
      ? <ErrorState message={error.message} unknownOutcome={error.unknownOutcome} onRetry={() => void loadAll()} />
      : content

  return (
    <div className="space-y-6">
      <PageHeader
        title={pageTitle}
        breadcrumbs={breadcrumbs}
        statusPill={<LiveReadState state={capabilityState} />}
        secondaryActions={[
          {
            id: 'refresh',
            label: t('common.refresh'),
            icon: <RefreshCw className="size-4" />,
            onSelect: () => void loadAll(),
          },
        ]}
      />

      <Tabs
        defaultValue="tasks"
        items={[
          { value: 'tasks', label: bi(locale, 'Tasks', 'المهام'), content: <TaskList /> },
          { value: 'scripts', label: bi(locale, 'Script library', 'مكتبة السكربتات'), content: <ScriptList /> },
          { value: 'triggers', label: bi(locale, 'Triggers', 'المشغّلات'), content: <TriggerList /> },
          { value: 'webhooks', label: bi(locale, 'Webhooks', 'خطافات الويب'), content: <WebhookList /> },
          {
            value: 'timers',
            label: bi(locale, 'System timers & cron.d', 'مؤقتات النظام و cron.d'),
            content: observed(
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
            content: observed(
              <Card>
                <CardHeader
                  title={bi(locale, 'Automatic updater schedule', 'جدول التحديث التلقائي')}
                  subtitle={bi(
                    locale,
                    'When an automatic panel update may start, in UTC. Turn automatic updates on in Upgrade Panel.',
                    'الوقت الذي قد يبدأ فيه تحديث اللوحة التلقائي، بتوقيت UTC. فعّل التحديثات التلقائية من صفحة ترقية اللوحة.',
                  )}
                />
                <CardBody className="space-y-6">
                  <LiveFormNotice form={maintForm} />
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
    </div>
  )
}
