import { KeyRound, ShieldCheck, ShieldOff } from 'lucide-react'
import { useRef, useState, type FormEvent } from 'react'
import { useNavigate } from 'react-router'
import { Bdi, IsolatedText } from '../../../components/Bdi.tsx'
import { Button } from '../../../components/Button.tsx'
import { Form } from '../../../components/Form.tsx'
import { Card, CardBody, CardHeader } from '../../../components/Card.tsx'
import { Dialog } from '../../../components/Dialog.tsx'
import { ErrorState } from '../../../components/ErrorState.tsx'
import { Field } from '../../../components/Field.tsx'
import { Input } from '../../../components/Input.tsx'
import { PageHeader } from '../../../components/PageHeader.tsx'
import { StatusBadge } from '../../../components/StatusBadge.tsx'
import { Tabs } from '../../../components/Tabs.tsx'
import { useToast } from '../../../components/Toast.tsx'
import { apiGet, apiPost } from '../../../lib/api-client.ts'
import { useLiveResource } from '../../../lib/live-resource.ts'
import { useAuth } from '../../../lib/auth-context.tsx'
import { PasskeysPanel } from '../../Passkeys.tsx'
import { ApiAccessPanel } from '../../ApiAccess.tsx'
import { AppPasswords } from '../../AppPasswords.tsx'
import {
  formatApiError,
  SettingsLoadError,
  SettingsLoadingCard,
  useXmailPageMeta,
  type WorkspacePageProps,
} from './shared.tsx'
import { translate } from '../../../lib/i18n.tsx'
import '../../mailbox-tools.ts'
import './messages.ts'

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
  const [tab, setTab] = useState('password')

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
      setPasswordError({ message: translate(locale, 'xmailSettings.security.currentPasswordRequired'), unknownOutcome: false })
      return
    }
    if (newPassword.length < 8) {
      setPasswordError({ message: t('auth.passwordMinLength'), unknownOutcome: false })
      return
    }
    if (newPassword === currentPassword) {
      setPasswordError({
        message: translate(locale, 'xmailSettings.security.newPasswordMustDifferCurrent'),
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
        title: translate(locale, 'xmailSettings.security.mailboxPasswordUpdatedPleaseSign'),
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
      setMfaError({ message: translate(locale, 'xmailSettings.security.enterCurrentPasswordStartSetup'), unknownOutcome: false })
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
      setMfaError({ message: translate(locale, 'xmailSettings.security.enter6digitAuthenticatorCode'), unknownOutcome: false })
      return
    }
    setMfaBusy(true)
    try {
      await apiPost('/api/webmail/security/2fa/enable', { code: enableCode.trim() })
      setSetupOpen(false)
      setSetupData(null)
      setEnableCode('')
      pushToast({ title: translate(locale, 'xmailSettings.security.twofactorAuthenticationEnabled'), tone: 'ok' })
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
        message: translate(locale, 'xmailSettings.security.currentPasswordEitherAuthenticatorCode'),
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
      pushToast({ title: translate(locale, 'xmailSettings.security.twofactorAuthenticationDisabled'), tone: 'ok' })
      await Promise.all([loadSecurity(), refreshSession()])
    } catch (err) {
      setMfaError(formatApiError(err, locale))
    } finally {
      setMfaBusy(false)
    }
  }

  // Read only once the security view is loaded.
  const passwordCard = (view: MailboxSecurityView) => (
    <Card>
      <CardHeader
        title={t('shell.changePassword')}
        subtitle={
          <div className="flex flex-wrap items-baseline gap-x-4 gap-y-2">
            <Bdi className="min-w-0 font-mono wrap-anywhere">{view.mailbox}</Bdi>
            <span>{isImpersonating
              ? translate(locale, 'xmailSettings.security.handoffSession')
              : translate(locale, 'xmailSettings.security.directSignin')}</span>
          </div>
        }
      />
      <CardBody>
        <Form aria-label={t('shell.changePassword')} className="ds-form" onSubmit={(e) => { void handlePasswordChange(e) }}>
          {passwordError && <ErrorState failedAction={t('shell.changePassword')} message={passwordError.message} unknownOutcome={passwordError.unknownOutcome} />}

          <div className="grid gap-4 md:grid-cols-3">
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
                  onGenerate={generated => {
                    setNewPassword(generated)
                    setConfirmPassword(generated)
                  }}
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
          </div>

          <p className="text-[13px] leading-(--ds-lh-13) text-text-2">
            <IsolatedText
              text={translate(locale, 'xmailSettings.security.changingPasswordEndsAllWebmail')}
              tokens={['IMAP', 'SMTP']}
            />
          </p>
          <div className="flex justify-end">
            <Button type="submit" variant="primary" loading={changingPassword} disabled={changingPassword || isImpersonating}>
              {t('auth.updatePasswordButton')}
            </Button>
          </div>
        </Form>
      </CardBody>
    </Card>
  )

  const twoFactorCard = (view: MailboxSecurityView) => (
    <Card>
      <CardHeader
        title={translate(locale, 'xmailSettings.security.twofactorAuthentication')}
        subtitle={
          <IsolatedText
            text={translate(locale, 'xmailSettings.security.authenticatorCodesTotpProtectWebmail')}
            tokens={['TOTP']}
          />
        }
        actions={
          <StatusBadge
            tone={mfaDisabledByMode ? 'neutral' : view.totpEnabled ? 'ok' : 'warn'}
            label={mfaDisabledByMode
              ? t('common.disabled')
              : view.totpEnabled ? t('common.active')
              : view.mfaMode === 'optional' ? translate(locale, 'common.optional') : t('common.disabled')}
          />
        }
      />
      <CardBody>
        <div className="space-y-4">
          <p className="text-[14px] leading-[22px] text-text-2">
            {mfaDisabledByMode
              ? translate(locale, 'xmailSettings.security.twofactorEnrollmentDisabledWhileServer')
              : view.totpEnabled
                ? translate(locale, 'xmailSettings.security.useCodeAuthenticatorAppWhen')
                : translate(locale, 'xmailSettings.security.addAuthenticatorAppRequire6digit')}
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
                {translate(locale, 'xmailSettings.security.disable2fa')}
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
                {translate(locale, 'xmailSettings.security.setUpAuthenticator')}
              </Button>
            )}
          </div>
        </div>
      </CardBody>
    </Card>
  )

  return (
    <div className="space-y-6">
      <PageHeader
        title={pageTitle}
        breadcrumbs={breadcrumbs}
        statusPill={
          view ? (
            <StatusBadge
              tone={view.totpEnabled ? 'ok' : 'info'}
              label={view.totpEnabled ? translate(locale, 'xmailSettings.security.2faActive') : translate(locale, 'xmailSettings.security.passwordOnly')}
            />
          ) : undefined
        }
        primaryAction={{
          label: t('shell.changePassword'),
          icon: <KeyRound className="size-4" />,
          disabled: !view || loading || Boolean(loadError) || isImpersonating || changingPassword,
          onClick: () => {
            setTab('password')
            requestAnimationFrame(() => currentPasswordRef.current?.focus())
          },
        }}
      />

      {loading ? (
        <SettingsLoadingCard rows={5} />
      ) : loadError ? (
        <SettingsLoadError error={loadError} onRetry={() => { void loadSecurity() }} />
      ) : view ? (
        <div className="space-y-6">
          {isImpersonating && (
            <ErrorState
              title={translate(locale, 'xmailSettings.security.credentialChangesDisabledHandoffSession')}
              message={translate(locale, 'xmailSettings.security.signDirectlyMailboxPasswordChange')}
            />
          )}

          {isImpersonating ? (
            <>
              {passwordCard(view)}
              {twoFactorCard(view)}
            </>
          ) : (
            // Tabs, not columns: the parts differ too much in height to sit side by side.
            <Tabs
              value={tab}
              onValueChange={setTab}
              items={[
                { value: 'password', label: translate(locale, 'xmailSettings.security.password'), content: passwordCard(view) },
                { value: 'two-factor', label: translate(locale, 'xmailSettings.security.twofactorAuthentication'), content: twoFactorCard(view) },
                { value: 'passkeys', label: translate(locale, 'xmailSettings.security.passkeys'), content: <PasskeysPanel /> },
                { value: 'devices', label: t('mailboxTools.appPasswords.title'), content: <AppPasswords fixed={isImpersonating} /> },
                { value: 'api', label: t('apiAccess.title'), content: <ApiAccessPanel surface="mailbox" sectionTitle={t('apiAccess.title')} /> },
              ]}
            />
          )}
        </div>
      ) : null}

      <Dialog
        open={setupOpen}
        onOpenChange={(open) => {
          if (!mfaBusy) setSetupOpen(open)
        }}
        title={translate(locale, 'xmailSettings.security.setUpTwofactorAuthentication')}
        footer={
          <Button variant="secondary" onClick={() => setSetupOpen(false)} disabled={mfaBusy}>
            {t('common.cancel')}
          </Button>
        }
      >
        <div className="space-y-4">
          {mfaError && <ErrorState message={mfaError.message} unknownOutcome={mfaError.unknownOutcome} />}

          {!setupData ? (
            <Form className="ds-form" onSubmit={(e) => { void handleStart2fa(e) }}>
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
            </Form>
          ) : (
            <Form className="ds-form" onSubmit={(e) => { void handleEnable2fa(e) }}>
              {setupData.qrCodeSvg && (
                <div className="flex justify-center p-3 rounded-card border border-line bg-surface">
                  <img
                    src={`data:image/svg+xml;charset=utf-8,${encodeURIComponent(setupData.qrCodeSvg)}`}
                    alt={translate(locale, 'xmailSettings.security.authenticatorQrCode')}
                    className="size-44"
                  />
                </div>
              )}

              <div className="rounded-control border border-line bg-subtle p-3 space-y-1">
                <div className="text-[12px] leading-[18px] text-muted">
                  {translate(locale, 'xmailSettings.security.manualSetupKey')}
                </div>
                <Bdi className="font-mono text-[13px] leading-[20px] text-text break-all">{setupData.secret}</Bdi>
              </div>

              <div className="rounded-control border border-line bg-subtle p-3 space-y-2">
                <div className="text-[12px] leading-[18px] font-semibold text-text">
                  {translate(locale, 'xmailSettings.security.saveOnetimeRecoveryCodes')}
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
                  {translate(locale, 'xmailSettings.security.verifyEnable')}
                </Button>
              </div>
            </Form>
          )}
        </div>
      </Dialog>

      <Dialog
        open={disableOpen}
        onOpenChange={(open) => {
          if (!mfaBusy) setDisableOpen(open)
        }}
        title={translate(locale, 'xmailSettings.security.disableTwofactorAuthentication')}
        footer={
          <>
            <Button variant="secondary" onClick={() => setDisableOpen(false)} disabled={mfaBusy}>
              {t('common.cancel')}
            </Button>
            <Button type="submit" form="xmail-disable-2fa-form" variant="danger" loading={mfaBusy} disabled={mfaBusy}>
              {translate(locale, 'xmailSettings.security.disable2fa')}
            </Button>
          </>
        }
      >
        <Form id="xmail-disable-2fa-form" className="ds-form" onSubmit={(e) => { void handleDisable2fa(e) }}>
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
        </Form>
      </Dialog>
    </div>
  )
}
