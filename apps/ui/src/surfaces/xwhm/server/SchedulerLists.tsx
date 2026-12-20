import { KeyRound, Play } from 'lucide-react'
import { useState } from 'react'
import { Bdi, Button, CodeBlock, Dialog, StatusBadge, type DataTableColumn } from '../../../components/index.ts'
import { useI18n } from '../../../lib/i18n.tsx'
import type { LocaleCode } from '../../../lib/types.ts'
import { RecordList, runLabel, type RecordField, type RecordsView, type RecordValues, type TaskRun } from './RecordList.tsx'
import { bi, formatTimestamp } from './shared.tsx'

const TYPES = [
  ['command', 'Run a command', 'تشغيل أمر'],
  ['script', 'Run a library script', 'تشغيل سكربت من المكتبة'],
  ['site-backup', 'Back up a site', 'نسخ موقع احتياطيًا'],
  ['database-backup', 'Back up a database', 'نسخ قاعدة بيانات احتياطيًا'],
  ['directory-backup', 'Back up a folder', 'نسخ مجلد احتياطيًا'],
  ['log-rotation', 'Rotate the logs', 'تدوير السجلات'],
  ['time-sync', 'Synchronize the clock', 'مزامنة الساعة'],
  ['memory-release', 'Release cached memory', 'تحرير الذاكرة المخبأة'],
  ['url', 'Call a web address', 'استدعاء عنوان ويب'],
] as const

const CYCLES = [
  ['manual', 'Only by hand or a trigger', 'يدويًا أو بمشغّل فقط'],
  ['seconds', 'Every few seconds', 'كل عدد من الثواني'],
  ['minutes', 'Every few minutes', 'كل عدد من الدقائق'],
  ['hourly', 'Every hour', 'كل ساعة'],
  ['hours', 'Every few hours', 'كل عدد من الساعات'],
  ['daily', 'Every day', 'كل يوم'],
  ['days', 'Every few days', 'كل عدد من الأيام'],
  ['weekly', 'Every week', 'كل أسبوع'],
  ['monthly', 'Every month', 'كل شهر'],
] as const

const WEEKDAYS = [
  ['0', 'Sunday', 'الأحد'], ['1', 'Monday', 'الاثنين'], ['2', 'Tuesday', 'الثلاثاء'], ['3', 'Wednesday', 'الأربعاء'],
  ['4', 'Thursday', 'الخميس'], ['5', 'Friday', 'الجمعة'], ['6', 'Saturday', 'السبت'],
] as const

const MATCHES = [
  ['include', 'contains', 'تحتوي'],
  ['exclude', 'does not contain', 'لا تحتوي'],
  ['equal', 'is exactly', 'تساوي تمامًا'],
  ['not-equal', 'is not', 'لا تساوي'],
] as const

type Choice = readonly (readonly [string, string, string])[]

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
  choice.map(([value, en, ar]) => ({ value, label: bi(locale, en, ar) }))

const labelOf = (choice: Choice, value: string, locale: LocaleCode) => {
  const found = choice.find(([id]) => id === value)
  return found ? bi(locale, found[1], found[2]) : value
}

const named = (rows: readonly Named[]) => rows.map(row => ({ value: row.id, label: row.name }))
const nameIn = (rows: readonly Named[], id: string) => rows.find(row => row.id === id)?.name ?? '—'

const nameField = (locale: LocaleCode): RecordField =>
  ({ id: 'name', kind: 'text', label: bi(locale, 'Name', 'الاسم'), initial: '', required: true })

const remarkField = (locale: LocaleCode): RecordField =>
  ({ id: 'remark', kind: 'text', label: bi(locale, 'Remark', 'ملاحظة'), initial: '' })

const two = (value: number) => String(value).padStart(2, '0')

/** When a task runs, in words; the server's timers use UTC. */
function scheduleText(task: Task, locale: LocaleCode): string {
  const clock = `${two(task.hour)}:${two(task.minute)} UTC`
  switch (task.cycle) {
    case 'seconds': return bi(locale, `Every ${task.every} s`, `كل ${task.every} ث`)
    case 'minutes': return bi(locale, `Every ${task.every} min`, `كل ${task.every} د`)
    case 'hourly': return bi(locale, `Every hour at :${two(task.minute)}`, `كل ساعة عند الدقيقة ${two(task.minute)}`)
    case 'hours': return bi(locale, `Every ${task.every} h at :${two(task.minute)}`, `كل ${task.every} س عند الدقيقة ${two(task.minute)}`)
    case 'daily': return bi(locale, `Every day at ${clock}`, `كل يوم ${clock}`)
    case 'days': return bi(locale, `Every ${task.every} days at ${clock}`, `كل ${task.every} أيام ${clock}`)
    case 'weekly': return `${labelOf(WEEKDAYS, String(task.weekday), locale)} ${clock}`
    case 'monthly': return bi(locale, `Day ${task.day} of the month at ${clock}`, `اليوم ${task.day} من الشهر ${clock}`)
    default: return labelOf(CYCLES, task.cycle, locale)
  }
}

function LastRun({ run }: { readonly run: TaskRun | undefined }) {
  const { locale } = useI18n()
  if (!run) return <span className="text-muted">{bi(locale, 'Not run yet', 'لم تعمل بعد')}</span>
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
    header: bi(locale, 'Last run', 'آخر تشغيل'),
    mobileRole: 'metric',
    cell: (row) => <LastRun run={view.runs[row.id]} />,
  }
}

const nameColumn = <Row extends Named & { readonly remark?: string }>(locale: LocaleCode): DataTableColumn<Row> => ({
  id: 'name',
  header: bi(locale, 'Name', 'الاسم'),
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
  label: bi(locale, 'Run now', 'تشغيل الآن'),
  icon: <Play className="size-4" />,
  done: bi(locale, 'Started', 'بدأ التشغيل'),
})

const uses = (...cycles: readonly string[]) => (values: RecordValues) => cycles.includes(String(values.cycle))
const does = (...types: readonly string[]) => (values: RecordValues) => types.includes(String(values.type))

export function TaskList() {
  const { locale } = useI18n()
  const fields = (view: SchedulerView<Task>): RecordField[] => [
    nameField(locale),
    { id: 'type', kind: 'select', label: bi(locale, 'What it does', 'ماذا تفعل'), initial: 'command', options: options(TYPES, locale) },
    {
      id: 'command', kind: 'lines', initial: '', required: true, when: does('command'),
      label: bi(locale, 'Command', 'الأمر'),
      hint: bi(locale, 'The full path of a program with its arguments. Use a library script for pipes and redirections.', 'المسار الكامل للبرنامج مع وسائطه. استخدم سكربتًا من المكتبة للأنابيب وإعادة التوجيه.'),
    },
    { id: 'scriptId', kind: 'select', initial: '', required: true, when: does('script'), label: bi(locale, 'Script', 'السكربت'), options: named(view.scripts) },
    { id: 'target', kind: 'technical', initial: '', required: true, when: does('url'), label: bi(locale, 'Web address', 'عنوان الويب') },
    {
      id: 'target', kind: 'technical', initial: '', required: true, when: does('site-backup', 'database-backup', 'directory-backup'),
      label: bi(locale, 'What to back up', 'ما يُنسخ'),
      hint: bi(locale, 'The domain of the site, the name of the database, or the full path of the folder.', 'نطاق الموقع، أو اسم قاعدة البيانات، أو المسار الكامل للمجلد.'),
    },
    { id: 'keep', kind: 'number', initial: 7, min: 1, max: 365, when: does('site-backup', 'database-backup', 'directory-backup'), label: bi(locale, 'Copies to keep', 'عدد النسخ المحتفظ بها') },
    { id: 'cycle', kind: 'select', label: bi(locale, 'When', 'متى'), initial: 'daily', options: options(CYCLES, locale) },
    { id: 'every', kind: 'number', initial: 10, min: 1, max: 3600, when: uses('seconds', 'minutes', 'hours', 'days'), label: bi(locale, 'How many between runs', 'العدد بين مرتين') },
    { id: 'weekday', kind: 'select', initial: 0, when: uses('weekly'), label: bi(locale, 'Weekday', 'يوم الأسبوع'), options: options(WEEKDAYS, locale) },
    { id: 'day', kind: 'number', initial: 1, min: 1, max: 31, when: uses('monthly'), label: bi(locale, 'Day of the month', 'يوم الشهر') },
    { id: 'hour', kind: 'number', initial: 2, min: 0, max: 23, when: uses('daily', 'days', 'weekly', 'monthly'), label: bi(locale, 'Hour (UTC)', 'الساعة (UTC)') },
    { id: 'minute', kind: 'number', initial: 0, min: 0, max: 59, when: uses('hourly', 'hours', 'daily', 'days', 'weekly', 'monthly'), label: bi(locale, 'Minute', 'الدقيقة') },
    { id: 'enabled', kind: 'switch', initial: true, label: bi(locale, 'Run on schedule', 'التشغيل حسب الجدول') },
    { id: 'alert', kind: 'switch', initial: false, label: bi(locale, 'Email the administrator when it fails', 'مراسلة المدير عند الفشل') },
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
          id: 'type', header: bi(locale, 'What it does', 'ماذا تفعل'), sortValue: (row) => row.type,
          cell: (row) => labelOf(TYPES, row.type, locale),
        },
        {
          id: 'schedule', header: bi(locale, 'When', 'متى'), mobileRole: 'secondary',
          cell: (row) => (
            <div className="grid gap-1">
              <span>{scheduleText(row, locale)}</span>
              {!row.enabled && <StatusBadge tone="neutral" label={bi(locale, 'Paused', 'متوقفة')} />}
            </div>
          ),
        },
        lastRunColumn(view, locale),
      ]}
      actions={[runAction(locale)]}
      log="clear"
      addLabel={bi(locale, 'Add task', 'إضافة مهمة')}
      emptyTitle={bi(locale, 'No scheduled tasks', 'لا توجد مهام مجدولة')}
      emptyDescription={bi(locale, 'A task runs as root on a schedule, by hand, or after another task.', 'تعمل المهمة بالمستخدم root حسب جدول أو يدويًا أو بعد مهمة أخرى.')}
      removeDescription={bi(locale, 'The task stops running. Backups it already made stay on the server. This cannot be undone.', 'تتوقف المهمة عن العمل، وتبقى النسخ التي أنشأتها على الخادم. لا يمكن التراجع.')}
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
          id: 'language', kind: 'select', initial: 'bash', label: bi(locale, 'Language', 'اللغة'),
          options: [{ value: 'bash', label: 'Bash', technical: true }, { value: 'python', label: 'Python 3', technical: true }],
        },
        { id: 'content', kind: 'lines', initial: '', required: true, label: bi(locale, 'Script', 'السكربت') },
        { id: 'args', kind: 'technical', initial: '', label: bi(locale, 'Arguments', 'الوسائط') },
        {
          id: 'returns', kind: 'select', initial: 'string', label: bi(locale, 'Last output line is', 'آخر سطر من المخرجات'),
          hint: bi(locale, 'A run whose last line is of another type counts as failed.', 'يُعدّ التشغيل فاشلًا إذا كان آخر سطر من نوع آخر.'),
          options: [
            { value: 'string', label: bi(locale, 'Any text', 'أي نص') },
            { value: 'integer', label: bi(locale, 'A whole number', 'عدد صحيح') },
            { value: 'float', label: bi(locale, 'A number', 'عدد') },
          ],
        },
        remarkField(locale),
      ]}
      columns={(view) => [
        nameColumn<Script>(locale),
        { id: 'language', header: bi(locale, 'Language', 'اللغة'), mobileRole: 'secondary', cell: (row) => <Bdi>{row.language === 'python' ? 'Python 3' : 'Bash'}</Bdi> },
        lastRunColumn(view, locale),
      ]}
      actions={[runAction(locale)]}
      log="clear"
      addLabel={bi(locale, 'Add script', 'إضافة سكربت')}
      emptyTitle={bi(locale, 'The script library is empty', 'مكتبة السكربتات فارغة')}
      emptyDescription={bi(locale, 'Tasks and webhooks run scripts from this library as root.', 'تشغّل المهام وخطافات الويب سكربتات هذه المكتبة بالمستخدم root.')}
      removeDescription={bi(locale, 'The script is deleted and this cannot be undone. A script that a task or webhook uses is refused.', 'يُحذف السكربت ولا يمكن التراجع. تُرفض إزالة سكربت تستخدمه مهمة أو خطاف ويب.')}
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
        { id: 'taskId', kind: 'select', initial: '', required: true, label: bi(locale, 'After this task', 'بعد هذه المهمة'), options: named(view.tasks) },
        { id: 'match', kind: 'select', initial: 'include', label: bi(locale, 'When its output', 'عندما تكون مخرجاتها'), options: options(MATCHES, locale) },
        { id: 'value', kind: 'technical', initial: '', required: true, label: bi(locale, 'This text', 'هذا النص') },
        { id: 'targetId', kind: 'select', initial: '', required: true, label: bi(locale, 'Run this task', 'تُشغَّل هذه المهمة'), options: named(view.tasks) },
        remarkField(locale),
      ]}
      columns={(view) => [
        nameColumn<Trigger>(locale),
        {
          id: 'condition', header: bi(locale, 'Condition', 'الشرط'), mobileRole: 'secondary',
          cell: (row) => (
            <span>{nameIn(view.tasks, row.taskId)} {labelOf(MATCHES, row.match, locale)} <Bdi className="font-mono">{row.value}</Bdi></span>
          ),
        },
        { id: 'target', header: bi(locale, 'Runs', 'تُشغّل'), mobileRole: 'metric', cell: (row) => nameIn(view.tasks, row.targetId) },
      ]}
      log="read"
      addLabel={bi(locale, 'Add trigger', 'إضافة مشغّل')}
      emptyTitle={bi(locale, 'No triggers', 'لا توجد مشغّلات')}
      emptyDescription={bi(locale, 'A trigger runs one task after another when the output matches.', 'يشغّل المشغّل مهمة بعد أخرى عندما تطابق المخرجات الشرط.')}
      removeDescription={bi(locale, 'Both tasks stay; only the link between them is removed. You can link them again.', 'تبقى المهمتان، ويُزال الربط بينهما فقط. يمكنك ربطهما من جديد.')}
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
          { id: 'scriptId', kind: 'select', initial: '', required: true, label: bi(locale, 'Script to run', 'السكربت الذي يعمل'), options: named(view.scripts) },
        ]}
        columns={(view) => [
          nameColumn<Webhook>(locale),
          { id: 'script', header: bi(locale, 'Script', 'السكربت'), mobileRole: 'secondary', cell: (row) => nameIn(view.scripts, row.scriptId) },
          { id: 'created', header: bi(locale, 'Added', 'أُضيف'), cell: (row) => <Bdi>{formatTimestamp(row.createdAt, locale)}</Bdi> },
          lastRunColumn(view, locale),
        ]}
        actions={[{
          id: 'rotate',
          label: bi(locale, 'Issue a new key', 'إصدار مفتاح جديد'),
          icon: <KeyRound className="size-4" />,
          done: bi(locale, 'The former key no longer works', 'لم يعد المفتاح السابق يعمل'),
        }]}
        log="read"
        onAnswer={reveal}
        addLabel={bi(locale, 'Add webhook', 'إضافة خطاف ويب')}
        emptyTitle={bi(locale, 'No webhooks', 'لا توجد خطافات ويب')}
        emptyDescription={bi(locale, 'Another system calls a webhook with its key to run one library script.', 'يستدعي نظام آخر خطاف الويب بمفتاحه ليشغّل سكربتًا واحدًا من المكتبة.')}
        removeDescription={bi(locale, 'Its address and key stop working at once. This cannot be undone.', 'يتوقف عنوانه ومفتاحه عن العمل فورًا، ولا يمكن التراجع.')}
      />
      <Dialog
        open={issued !== null}
        onOpenChange={(open) => { if (!open) setIssued(null) }}
        title={bi(locale, 'Copy the key now', 'انسخ المفتاح الآن')}
        description={bi(locale, 'The server keeps only its digest, so the key is not shown again.', 'يحفظ الخادم بصمة المفتاح فقط، فلن يظهر المفتاح مرة أخرى.')}
        footer={<Button variant="primary" onClick={() => setIssued(null)}>{t('common.close')}</Button>}
      >
        <CodeBlock title={bi(locale, 'Call it', 'استدعاؤه')} language="sh" code={`curl -X POST -H 'X-Hook-Key: ${issued?.key ?? ''}' ${issued?.address ?? ''}`} />
      </Dialog>
    </>
  )
}
