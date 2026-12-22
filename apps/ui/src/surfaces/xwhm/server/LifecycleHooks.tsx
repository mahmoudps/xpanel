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
import { translate, useI18n } from '../../../lib/i18n.tsx'
import { useLiveResource } from '../../../lib/live-resource.ts'
import type { LocaleCode } from '../../../lib/types.ts'
import { RecordInput, type RecordField, type RecordValues } from './RecordList.tsx'
import { extractErrorInfo, formatTimestamp } from './shared.tsx'
import './messages.ts'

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

const POINTS: Readonly<Record<string, string>> = {
  'account.create': 'xwhmServer.lifecycleHooks.points.accountCreate',
  'account.suspend': 'xwhmServer.lifecycleHooks.points.accountSuspend',
  'account.unsuspend': 'xwhmServer.lifecycleHooks.points.accountUnsuspend',
  'account.trash': 'xwhmServer.lifecycleHooks.points.accountTrash',
  'account.restore': 'xwhmServer.lifecycleHooks.points.accountRestore',
  'account.terminate': 'xwhmServer.lifecycleHooks.points.accountTerminate',
  'service.restart': 'xwhmServer.lifecycleHooks.points.serviceRestart',
  'service.failure': 'xwhmServer.lifecycleHooks.points.serviceFailure',
  'service.recovery': 'xwhmServer.lifecycleHooks.points.serviceRecovery',
}

const pointLabel = (point: string, locale: LocaleCode) => {
  const key = POINTS[point]
  return key ? translate(locale, key) : point
}

const stageLabel = (stage: string, locale: LocaleCode) =>
  stage === 'pre' ? translate(locale, 'xwhmServer.lifecycleHooks.before') : translate(locale, 'xwhmServer.lifecycleHooks.after')

function outcomeLabel(outcome: HookRun['outcome'], locale: LocaleCode): string {
  switch (outcome) {
    case 'ok': return translate(locale, 'xwhmServer.lifecycleHooks.finished')
    case 'timeout': return translate(locale, 'xwhmServer.lifecycleHooks.stoppedTimeLimit')
    case 'refused': return translate(locale, 'xwhmServer.common.notRun')
    default: return translate(locale, 'common.failed')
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
      id: 'point', kind: 'select', initial: data.points[0]?.point ?? '', label: translate(locale, 'xwhmServer.common.event'),
      options: data.points.map(row => ({ value: row.point, label: pointLabel(row.point, locale) })),
    },
    {
      id: 'stage', kind: 'select', initial: 'post', label: translate(locale, 'xwhmServer.lifecycleHooks.runs'),
      options: stages(form?.values.point).map(stage => ({ value: stage, label: stageLabel(stage, locale) })),
    },
    {
      id: 'program', kind: 'technical', initial: '', required: true, label: translate(locale, 'xwhmServer.lifecycleHooks.programFile'),
      hint: translate(locale, 'xwhmServer.lifecycleHooks.fileDirectoryRootOwnsNobody', { directory: data.directory }),
    },
    { id: 'args', kind: 'lines', initial: '', label: translate(locale, 'xwhmServer.lifecycleHooks.argumentsOnePerLine') },
    { id: 'timeoutSeconds', kind: 'number', initial: 10, min: 1, max: 60, label: translate(locale, 'xwhmServer.lifecycleHooks.timeLimitS') },
    {
      id: 'blocking', kind: 'switch', initial: false, when: (values) => stageOf(values) === 'pre',
      label: translate(locale, 'xwhmServer.lifecycleHooks.mayStopChange'),
      hint: translate(locale, 'xwhmServer.lifecycleHooks.changeDoesNotHappenWhen'),
    },
    { id: 'description', kind: 'text', initial: '', label: translate(locale, 'xwhmServer.common.remark') },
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
      pushToast({ tone: 'ok', title: translate(locale, 'xwhmServer.lifecycleHooks.hookAdded') })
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
      pushToast({ tone: 'bad', title: translate(locale, 'xwhmServer.lifecycleHooks.hookNotChanged'), description: extractErrorInfo(err, locale).message })
    }
    await reload()
  }

  const path = (hook: Hook) => `${ENDPOINT}/${encodeURIComponent(hook.id)}`
  const nameOf = (hook: Hook) => hook.executable.slice(data.directory.length + 1)
  const seen = (hook: Hook) => data.observation?.find(row => row.id === hook.id)
  const add = <Button variant="primary" leadingIcon={<Plus className="size-4" />} onClick={open}>{translate(locale, 'xwhmServer.lifecycleHooks.addHook')}</Button>

  return (
    <div className="space-y-4">
      {data.state === 'invalid' && (
        <ErrorState
          message={translate(locale, 'xwhmServer.lifecycleHooks.savedHooksCannotReadAccount')}
          action={<Button variant="danger" onClick={() => setClearing(true)}>{translate(locale, 'xwhmServer.lifecycleHooks.deleteList')}</Button>}
        />
      )}
      <DataTable
        rows={data.hooks}
        getRowId={(row) => row.id}
        getRowLabel={nameOf}
        searchable
        toolbarExtra={data.hooks.length > 0 ? add : null}
        emptyTitle={translate(locale, 'xwhmServer.lifecycleHooks.noHooks')}
        emptyDescription={translate(locale, 'xwhmServer.lifecycleHooks.hookRunsOwnProgramWhen')}
        emptyAction={add}
        columns={[
          {
            id: 'program', header: translate(locale, 'xwhmServer.lifecycleHooks.program'), mobileRole: 'primary',
            cell: (row) => (
              <div>
                <Bdi className="font-mono font-medium text-text">{nameOf(row)}</Bdi>
                {row.description && <div className="text-[12px] text-text-2">{row.description}</div>}
              </div>
            ),
          },
          {
            id: 'event', header: translate(locale, 'xwhmServer.common.event'), mobileRole: 'secondary', sortValue: (row) => row.point,
            cell: (row) => (
              <div className="flex flex-wrap items-center gap-2">
                <span>{pointLabel(row.point, locale)} · {stageLabel(row.stage, locale)}</span>
                {row.blocking && <StatusBadge tone="info" label={translate(locale, 'xwhmServer.lifecycleHooks.mayStop')} />}
              </div>
            ),
          },
          {
            id: 'state', header: translate(locale, 'common.status'), mobileRole: 'metric',
            cell: (row) => {
              const state = seen(row)?.state
              if (!row.enabled) return <StatusBadge tone="neutral" label={translate(locale, 'xwhmServer.common.paused')} />
              if (!state) return <StatusBadge tone="neutral" label={translate(locale, 'xwhmServer.lifecycleHooks.notChecked')} />
              if (state === 'reviewed') return <StatusBadge tone="ok" label={translate(locale, 'xwhmServer.common.ready')} />
              return <StatusBadge tone="bad" label={state === 'hook_executable_changed'
                ? translate(locale, 'xwhmServer.lifecycleHooks.fileChangedAddAgain')
                : translate(locale, 'xwhmServer.lifecycleHooks.fileMissingNotSafe')} />
            },
          },
          {
            id: 'last', header: translate(locale, 'xwhmServer.common.lastRun'),
            cell: (row) => {
              const run = seen(row)?.runs[0]
              if (!run) return <span className="text-muted">{translate(locale, 'xwhmServer.lifecycleHooks.notRunYet')}</span>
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
                      label: row.enabled ? translate(locale, 'xwhmServer.lifecycleHooks.pause') : translate(locale, 'xwhmServer.lifecycleHooks.resume'),
                      icon: row.enabled ? <Pause className="size-4" /> : <Play className="size-4" />,
                      onSelect: () => void change(apiPatch(path(row), { enabled: !row.enabled, expectedRevision: data.revision })),
                    },
                    { id: 'up', label: translate(locale, 'xwhmServer.lifecycleHooks.runEarlier'), icon: <ArrowUp className="size-4" />, disabled: at <= 0, onSelect: () => move('up') },
                    { id: 'down', label: translate(locale, 'xwhmServer.lifecycleHooks.runLater'), icon: <ArrowDown className="size-4" />, disabled: at === peers.length - 1, onSelect: () => move('down') },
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
        title={translate(locale, 'xwhmServer.lifecycleHooks.addHook')}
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
        title={translate(locale, 'xwhmServer.lifecycleHooks.removeHook')}
        description={translate(locale, 'xwhmServer.lifecycleHooks.programNoLongerRunsEvent')}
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
        title={translate(locale, 'xwhmServer.lifecycleHooks.deleteSavedHooks')}
        description={translate(locale, 'xwhmServer.lifecycleHooks.unreadableListReplacedEmptyOne')}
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
