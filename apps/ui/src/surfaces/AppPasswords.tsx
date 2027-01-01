import { KeyRound, Trash2 } from 'lucide-react'
import { useState } from 'react'
import {
  Button, CodeBlock, ConfirmDialog, DataTable, Dialog, ErrorState, Field, Form, Input, Switch, TableSkeleton, useToast,
  type DataTableColumn,
} from '../components/index.ts'
import { apiDelete, apiGet, apiPost, apiPut } from '../lib/api-client.ts'
import { formatDateTime } from '../lib/formatters.ts'
import { useI18n } from '../lib/i18n.tsx'
import { useLiveResource } from '../lib/live-resource.ts'
import { Bdi } from '../components/Bdi.tsx'
import { messageOf } from './mailbox-tools.ts'

interface AppPassword {
  readonly id: string
  readonly label: string
  readonly createdAt: string
}

interface PasswordsView {
  readonly mailbox: string
  readonly passwords: readonly AppPassword[]
  readonly appPasswordsOnly: boolean
  readonly limit: number
  /** Only in the answer that made it. */
  readonly password?: string
}

/**
 * The passwords of a mailbox's devices: of `userId`, for the owner of its account, or of the mailbox signed in,
 * which proves with its password that it is not just an open window.
 */
export function AppPasswords({ userId, fixed = false }: {
  readonly userId?: string
  /** Somebody signed in in the place of the mailbox sees the devices and changes nothing. */
  readonly fixed?: boolean
}) {
  const asksPassword = !userId
  const path = userId ? `/api/service-users/${encodeURIComponent(userId)}/app-passwords` : '/api/webmail/security/app-passwords'
  const { locale, t } = useI18n()
  const { pushToast } = useToast()
  const { data, loading, error, reload } = useLiveResource(signal => apiGet<PasswordsView>(path, { signal }), { deps: [path] })
  const [step, setStep] = useState<'add' | 'only' | null>(null)
  const [label, setLabel] = useState('')
  const [password, setPassword] = useState('')
  const [made, setMade] = useState<string | null>(null)
  const [busy, setBusy] = useState(false)
  const [problem, setProblem] = useState<string | null>(null)
  const [gone, setGone] = useState<AppPassword | null>(null)

  if (loading) return <TableSkeleton rows={2} columns={3} />
  if (error || !data) return <ErrorState message={messageOf(error, t('states.errorDefaultBody'))} onRetry={reload} />

  const open = (next: 'add' | 'only') => {
    setLabel('')
    setPassword('')
    setMade(null)
    setProblem(null)
    setStep(next)
  }
  const send = async (next: 'add' | 'only') => {
    setBusy(true)
    setProblem(null)
    const proof = asksPassword ? { password } : {}
    try {
      if (next === 'add') {
        const view = await apiPost<PasswordsView>(path, { label: label.trim(), ...proof }, { silentAuth: true })
        setMade(view.password ?? null)
      } else {
        await apiPut(path, { appPasswordsOnly: !data.appPasswordsOnly, ...proof }, { silentAuth: true })
        setStep(null)
        pushToast({ tone: 'ok', title: t('mailboxTools.appPasswords.onlySaved') })
      }
      await reload()
    } catch (err) {
      setProblem(messageOf(err, t('states.errorDefaultBody')))
    } finally {
      setPassword('')
      setBusy(false)
    }
  }
  const remove = async () => {
    if (!gone) return
    await apiDelete(`${path}/${gone.id}`)
    pushToast({ tone: 'ok', title: t('mailboxTools.appPasswords.removed') })
    await reload()
  }

  const full = data.passwords.length >= data.limit
  const columns: DataTableColumn<AppPassword>[] = [
    { id: 'label', header: t('mailboxTools.appPasswords.device'), mobileRole: 'primary', sortValue: row => row.label, cell: row => <span className="font-medium wrap-anywhere" dir="auto">{row.label}</span> },
    { id: 'created', header: t('mailboxTools.appPasswords.created'), sortValue: row => row.createdAt, cell: row => <Bdi>{formatDateTime(row.createdAt, locale)}</Bdi> },
  ]
  const proof = asksPassword && (
    <Field label={t('auth.currentPasswordLabel')} required name="password">
      {({ id }) => (
        <Input id={id} type="password" autoComplete="current-password" allowPasswordToggle value={password}
          onChange={event => setPassword(event.target.value)} disabled={busy} />
      )}
    </Field>
  )
  return (
    <div className="space-y-6">
      <div className="flex flex-wrap items-start justify-between gap-4">
        <p className="min-w-0 max-w-prose grow basis-64 text-[14px] leading-(--ds-lh-14) text-text-2">{t('mailboxTools.appPasswords.note')}</p>
        <Button variant="primary" leadingIcon={<KeyRound className="size-4" aria-hidden="true" />} disabled={full || fixed} onClick={() => open('add')}>
          {t('mailboxTools.appPasswords.add')}
        </Button>
      </div>
      <DataTable
        rows={data.passwords}
        columns={columns}
        getRowId={row => row.id}
        searchable={data.passwords.length > 10}
        scrollRegionLabel={t('mailboxTools.appPasswords.title')}
        emptyTitle={t('mailboxTools.appPasswords.noneTitle')}
        emptyDescription={t('mailboxTools.appPasswords.noneNote')}
        rowActions={[{
          id: 'remove',
          action: row => (
            <Button size="sm" variant="ghost" iconOnly leadingIcon={<Trash2 className="size-4 text-bad" aria-hidden="true" />}
              disabled={fixed}
              aria-label={t('mailboxTools.appPasswords.removeOf', { label: row.label })} onClick={() => setGone(row)} />
          ),
        }]}
      />
      {(data.passwords.length > 0 || data.appPasswordsOnly) && (
        <Switch
          checked={data.appPasswordsOnly}
          onCheckedChange={() => { if (asksPassword) open('only'); else void send('only') }}
          disabled={busy || fixed}
          label={t('mailboxTools.appPasswords.only')}
          description={t('mailboxTools.appPasswords.onlyNote')}
        />
      )}
      {problem && !step && <p role="alert" className="text-bad wrap-anywhere">{problem}</p>}

      <Dialog
        open={step !== null}
        onOpenChange={next => { if (!next && !busy) setStep(null) }}
        title={t(step === 'only' ? 'mailboxTools.appPasswords.only' : 'mailboxTools.appPasswords.add')}
        footer={made ? <Button variant="primary" onClick={() => setStep(null)}>{t('common.close')}</Button> : (
          <>
            <Button onClick={() => setStep(null)} disabled={busy}>{t('common.cancel')}</Button>
            <Button variant="primary" type="submit" form="app-password" loading={busy}>
              {t(step === 'only' ? 'common.save' : 'mailboxTools.appPasswords.add')}
            </Button>
          </>
        )}
      >
        {made ? (
          <div className="space-y-4">
            <p>{t('mailboxTools.appPasswords.madeNote')}</p>
            <CodeBlock title={label} language="text" wrap code={made} />
            <p className="text-[13px] leading-(--ds-lh-13) text-text-2">
              {t('mailboxTools.appPasswords.userName')} <Bdi className="font-mono wrap-anywhere">{data.mailbox}</Bdi>
            </p>
          </div>
        ) : (
          <Form id="app-password" className="ds-form" onSubmit={() => { if (step) void send(step) }}>
            {problem && <p role="alert" className="text-bad wrap-anywhere">{problem}</p>}
            {step === 'add' && (
              <Field label={t('mailboxTools.appPasswords.device')} required name="label" hint={t('mailboxTools.appPasswords.deviceNote')}>
                {({ id, describedBy }) => (
                  <Input id={id} aria-describedby={describedBy} maxLength={64} value={label} dir="auto"
                    onChange={event => setLabel(event.target.value)} disabled={busy} />
                )}
              </Field>
            )}
            {proof}
          </Form>
        )}
      </Dialog>
      <ConfirmDialog
        reversible={false}
        open={gone !== null}
        onOpenChange={next => { if (!next) setGone(null) }}
        title={t('mailboxTools.appPasswords.remove')}
        description={t('mailboxTools.appPasswords.removeNote')}
        targetLabel={gone?.label ?? ''}
        confirmLabel={t('mailboxTools.appPasswords.remove')}
        onConfirm={remove}
      />
    </div>
  )
}
