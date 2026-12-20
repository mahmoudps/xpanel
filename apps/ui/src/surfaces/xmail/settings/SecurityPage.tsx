import { KeyRound, ShieldCheck, ShieldOff } from 'lucide-react'
import { useRef, useState, type FormEvent } from 'react'
import { useNavigate } from 'react-router'
import { Bdi, IsolatedText } from '../../../components/Bdi.tsx'
import { Button } from '../../../components/Button.tsx'
import { Card, CardBody, CardHeader } from '../../../components/Card.tsx'
import { Dialog } from '../../../components/Dialog.tsx'
import { ErrorState } from '../../../components/ErrorState.tsx'
import { Field } from '../../../components/Field.tsx'
import { Input } from '../../../components/Input.tsx'
import { PageHeader } from '../../../components/PageHeader.tsx'
import { StatusBadge } from '../../../components/StatusBadge.tsx'
import { useToast } from '../../../components/Toast.tsx'
import { apiGet, apiPost } from '../../../lib/api-client.ts'
import { useLiveResource } from '../../../lib/live-resource.ts'
import { useAuth } from '../../../lib/auth-context.tsx'
import { ApiAccessPanel } from '../../ApiAccess.tsx'
import {
  bi,
  formatApiError,
  SettingsLoadError,
  SettingsLoadingCard,
  useXmailPageMeta,
  type WorkspacePageProps,
} from './shared.tsx'

interface MailboxSecurityView {
  readonly mailbox: string
  readonly mfaMode: 'disabled' | 'optional' | 'enforced' | string
  readonly totpEnabled: boolean
  readonly enrolled: boolean
  readonly secondFactor: {
    readonly protects: string
    readonly mailProtocols: string
    readonly appPasswords: boolean
  }
}

interface TotpSetupResponse {
  readonly secret: string
  readonly otpauthUrl: string
  readonly qrCodeSvg?: string
  readonly recoveryCodes: readonly string[]
  readonly expiresAt: string
}

export function SecurityPage(props: WorkspacePageProps) {
  const { locale, t, pageTitle, breadcrumbs } = useXmailPageMeta(props)
  const { me, logout, refreshSession } = useAuth()
  const { pushToast } = useToast()
  const navigate = useNavigate()
  const currentPasswordRef = useRef<HTMLInputElement>(null)

  const { data: view, loading, error, reload: loadSecurity } = useLiveResource((signal) =>
    apiGet<MailboxSecurityView>('/api/webmail/security', { signal }),
  )
  const loadError = error ? formatApiError(error, locale) : null

  // Password change state
  const [currentPassword, setCurrentPassword] = useState('')
  const [newPassword, setNewPassword] = useState('')
  const [confirmPassword, setConfirmPassword] = useState('')
  const [changingPassword, setChangingPassword] = useState(false)
  const [passwordError, setPasswordError] = useState<{ message: string; unknownOutcome: boolean } | null>(null)

  // 2FA setup / disable dialogs
  const [setupOpen, setSetupOpen] = useState(false)
  const [setupPassword, setSetupPassword] = useState('')
  const [setupData, setSetupData] = useState<TotpSetupResponse | null>(null)
  const [enableCode, setEnableCode] = useState('')
  const [mfaBusy, setMfaBusy] = useState(false)
  const [mfaError, setMfaError] = useState<{ message: string; unknownOutcome: boolean } | null>(null)

  const [disableOpen, setDisableOpen] = useState(false)
  const [disablePassword, setDisablePassword] = useState('')
  const [disableCode, setDisableCode] = useState('')
  const [disableRecovery, setDisableRecovery] = useState('')

  const isImpersonating = Boolean(me?.impersonation)
  const mfaDisabledByMode = view?.mfaMode === 'disabled'

  const handlePasswordChange = async (e: FormEvent) => {
    e.preventDefault()
    if (changingPassword || isImpersonating) return
    setPasswordError(null)

    if (!currentPassword) {
      setPasswordError({ message: bi(locale, 'Current password is required.', 'كلمة المرور الحالية مطلوبة.'), unknownOutcome: false })
      return
    }
    if (newPassword.length < 8) {
      setPasswordError({ message: t('auth.passwordMinLength'), unknownOutcome: false })
      return
    }
    if (newPassword === currentPassword) {
      setPasswordError({
        message: bi(locale, 'New password must differ from current password.', 'يجب أن تختلف كلمة المرور الجديدة عن الحالية.'),
        unknownOutcome: false,
      })
      return
    }
    if (newPassword !== confirmPassword) {
      setPasswordError({ message: t('auth.passwordMismatch'), unknownOutcome: false })
      return
    }

    setChangingPassword(true)
    try {
      await apiPost('/api/webmail/security/password', {
        currentPassword,
        newPassword,
      }, { silentAuth: true })
      setCurrentPassword('')
      setNewPassword('')
      setConfirmPassword('')
      pushToast({
        title: bi(locale, 'Mailbox password updated. Please sign in again.', 'تم تحديث كلمة مرور الصندوق. يُرجى تسجيل الدخول مجددًا.'),
        tone: 'ok',
      })
      await logout()
      void navigate('/login', { replace: true })
    } catch (err) {
      setCurrentPassword('')
      setNewPassword('')
      setConfirmPassword('')
      setPasswordError(formatApiError(err, locale))
    } finally {
      setChangingPassword(false)
    }
  }

  const handleStart2fa = async (e: FormEvent) => {
    e.preventDefault()
    if (mfaBusy) return
    setMfaError(null)
    if (!setupPassword) {
      setMfaError({ message: bi(locale, 'Enter your current password to start setup.', 'أدخل كلمة المرور الحالية لبدء الإعداد.'), unknownOutcome: false })
      return
    }
    setMfaBusy(true)
    try {
      const res = await apiPost<TotpSetupResponse>('/api/webmail/security/2fa/setup', { password: setupPassword }, { silentAuth: true })
      setSetupData(res)
      setSetupPassword('')
    } catch (err) {
      setMfaError(formatApiError(err, locale))
    } finally {
      setMfaBusy(false)
    }
  }

  const handleEnable2fa = async (e: FormEvent) => {
    e.preventDefault()
    if (mfaBusy) return
    setMfaError(null)
    if (!enableCode.trim()) {
      setMfaError({ message: bi(locale, 'Enter the 6-digit authenticator code.', 'أدخل رمز المصادقة المكون من 6 أرقام.'), unknownOutcome: false })
      return
    }
    setMfaBusy(true)
    try {
      await apiPost('/api/webmail/security/2fa/enable', { code: enableCode.trim() })
      setSetupOpen(false)
      setSetupData(null)
      setEnableCode('')
      pushToast({ title: bi(locale, 'Two-factor authentication enabled', 'تم تفعيل التحقق بخطوتين'), tone: 'ok' })
      await Promise.all([loadSecurity(), refreshSession()])
    } catch (err) {
      setMfaError(formatApiError(err, locale))
    } finally {
      setMfaBusy(false)
    }
  }

  const handleDisable2fa = async (e: FormEvent) => {
    e.preventDefault()
    if (mfaBusy) return
    setMfaError(null)
    if (!disablePassword || (!disableCode.trim() && !disableRecovery.trim())) {
      setMfaError({
        message: bi(
          locale,
          'Current password and either an authenticator code or recovery code are required.',
          'كلمة المرور الحالية ورمز المصادقة أو رمز الاسترداد مطلوبان.',
        ),
        unknownOutcome: false,
      })
      return
    }
    setMfaBusy(true)
    try {
      await apiPost('/api/webmail/security/2fa/disable', {
        password: disablePassword,
        ...(disableCode.trim() ? { code: disableCode.trim() } : { recoveryCode: disableRecovery.trim() }),
      }, { silentAuth: true })
      setDisableOpen(false)
      setDisablePassword('')
      setDisableCode('')
      setDisableRecovery('')
      pushToast({ title: bi(locale, 'Two-factor authentication disabled', 'تم تعطيل التحقق بخطوتين'), tone: 'ok' })
      await Promise.all([loadSecurity(), refreshSession()])
    } catch (err) {
      setMfaError(formatApiError(err, locale))
    } finally {
      setMfaBusy(false)
    }
  }

  return (
    <div className="space-y-6">
      <PageHeader
        title={pageTitle}
        breadcrumbs={breadcrumbs}
        statusPill={
          view ? (
            <StatusBadge
              tone={view.totpEnabled ? 'ok' : 'info'}
              label={view.totpEnabled ? bi(locale, '2FA active', 'التحقق بخطوتين مفعل') : bi(locale, 'Password only', 'كلمة المرور فقط')}
            />
          ) : undefined
        }
        primaryAction={{
          label: t('shell.changePassword'),
          icon: <KeyRound className="size-4" />,
          disabled: !view || loading || Boolean(loadError) || isImpersonating || changingPassword,
          onClick: () => currentPasswordRef.current?.focus(),
        }}
      />

      {loading ? (
        <SettingsLoadingCard rows={5} />
      ) : loadError ? (
        <SettingsLoadError error={loadError} onRetry={() => { void loadSecurity() }} />
      ) : view ? (
        <div className={isImpersonating ? 'space-y-6' : 'grid min-w-0 items-start gap-6 min-[75rem]:grid-cols-[minmax(19rem,1fr)_minmax(0,2fr)]'}>
          {isImpersonating && (
            <ErrorState
              title={bi(locale, 'Credential changes disabled in handoff session', 'تغيير بيانات الدخول معطّل في جلسة التمرير')}
              message={bi(
                locale,
                'Sign in directly with the mailbox password to change credentials or manage two-factor authentication.',
                'سجّل الدخول مباشرة بكلمة مرور صندوق البريد لتغيير كلمة المرور أو إدارة التحقق بخطوتين.',
              )}
            />
          )}

          <div className="grid min-w-0 grid-cols-[repeat(auto-fit,minmax(min(100%,21rem),1fr))] items-start gap-6">
            <Card>
              <CardHeader
                title={t('shell.changePassword')}
                subtitle={
                  <div className="flex flex-wrap items-baseline gap-x-4 gap-y-2">
                    <Bdi className="min-w-0 font-mono wrap-anywhere">{view.mailbox}</Bdi>
                    <span>{isImpersonating
                      ? bi(locale, 'Handoff session', 'دخول عبر لوحة التحكم')
                      : bi(locale, 'Direct sign-in', 'دخول مباشر')}</span>
                  </div>
                }
              />
              <CardBody>
                <form aria-label={t('shell.changePassword')} className="ds-form" onSubmit={(e) => { void handlePasswordChange(e) }} noValidate>
                  {passwordError && <ErrorState message={passwordError.message} unknownOutcome={passwordError.unknownOutcome} />}

                  <Field label={t('auth.currentPasswordLabel')} required>
                    {({ id }) => (
                      <Input
                        ref={currentPasswordRef}
                        id={id}
                        type="password"
                        autoComplete="current-password"
                        value={currentPassword}
                        onChange={e => setCurrentPassword(e.target.value)}
                        allowPasswordToggle
                        disabled={changingPassword || isImpersonating}
                      />
                    )}
                  </Field>

                  <Field label={t('auth.newPasswordLabel')} required>
                    {({ id }) => (
                      <Input
                        id={id}
                        type="password"
                        autoComplete="new-password"
                        value={newPassword}
                        onChange={e => setNewPassword(e.target.value)}
                        allowPasswordToggle
                        disabled={changingPassword || isImpersonating}
                      />
                    )}
                  </Field>

                  <Field label={t('auth.confirmPasswordLabel')} required>
                    {({ id }) => (
                      <Input
                        id={id}
                        type="password"
                        autoComplete="new-password"
                        value={confirmPassword}
                        onChange={e => setConfirmPassword(e.target.value)}
                        allowPasswordToggle
                        disabled={changingPassword || isImpersonating}
                      />
                    )}
                  </Field>

                  <p className="text-[13px] leading-(--ds-lh-13) text-text-2">
                    <IsolatedText
                      text={bi(
                        locale,
                        'Changing this password ends all webmail sessions. Use the new password for webmail, IMAP and SMTP.',
                        'يُنهي تغيير كلمة المرور كل جلسات بريد الويب. استخدم كلمة المرور الجديدة لبريد الويب وIMAP وSMTP.',
                      )}
                      tokens={['IMAP', 'SMTP']}
                    />
                  </p>
                  <div className="flex justify-end">
                    <Button type="submit" variant="primary" loading={changingPassword} disabled={changingPassword || isImpersonating}>
                      {t('auth.updatePasswordButton')}
                    </Button>
                  </div>
                </form>
              </CardBody>
            </Card>

            <Card>
              <CardHeader
                title={bi(locale, 'Two-factor authentication', 'التحقق بخطوتين')}
                subtitle={
                  <IsolatedText
                    text={bi(
                      locale,
                      'Authenticator codes (TOTP) protect webmail sign-in only.',
                      'تحمي رموز تطبيق المصادقة (TOTP) تسجيل الدخول إلى بريد الويب فقط.',
                    )}
                    tokens={['TOTP']}
                  />
                }
                actions={
                  <StatusBadge
                    tone={mfaDisabledByMode ? 'neutral' : view.totpEnabled ? 'ok' : 'warn'}
                    label={mfaDisabledByMode
                      ? t('common.disabled')
                      : view.totpEnabled ? t('common.active')
                      : view.mfaMode === 'optional' ? bi(locale, 'Optional', 'اختياري') : t('common.disabled')}
                  />
                }
              />
              <CardBody>
                <div className="space-y-4">
                  <p className="text-[14px] leading-[22px] text-text-2">
                    {mfaDisabledByMode
                      ? bi(
                          locale,
                          'Two-factor enrollment is disabled while the server is running in development mode.',
                          'التسجيل في التحقق بخطوتين معطّل أثناء تشغيل الخادم في وضع التطوير.',
                        )
                      : view.totpEnabled
                        ? bi(
                            locale,
                            'Use the code from your authenticator app when you sign in.',
                            'استخدم رمز تطبيق المصادقة عند تسجيل الدخول.',
                          )
                        : bi(
                            locale,
                            'Add an authenticator app to require a 6-digit verification code on sign-in.',
                            'أضف تطبيق مصادقة لطلب رمز تحقق من 6 أرقام عند تسجيل الدخول.',
                          )}
                  </p>

                  <div>
                    {view.totpEnabled ? (
                      <Button
                        variant="danger"
                        leadingIcon={<ShieldOff className="size-4" />}
                        disabled={isImpersonating || mfaDisabledByMode}
                        onClick={() => {
                          setMfaError(null)
                          setDisablePassword('')
                          setDisableCode('')
                          setDisableRecovery('')
                          setDisableOpen(true)
                        }}
                      >
                        {bi(locale, 'Disable 2FA', 'تعطيل التحقق بخطوتين')}
                      </Button>
                    ) : (
                      <Button
                        variant="primary"
                        leadingIcon={<ShieldCheck className="size-4" />}
                        disabled={isImpersonating || mfaDisabledByMode}
                        onClick={() => {
                          setMfaError(null)
                          setSetupPassword('')
                          setSetupData(null)
                          setEnableCode('')
                          setSetupOpen(true)
                        }}
                      >
                        {bi(locale, 'Set up authenticator', 'إعداد تطبيق المصادقة')}
                      </Button>
                    )}
                  </div>
                </div>
              </CardBody>
            </Card>
          </div>
          {!isImpersonating && (
            <section aria-label={t('apiAccess.title')} className="min-w-0">
              <ApiAccessPanel surface="mailbox" sectionTitle={t('apiAccess.title')} />
            </section>
          )}
        </div>
      ) : null}

      <Dialog
        open={setupOpen}
        onOpenChange={(open) => {
          if (!mfaBusy) setSetupOpen(open)
        }}
        title={bi(locale, 'Set up two-factor authentication', 'إعداد التحقق بخطوتين')}
        footer={
          <Button variant="secondary" onClick={() => setSetupOpen(false)} disabled={mfaBusy}>
            {t('common.cancel')}
          </Button>
        }
      >
        <div className="space-y-4">
          {mfaError && <ErrorState message={mfaError.message} unknownOutcome={mfaError.unknownOutcome} />}

          {!setupData ? (
            <form className="ds-form" onSubmit={(e) => { void handleStart2fa(e) }} noValidate>
              <Field label={t('auth.currentPasswordLabel')} required>
                {({ id }) => (
                  <Input
                    id={id}
                    type="password"
                    value={setupPassword}
                    onChange={e => setSetupPassword(e.target.value)}
                    allowPasswordToggle
                    disabled={mfaBusy}
                    autoFocus
                  />
                )}
              </Field>
              <div className="flex justify-end">
                <Button type="submit" variant="primary" loading={mfaBusy} disabled={mfaBusy}>
                  {t('common.next')}
                </Button>
              </div>
            </form>
          ) : (
            <form className="ds-form" onSubmit={(e) => { void handleEnable2fa(e) }} noValidate>
              {setupData.qrCodeSvg && (
                <div className="flex justify-center p-3 rounded-card border border-line bg-surface">
                  <img
                    src={`data:image/svg+xml;charset=utf-8,${encodeURIComponent(setupData.qrCodeSvg)}`}
                    alt={bi(locale, 'Authenticator QR code', 'رمز الاستجابة السريعة للمصادقة')}
                    className="size-44"
                  />
                </div>
              )}

              <div className="rounded-control border border-line bg-subtle p-3 space-y-1">
                <div className="text-[12px] leading-[18px] text-muted">
                  {bi(locale, 'Manual setup key', 'مفتاح الإعداد اليدوي')}
                </div>
                <Bdi className="font-mono text-[13px] leading-[20px] text-text break-all">{setupData.secret}</Bdi>
              </div>

              <div className="rounded-control border border-line bg-subtle p-3 space-y-2">
                <div className="text-[12px] leading-[18px] font-semibold text-text">
                  {bi(locale, 'Save these one-time recovery codes', 'احفظ رموز الاسترداد هذه للاستخدام لمرة واحدة')}
                </div>
                <div className="grid grid-cols-2 gap-1 font-mono text-[12px] leading-[18px] text-text-2" dir="ltr">
                  {setupData.recoveryCodes.map(code => (
                    <span key={code}>{code}</span>
                  ))}
                </div>
              </div>

              <Field label={t('auth.totpLabel')} required>
                {({ id }) => (
                  <Input
                    id={id}
                    value={enableCode}
                    onChange={e => setEnableCode(e.target.value)}
                    placeholder="000000"
                    technicalLtr
                    disabled={mfaBusy}
                  />
                )}
              </Field>

              <div className="flex justify-end">
                <Button type="submit" variant="primary" loading={mfaBusy} disabled={mfaBusy}>
                  {bi(locale, 'Verify and enable', 'تحقق وفعّل')}
                </Button>
              </div>
            </form>
          )}
        </div>
      </Dialog>

      <Dialog
        open={disableOpen}
        onOpenChange={(open) => {
          if (!mfaBusy) setDisableOpen(open)
        }}
        title={bi(locale, 'Disable two-factor authentication', 'تعطيل التحقق بخطوتين')}
        footer={
          <>
            <Button variant="secondary" onClick={() => setDisableOpen(false)} disabled={mfaBusy}>
              {t('common.cancel')}
            </Button>
            <Button type="submit" form="xmail-disable-2fa-form" variant="danger" loading={mfaBusy} disabled={mfaBusy}>
              {bi(locale, 'Disable 2FA', 'تعطيل التحقق بخطوتين')}
            </Button>
          </>
        }
      >
        <form id="xmail-disable-2fa-form" className="ds-form" onSubmit={(e) => { void handleDisable2fa(e) }} noValidate>
          {mfaError && <ErrorState message={mfaError.message} unknownOutcome={mfaError.unknownOutcome} />}

          <Field label={t('auth.currentPasswordLabel')} required>
            {({ id }) => (
              <Input
                id={id}
                type="password"
                value={disablePassword}
                onChange={e => setDisablePassword(e.target.value)}
                allowPasswordToggle
                disabled={mfaBusy}
              />
            )}
          </Field>

          <Field label={t('auth.totpLabel')}>
            {({ id }) => (
              <Input
                id={id}
                value={disableCode}
                onChange={e => setDisableCode(e.target.value)}
                placeholder="000000"
                technicalLtr
                disabled={mfaBusy}
              />
            )}
          </Field>

          <Field label={t('auth.recoveryLabel')}>
            {({ id }) => (
              <Input
                id={id}
                value={disableRecovery}
                onChange={e => setDisableRecovery(e.target.value)}
                technicalLtr
                disabled={mfaBusy}
              />
            )}
          </Field>
        </form>
      </Dialog>
    </div>
  )
}
