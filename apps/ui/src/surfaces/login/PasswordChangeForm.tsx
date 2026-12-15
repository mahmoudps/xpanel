import { useState, type FormEvent } from 'react'
import { useNavigate } from 'react-router'
import { Button } from '../../components/Button.tsx'
import { ErrorState } from '../../components/ErrorState.tsx'
import { Field } from '../../components/Field.tsx'
import { Input } from '../../components/Input.tsx'
import { useToast } from '../../components/Toast.tsx'
import { ApiError, apiPost } from '../../lib/api-client.ts'
import { useAuth } from '../../lib/auth-context.tsx'
import { useI18n } from '../../lib/i18n.tsx'
import { AuthLayout } from './AuthLayout.tsx'

export function PasswordChangeForm() {
  const navigate = useNavigate()
  const { t } = useI18n()
  const { logout } = useAuth()
  const { pushToast } = useToast()

  const [currentPassword, setCurrentPassword] = useState('')
  const [newPassword, setNewPassword] = useState('')
  const [confirmPassword, setConfirmPassword] = useState('')
  const [submitting, setSubmitting] = useState(false)
  const [error, setError] = useState<{ message: string; unknownOutcome: boolean } | null>(null)

  const handleSubmit = async (e: FormEvent) => {
    e.preventDefault()
    if (submitting) return
    if (newPassword.length < 8) {
      setError({ message: t('auth.passwordMinLength'), unknownOutcome: false })
      return
    }
    if (newPassword !== confirmPassword) {
      setError({ message: t('auth.passwordMismatch'), unknownOutcome: false })
      return
    }
    setSubmitting(true)
    setError(null)
    try {
      await apiPost('/api/auth/change-password', {
        currentPassword,
        newPassword,
      })
      setCurrentPassword('')
      setNewPassword('')
      setConfirmPassword('')
      pushToast({ title: t('auth.updatePasswordButton'), tone: 'ok' })
      await logout()
      void navigate('/login', { replace: true })
    } catch (err) {
      setCurrentPassword('')
      setNewPassword('')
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
    <AuthLayout title={t('auth.changePasswordTitle')} subtitle={t('auth.changePasswordSubtitle')}>
      <form className="ds-form" onSubmit={(e) => { void handleSubmit(e) }} noValidate>
        {error && <ErrorState message={error.message} unknownOutcome={error.unknownOutcome} />}

        <Field label={t('auth.currentPasswordLabel')} required>
          {({ id, describedBy, invalid }) => (
            <Input
              id={id}
              type="password"
              autoComplete="current-password"
              value={currentPassword}
              onChange={(e) => setCurrentPassword(e.target.value)}
              aria-describedby={describedBy}
              aria-invalid={invalid || undefined}
              disabled={submitting}
              allowPasswordToggle
              authSize
              required
            />
          )}
        </Field>

        <Field label={t('auth.newPasswordLabel')} required>
          {({ id, describedBy, invalid }) => (
            <Input
              id={id}
              type="password"
              autoComplete="new-password"
              value={newPassword}
              onChange={(e) => setNewPassword(e.target.value)}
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
          {t('auth.updatePasswordButton')}
        </Button>
      </form>
    </AuthLayout>
  )
}
export default PasswordChangeForm
