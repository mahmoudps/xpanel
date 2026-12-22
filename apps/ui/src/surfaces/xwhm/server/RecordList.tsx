import { FileText, Pencil, Plus, Trash2 } from 'lucide-react'
import { useState, type ReactNode } from 'react'
import {
  ActionMenu,
  Bdi,
  Button,
  ConfirmDialog,
  CutNotice,
  DataTable,
  DateCell,
  Dialog,
  Drawer,
  ErrorState,
  Field,
  Input,
  Select,
  Skeleton,
  Switch,
  useToast,
  type ActionMenuItem,
  type DataTableColumn,
} from '../../../components/index.ts'
import { apiDelete, apiGet, apiPost, apiPut } from '../../../lib/api-client.ts'
import { translate, useI18n } from '../../../lib/i18n.tsx'
import { useLiveResource } from '../../../lib/live-resource.ts'
import type { LocaleCode } from '../../../lib/types.ts'
import { extractErrorInfo, formatTimestamp } from './shared.tsx'
import './messages.ts'

type Value = string | number | boolean
export type RecordValues = Readonly<Record<string, Value>>

export interface RecordField {
  readonly id: string
  readonly label: string
  readonly hint?: string
  readonly kind: 'text' | 'technical' | 'number' | 'lines' | 'select' | 'switch'
  /** The value a new record starts with. */
  readonly initial: Value
  readonly required?: boolean
  readonly min?: number
  readonly max?: number
  readonly options?: readonly { readonly value: string; readonly label: string; readonly technical?: boolean }[]
  /** Shown, and sent, only while this holds. */
  readonly when?: (values: RecordValues) => boolean
}

export interface RecordRow {
  readonly id: string
}

export interface RecordsView<Row> {
  /** Absent for a list whose entries are written one by one. */
  readonly revision?: string
  readonly rows: readonly Row[]
}

export interface RecordAction<Row> {
  readonly id: string
  readonly label: string
  readonly icon?: ReactNode
  readonly done: string
  /** The address under the row when it is not `/<id>`. */
  readonly path?: string
  readonly disabled?: (row: Row) => boolean
}

/** One finished run, as the task program records it. */
export interface TaskRun {
  readonly at: string
  readonly code: number | null
  readonly result: string
}

interface LogView {
  readonly log: string
  readonly truncated?: boolean
  readonly runs?: readonly TaskRun[]
  readonly calls?: readonly { readonly at: string; readonly ip: string | null; readonly outcome: string }[]
}

interface RecordListProps<Row extends RecordRow, View extends RecordsView<Row>> {
  readonly endpoint: string
  readonly columns: (view: View) => readonly DataTableColumn<Row>[]
  readonly fields: (view: View) => readonly RecordField[]
  readonly nameOf: (row: Row) => string
  readonly addLabel: string
  readonly emptyTitle: string
  readonly emptyDescription?: string
  readonly removeDescription: string
  /** Each calls `POST <endpoint>/<row>/<action id>`. */
  readonly actions?: readonly RecordAction<Row>[]
  readonly log?: 'read' | 'clear'
  readonly fixed?: boolean
  readonly toolbar?: (view: View) => ReactNode
  readonly onAnswer?: (answer: unknown, row: Row | null) => void
}

export function runLabel(run: TaskRun, locale: LocaleCode): string {
  if (run.result === 'ok') return translate(locale, 'xwhmServer.recordList.finished')
  return translate(locale, 'xwhmServer.recordList.failedExitCodeCode', { code: run.code ?? '—' })
}

/** A saved list of the server: its table, the form of one record, its actions and its log. */
export function RecordList<Row extends RecordRow, View extends RecordsView<Row> = RecordsView<Row>>(
  props: RecordListProps<Row, View>,
) {
  const { endpoint, nameOf } = props
  const { locale, t } = useI18n()
  const { pushToast } = useToast()
  const { data, error, reload } = useLiveResource<View>(
    (signal) => apiGet<View>(endpoint, { signal }),
    { deps: [endpoint, locale], topics: ['state', 'job', 'host:services'] },
  )
  const [form, setForm] = useState<{ row: Row | null; values: RecordValues; revision: string | undefined } | null>(null)
  const [saving, setSaving] = useState(false)
  const [refused, setRefused] = useState<string | null>(null)
  const [removing, setRemoving] = useState<Row | null>(null)
  const [logOf, setLogOf] = useState<Row | null>(null)

  if (!data) {
    return error
      ? <ErrorState message={extractErrorInfo(error, locale).message} onRetry={() => void reload()} />
      : <Skeleton heightClass="h-60" />
  }

  const pathOf = (row: Row) => `${endpoint}/${encodeURIComponent(row.id)}`
  const fields = props.fields(data)
  const shown = form ? fields.filter(field => field.when?.(form.values) ?? true) : []

  const open = (row: Row | null) => {
    const saved = (row ?? {}) as Readonly<Record<string, unknown>>
    const values = fields.map(field => [field.id, (saved[field.id] ?? field.initial) as Value] as const)
    setRefused(null)
    // A change made by someone else while the form is open makes the save fail, not win.
    setForm({ row, values: Object.fromEntries(values), revision: data.revision })
  }

  const save = async () => {
    if (!form) return
    if (shown.some(field => field.required && String(form.values[field.id]).trim() === '')) {
      setRefused(translate(locale, 'xwhmServer.recordList.fillRequiredFields'))
      return
    }
    setSaving(true)
    setRefused(null)
    try {
      const sent = Object.fromEntries(shown.map(field => {
        const value = form.values[field.id]
        return [field.id, typeof field.initial === 'number' ? Number(value) : value]
      }))
      const body = { ...sent, expectedRevision: form.revision }
      const answer = form.row ? await apiPut(pathOf(form.row), body) : await apiPost(endpoint, body)
      setForm(null)
      pushToast({ tone: 'ok', title: translate(locale, 'xwhmServer.common.savedApplied') })
      props.onAnswer?.(answer, form.row)
      await reload()
    } catch (err) {
      setRefused(extractErrorInfo(err, locale).message)
    } finally {
      setSaving(false)
    }
  }

  const act = async (action: RecordAction<Row>, row: Row) => {
    try {
      const answer = await apiPost(`${pathOf(row)}${action.path ?? `/${action.id}`}`, { expectedRevision: data.revision })
      pushToast({ tone: 'ok', title: action.done, description: nameOf(row) })
      props.onAnswer?.(answer, row)
    } catch (err) {
      const { message, unknownOutcome } = extractErrorInfo(err, locale)
      pushToast({ tone: unknownOutcome ? 'warn' : 'bad', title: action.label, description: message })
    }
    await reload()
  }

  const itemsOf = (row: Row): ActionMenuItem[] => [
    ...(props.actions ?? []).map(action => ({
      id: action.id,
      label: action.label,
      icon: action.icon,
      disabled: action.disabled?.(row) ?? false,
      onSelect: () => void act(action, row),
    })),
    ...(props.log ? [{
      id: 'log',
      label: translate(locale, 'xwhmServer.common.showLog'),
      icon: <FileText className="size-4" />,
      onSelect: () => setLogOf(row),
    }] : []),
    ...(props.fixed ? [] : [{
      id: 'edit',
      label: t('common.edit'),
      icon: <Pencil className="size-4" />,
      onSelect: () => open(row),
    }]),
    {
      id: 'delete',
      label: t('common.delete'),
      icon: <Trash2 className="size-4" />,
      destructive: true,
      onSelect: () => setRemoving(row),
    },
  ]

  const add = (
    <Button variant="primary" leadingIcon={<Plus className="size-4" />} onClick={() => open(null)}>
      {props.addLabel}
    </Button>
  )

  return (
    <div className="space-y-4">
      <DataTable
        rows={data.rows}
        columns={props.columns(data)}
        rowActions={[{ id: 'menu', action: (row) => <ActionMenu items={itemsOf(row)} label={`${t('common.actions')}: ${nameOf(row)}`} /> }]}
        getRowId={(row) => row.id}
        getRowLabel={nameOf}
        searchable
        toolbarExtra={<>{props.toolbar?.(data)}{data.rows.length > 0 && add}</>}
        emptyTitle={props.emptyTitle}
        emptyDescription={props.emptyDescription}
        emptyAction={add}
      />

      <Drawer
        open={form !== null}
        onOpenChange={(next) => { if (!next) setForm(null) }}
        title={form?.row ? nameOf(form.row) : props.addLabel}
        footer={
          <div className="flex items-center justify-end gap-2">
            <Button variant="ghost" onClick={() => setForm(null)}>{t('common.cancel')}</Button>
            <Button variant="primary" loading={saving} onClick={() => void save()}>{t('common.save')}</Button>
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
                value={form.values[field.id] ?? field.initial}
                onChange={(value) => setForm(current => current && {
                  ...current, values: { ...current.values, [field.id]: value },
                })}
              />
            ))}
          </div>
        )}
      </Drawer>

      <ConfirmDialog
        reversible={false}
        open={removing !== null}
        onOpenChange={(next) => { if (!next) setRemoving(null) }}
        title={translate(locale, 'xwhmServer.recordList.removeEntry')}
        description={props.removeDescription}
        targetLabel={removing ? nameOf(removing) : ''}
        confirmLabel={t('common.delete')}
        destructive
        onConfirm={async () => {
          if (!removing) return
          await apiDelete(pathOf(removing), { expectedRevision: data.revision })
          await reload()
        }}
      />

      {logOf && (
        <RecordLog
          path={`${pathOf(logOf)}/log`}
          title={nameOf(logOf)}
          clearable={props.log === 'clear'}
          onClose={() => setLogOf(null)}
        />
      )}
    </div>
  )
}

export function RecordInput({ field, value, onChange }: {
  readonly field: RecordField
  readonly value: Value
  readonly onChange: (value: Value) => void
}) {
  if (field.kind === 'switch') {
    return <Switch checked={value === true} onCheckedChange={onChange} label={field.label} description={field.hint} />
  }
  return (
    <Field label={field.label} hint={field.hint} required={field.required}>
      {({ id, describedBy }) => {
        if (field.kind === 'select') {
          return (
            <Select id={id} ariaDescribedBy={describedBy} value={String(value)} onValueChange={onChange} options={field.options ?? []} />
          )
        }
        if (field.kind === 'lines') {
          return (
            <textarea
              id={id}
              aria-describedby={describedBy}
              rows={8}
              dir="ltr"
              spellCheck={false}
              className="ds-input font-mono"
              value={String(value)}
              onChange={(event) => onChange(event.target.value)}
            />
          )
        }
        return (
          <Input
            id={id}
            aria-describedby={describedBy}
            type={field.kind === 'number' ? 'number' : 'text'}
            min={field.min}
            max={field.max}
            technicalLtr={field.kind !== 'text'}
            value={String(value)}
            onChange={(event) => onChange(event.target.value)}
          />
        )
      }}
    </Field>
  )
}

/** Every run or call the server kept, the newest five first. */
function LogEntries({ entries }: { readonly entries: readonly { readonly at: string; readonly result: ReactNode }[] }) {
  const { locale } = useI18n()
  return (
    <DataTable
      rows={entries.map((entry, index) => ({ ...entry, id: `${entry.at}-${index}` }))}
      columns={[
        { id: 'result', header: translate(locale, 'xwhmServer.common.result'), mobileRole: 'primary', cell: (row) => row.result },
        { id: 'at', header: translate(locale, 'xwhmServer.common.time'), mobileRole: 'metric', cell: (row) => <DateCell>{formatTimestamp(row.at, locale)}</DateCell> },
      ]}
      getRowId={(row) => row.id}
      searchable={false}
      pageSize={5}
    />
  )
}

/** The log a server program writes, with its runs and calls when it has them. */
export function RecordLog({ path, title, clearable, onClose }: {
  readonly path: string
  readonly title: string
  readonly clearable?: boolean
  readonly onClose: () => void
}) {
  const { locale, t } = useI18n()
  const { pushToast } = useToast()
  const { data, error, reload } = useLiveResource<LogView>(
    (signal) => apiGet<LogView>(path, { signal }),
    { deps: [path, locale], topics: ['state', 'job', 'host:services'] },
  )
  const clear = async () => {
    try {
      await apiDelete(path)
    } catch (err) {
      pushToast({ tone: 'bad', title, description: extractErrorInfo(err, locale).message })
    }
    await reload()
  }
  const outcomes: Record<string, string> = {
    ran: translate(locale, 'xwhmServer.recordList.startedScript'),
    refused: translate(locale, 'xwhmServer.recordList.refusedWrongKey'),
    failed: translate(locale, 'xwhmServer.recordList.scriptDidNotStart'),
  }
  return (
    <Dialog
      open
      onOpenChange={(next) => { if (!next) onClose() }}
      title={title}
      description={translate(locale, 'xwhmServer.recordList.endLogServer')}
      footer={
        <div className="flex flex-wrap justify-end gap-2">
          {clearable && <Button variant="ghost" onClick={() => void clear()}>{translate(locale, 'xwhmServer.recordList.clearLog')}</Button>}
          <Button variant="secondary" onClick={() => void reload()}>{t('common.refresh')}</Button>
          <Button variant="primary" onClick={onClose}>{t('common.close')}</Button>
        </div>
      }
    >
      <div className="grid gap-4">
        {error && <ErrorState message={extractErrorInfo(error, locale).message} onRetry={() => void reload()} />}
        {!data && !error && <Skeleton heightClass="h-40" />}
        {data?.runs && data.runs.length > 0 && (
          <LogEntries entries={data.runs.map(run => ({ at: run.at, result: runLabel(run, locale) }))} />
        )}
        {data?.calls && data.calls.length > 0 && (
          <LogEntries entries={data.calls.map(call => ({ at: call.at, result: <>{outcomes[call.outcome] ?? call.outcome} <Bdi>{call.ip ?? ''}</Bdi></> }))} />
        )}
        {data?.truncated && <div><CutNotice /></div>}
        {data && (
          <pre dir="ltr" tabIndex={0} className="rounded-control bg-code text-code-text max-h-80 overflow-auto p-4 font-mono text-[12px] whitespace-pre-wrap wrap-anywhere">
            {data.log || translate(locale, 'xwhmServer.recordList.noRecordedOutputYet')}
          </pre>
        )}
      </div>
    </Dialog>
  )
}
