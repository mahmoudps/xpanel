import { useState, type FormEvent } from 'react'
import { Link, useSearchParams } from 'react-router'
import { Button } from '../../components/Button.tsx'
import { ErrorState } from '../../components/ErrorState.tsx'
import { Field } from '../../components/Field.tsx'
import { Input } from '../../components/Input.tsx'
import { StatusBadge } from '../../components/StatusBadge.tsx'
import { ApiError, apiPost } from '../../lib/api-client.ts'
import { useI18n } from '../../lib/i18n.tsx'
import { AuthLayout } from './AuthLayout.tsx'

export function TeamPasswordForm() {
  const { t } = useI18n()
  const [searchParams] = useSearchParams()
  const token = searchParams.get('token')?.trim() ?? ''

  const [password, setPassword] = useState('')
  const [confirmPassword, setConfirmPassword] = useState('')
  const [submitting, setSubmitting] = useState(false)
  const [doneLogin, setDoneLogin] = useState<string | null>(null)
  const [error, setError] = useState<{ message: string; unknownOutcome: boolean } | null>(null)

  const handleSubmit = async (e: FormEvent) => {
    e.preventDefault()
    if (submitting || !token) return
    if (password.length < 8) {
      setError({ message: t('auth.passwordMinLength'), unknownOutcome: false })
      return
    }
    if (password !== confirmPassword) {
      setError({ message: t('auth.passwordMismatch'), unknownOutcome: false })
      return
    }
    setSubmitting(true)
    setError(null)
    try {
      const res = await apiPost<{ ok: boolean; login: string }>('/api/auth/team/password', {
        token,
        password,
      }, { silentAuth: true })
      setPassword('')
      setConfirmPassword('')
      setDoneLogin(res.login)
    } catch (err) {
      setPassword('')
      setConfirmPassword('')
      if (err instanceof ApiError) {
        setError({ message: err.message, unknownOutcome: err.unknownOutcome })
      } else {
        setError({ message: t('states.errorDefaultBody'), unknownOutcome: false })
      }
    } finally {
      setSubmitting(false)
    }
  }

  return (
    <AuthLayout title={t('auth.teamPasswordTitle')} subtitle={t('auth.teamPasswordSubtitle')}>
      {!token ? (
        <div className="space-y-4">
          <ErrorState message={t('auth.teamPasswordMissingToken')} />
          <Link to="/login" className="ds-btn ds-btn--secondary w-full">
            {t('auth.backToSignIn')}
          </Link>
        </div>
      ) : doneLogin ? (
        <div className="space-y-4">
          <StatusBadge tone="ok" label={t('common.active')} />
          <p className="m-0 text-[14px] leading-[22px] text-text">
            {t('auth.teamPasswordSuccess', { login: doneLogin })}
          </p>
          <Link to="/login" className="ds-btn ds-btn--primary ds-btn--lg w-full">
            {t('auth.signInButton')}
          </Link>
        </div>
      ) : (
        <form className="ds-form" onSubmit={(e) => { void handleSubmit(e) }} noValidate>
          {error && <ErrorState message={error.message} unknownOutcome={error.unknownOutcome} />}

          <Field label={t('auth.newPasswordLabel')} required>
            {({ id, describedBy, invalid }) => (
              <Input
                id={id}
                type="password"
                autoComplete="new-password"
                value={password}
                onChange={(e) => setPassword(e.target.value)}
                aria-describedby={describedBy}
                aria-invalid={invalid || undefined}
                disabled={submitting}
                allowPasswordToggle
                authSize
                required
              />
            )}
          </Field>

          <Field label={t('auth.confirmPasswordLabel')} required>
            {({ id, describedBy, invalid }) => (
              <Input
                id={id}
                type="password"
                autoComplete="new-password"
                value={confirmPassword}
                onChange={(e) => setConfirmPassword(e.target.value)}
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
            {t('auth.setPasswordButton')}
          </Button>
        </form>
      )}
    </AuthLayout>
  )
}
export default TeamPasswordForm
