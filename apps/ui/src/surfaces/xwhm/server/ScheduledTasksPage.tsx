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
  DateCell,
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
  extractErrorInfo,
  formatTimestamp,
  usePageIdentity,
  type WorkspacePageProps,
} from './shared.tsx'
import { translate } from '../../../lib/i18n.tsx'
import './messages.ts'

interface TimersObservationResponse {
  readonly observedAt: string
  readonly timers: {
    readonly state: string
    readonly items: readonly {
      readonly unit: string
      readonly activates: string
      readonly next: string | null
      readonly last: string | null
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
        title: translate(locale, 'xwhmServer.scheduledTasks.maintenanceScheduleUpdated'),
      })
    } catch (err) {
      const parsed = extractErrorInfo(err, locale)
      pushToast({
        tone: parsed.unknownOutcome ? 'warn' : 'bad',
        title: translate(locale, 'xwhmServer.common.failedSaveSchedule'),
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
        header: translate(locale, 'xwhmServer.common.systemdUnit'),
        mobileRole: 'primary',
        sortValue: (row) => row.unit,
        cell: (row) => <span className="font-mono"><Bdi>{row.unit}</Bdi></span>,
      },
      {
        id: 'activates',
        header: translate(locale, 'xwhmServer.scheduledTasks.activates'),
        mobileRole: 'secondary',
        cell: (row) => <span className="font-mono text-[13px]"><Bdi>{row.activates}</Bdi></span>,
      },
      {
        id: 'next',
        header: translate(locale, 'xwhmServer.scheduledTasks.nextRun'),
        cell: (row) => <DateCell>{formatTimestamp(row.next, locale)}</DateCell>,
      },
      {
        id: 'last',
        header: translate(locale, 'xwhmServer.common.lastRun'),
        mobileRole: 'metric',
        cell: (row) => <DateCell>{formatTimestamp(row.last, locale)}</DateCell>,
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
          { value: 'tasks', label: translate(locale, 'xwhmServer.scheduledTasks.tasks'), content: <TaskList /> },
          { value: 'scripts', label: translate(locale, 'xwhmServer.scheduledTasks.scriptLibrary'), content: <ScriptList /> },
          { value: 'triggers', label: translate(locale, 'xwhmServer.scheduledTasks.triggers'), content: <TriggerList /> },
          { value: 'webhooks', label: translate(locale, 'xwhmServer.scheduledTasks.webhooks'), content: <WebhookList /> },
          {
            value: 'timers',
            label: translate(locale, 'xwhmServer.scheduledTasks.systemTimersCronD'),
            content: observed(
              <div className="space-y-6">
                <DataTable
                  rows={[...(timersData?.timers.items ?? [])]}
                  columns={timerColumns}
                  getRowId={(r) => r.unit}
                  getRowLabel={(r) => r.unit}
                  searchable
                  emptyTitle={translate(locale, 'xwhmServer.scheduledTasks.noHostTimersReported')}
                  emptyDescription={translate(locale, 'xwhmServer.scheduledTasks.systemdTimerVisibilityDependsHost')}
                />
                {timersData?.cronDirectory.items.length ? (
                  <Card>
                    <CardHeader title={translate(locale, 'xwhmServer.scheduledTasks.hostCronDirectoryEntries')} />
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
            label: translate(locale, 'xwhmServer.common.maintenanceSchedule'),
            content: observed(
              <Card>
                <CardHeader
                  title={translate(locale, 'xwhmServer.scheduledTasks.automaticUpdaterSchedule')}
                  subtitle={translate(locale, 'xwhmServer.scheduledTasks.whenAutomaticPanelUpdateMay')}
                />
                <CardBody className="space-y-6">
                  <LiveFormNotice form={maintForm} />
                  <CronBuilder value={updaterCron} onChange={setUpdaterCron} />
                  {maintData?.backup ? (
                    <div className="flex flex-wrap items-center gap-2 border-t border-line pt-4 text-[14px]">
                      <span className="text-text-2">{translate(locale, 'xwhmServer.scheduledTasks.backupScheduleConfiguredBackups')}</span>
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
                    {translate(locale, 'xwhmServer.scheduledTasks.saveMaintenanceSchedule')}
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
