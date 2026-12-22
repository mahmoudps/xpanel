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
  Dialog,
  EmptyState,
  ErrorState,
  Field,
  Input,
  LiveFormNotice,
  Skeleton,
  StatusBadge,
  useToast,
  type DataTableColumn,
} from '../components/index.ts'
import { apiDelete, apiGet, apiPost, apiPut } from '../lib/api-client.ts'
import { formatDateTime, toAsciiDigits } from '../lib/formatters.ts'
import { useAuth } from '../lib/auth-context.tsx'
import { useI18n } from '../lib/i18n.tsx'
import { useLiveForm, useLiveResource } from '../lib/live-resource.ts'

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
  const text = useCallback((en: string, ar: string) => toAsciiDigits(locale === 'ar' ? ar : en), [locale])
  const { pushToast } = useToast()
  const failed = useCallback(
    (err: unknown) =>
      pushToast({
        tone: 'bad',
        title: text('Could not save', 'تعذّر الحفظ'),
        description: err instanceof Error ? toAsciiDigits(err.message) : t('states.errorDefaultBody'),
      }),
    [pushToast, t, text],
  )
  return { locale, t, text, pushToast, failed }
}

interface TotpSetup {
  readonly secret: string
  readonly qrCodeSvg?: string
  readonly recoveryCodes: readonly string[]
}

/** The signed-in user's own authenticator app: set up, confirm with a first code, switch off. */
export function TwoFactorPanel({ onChanged }: { readonly onChanged?: () => Promise<unknown> }) {
  const { t, text, pushToast, failed } = useText()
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
    await changed(text('Two-factor enabled', 'تم تفعيل المصادقة الثنائية'))
  }
  const disable = async () => {
    const entered = code.trim()
    await apiPost(
      '/api/auth/2fa/disable',
      { password, ...(/^\d{6}$/.test(entered) ? { code: entered } : { recoveryCode: entered }) },
      { silentAuth: true },
    )
    await changed(text('Two-factor disabled', 'تم إيقاف المصادقة الثنائية'))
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
      hint={enabled ? text('A saved recovery code also works.', 'يمكن أيضًا إدخال رمز استرداد محفوظ.') : undefined}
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
        title={text('Authenticator app (TOTP)', 'تطبيق المصادقة (TOTP)')}
        actions={
          <StatusBadge
            tone={enabled ? 'ok' : 'neutral'}
            label={enabled ? t('common.active') : unavailable ? t('common.disabled') : text('Optional', 'اختيارية')}
          />
        }
      />
      <CardBody className="space-y-4">
        {unavailable ? (
          <EmptyState
            title={text('Two-factor enrollment disabled in development mode', 'تفعيل المصادقة الثنائية معطل في وضع التطوير')}
            description={text(
              'Enable optional MFA in production configuration to enroll authenticator apps.',
              'فعّل وضع المصادقة الاختياري في إعدادات الإنتاج لتسجيل تطبيقات المصادقة.',
            )}
          />
        ) : enabled ? (
          <form className="ds-form max-w-md" onSubmit={e => void send(e, disable)}>
            {passwordField}
            {codeField}
            <div>
              <Button type="submit" variant="danger" loading={busy}>{text('Disable two-factor', 'إيقاف المصادقة الثنائية')}</Button>
            </div>
          </form>
        ) : setup ? (
          <div className="flex flex-wrap items-start gap-6">
            {setup.qrCodeSvg && (
              <img
                src={`data:image/svg+xml;charset=utf-8,${encodeURIComponent(setup.qrCodeSvg)}`}
                alt={text('Authenticator QR code', 'رمز الاستجابة السريعة للمصادقة')}
                className="size-44 rounded-control border border-line"
              />
            )}
            <div className="min-w-0 flex-1 basis-60 space-y-4">
              <CodeBlock title={text('Manual key', 'المفتاح اليدوي')} language="text" code={setup.secret} />
              <CodeBlock
                title={text('Recovery codes (save securely)', 'رموز الاسترداد (احفظها بأمان)')}
                language="text"
                code={setup.recoveryCodes.join('\n')}
              />
              <form className="ds-form max-w-sm" onSubmit={e => void send(e, enable)}>
                {codeField}
                <div className="flex flex-wrap gap-2">
                  <Button type="submit" variant="primary" loading={busy}>{text('Verify & enable', 'تحقق وتفعيل')}</Button>
                  <Button variant="secondary" onClick={() => setSetup(null)}>{t('common.cancel')}</Button>
                </div>
              </form>
            </div>
          </div>
        ) : (
          <form className="ds-form max-w-md" onSubmit={e => void send(e, start)}>
            {passwordField}
            <div>
              <Button type="submit" variant="primary" loading={busy}>{text('Set up two-factor', 'إعداد المصادقة الثنائية')}</Button>
            </div>
          </form>
        )}
      </CardBody>
    </Card>
  )
}

/** The signed-in user's own security questions and the addresses that are not asked them. */
export function SecurityQuestionsPanel({ totpEnabled }: { readonly totpEnabled: boolean }) {
  const { locale, t, text, pushToast, failed } = useText()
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
          ? text('Security questions saved', 'تم حفظ أسئلة الأمان')
          : text('Security questions removed', 'تمت إزالة أسئلة الأمان'),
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
          title: action === 'add' ? text('Address added', 'تمت إضافة العنوان') : text('Address removed', 'تمت إزالة العنوان'),
        })
        await reload()
      } catch (err) {
        failed(err)
      } finally {
        setBusy(false)
      }
    },
    [failed, pushToast, reload, text],
  )

  const columns = useMemo<DataTableColumn<VerifiedAddress>[]>(
    () => [
      {
        id: 'address',
        header: text('Address', 'العنوان'),
        sortValue: row => row.address,
        mobileRole: 'primary',
        cell: row => <Bdi className="font-mono">{row.address}</Bdi>,
      },
      {
        id: 'source',
        header: text('Verified by', 'طريقة التوثيق'),
        mobileRole: 'secondary',
        cell: row => (row.source === 'answered' ? text('Answering the questions', 'الإجابة عن الأسئلة') : text('You added it', 'أضفته بنفسك')),
      },
      {
        id: 'createdAt',
        header: text('Added on', 'تاريخ الإضافة'),
        sortValue: row => row.createdAt,
        mobileRole: 'metric',
        cell: row => <Bdi>{formatDateTime(row.createdAt, locale)}</Bdi>,
      },
      {
        id: 'actions',
        header: t('common.actions'),
        align: 'end',
        mobileRole: 'actions',
        cell: row => (
          <Button
            variant="ghost"
            size="sm"
            disabled={busy}
            aria-label={text(`Remove ${row.address}`, `إزالة ${row.address}`)}
            onClick={() => void changeAddress('remove', row.address)}
          >
            <Trash2 className="size-4" aria-hidden="true" />
          </Button>
        ),
      },
    ],
    [busy, changeAddress, locale, t, text],
  )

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
          title={text('Security questions', 'أسئلة الأمان')}
          subtitle={
            !enforced
              ? text(
                  'Sign-in does not ask them on this server yet. You can save them now.',
                  'لا يطلبها تسجيل الدخول على هذا الخادم حاليًا. يمكنك حفظها الآن.',
                )
              : totpEnabled
                ? text('Your authenticator app replaces them at sign-in.', 'يغني عنها تطبيق المصادقة لديك عند تسجيل الدخول.')
                : text(
                    'Asked after your password when you sign in from an address that is not verified.',
                    'تُطلب بعد كلمة المرور عند تسجيل الدخول من عنوان غير موثّق.',
                  )
          }
          actions={
            <StatusBadge
              tone={data.questions.length ? 'ok' : 'neutral'}
              label={data.questions.length ? text('Saved', 'محفوظة') : text('Not set', 'غير محددة')}
            />
          }
        />
        <CardBody>
          <form
            className="ds-form"
            aria-label={text('Security questions', 'أسئلة الأمان')}
            onSubmit={(event: FormEvent) => {
              event.preventDefault()
              void save(form.values)
            }}
          >
            <LiveFormNotice form={form} />
            {form.values.map((row, index) => (
              <div key={index} className="grid min-w-0 gap-4 sm:grid-cols-2">
                <Field label={text(`Question ${index + 1}`, `السؤال ${index + 1}`)} required>
                  {({ id }) => (
                    <Input id={id} value={row.question} maxLength={200} required
                      onChange={event => edit(index, { question: event.target.value })} />
                  )}
                </Field>
                <Field label={text(`Answer ${index + 1}`, `الإجابة ${index + 1}`)} required>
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
                {text('Add question', 'إضافة سؤال')}
              </Button>
              <Button
                variant="ghost"
                size="sm"
                disabled={busy || form.values.length <= data.limits.minQuestions}
                onClick={() => form.setValues(rows => rows.slice(0, -1))}
              >
                {text('Remove last question', 'إزالة السؤال الأخير')}
              </Button>
            </div>
            <Field
              label={t('auth.currentPasswordLabel')}
              hint={text(
                'Saved answers are never shown. Enter every answer again to change the set.',
                'لا تُعرض الإجابات المحفوظة. أدخل جميع الإجابات من جديد لتغييرها.',
              )}
              required
            >
              {({ id, describedBy }) => (
                <Input id={id} aria-describedby={describedBy} type="password" value={password} autoComplete="current-password"
                  allowPasswordToggle required onChange={event => setPassword(event.target.value)} />
              )}
            </Field>
            <div className="flex flex-wrap gap-2">
              <Button type="submit" variant="primary" loading={busy} disabled={!password || !complete}>
                {text('Save questions', 'حفظ الأسئلة')}
              </Button>
              {data.questions.length > 0 && (
                <Button variant="danger" disabled={busy || !password} onClick={() => void save([])}>
                  {text('Remove all questions', 'إزالة جميع الأسئلة')}
                </Button>
              )}
            </div>
          </form>
        </CardBody>
      </Card>

      <div className="min-w-0 space-y-4">
        <Card>
          <CardHeader
            title={text('Verified addresses', 'العناوين الموثّقة')}
            subtitle={
              data.client.address && (
                <>
                  {text('This device signs in from', 'يسجّل هذا الجهاز الدخول من')} <Bdi>{data.client.address}</Bdi>
                </>
              )
            }
            actions={data.client.verified && <StatusBadge tone="ok" label={text('Verified', 'موثّق')} />}
          />
          <CardBody>
            <form
              className="ds-form"
              onSubmit={(event: FormEvent) => {
                event.preventDefault()
                void changeAddress('add', address)
              }}
            >
              <Field
                label={text('Address', 'العنوان')}
                hint={text('An IPv4 or IPv6 address. An IPv4 address may end in *.', 'عنوان IPv4 أو IPv6. يمكن أن ينتهي عنوان IPv4 بالرمز *.')}
                required
              >
                {({ id, describedBy }) => (
                  <Input id={id} aria-describedby={describedBy} value={address} technicalLtr required maxLength={64}
                    onChange={event => setAddress(event.target.value)} />
                )}
              </Field>
              <div className="flex flex-wrap gap-2">
                <Button type="submit" variant="secondary" disabled={busy || !address.trim()}>
                  {text('Add address', 'إضافة عنوان')}
                </Button>
                {data.client.address && !data.client.verified && (
                  <Button variant="ghost" disabled={busy} onClick={() => void changeAddress('add', data.client.address ?? '')}>
                    {text('Add this device', 'إضافة هذا الجهاز')}
                  </Button>
                )}
              </div>
            </form>
          </CardBody>
        </Card>
        <DataTable
          rows={data.addresses}
          columns={columns}
          getRowId={row => row.address}
          searchable={false}
          scrollRegionLabel={text('Verified addresses', 'العناوين الموثّقة')}
          emptyTitle={text('No verified addresses', 'لا توجد عناوين موثّقة')}
          emptyDescription={text(
            'An address is added here when you answer your questions from it.',
            'يُضاف العنوان هنا عندما تجيب عن أسئلتك منه.',
          )}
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
  const { locale, t, text, pushToast } = useText()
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
    if (loading) return <Skeleton heightClass="h-40" />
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
        title={text('Linked identities', 'الهويات المرتبطة')}
        subtitle={text('Sign in with an account you already have elsewhere.', 'سجّل الدخول بحساب تملكه في خدمة أخرى.')}
      />
      <CardBody className="space-y-4">
        {outcome === 'failed' && (
          <ErrorState message={text('The identity was not linked. Try again.', 'لم تُربط الهوية. حاول مجددًا.')} />
        )}
        {outcome === 'linked' && (
          <p role="status">
            <StatusBadge tone="ok" label={text('The identity is linked. You can sign in with it.', 'رُبطت الهوية، ويمكنك تسجيل الدخول بها.')} />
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
                      ? <>{text('Last used', 'آخر استخدام')} <Bdi>{formatDateTime(identity.lastUsedAt, locale)}</Bdi></>
                      : text('Never used', 'لم تُستخدم بعد')}
                  </div>
                </div>
                <Button variant="ghost" size="sm" aria-label={text(`Unlink ${name(identity)}`, `فك ارتباط ${name(identity)}`)} onClick={() => setUnlink(identity)}>
                  {text('Unlink', 'فك الارتباط')}
                </Button>
              </li>
            ))}
          </ul>
        ) : data.providers.length > 0 ? (
          <p className="text-[14px] leading-(--ds-lh-14) text-muted">{text('No identity is linked yet.', 'لا توجد هوية مرتبطة بعد.')}</p>
        ) : (
          <EmptyState
            title={text('No identity providers', 'لا يوجد مزودو هوية')}
            description={text('The server administrator has not opened this sign-in.', 'لم يُتح مدير الخادم طريقة الدخول هذه.')}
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
                {text(`Link ${provider.label}`, `ربط ${provider.label}`)}
              </Button>
            ))}
          </div>
        )}
      </CardBody>

      <Dialog
        open={target !== null}
        onOpenChange={(open) => { if (!open) setTarget(null) }}
        busy={busy}
        title={text(`Link ${target?.label ?? ''}`, `ربط ${target?.label ?? ''}`)}
        description={text(
          'Confirm your password. You then sign in at the provider and come back here.',
          'أكّد كلمة مرورك، ثم سجّل الدخول لدى المزود لتعود إلى هنا.',
        )}
        footer={
          <>
            <Button variant="secondary" disabled={busy} onClick={() => setTarget(null)}>{t('common.cancel')}</Button>
            <Button variant="primary" loading={busy} disabled={!password} onClick={() => void start()}>
              {text('Continue', 'متابعة')}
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
        title={text('Unlink identity', 'فك ارتباط الهوية')}
        description={text('This identity can no longer sign you in. Your password keeps working, and you can link the identity again.', 'لن تتمكن من الدخول بهذه الهوية. تبقى كلمة مرورك صالحة ويمكنك ربط الهوية من جديد.')}
        targetLabel={unlink ? name(unlink) : ''}
        destructive
        confirmLabel={text('Unlink', 'فك الارتباط')}
        onConfirm={async () => {
          if (!unlink) return
          await apiDelete(`${IDENTITIES}/${unlink.id}`)
          pushToast({ tone: 'ok', title: text('Identity unlinked', 'تم فك ارتباط الهوية') })
          await reload()
        }}
      />
    </Card>
  )
}
