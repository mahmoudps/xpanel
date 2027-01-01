import { KeyRound, Plus } from 'lucide-react'
import { useId, useState } from 'react'
import {
  Bdi, Button, Card, CardBody, CardHeader, ConfirmDialog, DateCell, Dialog, EmptyState, ErrorState, Field, Form, Input, Skeleton, useForm, useToast,
} from '../components/index.ts'
import { apiDelete, apiGet, apiPost } from '../lib/api-client.ts'
import { useAuth } from '../lib/auth-context.tsx'
import { formatDateTime, toAsciiDigits } from '../lib/formatters.ts'
import { loadNamespace, useI18n } from '../lib/i18n.tsx'
import { useLiveResource } from '../lib/live-resource.ts'
import { makePasskey, passkeysWork, type CreationOptions } from '../lib/passkeys.ts'

await loadNamespace('signInSecurity')

const PATH = '/api/auth/passkeys'

interface OwnPasskey {
  readonly id: string
  readonly name: string
  readonly host: string
  readonly createdAt: string
  readonly lastUsedAt: string | null
}

interface PasskeysView {
  readonly available: boolean
  readonly host: string | null
  readonly limit: number
  /** The user signs in with a code too, so a new passkey asks for one. */
  readonly secondFactor: boolean
  readonly passkeys: readonly OwnPasskey[]
}

/** The signed-in user's own passkeys. */
export function PasskeysPanel() {
  const { t, locale } = useI18n()
  const { context } = useAuth()
  const { pushToast } = useToast()
  const { data, error, reload } = useLiveResource(signal => apiGet<PasskeysView>(PATH, { signal }))
  const [adding, setAdding] = useState(false)
  const [removing, setRemoving] = useState<OwnPasskey | null>(null)
  if (!data) {
    return error
      ? <ErrorState message={error instanceof Error ? toAsciiDigits(error.message) : t('states.errorDefaultBody')} onRetry={() => void reload()} />
      : <Skeleton heightClass="h-40" />
  }
  const works = data.available && passkeysWork(context)
  return (
    <Card>
      <CardHeader title={t('signInSecurity.passkeys')} subtitle={t('signInSecurity.passkeysHint')}
        actions={works && (
          <Button variant="secondary" size="sm" disabled={data.passkeys.length >= data.limit} leadingIcon={<Plus className="size-4" aria-hidden="true" />} onClick={() => setAdding(true)}>
            {t('signInSecurity.addPasskey')}
          </Button>
        )} />
      <CardBody className="space-y-4">
        {data.passkeys.length === 0 ? (
          <EmptyState icon={<KeyRound className="size-5" />} title={t('signInSecurity.noPasskeys')}
            description={works ? undefined : data.available ? t('signInSecurity.passkeysNotHere', { host: data.host ?? '' }) : t('signInSecurity.passkeysNeedName')} />
        ) : <>
          <ul className="list-none space-y-2 p-0">
            {data.passkeys.map(one => (
              <li key={one.id} className="flex flex-wrap items-center justify-between gap-3 rounded-control border border-line bg-subtle px-4 py-2">
                <div className="min-w-0">
                  <Bdi className="text-[14px] font-semibold text-text wrap-anywhere">{one.name}</Bdi>
                  <p className="text-[12px] text-muted">
                    {one.lastUsedAt
                      ? <>{t('signInSecurity.lastUsed')} <DateCell>{formatDateTime(one.lastUsedAt, locale)}</DateCell></>
                      : t('signInSecurity.neverUsed')}
                    {one.host !== data.host && <>{' · '}{t('signInSecurity.passkeyOfHost', { host: one.host })}</>}
                  </p>
                </div>
                <Button variant="ghost" size="sm" aria-label={t('signInSecurity.removePasskeyName', { name: one.name })} onClick={() => setRemoving(one)}>
                  {t('signInSecurity.removePasskey')}
                </Button>
              </li>
            ))}
          </ul>
          <p className="text-[13px] leading-(--ds-lh-13) text-text-2">{t('signInSecurity.passkeyLost')}</p>
        </>}
      </CardBody>
      {adding && <AddPasskey secondFactor={data.secondFactor} onClose={() => setAdding(false)} onAdded={reload} />}
      <ConfirmDialog open={removing !== null} onOpenChange={open => { if (!open) setRemoving(null) }} destructive reversible={false}
        title={t('signInSecurity.removePasskeyTitle')} description={t('signInSecurity.removePasskeyEffect')} targetLabel={removing?.name ?? ''}
        confirmLabel={t('signInSecurity.removePasskey')}
        onConfirm={async () => {
          await apiDelete(`${PATH}/${removing?.id}`)
          pushToast({ tone: 'ok', title: t('signInSecurity.passkeyRemoved') })
          await reload()
        }} />
    </Card>
  )
}

function AddPasskey({ secondFactor, onClose, onAdded }: {
  readonly secondFactor: boolean
  readonly onClose: () => void
  readonly onAdded: () => Promise<unknown>
}) {
  const { t } = useI18n()
  const { pushToast } = useToast()
  const id = useId()
  const form = useForm()
  const [name, setName] = useState('')
  const [password, setPassword] = useState('')
  const [code, setCode] = useState('')
  const [busy, setBusy] = useState(false)
  const [failure, setFailure] = useState<string | null>(null)
  const add = async () => {
    setBusy(true)
    setFailure(null)
    try {
      const asked = { currentPassword: password, ...(secondFactor && { totpCode: code.trim() }) }
      const credential = await makePasskey(await apiPost<CreationOptions>(`${PATH}/start`, asked, { silentAuth: true }))
      if (!credential) return setFailure(t('signInSecurity.passkeyNotGiven'))
      await apiPost(`${PATH}/finish`, { name: name.trim(), credential })
      pushToast({ tone: 'ok', title: t('signInSecurity.passkeyAdded') })
      onClose()
      await onAdded()
    } catch (err) {
      setFailure(err instanceof Error ? toAsciiDigits(err.message) : t('states.errorDefaultBody'))
    } finally {
      setBusy(false)
    }
  }
  return (
    <Dialog open onOpenChange={open => { if (!open) onClose() }} busy={busy} title={t('signInSecurity.addPasskey')} description={t('signInSecurity.addPasskeyHint')}
      footer={<>
        <Button variant="secondary" disabled={busy} onClick={onClose}>{t('common.cancel')}</Button>
        <Button variant="primary" type="submit" form={id} loading={busy}>{t('signInSecurity.continue')}</Button>
      </>}>
      <Form id={id} form={form} className="ds-form" onSubmit={event => { event.preventDefault(); void add() }}>
        {failure && <ErrorState message={failure} />}
        <Field label={t('signInSecurity.passkeyName')} hint={t('signInSecurity.passkeyNameHint')} required>
          {field => <Input id={field.id} aria-describedby={field.describedBy} value={name} maxLength={60} required data-dialog-initial onChange={event => setName(event.target.value)} />}
        </Field>
        <Field label={t('auth.currentPasswordLabel')} required>
          {field => (
            <Input id={field.id} type="password" value={password} autoComplete="current-password" allowPasswordToggle required
              onChange={event => setPassword(event.target.value)} />
          )}
        </Field>
        {secondFactor && (
          <Field label={t('auth.totpLabel')} required>
            {field => (
              <Input id={field.id} value={code} inputMode="numeric" autoComplete="one-time-code" technicalLtr required maxLength={8}
                onChange={event => setCode(event.target.value)} />
            )}
          </Field>
        )}
      </Form>
    </Dialog>
  )
}
