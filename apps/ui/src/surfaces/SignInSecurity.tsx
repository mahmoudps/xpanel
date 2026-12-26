import { Link2, Plus, Trash2 } from 'lucide-react'
import { useCallback, useMemo, useState, type FormEvent } from 'react'
import { useSearchParams } from 'react-router'
import {
  Bdi,
  Button,
  Card,
  CardBody,
  CardHeader,
  CodeBlock,
  ConfirmDialog,
  DataTable,
  DateCell,
  Dialog,
  EmptyState,
  ErrorState,
  Field,
  Form,
  Input,
  LiveFormNotice,
  Skeleton,
  StatusBadge,
  useToast,
  type DataTableColumn,
  type RowAction,
} from '../components/index.ts'
import { apiDelete, apiGet, apiPost, apiPut } from '../lib/api-client.ts'
import { formatDateTime, toAsciiDigits } from '../lib/formatters.ts'
import { useAuth } from '../lib/auth-context.tsx'
import { loadNamespace, useI18n } from '../lib/i18n.tsx'
import { useLiveForm, useLiveResource } from '../lib/live-resource.ts'

await loadNamespace('signInSecurity')

interface VerifiedAddress {
  readonly address: string
  readonly source: 'answered' | 'added'
  readonly createdAt: string
}

export interface SecurityQuestionsView {
  readonly policy: { readonly verifiedIpSignIn: boolean }
  readonly questions: readonly { readonly position: number; readonly question: string }[]
  readonly addresses: readonly VerifiedAddress[]
  readonly client: { readonly address: string | null; readonly verified: boolean }
  readonly limits: { readonly minQuestions: number; readonly maxQuestions: number; readonly maxAddresses: number }
}

interface Answered {
  readonly question: string
  readonly answer: string
}

const ROUTE = '/api/auth/security-questions'
const NOTHING: Answered = { question: '', answer: '' }

/** The saved questions, padded to the fewest a set can hold, with empty answers. */
export function questionRows(view: Pick<SecurityQuestionsView, 'questions' | 'limits'>): Answered[] {
  const rows = view.questions.map(({ question }) => ({ question, answer: '' }))
  while (rows.length < view.limits.minQuestions) rows.push(NOTHING)
  return rows
}

function useText() {
  const { locale, t } = useI18n()
  const { pushToast } = useToast()
  const failed = useCallback(
    (err: unknown) =>
      pushToast({
        tone: 'bad',
        title: t('signInSecurity.couldNotSave'),
        description: err instanceof Error ? toAsciiDigits(err.message) : t('states.errorDefaultBody'),
      }),
    [pushToast, t],
  )
  return { locale, t, pushToast, failed }
}

interface TotpSetup {
  readonly secret: string
  readonly qrCodeSvg?: string
  readonly recoveryCodes: readonly string[]
}

/** The signed-in user's own authenticator app: set up, confirm with a first code, switch off. */
export function TwoFactorPanel({ onChanged }: { readonly onChanged?: () => Promise<unknown> }) {
  const { t, pushToast, failed } = useText()
  const { me, refreshSession } = useAuth()
  const [password, setPassword] = useState('')
  const [code, setCode] = useState('')
  const [setup, setSetup] = useState<TotpSetup | null>(null)
  const [busy, setBusy] = useState(false)
  const enabled = me?.totpEnabled ?? false
  const unavailable = (me?.mfaMode ?? 'disabled') === 'disabled'

  const send = async (e: FormEvent, action: () => Promise<void>) => {
    e.preventDefault()
    setBusy(true)
    try {
      await action()
    } catch (err) {
      failed(err)
    } finally {
      setBusy(false)
    }
  }
  const changed = async (title: string) => {
    setSetup(null)
    setPassword('')
    setCode('')
    pushToast({ tone: 'ok', title })
    await Promise.all([refreshSession(), onChanged?.()])
  }
  const start = async () => {
    setSetup(await apiPost<TotpSetup>('/api/auth/2fa/setup', { password }, { silentAuth: true }))
    setPassword('')
  }
  const enable = async () => {
    await apiPost('/api/auth/2fa/enable', { code: code.trim() })
    await changed(t('signInSecurity.twofactorEnabled'))
  }
  const disable = async () => {
    const entered = code.trim()
    await apiPost(
      '/api/auth/2fa/disable',
      { password, ...(/^\d{6}$/.test(entered) ? { code: entered } : { recoveryCode: entered }) },
      { silentAuth: true },
    )
    await changed(t('signInSecurity.twofactorDisabled'))
  }

  const passwordField = (
    <Field label={t('auth.currentPasswordLabel')} required>
      {({ id }) => (
        <Input id={id} type="password" autoComplete="current-password" value={password} onChange={e => setPassword(e.target.value)} allowPasswordToggle required />
      )}
    </Field>
  )
  const codeField = (
    <Field
      label={t('auth.totpLabel')}
      hint={enabled ? t('signInSecurity.savedRecoveryCodeAlsoWorks') : undefined}
      required
    >
      {({ id }) => (
        <Input id={id} autoComplete="one-time-code" value={code} onChange={e => setCode(e.target.value)} placeholder="000000" technicalLtr required />
      )}
    </Field>
  )
  return (
    <Card>
      <CardHeader
        title={t('signInSecurity.authenticatorAppTotp')}
        actions={
          <StatusBadge
            tone={enabled ? 'ok' : 'neutral'}
            label={enabled ? t('common.active') : unavailable ? t('common.disabled') : t('signInSecurity.optional')}
          />
        }
      />
      <CardBody className="space-y-4">
        {unavailable ? (
          <EmptyState
            title={t('signInSecurity.twofactorEnrollmentDisabledDevelopmentMode')}
            description={t('signInSecurity.enableOptionalMfaProductionConfiguration')}
          />
        ) : enabled ? (
          <Form className="ds-form max-w-md" onSubmit={e => void send(e, disable)}>
            {passwordField}
            {codeField}
            <div>
              <Button type="submit" variant="danger" loading={busy}>{t('signInSecurity.disableTwofactor')}</Button>
            </div>
          </Form>
        ) : setup ? (
          <div className="flex flex-wrap items-start gap-6">
            {setup.qrCodeSvg && (
              <img
                src={`data:image/svg+xml;charset=utf-8,${encodeURIComponent(setup.qrCodeSvg)}`}
                alt={t('signInSecurity.authenticatorQrCode')}
                className="size-44 rounded-control border border-line"
              />
            )}
            <div className="min-w-0 flex-1 basis-60 space-y-4">
              <CodeBlock title={t('signInSecurity.manualKey')} language="text" code={setup.secret} />
              <CodeBlock
                title={t('signInSecurity.recoveryCodesSaveSecurely')}
                language="text"
                code={setup.recoveryCodes.join('\n')}
              />
              <Form className="ds-form max-w-sm" onSubmit={e => void send(e, enable)}>
                {codeField}
                <div className="flex flex-wrap gap-2">
                  <Button type="submit" variant="primary" loading={busy}>{t('signInSecurity.verifyEnable')}</Button>
                  <Button variant="secondary" onClick={() => setSetup(null)}>{t('common.cancel')}</Button>
                </div>
              </Form>
            </div>
          </div>
        ) : (
          <Form className="ds-form max-w-md" onSubmit={e => void send(e, start)}>
            {passwordField}
            <div>
              <Button type="submit" variant="primary" loading={busy}>{t('signInSecurity.setUpTwofactor')}</Button>
            </div>
          </Form>
        )}
      </CardBody>
    </Card>
  )
}

/** The signed-in user's own security questions and the addresses that are not asked them. */
export function SecurityQuestionsPanel({ totpEnabled }: { readonly totpEnabled: boolean }) {
  const { locale, t, pushToast, failed } = useText()
  const { data, loading, error, reload } = useLiveResource(signal => apiGet<SecurityQuestionsView>(ROUTE, { signal }))
  const saved = useMemo(() => (data ? questionRows(data) : null), [data])
  const form = useLiveForm<Answered[]>(saved, [NOTHING, NOTHING])
  const [password, setPassword] = useState('')
  const [address, setAddress] = useState('')
  const [busy, setBusy] = useState(false)

  const save = async (questions: readonly Answered[]) => {
    setBusy(true)
    try {
      const view = await apiPut<SecurityQuestionsView>(ROUTE, { currentPassword: password, questions }, { silentAuth: true })
      form.markSaved()
      form.setValues(questionRows(view))
      setPassword('')
      pushToast({
        tone: 'ok',
        title: questions.length
          ? t('signInSecurity.securityQuestionsSaved')
          : t('signInSecurity.securityQuestionsRemoved'),
      })
      await reload()
    } catch (err) {
      failed(err)
    } finally {
      setBusy(false)
    }
  }

  const changeAddress = useCallback(
    async (action: 'add' | 'remove', value: string) => {
      setBusy(true)
      try {
        await apiPost(`${ROUTE}/addresses`, { action, address: value })
        if (action === 'add') setAddress('')
        pushToast({
          tone: 'ok',
          title: action === 'add' ? t('signInSecurity.addressAdded') : t('signInSecurity.addressRemoved'),
        })
        await reload()
      } catch (err) {
        failed(err)
      } finally {
        setBusy(false)
      }
    },
    [failed, pushToast, reload, t],
  )

  const columns = useMemo<DataTableColumn<VerifiedAddress>[]>(
    () => [
      {
        id: 'address',
        header: t('signInSecurity.address'),
        sortValue: row => row.address,
        mobileRole: 'primary',
        cell: row => <Bdi className="font-mono">{row.address}</Bdi>,
      },
      {
        id: 'source',
        header: t('signInSecurity.verified'),
        mobileRole: 'secondary',
        cell: row => (row.source === 'answered' ? t('signInSecurity.answeringQuestions') : t('signInSecurity.added')),
      },
      {
        id: 'createdAt',
        header: t('signInSecurity.addedHeader'),
        sortValue: row => row.createdAt,
        mobileRole: 'metric',
        cell: row => <DateCell>{formatDateTime(row.createdAt, locale)}</DateCell>,
      },
    ],
    [locale, t],
  )

  const rowActions: readonly RowAction<VerifiedAddress>[] = [
    {
      id: 'remove',
      action: row => (
        <Button
          variant="ghost"
          size="sm"
          disabled={busy}
          aria-label={t('signInSecurity.removeAddress', { address: row.address })}
          onClick={() => void changeAddress('remove', row.address)}
        >
          <Trash2 className="size-4" aria-hidden="true" />
        </Button>
      ),
    },
  ]

  if (loading && !data) return <Skeleton heightClass="h-56" />
  if (!data) {
    return (
      <ErrorState
        message={error instanceof Error ? toAsciiDigits(error.message) : t('states.errorDefaultBody')}
        onRetry={reload}
      />
    )
  }

  const enforced = data.policy.verifiedIpSignIn
  const edit = (index: number, patch: Partial<Answered>) =>
    form.setValues(rows => rows.map((row, i) => (i === index ? { ...row, ...patch } : row)))
  const complete = form.values.every(row => row.question.trim() && row.answer.trim())

  return (
    <div className="grid min-w-0 grid-cols-1 items-start gap-6 xl:grid-cols-2">
      <Card>
        <CardHeader
          title={t('signInSecurity.securityQuestions')}
          subtitle={
            !enforced
              ? t('signInSecurity.signinDoesNotAskThem')
              : totpEnabled
                ? t('signInSecurity.authenticatorAppReplacesThemSignin')
                : t('signInSecurity.askedAfterPasswordWhenSign')
          }
          actions={
            <StatusBadge
              tone={data.questions.length ? 'ok' : 'neutral'}
              label={data.questions.length ? t('signInSecurity.saved') : t('signInSecurity.notSet')}
            />
          }
        />
        <CardBody>
          <Form
            className="ds-form"
            aria-label={t('signInSecurity.securityQuestions')}
            onSubmit={(event: FormEvent) => {
              event.preventDefault()
              void save(form.values)
            }}
          >
            <LiveFormNotice form={form} />
            {form.values.map((row, index) => (
              <div key={index} className="grid min-w-0 gap-4 sm:grid-cols-2">
                <Field label={t('signInSecurity.questionIndex', { index: index + 1 })} required>
                  {({ id }) => (
                    <Input id={id} value={row.question} maxLength={200} required
                      onChange={event => edit(index, { question: event.target.value })} />
                  )}
                </Field>
                <Field label={t('signInSecurity.answerIndex', { index: index + 1 })} required>
                  {({ id }) => (
                    <Input id={id} type="password" value={row.answer} maxLength={200} autoComplete="off" allowPasswordToggle required
                      onChange={event => edit(index, { answer: event.target.value })} />
                  )}
                </Field>
              </div>
            ))}
            <div className="flex flex-wrap gap-2">
              <Button
                variant="secondary"
                size="sm"
                leadingIcon={<Plus className="size-4" aria-hidden="true" />}
                disabled={busy || form.values.length >= data.limits.maxQuestions}
                onClick={() => form.setValues(rows => [...rows, NOTHING])}
              >
                {t('signInSecurity.addQuestion')}
              </Button>
              <Button
                variant="ghost"
                size="sm"
                disabled={busy || form.values.length <= data.limits.minQuestions}
                onClick={() => form.setValues(rows => rows.slice(0, -1))}
              >
                {t('signInSecurity.removeLastQuestion')}
              </Button>
            </div>
            <Field
              label={t('auth.currentPasswordLabel')}
              hint={t('signInSecurity.savedAnswersNeverShownEnter')}
              required
            >
              {({ id, describedBy }) => (
                <Input id={id} aria-describedby={describedBy} type="password" value={password} autoComplete="current-password"
                  allowPasswordToggle required onChange={event => setPassword(event.target.value)} />
              )}
            </Field>
            <div className="flex flex-wrap gap-2">
              <Button type="submit" variant="primary" loading={busy} disabled={!password || !complete}>
                {t('signInSecurity.saveQuestions')}
              </Button>
              {data.questions.length > 0 && (
                <Button variant="danger" disabled={busy || !password} onClick={() => void save([])}>
                  {t('signInSecurity.removeAllQuestions')}
                </Button>
              )}
            </div>
          </Form>
        </CardBody>
      </Card>

      <div className="min-w-0 space-y-4">
        <Card>
          <CardHeader
            title={t('signInSecurity.verifiedAddresses')}
            subtitle={
              data.client.address && (
                <>
                  {t('signInSecurity.deviceSigns')} <Bdi>{data.client.address}</Bdi>
                </>
              )
            }
            actions={data.client.verified && <StatusBadge tone="ok" label={t('signInSecurity.verifiedLabel')} />}
          />
          <CardBody>
            <Form
              className="ds-form"
              onSubmit={(event: FormEvent) => {
                event.preventDefault()
                void changeAddress('add', address)
              }}
            >
              <Field
                label={t('signInSecurity.address')}
                hint={t('signInSecurity.ipv4Ipv6AddressIpv4Address')}
                required
              >
                {({ id, describedBy }) => (
                  <Input id={id} aria-describedby={describedBy} value={address} technicalLtr required maxLength={64}
                    onChange={event => setAddress(event.target.value)} />
                )}
              </Field>
              <div className="flex flex-wrap gap-2">
                <Button type="submit" variant="secondary" disabled={busy || !address.trim()}>
                  {t('signInSecurity.addAddress')}
                </Button>
                {data.client.address && !data.client.verified && (
                  <Button variant="ghost" disabled={busy} onClick={() => void changeAddress('add', data.client.address ?? '')}>
                    {t('signInSecurity.addDevice')}
                  </Button>
                )}
              </div>
            </Form>
          </CardBody>
        </Card>
        <DataTable
          rows={data.addresses}
          columns={columns}
          rowActions={rowActions}
          getRowId={row => row.address}
          searchable={false}
          scrollRegionLabel={t('signInSecurity.verifiedAddresses')}
          emptyTitle={t('signInSecurity.noVerifiedAddresses')}
          emptyDescription={t('signInSecurity.addressAddedHereWhenAnswer')}
        />
      </div>
    </div>
  )
}

interface LinkedIdentity {
  readonly id: string
  readonly providerId: string
  readonly issuer: string
  readonly subject: string
  readonly label: string | null
  readonly createdAt: string
  readonly lastUsedAt: string | null
}

interface IdentitiesView {
  readonly identities: readonly LinkedIdentity[]
  readonly providers: readonly { readonly id: string; readonly label: string }[]
}

const IDENTITIES = '/api/auth/external-identities'

/** The identities of other services that may sign this user in, and the way to link another. */
export function ExternalIdentitiesPanel({ hideWhenUnavailable = false }: { readonly hideWhenUnavailable?: boolean }) {
  const { locale, t, pushToast } = useText()
  const [searchParams] = useSearchParams()
  const { data, loading, error, reload } = useLiveResource(signal => apiGet<IdentitiesView>(IDENTITIES, { signal }))
  const [target, setTarget] = useState<IdentitiesView['providers'][number] | null>(null)
  const [unlink, setUnlink] = useState<LinkedIdentity | null>(null)
  const [password, setPassword] = useState('')
  const [busy, setBusy] = useState(false)
  const [failure, setFailure] = useState<string | null>(null)
  const outcome = searchParams.get('external')
  const name = (identity: LinkedIdentity) => identity.label ?? identity.subject

  const start = async () => {
    if (!target) return
    setBusy(true)
    setFailure(null)
    try {
      const { authorizationUrl } = await apiPost<{ authorizationUrl: string }>(`${IDENTITIES}/start`, {
        providerId: target.id,
        currentPassword: password,
      }, { silentAuth: true })
      window.location.assign(authorizationUrl)
    } catch (err) {
      setFailure(err instanceof Error ? toAsciiDigits(err.message) : t('states.errorDefaultBody'))
      setBusy(false)
    }
  }

  if (!data) {
    if (loading) return hideWhenUnavailable ? null : <Skeleton heightClass="h-40" />
    return (
      <ErrorState
        message={error instanceof Error ? toAsciiDigits(error.message) : t('states.errorDefaultBody')}
        onRetry={reload}
      />
    )
  }
  if (hideWhenUnavailable && !data.providers.length && !data.identities.length && !outcome) return null

  return (
    <Card>
      <CardHeader
        title={t('signInSecurity.linkedIdentities')}
        subtitle={t('signInSecurity.signAccountAlreadyHaveElsewhere')}
      />
      <CardBody className="space-y-4">
        {outcome === 'failed' && (
          <ErrorState title={t('signInSecurity.identityNotLinkedTryAgain')} />
        )}
        {outcome === 'linked' && (
          <p role="status">
            <StatusBadge tone="ok" label={t('signInSecurity.identityLinkedSign')} />
          </p>
        )}
        {data.identities.length > 0 ? (
          <ul className="list-none space-y-2 p-0">
            {data.identities.map(identity => (
              <li key={identity.id} className="flex flex-wrap items-center justify-between gap-3 rounded-control border border-line bg-subtle px-4 py-2">
                <div className="min-w-0">
                  <Bdi className="text-[14px] font-semibold text-text wrap-anywhere">{name(identity)}</Bdi>
                  <div className="text-[12px] text-muted">
                    {data.providers.find(p => p.id === identity.providerId)?.label ?? <Bdi>{identity.issuer}</Bdi>}
                    {' · '}
                    {identity.lastUsedAt
                      ? <>{t('signInSecurity.lastUsed')} <Bdi>{formatDateTime(identity.lastUsedAt, locale)}</Bdi></>
                      : t('signInSecurity.neverUsed')}
                  </div>
                </div>
                <Button variant="ghost" size="sm" aria-label={t('signInSecurity.unlinkName', { name: name(identity) })} onClick={() => setUnlink(identity)}>
                  {t('signInSecurity.unlink')}
                </Button>
              </li>
            ))}
          </ul>
        ) : data.providers.length > 0 ? (
          <p className="text-[14px] leading-(--ds-lh-14) text-muted">{t('signInSecurity.noIdentityLinkedYet')}</p>
        ) : (
          <EmptyState
            title={t('signInSecurity.noIdentityProviders')}
            description={t('signInSecurity.serverAdministratorHasNotOpened')}
          />
        )}
        {data.providers.length > 0 && (
          <div className="flex flex-wrap gap-2">
            {data.providers.map(provider => (
              <Button
                key={provider.id}
                variant="secondary"
                leadingIcon={<Link2 className="size-4" aria-hidden="true" />}
                onClick={() => {
                  setPassword('')
                  setFailure(null)
                  setTarget(provider)
                }}
              >
                {t('signInSecurity.linkLabel', { label: provider.label })}
              </Button>
            ))}
          </div>
        )}
      </CardBody>

      <Dialog
        open={target !== null}
        onOpenChange={(open) => { if (!open) setTarget(null) }}
        busy={busy}
        title={t('signInSecurity.linkLabel', { label: target?.label ?? '' })}
        description={t('signInSecurity.confirmPasswordSignProviderCome')}
        footer={
          <>
            <Button variant="secondary" disabled={busy} onClick={() => setTarget(null)}>{t('common.cancel')}</Button>
            <Button variant="primary" loading={busy} disabled={!password} onClick={() => void start()}>
              {t('signInSecurity.continue')}
            </Button>
          </>
        }
      >
        <div className="ds-form">
          {failure && <ErrorState message={failure} />}
          <Field label={t('auth.currentPasswordLabel')} required>
            {({ id }) => (
              <Input id={id} type="password" value={password} autoComplete="current-password" allowPasswordToggle required data-dialog-initial
                onChange={event => setPassword(event.target.value)} />
            )}
          </Field>
        </div>
      </Dialog>
      <ConfirmDialog
        reversible
        open={unlink !== null}
        onOpenChange={(open) => { if (!open) setUnlink(null) }}
        title={t('signInSecurity.unlinkIdentity')}
        description={t('signInSecurity.identityNoLongerSignPassword')}
        targetLabel={unlink ? name(unlink) : ''}
        destructive
        confirmLabel={t('signInSecurity.unlink')}
        onConfirm={async () => {
          if (!unlink) return
          await apiDelete(`${IDENTITIES}/${unlink.id}`)
          pushToast({ tone: 'ok', title: t('signInSecurity.identityUnlinked') })
          await reload()
        }}
      />
    </Card>
  )
}
