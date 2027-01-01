import { FileText, Pencil, Play, Plus, RotateCw, Square, Trash2 } from 'lucide-react'
import { useState } from 'react'
import { ActionMenu, Bdi, Button, CodeBlock, ConfirmDialog, DataTable, Dialog, Field, Form, Input, Select, StatusBadge, useToast } from '../../../components/index.ts'
import { apiGet, apiPost } from '../../../lib/api-client.ts'
import { isEnvText, parseEnvText } from '../../../lib/form-rules.ts'
import { formatBytes, formatNumber } from '../../../lib/formatters.ts'
import { translate, useI18n } from '../../../lib/i18n.tsx'
import { versionLabel, type PhpLifecycle } from '../../../lib/php-versions.ts'
import { stateLabel } from '../../../lib/state-labels.ts'
import type { LocaleCode } from '../../../lib/types.ts'
import { FolderPathField } from '../files/FolderPathField.tsx'
import { formatApiError, TechnicalCode, unitTone } from './shared.tsx'
import './messages.ts'

export interface VersionChoice {
  readonly language: 'node' | 'python'
  readonly line: string
  readonly version: string
  readonly lifecycle: PhpLifecycle
}

export interface Worker {
  readonly name: string
  readonly root: string
  readonly command: string
  readonly nodeVersion: string | null
  readonly pythonVersion: string | null
  readonly restart: 'always' | 'on-failure' | 'never'
  readonly env: readonly { readonly name: string; readonly value: string }[]
  readonly enabled: boolean
  readonly state: string
  readonly restarts: number | null
  readonly memoryBytes: number | null
}

/** The versions of a language an application can choose. `server` stands for the one of the server itself. */
export function versionOptions(locale: LocaleCode, versions: readonly VersionChoice[] | undefined, language: string, saved: string) {
  const name = language === 'node' ? 'Node.js' : 'Python'
  const listed = (versions ?? []).filter(v => v.language === language)
  const options = listed.map(v => ({ value: v.line, label: versionLabel(locale, `${name} ${v.line}`, v.lifecycle) }))
  // A saved version that is no longer installed stays visible.
  if (saved && !listed.some(v => v.line === saved)) options.unshift({ value: saved, label: `${name} ${saved}` })
  return [{ value: 'server', label: translate(locale, 'xpanelOps.workers.serverVersion', { name }) }, ...options]
}

export const envText = (env: readonly { readonly name: string; readonly value: string }[]) =>
  env.map(v => `${v.name}=${v.value}`).join('\n')

const RULES = ['always', 'on-failure', 'never'] as const
const NEW: Worker = {
  name: '', root: '', command: '', nodeVersion: null, pythonVersion: null, restart: 'always', env: [], enabled: false,
  state: 'stopped', restarts: null, memoryBytes: null,
}

/** Programs of the account that run all the time and take no visitors, such as the reader of a queue. */
export function Workers({ workers, versions, revision, maxWorkers, allowed, reload }: {
  readonly workers: readonly Worker[]
  readonly versions: readonly VersionChoice[] | undefined
  readonly revision: string
  readonly maxWorkers: number
  readonly allowed: boolean
  readonly reload: () => Promise<void>
}) {
  const { locale, t } = useI18n()
  const { pushToast } = useToast()
  const [form, setForm] = useState<{ readonly worker: Worker; readonly env: string; readonly isNew: boolean; readonly revision: string } | null>(null)
  const [busy, setBusy] = useState(false)
  const [log, setLog] = useState<{ readonly name: string; readonly lines: readonly string[] } | null>(null)
  const [removing, setRemoving] = useState<string | null>(null)
  const w = (key: string, values?: Record<string, string>) => translate(locale, `xpanelOps.workers.${key}`, values)

  const send = async (body: object, done: string) => {
    setBusy(true)
    try {
      await apiPost('/api/account/runtime', body)
      pushToast({ title: done, tone: 'ok' })
      setForm(null)
    } catch (err) {
      pushToast({ title: formatApiError(err, t('states.errorDefaultBody')).message, tone: 'bad' })
    } finally {
      setBusy(false)
      await reload()
    }
  }
  const act = (op: string, name: string, done: string) => send({ op, expectedRevision: revision, name }, done)
  const open = (worker: Worker, isNew: boolean) => setForm({ worker, env: envText(worker.env), isNew, revision })
  const set = (patch: Partial<Worker>) => setForm(f => f && { ...f, worker: { ...f.worker, ...patch } })
  const showLog = async (name: string) => {
    try {
      const { lines } = await apiGet<{ lines: readonly string[] }>(`/api/account/runtime/log?target=${encodeURIComponent(`worker:${name}`)}`)
      setLog({ name, lines })
    } catch (err) {
      pushToast({ title: formatApiError(err, t('states.errorDefaultBody')).message, tone: 'bad' })
    }
  }
  const create = (
    <Button variant="primary" size="sm" leadingIcon={<Plus className="size-4" />} disabled={!allowed || workers.length >= maxWorkers} onClick={() => open(NEW, true)}>
      {w('createWorker')}
    </Button>
  )

  return (
    <>
      <DataTable
        rows={workers}
        getRowId={r => r.name}
        getRowLabel={r => r.name}
        toolbarExtra={workers.length > 0 && create}
        emptyTitle={w('noWorkers')}
        emptyDescription={w('whatWorkersDo')}
        emptyAction={create}
        columns={[
          {
            id: 'name',
            header: w('worker'),
            mobileRole: 'primary',
            sortValue: r => r.name,
            cell: r => (
              <div className="min-w-0">
                <div className="font-medium text-text"><TechnicalCode>{r.name}</TechnicalCode></div>
                <div className="break-words text-[12px] text-muted"><TechnicalCode>{r.command}</TechnicalCode></div>
              </div>
            ),
          },
          { id: 'restart', header: w('restartRule'), mobileRole: 'secondary', cell: r => w(`rule.${r.restart}`) },
          {
            id: 'memory',
            header: w('memory'),
            numeric: true,
            cell: r => r.memoryBytes === null ? '—' : <Bdi>{formatBytes(r.memoryBytes, locale)}</Bdi>,
          },
          {
            id: 'state',
            header: t('common.status'),
            mobileRole: 'metric',
            cell: r => (
              <div className="space-y-1">
                <StatusBadge tone={unitTone(r.state)} label={stateLabel(locale, r.state)} />
                {!!r.restarts && <div className="text-[12px] text-text-2">{w('restarts')}: {formatNumber(r.restarts, locale)}</div>}
              </div>
            ),
          },
        ]}
        rowActions={[
          {
            id: 'power',
            action: r => r.enabled
              ? <Button size="sm" disabled={busy} leadingIcon={<Square className="size-3.5" />} onClick={() => void act('worker.stop', r.name, w('stopped'))}>{translate(locale, 'xpanelOps.software.stop')}</Button>
              : <Button size="sm" disabled={busy} leadingIcon={<Play className="size-3.5" />} onClick={() => void act('worker.start', r.name, w('started'))}>{translate(locale, 'xpanelOps.software.start')}</Button>,
          },
          {
            id: 'more',
            action: r => (
              <ActionMenu
                label={`${t('common.actions')}: ${r.name}`}
                items={[
                  ...(r.enabled ? [{ id: 'restart', label: translate(locale, 'xpanelOps.software.restart'), icon: <RotateCw className="size-4" />, disabled: busy, onSelect: () => void act('worker.restart', r.name, w('restarted')) }] : []),
                  { id: 'log', label: translate(locale, 'xpanelOps.software.logs'), icon: <FileText className="size-4" />, onSelect: () => void showLog(r.name) },
                  { id: 'edit', label: t('common.edit'), icon: <Pencil className="size-4" />, disabled: busy, onSelect: () => open(r, false) },
                  { id: 'delete', label: t('common.delete'), icon: <Trash2 className="size-4" />, destructive: true, disabled: busy, onSelect: () => setRemoving(r.name) },
                ]}
              />
            ),
          },
        ]}
      />

      <Dialog open={form !== null} onOpenChange={(next) => { if (!next) setForm(null) }} title={form?.isNew ? w('createWorker') : w('editWorker', { name: form?.worker.name ?? '' })}>
        {form && (
          <Form
            className="ds-form"
            onSubmit={(event) => {
              event.preventDefault()
              const { name, root, command, nodeVersion, pythonVersion, restart } = form.worker
              void send({
                op: 'worker.save',
                expectedRevision: form.revision,
                worker: { name: name.trim(), root: root.trim(), command: command.trim(), nodeVersion, pythonVersion, restart, env: parseEnvText(form.env) },
              }, form.isNew ? w('savedStopped') : w('saved'))
            }}
          >
            {form.isNew && (
              <Field label={w('name')} hint={w('nameHint')} required>
                {({ id, describedBy }) => <Input id={id} aria-describedby={describedBy} value={form.worker.name} onChange={e => set({ name: e.target.value })} placeholder="queue" technicalLtr required />}
              </Field>
            )}
            <FolderPathField label={w('folder')} value={form.worker.root} onChange={root => set({ root })} placeholder="apps/shop" required />
            <Field label={w('command')} hint={w('commandHint')} required>
              {({ id, describedBy }) => <Input id={id} aria-describedby={describedBy} value={form.worker.command} onChange={e => set({ command: e.target.value })} placeholder="php artisan queue:work" technicalLtr required />}
            </Field>
            <Field label={w('restartRule')} required>
              {({ id }) => (
                <Select id={id} value={form.worker.restart} onValueChange={v => set({ restart: v as Worker['restart'] })} options={RULES.map(value => ({ value, label: w(`rule.${value}`) }))} />
              )}
            </Field>
            {(['node', 'python'] as const).map((language) => {
              const key = language === 'node' ? 'nodeVersion' : 'pythonVersion'
              return (
                <Field key={language} label={language === 'node' ? w('nodeVersion') : w('pythonVersion')}>
                  {({ id }) => (
                    <Select
                      id={id}
                      value={form.worker[key] ?? 'server'}
                      onValueChange={v => set({ [key]: v === 'server' ? null : v })}
                      options={versionOptions(locale, versions, language, form.worker[key] ?? '')}
                    />
                  )}
                </Field>
              )
            })}
            <Field label={translate(locale, 'xpanelOps.software.environmentVariables')} problem={isEnvText(form.env) ? null : translate(locale, 'xpanelOps.software.envLineRule')}>
              {({ id, describedBy }) => (
                <textarea
                  id={id}
                  aria-describedby={describedBy}
                  dir="ltr"
                  rows={3}
                  className="ds-input font-mono text-[13px] min-h-[80px] py-2"
                  value={form.env}
                  onChange={e => setForm({ ...form, env: e.target.value })}
                />
              )}
            </Field>
            <div className="flex justify-end gap-3 pt-2">
              <Button onClick={() => setForm(null)} disabled={busy}>{t('common.cancel')}</Button>
              <Button type="submit" variant="primary" loading={busy}>{form.isNew ? t('common.create') : t('common.save')}</Button>
            </div>
          </Form>
        )}
      </Dialog>

      <Dialog open={log !== null} onOpenChange={(next) => { if (!next) setLog(null) }} title={log ? `${translate(locale, 'xpanelOps.software.logsTitle')}: ${log.name}` : ''}>
        {log && <CodeBlock title={translate(locale, 'xpanelOps.software.logOutput')} wrap code={log.lines.join('\n')} empty={translate(locale, 'xpanelOps.software.noLogOutputYet')} />}
      </Dialog>

      <ConfirmDialog
        reversible={false}
        open={removing !== null}
        onOpenChange={(next) => { if (!next) setRemoving(null) }}
        title={w('removeWorker')}
        description={w('removeWorkerEffect')}
        targetLabel={removing ?? ''}
        confirmLabel={t('common.delete')}
        destructive
        onConfirm={async () => { if (removing) await act('worker.remove', removing, w('removed')) }}
      />
    </>
  )
}
