import { KeyRound, Play } from 'lucide-react'
import { useState } from 'react'
import { Bdi, DateCell, Button, CodeBlock, Dialog, StatusBadge, type DataTableColumn } from '../../../components/index.ts'
import { translate, useI18n } from '../../../lib/i18n.tsx'
import type { LocaleCode } from '../../../lib/types.ts'
import { RecordList, runLabel, type RecordField, type RecordsView, type RecordValues, type TaskRun } from './RecordList.tsx'
import { formatTimestamp } from './shared.tsx'
import './messages.ts'

const TYPES = [
  ['command', 'xwhmServer.schedulerLists.types.command'],
  ['script', 'xwhmServer.schedulerLists.types.script'],
  ['site-backup', 'xwhmServer.schedulerLists.types.siteBackup'],
  ['database-backup', 'xwhmServer.schedulerLists.types.databaseBackup'],
  ['directory-backup', 'xwhmServer.schedulerLists.types.directoryBackup'],
  ['log-rotation', 'xwhmServer.schedulerLists.types.logRotation'],
  ['time-sync', 'xwhmServer.schedulerLists.types.timeSync'],
  ['memory-release', 'xwhmServer.schedulerLists.types.memoryRelease'],
  ['url', 'xwhmServer.schedulerLists.types.url'],
] as const

const CYCLES = [
  ['manual', 'xwhmServer.schedulerLists.cycles.manual'],
  ['seconds', 'xwhmServer.schedulerLists.cycles.seconds'],
  ['minutes', 'xwhmServer.schedulerLists.cycles.minutes'],
  ['hourly', 'xwhmServer.schedulerLists.cycles.hourly'],
  ['hours', 'xwhmServer.schedulerLists.cycles.hours'],
  ['daily', 'xwhmServer.schedulerLists.cycles.daily'],
  ['days', 'xwhmServer.schedulerLists.cycles.days'],
  ['weekly', 'xwhmServer.schedulerLists.cycles.weekly'],
  ['monthly', 'xwhmServer.schedulerLists.cycles.monthly'],
] as const

const WEEKDAYS = [
  ['0', 'xwhmServer.schedulerLists.weekdays.n0'], ['1', 'xwhmServer.schedulerLists.weekdays.n1'], ['2', 'xwhmServer.schedulerLists.weekdays.n2'], ['3', 'xwhmServer.schedulerLists.weekdays.n3'],
  ['4', 'xwhmServer.schedulerLists.weekdays.n4'], ['5', 'xwhmServer.schedulerLists.weekdays.n5'], ['6', 'xwhmServer.schedulerLists.weekdays.n6'],
] as const

const MATCHES = [
  ['include', 'xwhmServer.schedulerLists.matches.include'],
  ['exclude', 'xwhmServer.schedulerLists.matches.exclude'],
  ['equal', 'xwhmServer.schedulerLists.matches.equal'],
  ['not-equal', 'xwhmServer.schedulerLists.matches.notEqual'],
] as const

type Choice = readonly (readonly [string, string])[]

interface Named {
  readonly id: string
  readonly name: string
}

interface Task extends Named {
  readonly type: string
  readonly cycle: string
  readonly every: number
  readonly minute: number
  readonly hour: number
  readonly weekday: number
  readonly day: number
  readonly enabled: boolean
  readonly remark: string
}

interface Script extends Named {
  readonly language: string
  readonly remark: string
}

interface Trigger extends Named {
  readonly taskId: string
  readonly match: string
  readonly value: string
  readonly targetId: string
}

interface Webhook extends Named {
  readonly scriptId: string
  readonly createdAt: string
}

interface SchedulerView<Row> extends RecordsView<Row> {
  readonly runs: Readonly<Record<string, TaskRun>>
  readonly tasks: readonly Named[]
  readonly scripts: readonly Named[]
}

const options = (choice: Choice, locale: LocaleCode) =>
  choice.map(([value, key]) => ({ value, label: translate(locale, key) }))

const labelOf = (choice: Choice, value: string, locale: LocaleCode) => {
  const found = choice.find(([id]) => id === value)
  return found ? translate(locale, found[1]) : value
}

const named = (rows: readonly Named[]) => rows.map(row => ({ value: row.id, label: row.name }))
const nameIn = (rows: readonly Named[], id: string) => rows.find(row => row.id === id)?.name ?? '—'

const nameField = (locale: LocaleCode): RecordField =>
  ({ id: 'name', kind: 'text', label: translate(locale, 'xwhmServer.common.name'), initial: '', required: true })

const remarkField = (locale: LocaleCode): RecordField =>
  ({ id: 'remark', kind: 'text', label: translate(locale, 'xwhmServer.common.remark'), initial: '' })

const two = (value: number) => String(value).padStart(2, '0')

/** When a task runs, in words; the server's timers use UTC. */
function scheduleText(task: Task, locale: LocaleCode): string {
  const clock = translate(locale, 'xwhmServer.schedulerLists.clock', { time: `${two(task.hour)}:${two(task.minute)}` })
  switch (task.cycle) {
    case 'seconds': return translate(locale, 'xwhmServer.schedulerLists.everyEveryS', { every: task.every })
    case 'minutes': return translate(locale, 'xwhmServer.schedulerLists.everyEveryMin', { every: task.every })
    case 'hourly': return translate(locale, 'xwhmServer.schedulerLists.everyHourTwo', { two: two(task.minute) })
    case 'hours': return translate(locale, 'xwhmServer.schedulerLists.everyEveryHTwo', { every: task.every, two: two(task.minute) })
    case 'daily': return translate(locale, 'xwhmServer.schedulerLists.everyDayClock', { clock })
    case 'days': return translate(locale, 'xwhmServer.schedulerLists.everyEveryDaysClock', { every: task.every, clock })
    case 'weekly': return `${labelOf(WEEKDAYS, String(task.weekday), locale)} ${clock}`
    case 'monthly': return translate(locale, 'xwhmServer.schedulerLists.dayDayMonthClock', { day: task.day, clock })
    default: return labelOf(CYCLES, task.cycle, locale)
  }
}

function LastRun({ run }: { readonly run: TaskRun | undefined }) {
  const { locale } = useI18n()
  if (!run) return <span className="text-muted">{translate(locale, 'xwhmServer.schedulerLists.notRunYet')}</span>
  return (
    <div className="grid gap-1">
      <StatusBadge tone={run.result === 'ok' ? 'ok' : 'bad'} label={runLabel(run, locale)} />
      <Bdi className="text-[12px] text-text-2">{formatTimestamp(run.at, locale)}</Bdi>
    </div>
  )
}

function lastRunColumn<Row extends Named>(view: SchedulerView<Row>, locale: LocaleCode): DataTableColumn<Row> {
  return {
    id: 'last',
    header: translate(locale, 'xwhmServer.common.lastRun'),
    mobileRole: 'metric',
    cell: (row) => <LastRun run={view.runs[row.id]} />,
  }
}

const nameColumn = <Row extends Named & { readonly remark?: string }>(locale: LocaleCode): DataTableColumn<Row> => ({
  id: 'name',
  header: translate(locale, 'xwhmServer.common.name'),
  mobileRole: 'primary',
  sortValue: (row) => row.name,
  cell: (row) => (
    <div>
      <div className="font-medium text-text">{row.name}</div>
      {row.remark && <div className="text-[12px] text-text-2">{row.remark}</div>}
    </div>
  ),
})

const runAction = (locale: LocaleCode) => ({
  id: 'run',
  label: translate(locale, 'xwhmServer.schedulerLists.runNow'),
  icon: <Play className="size-4" />,
  done: translate(locale, 'xwhmServer.schedulerLists.started'),
})

const uses = (...cycles: readonly string[]) => (values: RecordValues) => cycles.includes(String(values.cycle))
const does = (...types: readonly string[]) => (values: RecordValues) => types.includes(String(values.type))

export function TaskList() {
  const { locale } = useI18n()
  const fields = (view: SchedulerView<Task>): RecordField[] => [
    nameField(locale),
    { id: 'type', kind: 'select', label: translate(locale, 'xwhmServer.schedulerLists.whatDoes'), initial: 'command', options: options(TYPES, locale) },
    {
      id: 'command', kind: 'lines', initial: '', required: true, when: does('command'),
      label: translate(locale, 'xwhmServer.common.command'),
      hint: translate(locale, 'xwhmServer.schedulerLists.fullPathProgramArgumentsUse'),
    },
    { id: 'scriptId', kind: 'select', initial: '', required: true, when: does('script'), label: translate(locale, 'xwhmServer.schedulerLists.script'), options: named(view.scripts) },
    { id: 'target', kind: 'technical', initial: '', required: true, when: does('url'), label: translate(locale, 'xwhmServer.schedulerLists.webAddress') },
    {
      id: 'target', kind: 'technical', initial: '', required: true, when: does('site-backup', 'database-backup', 'directory-backup'),
      label: translate(locale, 'xwhmServer.schedulerLists.whatBackUp'),
      hint: translate(locale, 'xwhmServer.schedulerLists.domainSiteNameDatabaseFull'),
    },
    { id: 'keep', kind: 'number', initial: 7, min: 1, max: 365, when: does('site-backup', 'database-backup', 'directory-backup'), label: translate(locale, 'xwhmServer.schedulerLists.copiesKeep') },
    { id: 'cycle', kind: 'select', label: translate(locale, 'xwhmServer.schedulerLists.when'), initial: 'daily', options: options(CYCLES, locale) },
    { id: 'every', kind: 'number', initial: 10, min: 1, max: 3600, when: uses('seconds', 'minutes', 'hours', 'days'), label: translate(locale, 'xwhmServer.schedulerLists.howManyBetweenRuns') },
    { id: 'weekday', kind: 'select', initial: 0, when: uses('weekly'), label: translate(locale, 'xwhmServer.schedulerLists.weekday'), options: options(WEEKDAYS, locale) },
    { id: 'day', kind: 'number', initial: 1, min: 1, max: 31, when: uses('monthly'), label: translate(locale, 'xwhmServer.schedulerLists.dayMonth') },
    { id: 'hour', kind: 'number', initial: 2, min: 0, max: 23, when: uses('daily', 'days', 'weekly', 'monthly'), label: translate(locale, 'xwhmServer.schedulerLists.hourUtc') },
    { id: 'minute', kind: 'number', initial: 0, min: 0, max: 59, when: uses('hourly', 'hours', 'daily', 'days', 'weekly', 'monthly'), label: translate(locale, 'xwhmServer.schedulerLists.minute') },
    { id: 'enabled', kind: 'switch', initial: true, label: translate(locale, 'xwhmServer.schedulerLists.runSchedule') },
    { id: 'alert', kind: 'switch', initial: false, label: translate(locale, 'xwhmServer.schedulerLists.emailAdministratorWhenFails') },
    remarkField(locale),
  ]
  return (
    <RecordList<Task, SchedulerView<Task>>
      endpoint="/api/server/host-tools/tasks"
      nameOf={(row) => row.name}
      fields={fields}
      columns={(view) => [
        nameColumn<Task>(locale),
        {
          id: 'type', header: translate(locale, 'xwhmServer.schedulerLists.whatDoes'), sortValue: (row) => row.type,
          cell: (row) => labelOf(TYPES, row.type, locale),
        },
        {
          id: 'schedule', header: translate(locale, 'xwhmServer.schedulerLists.when'), mobileRole: 'secondary',
          cell: (row) => (
            <div className="grid gap-1">
              <span>{scheduleText(row, locale)}</span>
              {!row.enabled && <StatusBadge tone="neutral" label={translate(locale, 'xwhmServer.schedulerLists.paused')} />}
            </div>
          ),
        },
        lastRunColumn(view, locale),
      ]}
      actions={[runAction(locale)]}
      log="clear"
      addLabel={translate(locale, 'xwhmServer.schedulerLists.addTask')}
      emptyTitle={translate(locale, 'xwhmServer.schedulerLists.noScheduledTasks')}
      emptyDescription={translate(locale, 'xwhmServer.schedulerLists.taskRunsRootScheduleHand')}
      removeDescription={translate(locale, 'xwhmServer.schedulerLists.taskStopsRunningBackupsAlready')}
    />
  )
}

export function ScriptList() {
  const { locale } = useI18n()
  return (
    <RecordList<Script, SchedulerView<Script>>
      endpoint="/api/server/host-tools/scripts"
      nameOf={(row) => row.name}
      fields={() => [
        nameField(locale),
        {
          id: 'language', kind: 'select', initial: 'bash', label: translate(locale, 'xwhmServer.schedulerLists.language'),
          options: [{ value: 'bash', label: 'Bash', technical: true }, { value: 'python', label: 'Python 3', technical: true }],
        },
        { id: 'content', kind: 'lines', initial: '', required: true, label: translate(locale, 'xwhmServer.schedulerLists.script') },
        { id: 'args', kind: 'technical', initial: '', label: translate(locale, 'xwhmServer.schedulerLists.arguments') },
        {
          id: 'returns', kind: 'select', initial: 'string', label: translate(locale, 'xwhmServer.schedulerLists.lastOutputLine'),
          hint: translate(locale, 'xwhmServer.schedulerLists.runWhoseLastLineAnother'),
          options: [
            { value: 'string', label: translate(locale, 'xwhmServer.schedulerLists.anyText') },
            { value: 'integer', label: translate(locale, 'xwhmServer.schedulerLists.wholeNumber') },
            { value: 'float', label: translate(locale, 'xwhmServer.schedulerLists.number') },
          ],
        },
        remarkField(locale),
      ]}
      columns={(view) => [
        nameColumn<Script>(locale),
        { id: 'language', header: translate(locale, 'xwhmServer.schedulerLists.language'), mobileRole: 'secondary', cell: (row) => <Bdi>{row.language === 'python' ? 'Python 3' : 'Bash'}</Bdi> },
        lastRunColumn(view, locale),
      ]}
      actions={[runAction(locale)]}
      log="clear"
      addLabel={translate(locale, 'xwhmServer.schedulerLists.addScript')}
      emptyTitle={translate(locale, 'xwhmServer.schedulerLists.scriptLibraryEmpty')}
      emptyDescription={translate(locale, 'xwhmServer.schedulerLists.tasksWebhooksRunScriptsLibrary')}
      removeDescription={translate(locale, 'xwhmServer.schedulerLists.scriptDeletedCannotUndoneScript')}
    />
  )
}

export function TriggerList() {
  const { locale } = useI18n()
  return (
    <RecordList<Trigger, SchedulerView<Trigger>>
      endpoint="/api/server/host-tools/triggers"
      nameOf={(row) => row.name}
      fields={(view) => [
        nameField(locale),
        { id: 'taskId', kind: 'select', initial: '', required: true, label: translate(locale, 'xwhmServer.schedulerLists.afterTask'), options: named(view.tasks) },
        { id: 'match', kind: 'select', initial: 'include', label: translate(locale, 'xwhmServer.schedulerLists.whenOutput'), options: options(MATCHES, locale) },
        { id: 'value', kind: 'technical', initial: '', required: true, label: translate(locale, 'xwhmServer.schedulerLists.text') },
        { id: 'targetId', kind: 'select', initial: '', required: true, label: translate(locale, 'xwhmServer.schedulerLists.runTask'), options: named(view.tasks) },
        remarkField(locale),
      ]}
      columns={(view) => [
        nameColumn<Trigger>(locale),
        {
          id: 'condition', header: translate(locale, 'xwhmServer.schedulerLists.condition'), mobileRole: 'secondary',
          cell: (row) => (
            <span>{nameIn(view.tasks, row.taskId)} {labelOf(MATCHES, row.match, locale)} <Bdi className="font-mono">{row.value}</Bdi></span>
          ),
        },
        { id: 'target', header: translate(locale, 'xwhmServer.schedulerLists.runs'), mobileRole: 'metric', cell: (row) => nameIn(view.tasks, row.targetId) },
      ]}
      log="read"
      addLabel={translate(locale, 'xwhmServer.schedulerLists.addTrigger')}
      emptyTitle={translate(locale, 'xwhmServer.schedulerLists.noTriggers')}
      emptyDescription={translate(locale, 'xwhmServer.schedulerLists.triggerRunsOneTaskAfter')}
      removeDescription={translate(locale, 'xwhmServer.schedulerLists.bothTasksStayOnlyLink')}
    />
  )
}

export function WebhookList() {
  const { locale, t } = useI18n()
  const [issued, setIssued] = useState<{ key: string; address: string } | null>(null)
  const reveal = (answer: unknown) => {
    const { id, key, panelHost, panelPort } = (answer ?? {}) as { id?: string; key?: string; panelHost?: string | null; panelPort?: number }
    // The account panel answers it, on its own name and port.
    if (id && key && panelPort) setIssued({ key, address: `https://${panelHost ?? window.location.hostname}:${panelPort}/hook/${id}` })
  }
  return (
    <>
      <RecordList<Webhook, SchedulerView<Webhook>>
        endpoint="/api/server/host-tools/hooks"
        nameOf={(row) => row.name}
        fixed
        fields={(view) => [
          nameField(locale),
          { id: 'scriptId', kind: 'select', initial: '', required: true, label: translate(locale, 'xwhmServer.schedulerLists.scriptRun'), options: named(view.scripts) },
        ]}
        columns={(view) => [
          nameColumn<Webhook>(locale),
          { id: 'script', header: translate(locale, 'xwhmServer.schedulerLists.script'), mobileRole: 'secondary', cell: (row) => nameIn(view.scripts, row.scriptId) },
          { id: 'created', header: translate(locale, 'xwhmServer.schedulerLists.added'), cell: (row) => <DateCell>{formatTimestamp(row.createdAt, locale)}</DateCell> },
          lastRunColumn(view, locale),
        ]}
        actions={[{
          id: 'rotate',
          label: translate(locale, 'xwhmServer.schedulerLists.issueNewKey'),
          icon: <KeyRound className="size-4" />,
          done: translate(locale, 'xwhmServer.schedulerLists.formerKeyNoLongerWorks'),
        }]}
        log="read"
        onAnswer={reveal}
        addLabel={translate(locale, 'xwhmServer.schedulerLists.addWebhook')}
        emptyTitle={translate(locale, 'xwhmServer.schedulerLists.noWebhooks')}
        emptyDescription={translate(locale, 'xwhmServer.schedulerLists.anotherSystemCallsWebhookKey')}
        removeDescription={translate(locale, 'xwhmServer.schedulerLists.addressKeyStopWorkingOnce')}
      />
      <Dialog
        open={issued !== null}
        onOpenChange={(open) => { if (!open) setIssued(null) }}
        title={translate(locale, 'xwhmServer.schedulerLists.copyKeyNow')}
        description={translate(locale, 'xwhmServer.schedulerLists.serverKeepsOnlyDigestKey')}
        footer={<Button variant="primary" onClick={() => setIssued(null)}>{t('common.close')}</Button>}
      >
        <CodeBlock title={translate(locale, 'xwhmServer.schedulerLists.call')} language="bash" code={`curl -X POST -H 'X-Hook-Key: ${issued?.key ?? ''}' ${issued?.address ?? ''}`} />
      </Dialog>
    </>
  )
}
