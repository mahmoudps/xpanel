import { ArrowDown, ArrowUp, Pause, Play, Plus, Trash2 } from 'lucide-react'
import { useState } from 'react'
import {
  ActionMenu,
  Bdi,
  Button,
  ConfirmDialog,
  DataTable,
  Drawer,
  ErrorState,
  Skeleton,
  StatusBadge,
  useToast,
} from '../../../components/index.ts'
import { apiDelete, apiGet, apiPatch, apiPost } from '../../../lib/api-client.ts'
import { useI18n } from '../../../lib/i18n.tsx'
import { useLiveResource } from '../../../lib/live-resource.ts'
import type { LocaleCode } from '../../../lib/types.ts'
import { RecordInput, type RecordField, type RecordValues } from './RecordList.tsx'
import { bi, extractErrorInfo, formatTimestamp } from './shared.tsx'

interface Hook {
  readonly id: string
  readonly point: string
  readonly stage: 'pre' | 'post'
  readonly executable: string
  readonly args: readonly string[]
  readonly timeoutSeconds: number
  readonly enabled: boolean
  readonly blocking: boolean
  readonly description: string
}

interface HookRun {
  readonly at: string
  readonly outcome: 'ok' | 'failed' | 'timeout' | 'refused'
  readonly output: string
}

interface HooksView {
  readonly state: 'saved' | 'invalid'
  readonly revision: string
  readonly directory: string
  readonly hooks: readonly Hook[]
  readonly points: readonly { readonly point: string; readonly stages: readonly string[] }[]
  readonly observation: readonly { readonly id: string; readonly state: string; readonly runs: readonly HookRun[] }[] | null
}

const ENDPOINT = '/api/server/hooks'

const POINTS: Readonly<Record<string, readonly [string, string]>> = {
  'account.create': ['Account created', 'إنشاء حساب'],
  'account.suspend': ['Account suspended', 'تعليق حساب'],
  'account.unsuspend': ['Account unsuspended', 'إلغاء تعليق حساب'],
  'account.trash': ['Account moved to the trash', 'نقل حساب إلى المهملات'],
  'account.restore': ['Account restored', 'استعادة حساب'],
  'account.terminate': ['Account removed for good', 'حذف حساب نهائيًا'],
  'service.restart': ['Service restarted from the panel', 'إعادة تشغيل خدمة من اللوحة'],
  'service.failure': ['Service failed', 'تعطّل خدمة'],
  'service.recovery': ['Service recovered', 'عودة خدمة'],
}

const pointLabel = (point: string, locale: LocaleCode) => {
  const names = POINTS[point]
  return names ? bi(locale, names[0], names[1]) : point
}

const stageLabel = (stage: string, locale: LocaleCode) =>
  stage === 'pre' ? bi(locale, 'Before', 'قبله') : bi(locale, 'After', 'بعده')

function outcomeLabel(outcome: HookRun['outcome'], locale: LocaleCode): string {
  switch (outcome) {
    case 'ok': return bi(locale, 'Finished', 'انتهى بنجاح')
    case 'timeout': return bi(locale, 'Stopped at its time limit', 'أُوقف عند انتهاء مهلته')
    case 'refused': return bi(locale, 'Not run', 'لم يُشغَّل')
    default: return bi(locale, 'Failed', 'فشل')
  }
}

/** Programs of the server owner that run when an account or a service changes. */
export function LifecycleHooks() {
  const { locale, t } = useI18n()
  const { pushToast } = useToast()
  const { data, error, reload } = useLiveResource(
    (signal) => apiGet<HooksView>(ENDPOINT, { signal }),
    { deps: [locale] },
  )
  const [form, setForm] = useState<{ values: RecordValues; revision: string } | null>(null)
  const [saving, setSaving] = useState(false)
  const [refused, setRefused] = useState<string | null>(null)
  const [removing, setRemoving] = useState<Hook | null>(null)
  const [clearing, setClearing] = useState(false)

  if (!data) {
    return error
      ? <ErrorState message={extractErrorInfo(error, locale).message} onRetry={() => void reload()} />
      : <Skeleton heightClass="h-60" />
  }

  const stages = (point: unknown) => data.points.find(row => row.point === point)?.stages ?? []
  const stageOf = (values: RecordValues) => {
    const allowed = stages(values.point)
    return allowed.includes(String(values.stage)) ? String(values.stage) : allowed[0] ?? 'post'
  }
  const fields: RecordField[] = [
    {
      id: 'point', kind: 'select', initial: data.points[0]?.point ?? '', label: bi(locale, 'Event', 'الحدث'),
      options: data.points.map(row => ({ value: row.point, label: pointLabel(row.point, locale) })),
    },
    {
      id: 'stage', kind: 'select', initial: 'post', label: bi(locale, 'Runs', 'يعمل'),
      options: stages(form?.values.point).map(stage => ({ value: stage, label: stageLabel(stage, locale) })),
    },
    {
      id: 'program', kind: 'technical', initial: '', required: true, label: bi(locale, 'Program file', 'ملف البرنامج'),
      hint: bi(locale, `A file in ${data.directory} that root owns and nobody else can change. It runs as the user nobody and reads the event as JSON from its standard input.`, `ملف في ${data.directory} يملكه root ولا يستطيع غيره تغييره. يعمل بالمستخدم nobody ويقرأ الحدث بصيغة JSON من دخله القياسي.`),
    },
    { id: 'args', kind: 'lines', initial: '', label: bi(locale, 'Arguments, one per line', 'الوسائط، واحد في كل سطر') },
    { id: 'timeoutSeconds', kind: 'number', initial: 10, min: 1, max: 60, label: bi(locale, 'Time limit (s)', 'المهلة (ث)') },
    {
      id: 'blocking', kind: 'switch', initial: false, when: (values) => stageOf(values) === 'pre',
      label: bi(locale, 'May stop the change', 'يمكنه إيقاف التغيير'),
      hint: bi(locale, 'The change does not happen when the program fails or takes too long.', 'لا يحدث التغيير إذا فشل البرنامج أو تجاوز المهلة.'),
    },
    { id: 'description', kind: 'text', initial: '', label: bi(locale, 'Remark', 'ملاحظة') },
  ]
  const shown = form ? fields.filter(field => field.when?.(form.values) ?? true) : []

  const open = () => {
    setRefused(null)
    setForm({ values: Object.fromEntries(fields.map(field => [field.id, field.initial])), revision: data.revision })
  }

  const save = async () => {
    if (!form) return
    setSaving(true)
    setRefused(null)
    const { values } = form
    const stage = stageOf(values)
    try {
      await apiPost(ENDPOINT, {
        point: values.point,
        stage,
        executable: `${data.directory}/${String(values.program).trim()}`,
        args: String(values.args).split('\n').filter(line => line !== ''),
        timeoutSeconds: Number(values.timeoutSeconds),
        blocking: stage === 'pre' && values.blocking === true,
        description: values.description,
        expectedRevision: form.revision,
      })
      setForm(null)
      pushToast({ tone: 'ok', title: bi(locale, 'Hook added', 'أُضيف الخطاف') })
      await reload()
    } catch (err) {
      setRefused(extractErrorInfo(err, locale).message)
    } finally {
      setSaving(false)
    }
  }

  const change = async (request: Promise<unknown>) => {
    try {
      await request
    } catch (err) {
      pushToast({ tone: 'bad', title: bi(locale, 'The hook was not changed', 'لم يتغيّر الخطاف'), description: extractErrorInfo(err, locale).message })
    }
    await reload()
  }

  const path = (hook: Hook) => `${ENDPOINT}/${encodeURIComponent(hook.id)}`
  const nameOf = (hook: Hook) => hook.executable.slice(data.directory.length + 1)
  const seen = (hook: Hook) => data.observation?.find(row => row.id === hook.id)
  const add = <Button variant="primary" leadingIcon={<Plus className="size-4" />} onClick={open}>{bi(locale, 'Add hook', 'إضافة خطاف')}</Button>

  return (
    <div className="space-y-4">
      {data.state === 'invalid' && (
        <ErrorState
          message={bi(locale, 'The saved hooks cannot be read. Account changes and service restarts stop until you repair the file on the server or delete the list.', 'تعذّرت قراءة الخطافات المحفوظة. تتوقف تغييرات الحسابات وإعادة تشغيل الخدمات حتى تصلح الملف على الخادم أو تحذف القائمة.')}
          action={<Button variant="danger" onClick={() => setClearing(true)}>{bi(locale, 'Delete the list', 'حذف القائمة')}</Button>}
        />
      )}
      <DataTable
        rows={data.hooks}
        getRowId={(row) => row.id}
        getRowLabel={nameOf}
        searchable
        toolbarExtra={data.hooks.length > 0 ? add : null}
        emptyTitle={bi(locale, 'No hooks', 'لا توجد خطافات')}
        emptyDescription={bi(locale, 'A hook runs your own program when an account or a service changes.', 'يشغّل الخطاف برنامجك عندما يتغيّر حساب أو خدمة.')}
        emptyAction={add}
        columns={[
          {
            id: 'program', header: bi(locale, 'Program', 'البرنامج'), mobileRole: 'primary',
            cell: (row) => (
              <div>
                <Bdi className="font-mono font-medium text-text">{nameOf(row)}</Bdi>
                {row.description && <div className="text-[12px] text-text-2">{row.description}</div>}
              </div>
            ),
          },
          {
            id: 'event', header: bi(locale, 'Event', 'الحدث'), mobileRole: 'secondary', sortValue: (row) => row.point,
            cell: (row) => (
              <div className="flex flex-wrap items-center gap-2">
                <span>{pointLabel(row.point, locale)} · {stageLabel(row.stage, locale)}</span>
                {row.blocking && <StatusBadge tone="info" label={bi(locale, 'May stop it', 'يمكنه إيقافه')} />}
              </div>
            ),
          },
          {
            id: 'state', header: bi(locale, 'Status', 'الحالة'), mobileRole: 'metric',
            cell: (row) => {
              const state = seen(row)?.state
              if (!row.enabled) return <StatusBadge tone="neutral" label={bi(locale, 'Paused', 'متوقف')} />
              if (!state) return <StatusBadge tone="neutral" label={bi(locale, 'Not checked', 'لم يُفحص')} />
              if (state === 'reviewed') return <StatusBadge tone="ok" label={bi(locale, 'Ready', 'جاهز')} />
              return <StatusBadge tone="bad" label={state === 'hook_executable_changed'
                ? bi(locale, 'File changed; add it again', 'تغيّر الملف؛ أضفه من جديد')
                : bi(locale, 'File missing or not safe', 'الملف مفقود أو غير آمن')} />
            },
          },
          {
            id: 'last', header: bi(locale, 'Last run', 'آخر تشغيل'),
            cell: (row) => {
              const run = seen(row)?.runs[0]
              if (!run) return <span className="text-muted">{bi(locale, 'Not run yet', 'لم يعمل بعد')}</span>
              return (
                <div className="grid gap-1" title={run.output}>
                  <StatusBadge tone={run.outcome === 'ok' ? 'ok' : 'bad'} label={outcomeLabel(run.outcome, locale)} />
                  <Bdi className="text-[12px] text-text-2">{formatTimestamp(run.at, locale)}</Bdi>
                </div>
              )
            },
          },
          {
            id: 'actions', header: t('common.actions'), align: 'end', mobileRole: 'actions',
            cell: (row) => {
              const peers = data.hooks.filter(hook => hook.point === row.point && hook.stage === row.stage)
              const at = peers.findIndex(hook => hook.id === row.id)
              const move = (direction: 'up' | 'down') =>
                void change(apiPost(`${path(row)}/move`, { direction, expectedRevision: data.revision }))
              return (
                <ActionMenu
                  label={`${t('common.actions')}: ${nameOf(row)}`}
                  items={[
                    {
                      id: 'switch',
                      label: row.enabled ? bi(locale, 'Pause', 'إيقاف مؤقت') : bi(locale, 'Resume', 'استئناف'),
                      icon: row.enabled ? <Pause className="size-4" /> : <Play className="size-4" />,
                      onSelect: () => void change(apiPatch(path(row), { enabled: !row.enabled, expectedRevision: data.revision })),
                    },
                    { id: 'up', label: bi(locale, 'Run earlier', 'تشغيله أبكر'), icon: <ArrowUp className="size-4" />, disabled: at <= 0, onSelect: () => move('up') },
                    { id: 'down', label: bi(locale, 'Run later', 'تشغيله لاحقًا'), icon: <ArrowDown className="size-4" />, disabled: at === peers.length - 1, onSelect: () => move('down') },
                    { id: 'delete', label: t('common.delete'), icon: <Trash2 className="size-4" />, destructive: true, onSelect: () => setRemoving(row) },
                  ]}
                />
              )
            },
          },
        ]}
      />

      <Drawer
        open={form !== null}
        onOpenChange={(next) => { if (!next) setForm(null) }}
        title={bi(locale, 'Add hook', 'إضافة خطاف')}
        footer={
          <div className="flex items-center justify-end gap-2">
            <Button variant="ghost" onClick={() => setForm(null)}>{t('common.cancel')}</Button>
            <Button variant="primary" loading={saving} disabled={!String(form?.values.program ?? '').trim()} onClick={() => void save()}>{t('common.save')}</Button>
          </div>
        }
      >
        {form && (
          <div className="ds-form">
            {refused && <ErrorState message={refused} />}
            {shown.map(field => (
              <RecordInput
                key={field.id}
                field={field}
                value={field.id === 'stage' ? stageOf(form.values) : form.values[field.id] ?? field.initial}
                onChange={(value) => setForm(current => current && { ...current, values: { ...current.values, [field.id]: value } })}
              />
            ))}
          </div>
        )}
      </Drawer>

      <ConfirmDialog
        reversible
        open={removing !== null}
        onOpenChange={(next) => { if (!next) setRemoving(null) }}
        title={bi(locale, 'Remove this hook?', 'إزالة هذا الخطاف؟')}
        description={bi(locale, 'The program no longer runs at this event. Its file stays on the server, and you can add the hook again.', 'لن يعمل البرنامج عند هذا الحدث. يبقى ملفه على الخادم ويمكنك إضافة الخطاف من جديد.')}
        targetLabel={removing ? nameOf(removing) : ''}
        confirmLabel={t('common.delete')}
        destructive
        onConfirm={async () => {
          if (!removing) return
          await apiDelete(path(removing), { expectedRevision: data.revision })
          await reload()
        }}
      />
      <ConfirmDialog
        reversible={false}
        open={clearing}
        onOpenChange={setClearing}
        title={bi(locale, 'Delete the saved hooks?', 'حذف الخطافات المحفوظة؟')}
        description={bi(locale, 'The unreadable list is replaced by an empty one. The program files stay on the server.', 'تحل قائمة فارغة محل القائمة غير المقروءة. تبقى ملفات البرامج على الخادم.')}
        targetLabel="hooks.json"
        confirmLabel={t('common.delete')}
        destructive
        onConfirm={async () => {
          await apiDelete(`${ENDPOINT}/unreadable`, {})
          await reload()
        }}
      />
    </div>
  )
}
