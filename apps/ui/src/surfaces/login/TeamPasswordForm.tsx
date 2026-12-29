import { useState, type FormEvent } from 'react'
import { Link, useLocation } from 'react-router'
import { IsolatedText } from '../../components/Bdi.tsx'
import { Button } from '../../components/Button.tsx'
import { ErrorState } from '../../components/ErrorState.tsx'
import { StatusBadge } from '../../components/StatusBadge.tsx'
import { ApiError, apiPost } from '../../lib/api-client.ts'
import { useI18n } from '../../lib/i18n.tsx'
import { AuthFailure, AuthField, useAuthFields } from './AuthField.tsx'
import { AuthLayout } from './AuthLayout.tsx'

export function TeamPasswordForm() {
  const { t } = useI18n()
  // Behind the '#', so neither the server's logs nor another site ever see it.
  const token = new URLSearchParams(useLocation().hash.slice(1)).get('token')?.trim() ?? ''

  const [password, setPassword] = useState('')
  const [confirmPassword, setConfirmPassword] = useState('')
  const [submitting, setSubmitting] = useState(false)
  const [doneLogin, setDoneLogin] = useState<string | null>(null)
  const [error, setError] = useState<{ message: string; unknownOutcome: boolean } | null>(null)

  const fields = useAuthFields({
    password: password.length < 8 ? t('auth.passwordMinLength') : null,
    confirmPassword: !confirmPassword ? t('auth.passwordPlaceholder') : password !== confirmPassword ? t('auth.passwordMismatch') : null,
  })

  const handleSubmit = async (e: FormEvent<HTMLFormElement>) => {
    e.preventDefault()
    if (submitting || !token) return
    if (!fields.validate(e.currentTarget)) return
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
          <ErrorState title={t('auth.passwordUpdateFailed')} message={t('auth.teamPasswordMissingToken')} />
          <Link to="/login" className="ds-btn ds-btn--secondary w-full">
            {t('auth.backToSignIn')}
          </Link>
        </div>
      ) : doneLogin ? (
        <div className="space-y-4">
          <StatusBadge tone="ok" label={t('common.active')} />
          <p className="text-[14px] leading-(--ds-lh-14) text-text">
            <IsolatedText text={t('auth.teamPasswordSuccess', { login: doneLogin })} tokens={[doneLogin]} />
          </p>
          <Link to="/login" className="ds-btn ds-btn--primary ds-btn--lg w-full">
            {t('auth.signInButton')}
          </Link>
        </div>
      ) : (
        <form className="ds-form" aria-busy={submitting} onSubmit={(e) => { void handleSubmit(e) }} noValidate>
          <AuthFailure title={t('auth.passwordUpdateFailed')} error={error} />

          <AuthField
            {...fields.field('password')}
            label={t('auth.newPasswordLabel')}
            hint={t('auth.passwordMinLength')}
            type="password"
            autoComplete="new-password"
            value={password}
            onChange={event => setPassword(event.target.value)}
            onGenerate={generated => {
              setPassword(generated)
              setConfirmPassword(generated)
            }}
            disabled={submitting}
            autoFocus
          />

          <AuthField
            {...fields.field('confirmPassword')}
            label={t('auth.confirmPasswordLabel')}
            type="password"
            autoComplete="new-password"
            value={confirmPassword}
            onChange={event => setConfirmPassword(event.target.value)}
            disabled={submitting}
          />

          <Button
            type="submit"
            variant="primary"
            size="lg"
            loading={submitting}
            disabled={submitting}
            className="w-full"
          >
            {submitting ? t('common.saving') : t('auth.setPasswordButton')}
          </Button>
        </form>
      )}
    </AuthLayout>
  )
}
export default TeamPasswordForm
