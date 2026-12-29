import { useEffect, useState, type FormEvent } from 'react'
import { useNavigate, useSearchParams } from 'react-router'
import { IsolatedText } from '../../components/Bdi.tsx'
import { Button } from '../../components/Button.tsx'
import { ErrorState } from '../../components/ErrorState.tsx'
import { useSurfaceName } from '../../components/surface-brand.ts'
import { ApiError, apiGet, apiPost, type SecurityQuestionPrompt } from '../../lib/api-client.ts'
import { useAuth } from '../../lib/auth-context.tsx'
import { useI18n } from '../../lib/i18n.tsx'
import type { LoginSuccessResponse } from '../../lib/types.ts'
import { getDefaultHomeRoute } from '../manifests.ts'
import { AuthFailure, AuthField, useAuthFields } from './AuthField.tsx'
import { AuthLayout } from './AuthLayout.tsx'
import { MfaChallenge } from './MfaChallenge.tsx'
import { SecurityQuestionsChallenge } from './SecurityQuestionsChallenge.tsx'

interface PendingOidcResponse {
  readonly pending?: boolean
  readonly username?: string
  readonly secondFactor?: 'enrolled' | 'none'
  readonly providerId?: string
  readonly email?: string | null
  readonly name?: string | null
  readonly reason?: string
}

export function LoginPage() {
  const navigate = useNavigate()
  const [searchParams] = useSearchParams()
  const { t } = useI18n()
  const {
    surface,
    context,
    authenticated,
    me,
    sessionExpiredNotice,
    listenerMismatchMessage,
    applyLoginSuccess,
    clearNotices,
  } = useAuth()

  const [username, setUsername] = useState('')
  const [password, setPassword] = useState('')
  const [submitting, setSubmitting] = useState(false)
  const [mfaStep, setMfaStep] = useState<{
    username: string
    password: string
    external: boolean
  } | null>(null)
  const [questionStep, setQuestionStep] = useState<{
    username: string
    password: string
    externalSignIn?: boolean
    questions: readonly SecurityQuestionPrompt[]
  } | null>(null)
  const [error, setError] = useState<{ message: string; unknownOutcome: boolean } | null>(null)

  const handoffFailed = context.handoffFailed || searchParams.get('handoff') === 'failed'
  const external = searchParams.get('external')

  const surfaceName = useSurfaceName()
  const mailbox = surface === 'xmail'
  const fields = useAuthFields({
    username: username.trim() ? null : mailbox ? t('auth.mailboxRequired') : t('auth.usernameRequired'),
    password: password ? null : t('auth.passwordPlaceholder'),
  })
  const hint = mailbox ? t('auth.mailboxHint') : surface === 'xwhm' ? t('auth.serverHint') : t('auth.accountHint')

  useEffect(() => {
    if (authenticated && me) {
      if (me.passwordChangeRequired) {
        void navigate('/account/password', { replace: true })
      } else {
        void navigate(getDefaultHomeRoute(surface), { replace: true })
      }
    }
  }, [authenticated, me, navigate, surface])

  const handleLoginSuccess = async (res: LoginSuccessResponse) => {
    await applyLoginSuccess(res)
    if (res.passwordChangeRequired) {
      void navigate('/account/password', { replace: true })
    } else {
      void navigate(getDefaultHomeRoute(res.entryPoint ?? surface), { replace: true })
    }
  }

  useEffect(() => {
    if (surface === 'xmail') return
    if (external !== 'verified') return
    let active = true
    void apiGet<PendingOidcResponse>('/api/auth/oidc/pending', { silentAuth: true })
      .then(async (res) => {
        if (!active || !res.pending) return
        if (res.secondFactor === 'enrolled') {
          setMfaStep({ username: res.username ?? '', password: '', external: true })
          return
        }
        const loginRes = await apiPost<LoginSuccessResponse>('/api/auth/login', { external: true }, { silentAuth: true })
        if (!active) return
        await applyLoginSuccess(loginRes)
        if (loginRes.passwordChangeRequired) {
          void navigate('/account/password', { replace: true })
        } else {
          void navigate(getDefaultHomeRoute(loginRes.entryPoint ?? surface), { replace: true })
        }
      })
      .catch((err) => {
        if (!active) return
        if (err instanceof ApiError && err.mfaRequired) {
          setMfaStep({ username: '', password: '', external: true })
        } else if (err instanceof ApiError && err.securityQuestions) {
          setQuestionStep({ username: '', password: '', externalSignIn: true, questions: err.securityQuestions })
        } else if (err instanceof ApiError) {
          setError({ message: err.message, unknownOutcome: err.unknownOutcome })
        } else {
          setError({ message: t('states.errorDefaultBody'), unknownOutcome: false })
        }
      })
    return () => {
      active = false
    }
  }, [surface, external, applyLoginSuccess, navigate, t])

  const handleSubmit = async (e: FormEvent<HTMLFormElement>) => {
    e.preventDefault()
    if (submitting) return
    clearNotices()
    const cleanUser = username.trim()
    if (!fields.validate(e.currentTarget)) return
    setSubmitting(true)
    setError(null)
    try {
      const res = await apiPost<LoginSuccessResponse>('/api/auth/login', {
        username: cleanUser,
        password,
      }, { silentAuth: true })
      setPassword('')
      await handleLoginSuccess(res)
    } catch (err) {
      if (err instanceof ApiError && err.mfaRequired) {
        setMfaStep({ username: cleanUser, password, external: false })
        setPassword('')
      } else if (err instanceof ApiError && err.securityQuestions) {
        setQuestionStep({ username: cleanUser, password, questions: err.securityQuestions })
        setPassword('')
      } else if (err instanceof ApiError) {
        setPassword('')
        setError({ message: err.message, unknownOutcome: err.unknownOutcome })
      } else {
        setPassword('')
        setError({ message: t('states.errorDefaultBody'), unknownOutcome: false })
      }
    } finally {
      setSubmitting(false)
    }
  }

  if (mfaStep) {
    return (
      <MfaChallenge
        username={mfaStep.username}
        password={mfaStep.password}
        externalSignIn={mfaStep.external}
        onCancel={() => {
          setMfaStep(null)
          setPassword('')
        }}
        onSuccess={handleLoginSuccess}
      />
    )
  }

  if (questionStep) {
    return <SecurityQuestionsChallenge {...questionStep} onCancel={() => setQuestionStep(null)} onSuccess={handleLoginSuccess} />
  }

  return (
    <AuthLayout
      title={<IsolatedText text={t('auth.signInTitle', { product: surfaceName })} tokens={[surfaceName]} />}
      subtitle={hint}
    >
      <form data-login-form="true" className="ds-form" aria-busy={submitting} onSubmit={(e) => { void handleSubmit(e) }} noValidate>
        {handoffFailed && <ErrorState title={t('auth.signInFailed')} message={t('auth.handoffFailed')} />}
        {external === 'failed' && <ErrorState title={t('auth.signInFailed')} message={t('auth.externalFailed')} />}
        {sessionExpiredNotice && <ErrorState title={t('auth.signInFailed')} message={t('auth.sessionExpired')} tone="warn" />}
        {listenerMismatchMessage && <ErrorState title={t('auth.signInFailed')} message={listenerMismatchMessage} />}
        <AuthFailure title={t('auth.signInFailed')} error={error} />

        <AuthField
          {...fields.field('username')}
          id="login-username"
          label={mailbox ? t('auth.mailboxLabel') : t('auth.usernameLabel')}
          inputMode={mailbox ? 'email' : 'text'}
          autoComplete="username"
          value={username}
          onChange={event => setUsername(event.target.value)}
          disabled={submitting}
          technicalLtr
          autoFocus={!username}
        />
        <AuthField
          {...fields.field('password')}
          id="login-password"
          label={t('auth.passwordLabel')}
          type="password"
          autoComplete="current-password"
          value={password}
          onChange={event => setPassword(event.target.value)}
          disabled={submitting}
          autoFocus={Boolean(username)}
        />

        <Button
          type="submit"
          variant="primary"
          size="lg"
          loading={submitting}
          disabled={submitting}
          className="w-full"
        >
          {submitting ? t('auth.signingIn') : t('auth.signInButton')}
        </Button>

        {context.externalProviders.length > 0 && surface !== 'xmail' && (
          <div className="grid gap-2 sm:gap-4">
            <p className="flex items-center justify-center gap-3 text-center text-[13px] leading-(--ds-lh-13) text-muted">
              <span className="grow border-t border-line" aria-hidden="true" />
              {t('auth.orContinueWith')}
              <span className="grow border-t border-line" aria-hidden="true" />
            </p>
            <div className="space-y-2">
              {context.externalProviders.map((provider) => (
                <a
                  key={provider.id}
                  href={`/api/auth/oidc/start?provider=${encodeURIComponent(provider.id)}`}
                  className="ds-btn ds-btn--secondary ds-btn--lg w-full"
                >
                  <span>{t('auth.signInWithProvider', { provider: provider.label })}</span>
                </a>
              ))}
            </div>
          </div>
        )}
      </form>
    </AuthLayout>
  )
}
export default LoginPage
