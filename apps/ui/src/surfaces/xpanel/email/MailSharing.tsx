import { Trash2, UserPlus } from 'lucide-react'
import { useState } from 'react'
import { Bdi } from '../../../components/Bdi.tsx'
import { Button, ConfirmDialog, Drawer, EmptyState, ErrorState, Field, Form, OptionCards, Select, StatusBadge, Switch, TableSkeleton, useToast } from '../../../components/index.ts'
import { apiDelete, apiGet, apiPost } from '../../../lib/api-client.ts'
import { useI18n } from '../../../lib/i18n.tsx'
import { useLiveResource } from '../../../lib/live-resource.ts'
import { mailFolderLabel } from '../../../lib/mail-folders.ts'
import { messageOf } from '../../mailbox-tools.ts'

type Rights = 'read' | 'write'

interface Share {
  readonly id: string
  readonly with: string
  readonly folder?: string | null
  readonly rights: Rights
  readonly sendAs: boolean
}

interface Received {
  readonly owner: string
  readonly shownAs: string
  readonly folder?: string | null
  readonly rights: Rights
  readonly sendAs: boolean
}

interface SharesView {
  readonly mailbox: string
  readonly shares: readonly Share[]
  readonly received: readonly Received[]
  readonly mailboxes: readonly string[]
  readonly folders: readonly string[] | null
  readonly limit: number
}

const WHOLE = '*'
const NEW = { with: '', folder: WHOLE, rights: 'read' as Rights, sendAs: false }

/** Who else sees a mailbox: a colleague of the same account, the whole mailbox or one folder. */
export function MailSharing({ userId, mailbox, onClose }: { readonly userId: string; readonly mailbox: string; readonly onClose: () => void }) {
  const path = `/api/service-users/${encodeURIComponent(userId)}/shares`
  const { locale, t } = useI18n()
  const { pushToast } = useToast()
  const { data, loading, error, reload } = useLiveResource(signal => apiGet<SharesView>(path, { signal }), { deps: [path] })
  const [adding, setAdding] = useState(false)
  const [values, setValues] = useState(NEW)
  const [busy, setBusy] = useState(false)
  const [problem, setProblem] = useState<string | null>(null)
  const [gone, setGone] = useState<Share | null>(null)

  const save = async () => {
    setBusy(true)
    setProblem(null)
    try {
      await apiPost(path, { ...values, folder: values.folder === WHOLE ? null : values.folder })
      pushToast({ tone: 'ok', title: t('mailboxTools.sharing.saved') })
      setAdding(false)
      setValues(NEW)
      await reload()
    } catch (err) {
      setProblem(messageOf(err, t('states.errorDefaultBody')))
    } finally {
      setBusy(false)
    }
  }
  const remove = async () => {
    if (!gone) return
    await apiDelete(`${path}/${gone.id}`)
    pushToast({ tone: 'ok', title: t('mailboxTools.sharing.removed') })
    await reload()
  }
  const part = (folder?: string | null) => folder ? mailFolderLabel(folder, locale) : t('mailboxTools.sharing.whole')
  const facts = (row: Share | Received) => (
    <div className="flex flex-wrap items-center gap-2 text-[13px] leading-(--ds-lh-13) text-text-2">
      <span dir="auto">{part(row.folder)}</span>
      <StatusBadge tone="neutral" label={t(`mailboxTools.sharing.rights.${row.rights}`)} />
      {row.sendAs && <StatusBadge tone="info" label={t('mailboxTools.sharing.sendsAs')} />}
    </div>
  )
  return (
    <Drawer
      open
      onOpenChange={next => { if (!next) onClose() }}
      title={t('mailboxTools.sharing.title')}
      description={<Bdi className="font-mono wrap-anywhere">{mailbox}</Bdi>}
      footer={adding ? (
        <>
          <Button disabled={busy} onClick={() => setAdding(false)}>{t('common.cancel')}</Button>
          <Button variant="primary" type="submit" form="mail-share" loading={busy}>{t('mailboxTools.sharing.save')}</Button>
        </>
      ) : <Button onClick={onClose}>{t('common.close')}</Button>}
    >
      {loading ? <TableSkeleton rows={2} columns={2} /> : error || !data ? (
        <ErrorState message={messageOf(error, t('states.errorDefaultBody'))} onRetry={reload} />
      ) : adding ? (
        <Form id="mail-share" className="ds-form" onSubmit={() => void save()}>
          {problem && <p role="alert" className="text-bad wrap-anywhere">{problem}</p>}
          <Field label={t('mailboxTools.sharing.with')} required name="with">
            {({ id }) => (
              <Select id={id} value={values.with} placeholder={t('mailboxTools.sharing.choose')} onValueChange={value => setValues(now => ({ ...now, with: value }))}
                options={data.mailboxes.map(value => ({ value, label: value }))} />
            )}
          </Field>
          <Field label={t('mailboxTools.sharing.what')} name="folder">
            {({ id }) => (
              <Select id={id} value={values.folder} onValueChange={folder => setValues(now => ({ ...now, folder }))}
                options={[
                  { value: WHOLE, label: t('mailboxTools.sharing.whole') },
                  ...(data.folders ?? []).map(value => ({ value, label: mailFolderLabel(value, locale) })),
                ]} />
            )}
          </Field>
          <OptionCards<Rights>
            legend={t('mailboxTools.sharing.may')}
            value={values.rights}
            onChange={rights => setValues(now => ({ ...now, rights }))}
            options={(['read', 'write'] as const).map(value => ({
              value, title: t(`mailboxTools.sharing.rights.${value}`), note: t(`mailboxTools.sharing.rightsNote.${value}`),
            }))}
          />
          <Switch checked={values.sendAs} onCheckedChange={sendAs => setValues(now => ({ ...now, sendAs }))}
            label={t('mailboxTools.sharing.sendAs')} description={t('mailboxTools.sharing.sendAsNote', { mailbox })} />
        </Form>
      ) : (
        <div className="space-y-8">
          <section className="space-y-4">
            {data.shares.length ? (
              <>
                <ul className="divide-y divide-line">
                  {data.shares.map(row => (
                    <li key={row.id} className="flex items-center gap-4 py-3">
                      <div className="min-w-0 grow space-y-2">
                        <Bdi className="block font-mono font-medium wrap-anywhere">{row.with}</Bdi>
                        {facts(row)}
                      </div>
                      <Button size="sm" variant="ghost" iconOnly leadingIcon={<Trash2 className="size-4 text-bad" aria-hidden="true" />}
                        aria-label={t('mailboxTools.sharing.removeOf', { mailbox: row.with })} onClick={() => setGone(row)} />
                    </li>
                  ))}
                </ul>
                <Button leadingIcon={<UserPlus className="size-4" aria-hidden="true" />}
                  disabled={data.shares.length >= data.limit} onClick={() => setAdding(true)}>{t('mailboxTools.sharing.add')}</Button>
              </>
            ) : (
              <EmptyState
                title={t('mailboxTools.sharing.noneTitle')}
                description={t(data.mailboxes.length ? 'mailboxTools.sharing.noneNote' : 'mailboxTools.sharing.needsAnother')}
                action={data.mailboxes.length ? (
                  <Button variant="primary" leadingIcon={<UserPlus className="size-4" aria-hidden="true" />} onClick={() => setAdding(true)}>
                    {t('mailboxTools.sharing.add')}
                  </Button>
                ) : undefined}
              />
            )}
          </section>
          {data.received.length > 0 && (
            <section className="space-y-2">
              <h3 className="font-semibold">{t('mailboxTools.sharing.received')}</h3>
              <ul className="divide-y divide-line">
                {data.received.map(row => (
                  <li key={row.owner + (row.folder ?? '')} className="space-y-2 py-3">
                    <Bdi className="block font-mono font-medium wrap-anywhere">{row.owner}</Bdi>
                    {facts(row)}
                    <p className="text-[13px] leading-(--ds-lh-13) text-text-2">
                      {t('mailboxTools.sharing.shownAs')} <Bdi className="font-mono wrap-anywhere">{row.shownAs}</Bdi>
                    </p>
                  </li>
                ))}
              </ul>
            </section>
          )}
        </div>
      )}
      <ConfirmDialog
        reversible
        open={gone !== null}
        onOpenChange={next => { if (!next) setGone(null) }}
        title={t('mailboxTools.sharing.remove')}
        description={t('mailboxTools.sharing.removeNote')}
        targetLabel={gone?.with ?? ''}
        confirmLabel={t('mailboxTools.sharing.remove')}
        onConfirm={remove}
      />
    </Drawer>
  )
}
