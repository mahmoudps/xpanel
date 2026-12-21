import { Ban, Check, Eye, MailX, Trash2, UserCheck } from 'lucide-react'
import { useMemo, useState, type ReactNode } from 'react'
import { ActionMenu } from '../components/ActionMenu.tsx'
import { Bdi } from '../components/Bdi.tsx'
import { Button } from '../components/Button.tsx'
import { Card, CardBody, CardHeader } from '../components/Card.tsx'
import { CodeBlock } from '../components/CodeBlock.tsx'
import { ConfirmDialog } from '../components/ConfirmDialog.tsx'
import { DataTable, type DataTableColumn } from '../components/DataTable.tsx'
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
import { formatBytes, formatDateTime, toAsciiDigits } from '../lib/formatters.ts'
import { useI18n } from '../lib/i18n.tsx'
import { useLiveForm, useLiveResource } from '../lib/live-resource.ts'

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

interface HeldMessage {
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
  const tx = (en: string, ar: string) => toAsciiDigits(locale === 'ar' ? ar : en)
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
      pushToast({ tone: 'ok', title: tx('Sender verification saved', 'حُفظت إعدادات التحقق من المرسلين') })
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
      pushToast({ tone: 'ok', title: tx('Sender rules saved', 'حُفظت قواعد المرسلين') })
    } catch (err) {
      setProblem({ at: 'lists', ...explain(err) })
    } finally {
      setBusy(null)
    }
  }
  const act = async (action: HeldAction, rows: readonly HeldMessage[]) => {
    const res = await apiPost<{ done: number; failed: number }>(`${route}/queue`, { op: 'act', args: { action, ids: rows.map(row => row.id) } })
    await Promise.all([queue.reload(), reload()])
    pushToast({
      tone: res.failed > 0 ? 'bad' : 'ok',
      title: res.failed > 0
        ? tx(`${res.done} messages done, ${res.failed} failed`, `اكتملت ${res.done} رسالة وفشلت ${res.failed}`)
        : tx(`${res.done} messages done`, `اكتملت ${res.done} رسالة`),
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
        ? { row, view: message.found ? message : null, error: message.found ? null : tx('The message is no longer held.', 'لم تعد الرسالة محتجزة.') }
        : current)
    } catch (err) {
      setOpened(current => current?.row.id === row.id ? { row, view: null, error: explain(err).message } : current)
    }
  }

  const heldActions: readonly { id: HeldAction; label: string; icon: ReactNode; confirm: boolean }[] = [
    { id: 'deliver', label: tx('Deliver', 'تسليم'), icon: <Check className="size-4" aria-hidden="true" />, confirm: false },
    { id: 'allow', label: tx('Deliver and allow sender', 'تسليم والسماح للمرسل'), icon: <UserCheck className="size-4" aria-hidden="true" />, confirm: false },
    { id: 'ignore', label: tx('Delete and ignore sender', 'حذف وتجاهل المرسل'), icon: <MailX className="size-4" aria-hidden="true" />, confirm: true },
    { id: 'deny', label: tx('Delete and refuse sender', 'حذف ورفض المرسل'), icon: <Ban className="size-4" aria-hidden="true" />, confirm: true },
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
      header: tx('Message', 'الرسالة'),
      mobileRole: 'primary',
      sortValue: row => row.subject,
      cell: row => (
        <div className="min-w-0">
          <div className="truncate font-medium text-text" dir="auto">{row.subject || tx('(no subject)', '(بلا موضوع)')}</div>
          <Bdi className="block truncate text-[13px] text-muted">{row.from || tx('Empty sender', 'مرسل فارغ')}</Bdi>
        </div>
      ),
    },
    { id: 'at', header: tx('Received', 'وقت الوصول'), mobileRole: 'secondary', sortValue: row => row.at, cell: row => <Bdi>{formatDateTime(row.at, locale)}</Bdi> },
    { id: 'size', header: tx('Size', 'الحجم'), align: 'end', numeric: true, mobileRole: 'metric', sortValue: row => row.size, cell: row => <Bdi>{formatBytes(row.size, locale)}</Bdi> },
    {
      id: 'actions',
      header: t('common.actions'),
      align: 'end',
      mobileRole: 'actions',
      cell: row => (
        <ActionMenu
          label={`${t('common.actions')} ${row.from}`}
          items={[
            { id: 'read', label: tx('Read', 'قراءة'), icon: <Eye className="size-4" aria-hidden="true" />, onSelect: () => void openMessage(row) },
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
    verify: tx('Verification request', 'طلب التحقق'),
    released: tx('Message delivered', 'إشعار التسليم'),
    failed: tx('Reply not matched', 'ردّ غير مطابق'),
    deny: tx('Sender refused', 'رفض المرسل'),
  }
  const listLabels: Record<ListName, { label: string; hint: string }> = {
    allow: { label: tx('Allow', 'السماح'), hint: tx('Delivered without verification.', 'تُسلَّم دون تحقق.') },
    ignore: { label: tx('Ignore', 'التجاهل'), hint: tx('Deleted with no reply.', 'تُحذف دون رد.') },
    deny: { label: tx('Refuse', 'الرفض'), hint: tx('Deleted, and the sender is told.', 'تُحذف ويُبلَّغ المرسل.') },
  }
  const days = queue.data?.days ?? []
  const setNotice = (change: Partial<NoticeTemplate>) =>
    form.set('templates', { ...values.templates, [template]: { ...values.templates[template], ...change } })

  return (
    <div className="space-y-6">
      {!ready && (
        <ErrorState
          title={tx('Sender verification cannot run on this server yet', 'لا يمكن تشغيل التحقق من المرسلين على هذا الخادم بعد')}
          message={tx(
            'The mail server has no module for external filter programs. Settings are saved, but no message is held.',
            'لا يملك خادم البريد وحدة برامج التصفية الخارجية. تُحفظ الإعدادات ولكن لا تُحتجز أي رسالة.',
          )}
        />
      )}

      <Card>
        <CardHeader
          title={tx('Verification', 'التحقق')}
          subtitle={<Bdi>{view.context.mailbox}</Bdi>}
          actions={
            <StatusBadge
              tone={view.host.active ? 'ok' : view.config.enabled ? 'warn' : 'neutral'}
              label={view.host.active ? tx('Holding mail', 'يحتجز الرسائل') : view.config.enabled ? tx('Not running', 'لا يعمل') : t('common.disabled')}
            />
          }
        />
        <CardBody>
          <form className="ds-form" noValidate onSubmit={(event) => { event.preventDefault(); void saveSettings() }}>
            <LiveFormNotice form={form} />
            {problem?.at === 'settings' && <ErrorState message={problem.message} unknownOutcome={problem.unknownOutcome} />}
            <div className="grid grid-cols-1 gap-4 sm:grid-cols-3">
              <Switch
                label={tx('Hold mail from unknown senders', 'احتجاز رسائل المرسلين غير المعروفين')}
                checked={values.enabled}
                onCheckedChange={value => form.set('enabled', value)}
              />
              <Switch
                label={tx('Allow people this mailbox writes to', 'السماح لمن يراسلهم هذا الصندوق')}
                checked={values.autoAllowSent}
                onCheckedChange={value => form.set('autoAllowSent', value)}
              />
              <Switch
                label={tx('Allow everyone named in an allowed message', 'السماح لكل من يرد في رسالة مسموحة')}
                checked={values.allowByAssociation}
                onCheckedChange={value => form.set('allowByAssociation', value)}
              />
            </div>
            <div className="grid grid-cols-1 gap-4 sm:grid-cols-3">
              <Field label={tx('Name in the notices', 'الاسم في الإشعارات')}>
                {({ id }) => <Input id={id} value={values.displayName} maxLength={100} onChange={event => form.set('displayName', event.target.value)} />}
              </Field>
              <Field label={tx('Keep held messages (days)', 'مدة حفظ الرسائل المحتجزة (أيام)')}>
                {({ id }) => <Input id={id} type="number" min={1} max={365} technicalLtr value={values.retentionDays} onChange={event => form.set('retentionDays', event.target.value)} />}
              </Field>
              <Field label={tx('Deliver below spam score', 'التسليم دون درجة إزعاج')} hint={tx('From -100 to 100.', 'من -100 إلى 100.')}>
                {({ id, describedBy }) => <Input id={id} aria-describedby={describedBy} type="number" min={-100} max={100} step="0.1" technicalLtr value={values.spamBypass} onChange={event => form.set('spamBypass', event.target.value)} />}
              </Field>
            </div>
            <div className="grid grid-cols-1 gap-4 sm:grid-cols-2">
              <Field label={tx('Other addresses of this mailbox', 'عناوين أخرى لهذا الصندوق')} hint={tx('One per line.', 'عنوان في كل سطر.')}>
                {({ id, describedBy }) => <textarea id={id} aria-describedby={describedBy} rows={3} dir="ltr" className="ds-input font-mono" value={values.extraAddresses} onChange={event => form.set('extraAddresses', event.target.value)} />}
              </Field>
              <Field label={tx('Copy allowed mail to', 'إرسال نسخة من البريد المسموح إلى')} hint={tx('One per line, at most 8.', 'عنوان في كل سطر، 8 كحد أقصى.')}>
                {({ id, describedBy }) => <textarea id={id} aria-describedby={describedBy} rows={3} dir="ltr" className="ds-input font-mono" value={values.forward} onChange={event => form.set('forward', event.target.value)} />}
              </Field>
            </div>
            <div className="grid grid-cols-1 gap-4 sm:grid-cols-2">
              <Field label={tx('Notice', 'الإشعار')}>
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
                label={tx('Subject', 'الموضوع')}
                hint={template === 'verify' ? tx('Must contain verify#{token}.', 'يجب أن يحتوي على verify#{token}.') : undefined}
              >
                {({ id, describedBy }) => <Input id={id} aria-describedby={describedBy} dir="auto" maxLength={200} value={values.templates[template].subject} onChange={event => setNotice({ subject: event.target.value })} />}
              </Field>
            </div>
            <Field label={tx('Text', 'النص')} hint={tx('{mailbox} and {subject} are filled in.', 'يُستبدل {mailbox} و{subject} تلقائيًا.')}>
              {({ id, describedBy }) => <textarea id={id} aria-describedby={describedBy} rows={6} dir="auto" maxLength={4000} className="ds-input" value={values.templates[template].body} onChange={event => setNotice({ body: event.target.value })} />}
            </Field>
            <div className="flex flex-wrap justify-end gap-2">
              <Button variant="ghost" onClick={() => setNotice(view.defaults[template])}>{tx('Use the default notice', 'استخدام الإشعار الافتراضي')}</Button>
              <Button type="submit" variant="primary" loading={busy === 'settings'}>{t('common.save')}</Button>
            </div>
          </form>
        </CardBody>
      </Card>

      {ready && (
        <Card>
          <CardHeader title={tx('Held messages', 'الرسائل المحتجزة')} subtitle={tx('Waiting for their sender to answer.', 'بانتظار رد مرسليها.')} />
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
                  getRowId={row => row.id}
                  getRowLabel={row => row.subject || row.from}
                  selectable
                  bulkActions={heldActions.map(item => ({
                    id: item.id,
                    label: item.label,
                    variant: item.confirm ? 'danger' as const : 'secondary' as const,
                    onAction: (rows: readonly HeldMessage[]) => choose(item.id, item.confirm, rows.slice(0, 100)),
                  }))}
                  searchable
                  searchMatcher={(row, query) => `${row.from} ${row.subject}`.toLowerCase().includes(query.toLowerCase())}
                  toolbarExtra={days.length > 1 ? (
                    <Select
                      ariaLabel={tx('Day', 'اليوم')}
                      value={queue.data?.day ?? day}
                      onValueChange={setDay}
                      options={days.map(item => ({ value: item.day, label: `${item.day} (${item.count})` }))}
                    />
                  ) : undefined}
                  emptyTitle={tx('No message is held', 'لا توجد رسائل محتجزة')}
                  emptyDescription={tx('Mail from a sender who has not confirmed waits here.', 'تنتظر هنا رسائل المرسلين الذين لم يؤكدوا بعد.')}
                />
              )}
            </div>
          </CardBody>
        </Card>
      )}

      {ready && (
        <Card>
          <CardHeader
            title={tx('Sender rules', 'قواعد المرسلين')}
            subtitle={tx('One rule per line: an address, or from, to or subject with * and ?.', 'قاعدة في كل سطر: عنوان، أو from أو to أو subject مع * و?.')}
          />
          <CardBody>
            {view.lists ? (
              <form className="ds-form" noValidate onSubmit={(event) => { event.preventDefault(); void saveLists() }}>
                <LiveFormNotice form={lists} />
                {problem?.at === 'lists' && <ErrorState message={problem.message} unknownOutcome={problem.unknownOutcome} />}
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
                  <Button type="submit" variant="primary" loading={busy === 'lists'}>{tx('Save rules', 'حفظ القواعد')}</Button>
                </div>
              </form>
            ) : (
              <ErrorState message={tx('The rules of this mailbox could not be read.', 'تعذرت قراءة قواعد هذا الصندوق.')} onRetry={() => void reload()} />
            )}
          </CardBody>
        </Card>
      )}

      <Drawer
        open={opened !== null}
        onOpenChange={(open) => { if (!open) setOpened(null) }}
        title={opened?.row.subject || tx('(no subject)', '(بلا موضوع)')}
        description={opened?.row.from}
        footer={<Button variant="secondary" onClick={() => setOpened(null)}>{t('common.close')}</Button>}
      >
        {opened?.error ? (
          <ErrorState message={opened.error} />
        ) : opened?.view ? (
          <div className="space-y-4">
            {opened.view.truncated && <p className="text-[13px] text-muted">{tx('Only the start of this message is shown.', 'يظهر بداية هذه الرسالة فقط.')}</p>}
            <CodeBlock title={tx('Headers', 'الترويسات')} language="text" code={opened.view.headers} />
            <CodeBlock title={tx('Message', 'الرسالة')} language="text" code={opened.view.body} />
          </div>
        ) : (
          <TableSkeleton rows={4} columns={1} />
        )}
      </Drawer>

      <ConfirmDialog
        open={pending !== null}
        onOpenChange={(open) => { if (!open) setPending(null) }}
        title={heldActions.find(item => item.id === pending?.action)?.label ?? ''}
        description={pending?.action === 'delete'
          ? tx(`Held messages to delete: ${pending.rows.length}. They are never delivered. This cannot be undone.`, `الرسائل المحتجزة التي ستُحذف: ${pending.rows.length}. لن تُسلَّم أبدًا، ولا يمكن التراجع.`)
          : tx('Every held message from these senders is deleted, and a rule is added for each sender. You can remove the rules later, but the messages do not come back.', 'تُحذف كل الرسائل المحتجزة من هؤلاء المرسلين وتُضاف قاعدة لكل مرسل. يمكنك إزالة القواعد لاحقًا، لكن الرسائل لا تعود.')}
        targetLabel={pending ? [...new Set(pending.rows.map(row => row.from))].join(', ') : undefined}
        destructive
        onConfirm={async () => {
          if (pending) await act(pending.action, pending.rows)
        }}
      />
    </div>
  )
}
