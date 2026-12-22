import { Ban, Check, Eye, MailX, Trash2, UserCheck } from 'lucide-react'
import { useMemo, useState, type ReactNode } from 'react'
import { ActionMenu } from '../components/ActionMenu.tsx'
import { Bdi, DateCell } from '../components/Bdi.tsx'
import { Button } from '../components/Button.tsx'
import { Form } from '../components/Form.tsx'
import { Card, CardBody, CardHeader } from '../components/Card.tsx'
import { CodeBlock } from '../components/CodeBlock.tsx'
import { ConfirmDialog } from '../components/ConfirmDialog.tsx'
import { DataTable, type DataTableColumn, type RowAction } from '../components/DataTable.tsx'
import { Drawer } from '../components/Drawer.tsx'
import { ErrorState } from '../components/ErrorState.tsx'
import { Field } from '../components/Field.tsx'
import { Input } from '../components/Input.tsx'
import { LiveFormNotice } from '../components/LiveFormNotice.tsx'
import { Select } from '../components/Select.tsx'
import { TableSkeleton } from '../components/Skeleton.tsx'
import { StatusBadge } from '../components/StatusBadge.tsx'
import { Switch } from '../components/Switch.tsx'
import { useToast } from '../components/Toast.tsx'
import { ApiError, apiGet, apiPost, apiPut } from '../lib/api-client.ts'
import { sendInBatches } from '../lib/batches.ts'
import { formatBytes, formatDateTime, toAsciiDigits } from '../lib/formatters.ts'
import { loadNamespace, useI18n } from '../lib/i18n.tsx'
import { useLiveForm, useLiveResource } from '../lib/live-resource.ts'

await loadNamespace('boxTrapper')

const TEMPLATE_NAMES = ['verify', 'released', 'failed', 'deny'] as const
const LIST_NAMES = ['allow', 'ignore', 'deny'] as const
type TemplateName = (typeof TEMPLATE_NAMES)[number]
type ListName = (typeof LIST_NAMES)[number]
type HeldAction = 'deliver' | ListName | 'delete'

interface NoticeTemplate {
  readonly subject: string
  readonly body: string
}

interface BoxTrapperConfig {
  readonly enabled: boolean
  readonly extraAddresses: readonly string[]
  readonly displayName: string
  readonly retentionDays: number
  readonly spamBypass: number
  readonly autoAllowSent: boolean
  readonly allowByAssociation: boolean
  readonly forward: readonly string[]
  readonly templates: Readonly<Record<TemplateName, NoticeTemplate | null>>
}

export interface BoxTrapperView {
  readonly context: { readonly mailbox: string }
  readonly revision: string
  readonly config: BoxTrapperConfig
  readonly defaults: Readonly<Record<TemplateName, NoticeTemplate>>
  readonly host: { readonly state: 'connected' | 'unverified'; readonly ready: boolean; readonly active: boolean }
  readonly lists: Readonly<Record<ListName, readonly string[]>> | null
  readonly listsRevision: string | null
}

export interface HeldMessage {
  readonly id: string
  readonly at: string
  readonly from: string
  readonly subject: string
  readonly size: number
}

interface HeldQueue {
  readonly days: readonly { readonly day: string; readonly count: number }[]
  readonly day: string | null
  readonly rows: readonly HeldMessage[]
}

interface HeldMessageView extends HeldMessage {
  readonly found: boolean
  readonly headers: string
  readonly body: string
  readonly truncated: boolean
}

interface HeldResult {
  readonly done: number
  readonly failed: number
}

/** The server takes this many messages in one request (`MAX_GATE_IDS` in mail_ops.rs). */
const MAX_HELD_IDS = 100

/** One action on every chosen message, with one total over all requests; `left` counts those without a confirmed result. */
export async function actOnHeld(rows: readonly HeldMessage[], send: (ids: readonly string[]) => Promise<HeldResult>) {
  const { replies, left, error } = await sendInBatches(rows, MAX_HELD_IDS, batch => send(batch.map(row => row.id)))
  const total = (key: keyof HeldResult) => replies.reduce((sum, reply) => sum + reply[key], 0)
  return { done: total('done'), failed: total('failed'), left: left.length, error }
}

/** One rule or address per line; blank lines are dropped. */
export function linesOf(text: string): string[] {
  return text.split('\n').map(line => line.trim()).filter(Boolean)
}

/** The settings a save sends; a notice left at the server's wording is saved as "use the default". */
export function boxTrapperConfig(form: BoxTrapperForm, defaults: BoxTrapperView['defaults']): BoxTrapperConfig {
  const templates = Object.fromEntries(TEMPLATE_NAMES.map((name) => {
    const { subject, body } = form.templates[name]
    return [name, subject === defaults[name].subject && body === defaults[name].body ? null : { subject, body }]
  })) as unknown as BoxTrapperConfig['templates']
  return {
    enabled: form.enabled,
    extraAddresses: linesOf(form.extraAddresses),
    displayName: form.displayName.trim(),
    retentionDays: Number(form.retentionDays),
    spamBypass: Number(form.spamBypass),
    autoAllowSent: form.autoAllowSent,
    allowByAssociation: form.allowByAssociation,
    forward: linesOf(form.forward),
    templates,
  }
}

export interface BoxTrapperForm {
  readonly revision: string
  readonly enabled: boolean
  readonly displayName: string
  readonly retentionDays: string
  readonly spamBypass: string
  readonly autoAllowSent: boolean
  readonly allowByAssociation: boolean
  readonly extraAddresses: string
  readonly forward: string
  readonly templates: Readonly<Record<TemplateName, NoticeTemplate>>
}

const NO_NOTICE: NoticeTemplate = { subject: '', body: '' }
const EMPTY_FORM: BoxTrapperForm = {
  revision: '',
  enabled: false,
  displayName: '',
  retentionDays: '15',
  spamBypass: '-2.5',
  autoAllowSent: true,
  allowByAssociation: true,
  extraAddresses: '',
  forward: '',
  templates: { verify: NO_NOTICE, released: NO_NOTICE, failed: NO_NOTICE, deny: NO_NOTICE },
}

function formOf(view: BoxTrapperView): BoxTrapperForm {
  const { config, defaults } = view
  return {
    revision: view.revision,
    enabled: config.enabled,
    displayName: config.displayName,
    retentionDays: String(config.retentionDays),
    spamBypass: String(config.spamBypass),
    autoAllowSent: config.autoAllowSent,
    allowByAssociation: config.allowByAssociation,
    extraAddresses: config.extraAddresses.join('\n'),
    forward: config.forward.join('\n'),
    templates: Object.fromEntries(
      TEMPLATE_NAMES.map(name => [name, config.templates[name] ?? defaults[name]]),
    ) as BoxTrapperForm['templates'],
  }
}

/**
 * Sender verification of one mailbox: its settings, the messages waiting for their sender, and the
 * sender rules. `route` is the mailbox's own endpoint in xMail or the owner's endpoint in xPanel.
 */
export function BoxTrapperPanel({ route }: { readonly route: string }) {
  const { locale, t } = useI18n()
  const { pushToast } = useToast()
  const { data: view, error: loadError, reload } = useLiveResource(
    signal => apiGet<BoxTrapperView>(route, { signal }),
    { topics: ['state', 'job'], deps: [route] },
  )
  const ready = view?.host.ready === true
  const [day, setDay] = useState('latest')
  const queue = useLiveResource(
    signal => (ready ? apiPost<HeldQueue>(`${route}/queue`, { op: 'queue', args: { day } }, { signal }) : Promise.resolve(null)),
    { topics: ['state', 'job'], deps: [route, ready, day] },
  )

  const saved = useMemo(() => (view ? formOf(view) : null), [view])
  const form = useLiveForm(saved, EMPTY_FORM)
  const values = form.values
  const savedLists = useMemo(() => (view?.lists && view.listsRevision
    ? {
        revision: view.listsRevision,
        allow: view.lists.allow.join('\n'),
        ignore: view.lists.ignore.join('\n'),
        deny: view.lists.deny.join('\n'),
      }
    : null), [view])
  const lists = useLiveForm(savedLists, { revision: '', allow: '', ignore: '', deny: '' })

  const [busy, setBusy] = useState<'settings' | 'lists' | 'act' | null>(null)
  const [problem, setProblem] = useState<{ at: 'settings' | 'lists' | 'queue'; message: string; unknownOutcome: boolean } | null>(null)
  const [template, setTemplate] = useState<TemplateName>('verify')
  const [opened, setOpened] = useState<{ row: HeldMessage; view: HeldMessageView | null; error: string | null } | null>(null)
  const [pending, setPending] = useState<{ action: HeldAction; rows: readonly HeldMessage[] } | null>(null)

  const explain = (err: unknown) => ({
    message: err instanceof Error && err.message ? toAsciiDigits(err.message) : t('states.errorDefaultBody'),
    unknownOutcome: err instanceof ApiError && (err.unknownOutcome || err.verificationRequired),
  })
  const saveSettings = async () => {
    if (!view || busy) return
    setBusy('settings')
    setProblem(null)
    try {
      await apiPut(route, { config: boxTrapperConfig(values, view.defaults), expectedRevision: values.revision })
      form.markSaved()
      await reload()
      pushToast({ tone: 'ok', title: t('boxTrapper.senderVerificationSaved') })
    } catch (err) {
      setProblem({ at: 'settings', ...explain(err) })
    } finally {
      setBusy(null)
    }
  }
  const saveLists = async () => {
    if (busy) return
    setBusy('lists')
    setProblem(null)
    try {
      await apiPost(`${route}/queue`, {
        op: 'lists',
        args: {
          revision: lists.values.revision,
          lists: { allow: linesOf(lists.values.allow), ignore: linesOf(lists.values.ignore), deny: linesOf(lists.values.deny) },
        },
      })
      lists.markSaved()
      await reload()
      pushToast({ tone: 'ok', title: t('boxTrapper.senderRulesSaved') })
    } catch (err) {
      setProblem({ at: 'lists', ...explain(err) })
    } finally {
      setBusy(null)
    }
  }
  const act = async (action: HeldAction, rows: readonly HeldMessage[]) => {
    const res = await actOnHeld(rows, ids => apiPost<HeldResult>(`${route}/queue`, { op: 'act', args: { action, ids } }))
    await Promise.all([queue.reload(), reload()])
    pushToast({
      tone: res.failed > 0 || res.left > 0 ? 'bad' : 'ok',
      title: res.failed > 0
        ? t('boxTrapper.doneMessagesDoneFailedFailed', { done: res.done, failed: res.failed })
        : t('boxTrapper.doneMessagesDone', { done: res.done }),
      description: res.left > 0 ? `${t('boxTrapper.leftNotConfirmed', { left: res.left })} ${explain(res.error).message}` : undefined,
    })
  }
  const actNow = async (action: HeldAction, rows: readonly HeldMessage[]) => {
    if (busy) return
    setBusy('act')
    setProblem(null)
    try {
      await act(action, rows)
    } catch (err) {
      setProblem({ at: 'queue', ...explain(err) })
    } finally {
      setBusy(null)
    }
  }
  const openMessage = async (row: HeldMessage) => {
    setOpened({ row, view: null, error: null })
    try {
      const message = await apiPost<HeldMessageView>(`${route}/queue`, { op: 'message', args: { id: row.id } })
      setOpened(current => current?.row.id === row.id
        ? { row, view: message.found ? message : null, error: message.found ? null : t('boxTrapper.messageNoLongerHeld') }
        : current)
    } catch (err) {
      setOpened(current => current?.row.id === row.id ? { row, view: null, error: explain(err).message } : current)
    }
  }

  const heldActions: readonly { id: HeldAction; label: string; icon: ReactNode; confirm: boolean }[] = [
    { id: 'deliver', label: t('boxTrapper.deliver'), icon: <Check className="size-4" aria-hidden="true" />, confirm: false },
    { id: 'allow', label: t('boxTrapper.deliverAllowSender'), icon: <UserCheck className="size-4" aria-hidden="true" />, confirm: false },
    { id: 'ignore', label: t('boxTrapper.deleteIgnoreSender'), icon: <MailX className="size-4" aria-hidden="true" />, confirm: true },
    { id: 'deny', label: t('boxTrapper.deleteRefuseSender'), icon: <Ban className="size-4" aria-hidden="true" />, confirm: true },
    { id: 'delete', label: t('common.delete'), icon: <Trash2 className="size-4" aria-hidden="true" />, confirm: true },
  ]
  const choose = (action: HeldAction, confirm: boolean, rows: readonly HeldMessage[]) => {
    if (confirm) setPending({ action, rows })
    else void actNow(action, rows)
  }

  if (!view) {
    return loadError
      ? <ErrorState message={explain(loadError).message} onRetry={() => void reload()} />
      : <TableSkeleton rows={4} columns={2} />
  }

  const columns: readonly DataTableColumn<HeldMessage>[] = [
    {
      id: 'message',
      header: t('boxTrapper.message'),
      mobileRole: 'primary',
      sortValue: row => row.subject,
      cell: row => (
        <div className="min-w-0">
          <div className="truncate font-medium text-text" dir="auto">{row.subject || t('boxTrapper.noSubject')}</div>
          <Bdi className="block truncate text-[13px] text-muted">{row.from || t('boxTrapper.emptySender')}</Bdi>
        </div>
      ),
    },
    { id: 'at', header: t('boxTrapper.received'), mobileRole: 'secondary', sortValue: row => row.at, cell: row => <DateCell>{formatDateTime(row.at, locale)}</DateCell> },
    { id: 'size', header: t('boxTrapper.size'), align: 'end', numeric: true, mobileRole: 'metric', sortValue: row => row.size, cell: row => <Bdi>{formatBytes(row.size, locale)}</Bdi> },
  ]

  const rowActions: readonly RowAction<HeldMessage>[] = [
    {
      id: 'menu',
      action: row => (
        <ActionMenu
          label={`${t('common.actions')} ${row.from}`}
          items={[
            { id: 'read', label: t('boxTrapper.read'), icon: <Eye className="size-4" aria-hidden="true" />, onSelect: () => void openMessage(row) },
            ...heldActions.map(item => ({
              id: item.id,
              label: item.label,
              icon: item.icon,
              destructive: item.confirm,
              disabled: busy !== null,
              onSelect: () => choose(item.id, item.confirm, [row]),
            })),
          ]}
        />
      ),
    },
  ]
  const templateLabels: Record<TemplateName, string> = {
    verify: t('boxTrapper.verificationRequest'),
    released: t('boxTrapper.messageDelivered'),
    failed: t('boxTrapper.replyNotMatched'),
    deny: t('boxTrapper.senderRefused'),
  }
  const listLabels: Record<ListName, { label: string; hint: string }> = {
    allow: { label: t('boxTrapper.allow'), hint: t('boxTrapper.deliveredWithoutVerification') },
    ignore: { label: t('boxTrapper.ignore'), hint: t('boxTrapper.deletedNoReply') },
    deny: { label: t('boxTrapper.refuse'), hint: t('boxTrapper.deletedSenderTold') },
  }
  const days = queue.data?.days ?? []
  const setNotice = (change: Partial<NoticeTemplate>) =>
    form.set('templates', { ...values.templates, [template]: { ...values.templates[template], ...change } })

  return (
    <div className="space-y-6">
      {!ready && (
        <ErrorState
          title={t('boxTrapper.senderVerificationCannotRunServer')}
          message={t('boxTrapper.mailServerHasNoModule')}
        />
      )}

      <Card>
        <CardHeader
          title={t('boxTrapper.verification')}
          subtitle={<Bdi>{view.context.mailbox}</Bdi>}
          actions={
            <StatusBadge
              tone={view.host.active ? 'ok' : view.config.enabled ? 'warn' : 'neutral'}
              label={view.host.active ? t('boxTrapper.holdingMail') : view.config.enabled ? t('boxTrapper.notRunning') : t('common.disabled')}
            />
          }
        />
        <CardBody>
          <Form className="ds-form" onSubmit={(event) => { event.preventDefault(); void saveSettings() }}>
            <LiveFormNotice form={form} />
            {problem?.at === 'settings' && <ErrorState failedAction={t('common.save')} message={problem.message} unknownOutcome={problem.unknownOutcome} />}
            <div className="flex flex-wrap gap-x-8 gap-y-2">
              <Switch
                className="max-sm:w-full"
                label={t('boxTrapper.holdMailUnknownSenders')}
                checked={values.enabled}
                onCheckedChange={value => form.set('enabled', value)}
              />
              <Switch
                className="max-sm:w-full"
                label={t('boxTrapper.allowPeopleMailboxWrites')}
                checked={values.autoAllowSent}
                onCheckedChange={value => form.set('autoAllowSent', value)}
              />
              <Switch
                className="max-sm:w-full"
                label={t('boxTrapper.allowEveryoneNamedAllowedMessage')}
                checked={values.allowByAssociation}
                onCheckedChange={value => form.set('allowByAssociation', value)}
              />
            </div>
            <div className="grid grid-cols-1 gap-4 sm:grid-cols-3">
              <Field label={t('boxTrapper.nameNotices')}>
                {({ id }) => <Input id={id} value={values.displayName} maxLength={100} onChange={event => form.set('displayName', event.target.value)} />}
              </Field>
              <Field label={t('boxTrapper.keepHeldMessagesDays')}>
                {({ id }) => <Input id={id} type="number" min={1} max={365} technicalLtr value={values.retentionDays} onChange={event => form.set('retentionDays', event.target.value)} />}
              </Field>
              <Field label={t('boxTrapper.deliverBelowSpamScore')} hint={t('boxTrapper.100100')}>
                {({ id, describedBy }) => <Input id={id} aria-describedby={describedBy} type="number" min={-100} max={100} step="0.1" technicalLtr value={values.spamBypass} onChange={event => form.set('spamBypass', event.target.value)} />}
              </Field>
            </div>
            <div className="grid grid-cols-1 gap-4 sm:grid-cols-2">
              <Field label={t('boxTrapper.otherAddressesMailbox')} hint={t('boxTrapper.onePerLine')}>
                {({ id, describedBy }) => <textarea id={id} aria-describedby={describedBy} rows={3} dir="ltr" className="ds-input font-mono" value={values.extraAddresses} onChange={event => form.set('extraAddresses', event.target.value)} />}
              </Field>
              <Field label={t('boxTrapper.copyAllowedMail')} hint={t('boxTrapper.onePerLineMost8')}>
                {({ id, describedBy }) => <textarea id={id} aria-describedby={describedBy} rows={3} dir="ltr" className="ds-input font-mono" value={values.forward} onChange={event => form.set('forward', event.target.value)} />}
              </Field>
            </div>
            <div className="grid grid-cols-1 gap-4 sm:grid-cols-2">
              <Field label={t('boxTrapper.notice')}>
                {({ id }) => (
                  <Select
                    id={id}
                    value={template}
                    onValueChange={value => setTemplate(value as TemplateName)}
                    options={TEMPLATE_NAMES.map(name => ({ value: name, label: templateLabels[name] }))}
                  />
                )}
              </Field>
              <Field
                label={t('boxTrapper.subject')}
                hint={template === 'verify' ? t('boxTrapper.mustContainVerifyToken') : undefined}
              >
                {({ id, describedBy }) => <Input id={id} aria-describedby={describedBy} dir="auto" maxLength={200} value={values.templates[template].subject} onChange={event => setNotice({ subject: event.target.value })} />}
              </Field>
            </div>
            <Field label={t('boxTrapper.text')} hint={t('boxTrapper.mailboxSubjectFilled')}>
              {({ id, describedBy }) => <textarea id={id} aria-describedby={describedBy} rows={6} dir="auto" maxLength={4000} className="ds-input" value={values.templates[template].body} onChange={event => setNotice({ body: event.target.value })} />}
            </Field>
            <div className="flex flex-wrap justify-end gap-2">
              <Button variant="ghost" onClick={() => setNotice(view.defaults[template])}>{t('boxTrapper.useDefaultNotice')}</Button>
              <Button type="submit" variant="primary" loading={busy === 'settings'}>{t('common.save')}</Button>
            </div>
          </Form>
        </CardBody>
      </Card>

      {ready && (
        <Card>
          <CardHeader title={t('boxTrapper.heldMessages')} subtitle={t('boxTrapper.waitingTheirSenderAnswer')} />
          <CardBody>
            <div className="space-y-4">
              {problem?.at === 'queue' && <ErrorState message={problem.message} unknownOutcome={problem.unknownOutcome} />}
              {queue.error ? (
                <ErrorState message={explain(queue.error).message} onRetry={() => void queue.reload()} />
              ) : queue.loading ? (
                <TableSkeleton rows={4} columns={3} />
              ) : (
                <DataTable
                  rows={queue.data?.rows ?? []}
                  columns={columns}
                  rowActions={rowActions}
                  getRowId={row => row.id}
                  getRowLabel={row => row.subject || row.from}
                  selectable
                  bulkActions={heldActions.map(item => ({
                    id: item.id,
                    label: item.label,
                    variant: item.confirm ? 'danger' as const : 'secondary' as const,
                    onAction: (rows: readonly HeldMessage[]) => choose(item.id, item.confirm, rows),
                  }))}
                  searchable
                  searchMatcher={(row, query) => `${row.from} ${row.subject}`.toLowerCase().includes(query.toLowerCase())}
                  toolbarExtra={days.length > 1 ? (
                    <Select
                      ariaLabel={t('boxTrapper.day')}
                      value={queue.data?.day ?? day}
                      onValueChange={setDay}
                      options={days.map(item => ({ value: item.day, label: `${item.day} (${item.count})` }))}
                    />
                  ) : undefined}
                  emptyTitle={t('boxTrapper.noMessageHeld')}
                  emptyDescription={t('boxTrapper.mailSenderWhoHasNot')}
                />
              )}
            </div>
          </CardBody>
        </Card>
      )}

      {ready && (
        <Card>
          <CardHeader
            title={t('boxTrapper.senderRules')}
            subtitle={t('boxTrapper.oneRulePerLineAddress')}
          />
          <CardBody>
            {view.lists ? (
              <Form className="ds-form" onSubmit={(event) => { event.preventDefault(); void saveLists() }}>
                <LiveFormNotice form={lists} />
                {problem?.at === 'lists' && <ErrorState failedAction={t('common.save')} message={problem.message} unknownOutcome={problem.unknownOutcome} />}
                <div className="grid grid-cols-1 gap-4 md:grid-cols-3">
                  {LIST_NAMES.map(name => (
                    <Field key={name} label={listLabels[name].label} hint={listLabels[name].hint}>
                      {({ id, describedBy }) => (
                        <textarea
                          id={id}
                          aria-describedby={describedBy}
                          rows={6}
                          dir="ltr"
                          className="ds-input font-mono"
                          value={lists.values[name]}
                          onChange={event => lists.set(name, event.target.value)}
                        />
                      )}
                    </Field>
                  ))}
                </div>
                <div className="flex justify-end">
                  <Button type="submit" variant="primary" loading={busy === 'lists'}>{t('boxTrapper.saveRules')}</Button>
                </div>
              </Form>
            ) : (
              <ErrorState message={t('boxTrapper.rulesMailboxCouldNotRead')} onRetry={() => void reload()} />
            )}
          </CardBody>
        </Card>
      )}

      <Drawer
        open={opened !== null}
        onOpenChange={(open) => { if (!open) setOpened(null) }}
        title={opened?.row.subject || t('boxTrapper.noSubject')}
        description={opened?.row.from}
        footer={<Button variant="secondary" onClick={() => setOpened(null)}>{t('common.close')}</Button>}
      >
        {opened?.error ? (
          <ErrorState message={opened.error} />
        ) : opened?.view ? (
          <div className="space-y-4">
            {opened.view.truncated && <p className="text-[13px] text-muted">{t('boxTrapper.onlyStartMessageShown')}</p>}
            <CodeBlock title={t('boxTrapper.headers')} language="text" code={opened.view.headers} />
            <CodeBlock title={t('boxTrapper.message')} language="text" code={opened.view.body} />
          </div>
        ) : (
          <TableSkeleton rows={4} columns={1} />
        )}
      </Drawer>

      <ConfirmDialog
        reversible={false}
        open={pending !== null}
        onOpenChange={(open) => { if (!open) setPending(null) }}
        title={heldActions.find(item => item.id === pending?.action)?.label ?? ''}
        description={pending?.action === 'delete'
          ? t('boxTrapper.heldMessagesDeleteRowscountThey', { rowsCount: pending.rows.length })
          : t('boxTrapper.everyHeldMessageSendersDeleted')}
        targetLabel={pending ? [...new Set(pending.rows.map(row => row.from))].join(', ') : ''}
        destructive
        onConfirm={async () => {
          if (pending) await act(pending.action, pending.rows)
        }}
      />
    </div>
  )
}
