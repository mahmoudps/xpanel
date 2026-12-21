import { useId, useState, type ReactNode } from 'react'
import { Bdi, Button, Dialog, Field, Input, StatusBadge } from '../../../components/index.ts'
import { apiPost } from '../../../lib/api-client.ts'
import { formatBytes, formatDateTime } from '../../../lib/formatters.ts'
import { useI18n } from '../../../lib/i18n.tsx'
import { bi, extractErrorInfo, formatCount } from './shared.tsx'

type SignInKind = 'password' | 'token'
type FetchMode = 'backup' | 'stream'
export type SignIn = { readonly password: string } | { readonly token: string }

/** Exactly one of the two, as the server takes it. A token is pasted, so its edges are trimmed. */
export function signInBody(kind: SignInKind, secret: string): SignIn | null {
  const value = kind === 'token' ? secret.trim() : secret
  if (!value) return null
  return kind === 'token' ? { token: value } : { password: value }
}

const MONTHS = ['Jan', 'Feb', 'Mar', 'Apr', 'May', 'Jun', 'Jul', 'Aug', 'Sep', 'Oct', 'Nov', 'Dec']

/** The server prints `Dec 21 12:00:00 2027 GMT`, a form browsers do not all parse. */
export function certificateExpiry(notAfter: string | null): Date | null {
  const m = /^([A-Z][a-z]{2}) +(\d{1,2}) (\d{2}):(\d{2}):(\d{2}) (\d{4}) GMT$/.exec(notAfter ?? '')
  const month = m ? MONTHS.indexOf(m[1] ?? '') : -1
  return m && month >= 0
    ? new Date(Date.UTC(Number(m[6]), month, Number(m[2]), Number(m[3]), Number(m[4]), Number(m[5])))
    : null
}

interface SourceCertificate {
  readonly host: string
  readonly port: number
  readonly fingerprint: string
  readonly subject: string | null
  readonly issuer: string | null
  readonly notAfter: string | null
}

export interface AccountInventory {
  readonly account: {
    readonly cpanelUser: string
    readonly mainDomain: string | null
    readonly addonDomains: readonly string[]
    readonly subDomains: readonly string[]
    readonly parkedDomains: readonly string[]
    readonly databases: readonly { readonly name: string; readonly bytes: number | null }[]
    readonly mailboxes: number | null
    readonly diskUsedBytes: number | null
    /** Null when the account has no limit or the source did not say. */
    readonly quotaFreeBytes: number | null
  }
  readonly method: FetchMode
}

/** A reply the page can show and act on; anything less is an error, never a half-filled review. */
export function completeInventory(reply: AccountInventory): boolean {
  const a = reply?.account
  return Boolean(a) && [a.addonDomains, a.subDomains, a.parkedDomains, a.databases].every(Array.isArray)
    && (reply.method === 'backup' || reply.method === 'stream')
}

export type AccountFetch = SignIn & {
  readonly host: string
  readonly port: number
  readonly cpanelUser: string
  readonly tlsFingerprint: string
  readonly mode: FetchMode
  readonly targetUsername?: string
}

function Facts({ items, columns = '' }: { readonly items: readonly (readonly [string, ReactNode, string?])[]; readonly columns?: string }) {
  return (
    <dl className={`grid grid-cols-2 gap-4 ${columns}`.trim()}>
      {items.map(([label, value, span]) => (
        <div key={label} className={`grid content-start gap-2 min-w-0 ${span ?? ''}`.trim()}>
          <dt className="text-muted">{label}</dt>
          <dd className="font-medium wrap-anywhere">{value}</dd>
        </div>
      ))}
    </dl>
  )
}

interface SignInFieldsProps {
  readonly kind: SignInKind
  readonly secret: string
  readonly disabled: boolean
  readonly initialFocus?: boolean
  readonly onChange: (kind: SignInKind, secret: string) => void
}

/** The choice between the account's password and one of its API tokens, and the one secret input. */
function SignInFields({ kind, secret, disabled, initialFocus = false, onChange }: SignInFieldsProps) {
  const { locale } = useI18n()
  const name = useId()
  return (
    <>
      <fieldset disabled={disabled} className="min-w-0">
        <legend className="mb-2 text-[14px] leading-(--ds-lh-14) font-medium text-text">
          {bi(locale, 'Sign in with', 'طريقة تسجيل الدخول')}
        </legend>
        <div className="flex flex-wrap gap-x-6 gap-y-2">
          {(['password', 'token'] as const).map(choice => (
            <label key={choice} className="flex min-h-[44px] items-center gap-2">
              {/* A typed password is not a token: the other choice starts empty. */}
              <input type="radio" name={name} checked={kind === choice} onChange={() => onChange(choice, '')} />
              {choice === 'password' ? bi(locale, 'Password', 'كلمة المرور') : bi(locale, 'API token', 'رمز API')}
            </label>
          ))}
        </div>
      </fieldset>
      <Field
        required
        label={kind === 'password' ? bi(locale, 'cPanel password', 'كلمة مرور cPanel') : bi(locale, 'cPanel API token', 'رمز API في cPanel')}
        hint={bi(
          locale,
          'An account with two-factor sign-in needs an API token. Make one in cPanel under "Manage API Tokens".',
          'إذا كان التحقق بخطوتين مفعّلًا في الحساب فاستخدم رمز API. أنشئ الرمز في cPanel من صفحة "Manage API Tokens".',
        )}
      >
        {({ id, describedBy }) => (
          <Input
            id={id}
            type="password"
            autoComplete="off"
            technicalLtr
            required
            allowPasswordToggle
            aria-describedby={describedBy}
            data-dialog-initial={initialFocus || undefined}
            disabled={disabled}
            value={secret}
            onChange={event => onChange(kind, event.target.value)}
          />
        )}
      </Field>
    </>
  )
}

interface Props {
  /** The destination username override shared with the other sources. */
  readonly target: string
  readonly busy: boolean
  readonly enabled: boolean
  readonly onBusy: (busy: boolean) => void
  /** Starts the import; resolves true once the server accepted it. */
  readonly onFetch: (request: AccountFetch) => Promise<boolean>
}

/** An account fetched with its own cPanel sign-in, for a customer who has no root on the source. */
export function TransferAccountSource({ target, busy, enabled, onBusy, onFetch }: Props) {
  const { t, locale } = useI18n()
  const modeName = useId()
  const [host, setHost] = useState('')
  const [portText, setPortText] = useState('2083')
  const [user, setUser] = useState('')
  const [kind, setKind] = useState<SignInKind>('password')
  const [secret, setSecret] = useState('')
  const [certificate, setCertificate] = useState<SourceCertificate | null>(null)
  const [confirmed, setConfirmed] = useState('')
  const [inventory, setInventory] = useState<AccountInventory | null>(null)
  const [mode, setMode] = useState<FetchMode>('backup')
  const [error, setError] = useState<{ readonly step: 'certificate' | 'account'; readonly message: string } | null>(null)

  const port = Number(portText)
  const validPort = Number.isInteger(port) && port > 0 && port <= 65535
  const endpoint = { host: host.trim(), port }
  const signIn = signInBody(kind, secret)
  const canShow = Boolean(enabled && endpoint.host && validPort)
  const account = canShow && confirmed && user.trim() && signIn
    ? { ...endpoint, cpanelUser: user.trim(), tlsFingerprint: confirmed, ...signIn }
    : null

  // Another server presents another certificate: what was confirmed and read no longer applies.
  const changeEndpoint = () => {
    setCertificate(null)
    setConfirmed('')
    setInventory(null)
  }

  const read = async (step: 'certificate' | 'account', work: () => Promise<void>) => {
    if (busy) return
    setError(null)
    onBusy(true)
    try {
      await work()
    } catch (err) {
      setError({ step, message: extractErrorInfo(err, locale).message })
    } finally {
      onBusy(false)
    }
  }

  const incomplete = () => new Error(bi(locale, 'The server sent an incomplete answer. Try again.', 'وصل من الخادم رد ناقص. أعد المحاولة.'))

  const showCertificate = () => {
    changeEndpoint()
    return read('certificate', async () => {
      const reply = await apiPost<{ certificate?: SourceCertificate }>('/api/transfers/cpanel-imports/account/certificate', endpoint)
      if (!reply.certificate?.fingerprint) throw incomplete()
      setCertificate(reply.certificate)
    })
  }

  const readAccount = () => read('account', async () => {
    if (!account) return
    setInventory(null)
    const reply = await apiPost<AccountInventory>('/api/transfers/cpanel-imports/account/inventory', account)
    if (!completeInventory(reply)) throw incomplete()
    setInventory(reply)
    setMode(reply.method)
  })

  const fetchAccount = async () => {
    if (!account || !inventory) return
    setError(null)
    const started = await onFetch({ ...account, mode, ...(target.trim() ? { targetUsername: target.trim() } : {}) })
    if (!started) return
    setSecret('')
    setInventory(null)
  }

  const count = (value: number | null) => value === null ? t('common.unknown') : <Bdi>{formatCount(value, locale)}</Bdi>
  const size = (value: number | null, missing: string) => value === null ? missing : <Bdi>{formatBytes(value, locale)}</Bdi>
  const expiry = certificateExpiry(certificate?.notAfter ?? null)
  const modes: readonly (readonly [FetchMode, string, string])[] = [
    ['backup', bi(locale, 'Full backup', 'نسخة احتياطية كاملة'), bi(
      locale,
      'cPanel makes a full backup in the account, this server downloads it and removes it there. Needs free space in the account about the size of the account.',
      'ينشئ cPanel نسخة احتياطية كاملة داخل الحساب، ثم ينزّلها هذا الخادم ويحذفها من هناك. يحتاج الحساب إلى مساحة فارغة تقارب حجمه.',
    )],
    ['stream', bi(locale, 'Direct file transfer', 'نقل الملفات مباشرة'), bi(
      locale,
      'For an account short of space: cPanel backs up settings and databases only, and the files are streamed straight to this server.',
      'للحساب الذي تضيق مساحته: ينسخ cPanel الإعدادات وقواعد البيانات فقط، وتُنقل الملفات مباشرة إلى هذا الخادم.',
    )],
  ]

  return (
    <div className="border-t border-line pt-4 ds-form" aria-busy={busy || undefined}>
      <h3 className="text-[15px] font-semibold text-text">
        {bi(locale, 'Or sign in to a cPanel account', 'أو تسجيل الدخول إلى حساب cPanel')}
      </h3>
      <p className="text-sm text-muted">
        {bi(
          locale,
          'For a hosting customer without root on the source: the cPanel username with its password or API token is enough. Confirm the server’s certificate first, then read the account and fetch it.',
          'لعميل استضافة لا يملك صلاحية root على المصدر: يكفي اسم مستخدم cPanel مع كلمة المرور أو رمز API. أكّد شهادة الخادم أولًا، ثم اقرأ الحساب واجلبه.',
        )}
      </p>
      <div className="grid grid-cols-1 sm:grid-cols-2 gap-4">
        <Field required label={bi(locale, 'cPanel server address', 'عنوان خادم cPanel')}>
          {({ id }) => (
            <Input
              id={id}
              technicalLtr
              required
              disabled={busy}
              value={host}
              onChange={event => {
                setHost(event.target.value)
                changeEndpoint()
              }}
              placeholder="cpanel.example.com"
            />
          )}
        </Field>
        <Field
          label={bi(locale, 'cPanel port', 'منفذ cPanel')}
          error={validPort ? null : bi(locale, 'Enter a port from 1 to 65535.', 'أدخل رقم منفذ من 1 إلى 65535.')}
        >
          {({ id, describedBy, invalid }) => (
            <Input
              id={id}
              type="number"
              technicalLtr
              aria-describedby={describedBy}
              aria-invalid={invalid || undefined}
              min={1}
              max={65535}
              disabled={busy}
              value={portText}
              onChange={event => {
                setPortText(event.target.value)
                changeEndpoint()
              }}
            />
          )}
        </Field>
      </div>
      <div>
        <Button variant="secondary" loading={busy} disabled={busy || !canShow} onClick={() => void showCertificate()}>
          {bi(locale, 'Show the server’s certificate', 'عرض شهادة الخادم')}
        </Button>
      </div>
      {error?.step === 'certificate' && <p role="alert" className="text-bad">{error.message}</p>}
      {certificate && (
        <div className="grid min-w-0 gap-4" aria-live="polite">
          <p className="text-sm text-text">
            {bi(
              locale,
              'Open the cPanel address in your browser and compare its certificate’s SHA-256 fingerprint with this one before you confirm it.',
              'افتح عنوان cPanel في المتصفح وقارن بصمة SHA-256 لشهادته بهذه البصمة قبل التأكيد.',
            )}
          </p>
          <Facts
            columns="lg:grid-cols-3"
            items={[
              [bi(locale, 'SHA-256 fingerprint', 'بصمة SHA-256'), <Bdi className="font-mono">{certificate.fingerprint}</Bdi>, 'col-span-2'],
              [bi(locale, 'Expires', 'تاريخ الانتهاء'), <span data-ds-ts="true"><Bdi>{expiry ? formatDateTime(expiry, locale) : certificate.notAfter ?? '—'}</Bdi></span>],
              [bi(locale, 'Issued to', 'صاحب الشهادة'), <Bdi className="font-mono">{certificate.subject ?? '—'}</Bdi>],
              [bi(locale, 'Issued by', 'جهة الإصدار'), <Bdi className="font-mono">{certificate.issuer ?? '—'}</Bdi>],
            ]}
          />
          <div className="flex flex-wrap items-center gap-2">
            <Button
              variant="secondary"
              aria-pressed={confirmed === certificate.fingerprint}
              disabled={busy}
              onClick={() => setConfirmed(certificate.fingerprint)}
            >
              {bi(locale, 'This is the server’s certificate', 'هذه شهادة الخادم')}
            </Button>
            {confirmed === certificate.fingerprint && (
              <StatusBadge tone="ok" label={bi(locale, 'Certificate confirmed', 'تم تأكيد الشهادة')} />
            )}
          </div>
        </div>
      )}
      <div className="grid grid-cols-1 sm:grid-cols-2 gap-4">
        <Field required label={bi(locale, 'cPanel username', 'اسم مستخدم cPanel')}>
          {({ id }) => (
            <Input
              id={id}
              technicalLtr
              required
              autoComplete="off"
              disabled={busy}
              value={user}
              onChange={event => {
                setUser(event.target.value)
                setInventory(null)
              }}
            />
          )}
        </Field>
        <SignInFields
          kind={kind}
          secret={secret}
          disabled={busy}
          onChange={(nextKind, nextSecret) => {
            setKind(nextKind)
            setSecret(nextSecret)
          }}
        />
      </div>
      <div>
        <Button variant="secondary" loading={busy} disabled={busy || !account} onClick={() => void readAccount()}>
          {bi(locale, 'Read account', 'قراءة الحساب')}
        </Button>
      </div>
      {error?.step === 'account' && <p role="alert" className="text-bad">{error.message}</p>}
      {inventory && (
        <div className="grid min-w-0 gap-6" aria-live="polite">
          <Facts
            columns="lg:grid-cols-4"
            items={[
              [bi(locale, 'Primary domain', 'النطاق الرئيسي'), <Bdi className="font-mono">{inventory.account.mainDomain ?? '—'}</Bdi>],
              [bi(locale, 'Addon domains', 'النطاقات الإضافية'), count(inventory.account.addonDomains.length)],
              [bi(locale, 'Subdomains', 'النطاقات الفرعية'), count(inventory.account.subDomains.length)],
              [bi(locale, 'Aliases', 'النطاقات البديلة'), count(inventory.account.parkedDomains.length)],
              [bi(locale, 'Databases', 'قواعد البيانات'), count(inventory.account.databases.length)],
              [bi(locale, 'Mailboxes', 'صناديق البريد'), count(inventory.account.mailboxes)],
              [bi(locale, 'Disk used', 'المساحة المستخدمة'), size(inventory.account.diskUsedBytes, t('common.unknown'))],
              [bi(locale, 'Quota left', 'المتبقي من الحصة'), size(inventory.account.quotaFreeBytes, bi(locale, 'No limit or unknown', 'بلا حد أو غير معروف'))],
            ]}
          />
          <fieldset disabled={busy} className="min-w-0">
            <legend className="mb-2 font-semibold">{bi(locale, 'How to fetch the account', 'طريقة جلب الحساب')}</legend>
            <div className="grid gap-4 md:grid-cols-2">
              {modes.map(([choice, title, description]) => (
                <label key={choice} className="flex min-h-[44px] items-start gap-2">
                  <input type="radio" name={modeName} className="mt-1" checked={mode === choice} onChange={() => setMode(choice)} />
                  <span className="grid min-w-0 gap-2">
                    <span className="flex flex-wrap items-center gap-2 font-medium">
                      {title}
                      {inventory.method === choice && (
                        <StatusBadge tone="info" label={bi(locale, 'Suggested for this account', 'مقترحة لهذا الحساب')} />
                      )}
                    </span>
                    <span className="text-sm text-muted">{description}</span>
                  </span>
                </label>
              ))}
            </div>
          </fieldset>
          <div>
            <Button variant="primary" loading={busy} disabled={busy || !account} onClick={() => void fetchAccount()}>
              {bi(locale, 'Fetch account', 'جلب الحساب')}
            </Button>
          </div>
        </div>
      )}
    </div>
  )
}

interface DialogProps {
  /** The record to sync, or null while the dialog is closed. */
  readonly account: { readonly host: string; readonly cpanelUser: string } | null
  readonly onClose: () => void
  readonly onSubmit: (signIn: SignIn) => void
}

/** A sync signs in again: the server never keeps the account's password or token. */
export function AccountSignInDialog(props: DialogProps) {
  // Mounted only while open, so the secret leaves memory with the dialog.
  return props.account ? <SignInPrompt {...props} account={props.account} /> : null
}

function SignInPrompt({ account, onClose, onSubmit }: DialogProps & { readonly account: NonNullable<DialogProps['account']> }) {
  const { t, locale } = useI18n()
  const form = useId()
  const [kind, setKind] = useState<SignInKind>('password')
  const [secret, setSecret] = useState('')
  const signIn = signInBody(kind, secret)
  return (
    <Dialog
      open
      onOpenChange={open => { if (!open) onClose() }}
      title={bi(locale, 'Sign in to the cPanel account', 'تسجيل الدخول إلى حساب cPanel')}
      description={bi(
        locale,
        'This server does not keep the password or the API token. Enter one of them again to sync what changed on the source.',
        'لا يحتفظ هذا الخادم بكلمة المرور ولا برمز API. أدخل أحدهما مرة أخرى لمزامنة ما تغيّر على المصدر.',
      )}
      footer={
        <>
          <Button variant="secondary" onClick={onClose}>{t('common.cancel')}</Button>
          <Button variant="primary" type="submit" form={form} disabled={!signIn}>
            {bi(locale, 'Sync changes', 'مزامنة التغييرات')}
          </Button>
        </>
      }
    >
      <form
        id={form}
        className="ds-form"
        onSubmit={event => {
          event.preventDefault()
          if (signIn) onSubmit(signIn)
        }}
      >
        <Facts
          items={[
            [bi(locale, 'cPanel username', 'اسم مستخدم cPanel'), <Bdi className="font-mono">{account.cpanelUser}</Bdi>],
            [bi(locale, 'cPanel server address', 'عنوان خادم cPanel'), <Bdi className="font-mono">{account.host}</Bdi>],
          ]}
        />
        <SignInFields
          kind={kind}
          secret={secret}
          disabled={false}
          initialFocus
          onChange={(nextKind, nextSecret) => {
            setKind(nextKind)
            setSecret(nextSecret)
          }}
        />
      </form>
    </Dialog>
  )
}
