import { useEffect, useState, type FormEvent } from 'react'
import { useNavigate, useSearchParams } from 'react-router'
import { Button } from '../../components/Button.tsx'
import { ErrorState } from '../../components/ErrorState.tsx'
import { Field } from '../../components/Field.tsx'
import { Input } from '../../components/Input.tsx'
import { ApiError, apiGet, apiPost } from '../../lib/api-client.ts'
import { useAuth } from '../../lib/auth-context.tsx'
import { useI18n } from '../../lib/i18n.tsx'
import type { LoginSuccessResponse } from '../../lib/types.ts'
import { getDefaultHomeRoute } from '../manifests.ts'
import { AuthLayout } from './AuthLayout.tsx'
import { MfaChallenge } from './MfaChallenge.tsx'

interface PendingOidcResponse {
  readonly pending: boolean
  readonly username?: string
  readonly secondFactor?: 'enrolled' | 'none'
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
  const [mfaStep, setMfaStep] = useState<{ username: string; password: string; external: boolean } | null>(null)
  const [error, setError] = useState<{ message: string; unknownOutcome: boolean } | null>(null)

  const handoffFailed = context.handoffFailed || searchParams.get('handoff') === 'failed'
  const oidcFailed = searchParams.get('oidc') === 'failed'

  const productTitle = context.branding.productName || (
    surface === 'xwhm'
      ? t('shell.surfaceXwhm')
      : surface === 'xmail'
        ? t('shell.surfaceXmail')
        : t('shell.surfaceXpanel')
  )

  useEffect(() => {
    if (authenticated && me) {
      if (me.passwordChangeRequired) {
        void navigate('/account/password', { replace: true })
      } else {
        void navigate(getDefaultHomeRoute(surface), { replace: true })
      }
    }
  }, [authenticated, me, navigate, surface])

  useEffect(() => {
    if (surface === 'xmail') return
    if (searchParams.get('oidc') !== 'pending') return
    let active = true
    void apiGet<PendingOidcResponse>('/api/auth/oidc/pending', { silentAuth: true })
      .then(async (res) => {
        if (!active || !res.pending) return
        if (res.secondFactor === 'enrolled' && res.username) {
          setMfaStep({ username: res.username, password: '', external: true })
          return
        }
        const loginRes = await apiPost<LoginSuccessResponse>('/api/auth/login', { external: true }, { silentAuth: true })
        await applyLoginSuccess(loginRes)
      })
      .catch((err) => {
        if (!active) return
        if (err instanceof ApiError && err.mfaRequired) {
          setMfaStep({ username: '', password: '', external: true })
        } else if (err instanceof ApiError) {
          setError({ message: err.message, unknownOutcome: err.unknownOutcome })
        }
      })
    return () => {
      active = false
    }
  }, [surface, searchParams, applyLoginSuccess])

  const handleLoginSuccess = async (res: LoginSuccessResponse) => {
    await applyLoginSuccess(res)
    if (res.passwordChangeRequired) {
      void navigate('/account/password', { replace: true })
    } else {
      void navigate(getDefaultHomeRoute(res.entryPoint ?? surface), { replace: true })
    }
  }

  const handleSubmit = async (e: FormEvent) => {
    e.preventDefault()
    if (submitting) return
    clearNotices()
    const cleanUser = username.trim()
    if (!cleanUser || !password) {
      setError({ message: t('auth.passwordPlaceholder'), unknownOutcome: false })
      return
    }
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

  return (
    <AuthLayout
      title={t('auth.signInTitle', { product: productTitle })}
      subtitle={t('auth.signInSubtitle', { surface: surface.toUpperCase() })}
    >
      <form data-login-form="true" className="ds-form" onSubmit={(e) => { void handleSubmit(e) }} noValidate>
        {handoffFailed && <ErrorState message={t('auth.handoffFailed')} />}
        {oidcFailed && <ErrorState message={searchParams.get('reason') ?? t('states.errorDefaultBody')} />}
        {sessionExpiredNotice && <ErrorState message={t('auth.sessionExpired')} />}
        {listenerMismatchMessage && <ErrorState message={listenerMismatchMessage} />}
        {error && <ErrorState message={error.message} unknownOutcome={error.unknownOutcome} />}

        <Field id="login-username" label={t('auth.usernameLabel')} required>
          {({ id, describedBy, invalid }) => (
            <Input
              id={id}
              name="username"
              type="text"
              autoComplete="username"
              value={username}
              onChange={(e) => setUsername(e.target.value)}
              placeholder={t('auth.usernamePlaceholder')}
              aria-describedby={describedBy}
              aria-invalid={invalid || undefined}
              disabled={submitting}
              authSize
              technicalLtr
              required
              autoFocus
            />
          )}
        </Field>

        <Field id="login-password" label={t('auth.passwordLabel')} required>
          {({ id, describedBy, invalid }) => (
            <Input
              id={id}
              name="password"
              type="password"
              autoComplete="current-password"
              value={password}
              onChange={(e) => setPassword(e.target.value)}
              placeholder={t('auth.passwordPlaceholder')}
              aria-describedby={describedBy}
              aria-invalid={invalid || undefined}
              disabled={submitting}
              allowPasswordToggle
              authSize
              required
            />
          )}
        </Field>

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
          <div className="pt-4 border-t border-line space-y-3">
            <p className="m-0 text-center text-[12px] leading-[18px] text-muted">
              {t('auth.orContinueWith')}
            </p>
            <div className="space-y-2">
              {context.externalProviders.map((provider) => (
                <a
                  key={provider.id}
                  href={`/api/auth/oidc/start?provider=${encodeURIComponent(provider.id)}`}
                  className="ds-btn ds-btn--secondary ds-btn--lg w-full"
                >
                  {t('auth.signInWithProvider', { provider: provider.label })}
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
