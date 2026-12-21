import { useState, type FormEvent } from 'react'
import { useNavigate } from 'react-router'
import { Button } from '../../components/Button.tsx'
import { Card } from '../../components/Card.tsx'
import { PageHeader } from '../../components/PageHeader.tsx'
import { useToast } from '../../components/Toast.tsx'
import { ApiError, apiPost } from '../../lib/api-client.ts'
import { useAuth } from '../../lib/auth-context.tsx'
import { useI18n } from '../../lib/i18n.tsx'
import { AuthFailure, AuthField, useAuthFields } from './AuthField.tsx'
import { AuthLayout } from './AuthLayout.tsx'

export function PasswordChangeForm() {
  const navigate = useNavigate()
  const { t } = useI18n()
  const { me, logout } = useAuth()
  const { pushToast } = useToast()

  const [currentPassword, setCurrentPassword] = useState('')
  const [newPassword, setNewPassword] = useState('')
  const [confirmPassword, setConfirmPassword] = useState('')
  const [submitting, setSubmitting] = useState(false)
  const [error, setError] = useState<{ message: string; unknownOutcome: boolean } | null>(null)

  const fields = useAuthFields({
    currentPassword: currentPassword ? null : t('auth.passwordPlaceholder'),
    newPassword: newPassword.length < 8 ? t('auth.passwordMinLength') : null,
    confirmPassword: !confirmPassword ? t('auth.passwordPlaceholder') : newPassword !== confirmPassword ? t('auth.passwordMismatch') : null,
  })

  const handleSubmit = async (e: FormEvent<HTMLFormElement>) => {
    e.preventDefault()
    if (submitting) return
    if (!fields.validate(e.currentTarget)) return
    setSubmitting(true)
    setError(null)
    try {
      await apiPost('/api/auth/change-password', {
        currentPassword,
        newPassword,
      }, { silentAuth: true })
      setCurrentPassword('')
      setNewPassword('')
      setConfirmPassword('')
      pushToast({ title: t('auth.passwordUpdated'), tone: 'ok' })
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

  const title = t('auth.changePasswordTitle')
  const form = (
    <form className="ds-form" aria-busy={submitting} onSubmit={(e) => { void handleSubmit(e) }} noValidate>
      <AuthFailure title={t('auth.passwordUpdateFailed')} error={error} />

      <AuthField
        {...fields.field('currentPassword')}
        label={t('auth.currentPasswordLabel')}
        type="password"
        autoComplete="current-password"
        value={currentPassword}
        onChange={event => setCurrentPassword(event.target.value)}
        disabled={submitting}
        autoFocus
      />

      <AuthField
        {...fields.field('newPassword')}
        label={t('auth.newPasswordLabel')}
        hint={t('auth.passwordMinLength')}
        type="password"
        autoComplete="new-password"
        value={newPassword}
        onChange={event => setNewPassword(event.target.value)}
        onGenerate={generated => {
          setNewPassword(generated)
          setConfirmPassword(generated)
        }}
        disabled={submitting}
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
        {submitting ? t('common.saving') : t('auth.updatePasswordButton')}
      </Button>
    </form>
  )
  if (me?.passwordChangeRequired) {
    return <AuthLayout title={title} subtitle={t('auth.changePasswordSubtitle')}>{form}</AuthLayout>
  }

  return (
    <div className="w-full max-w-md mx-auto min-w-0">
      <PageHeader title={title} subtitle={t('auth.changePasswordHint')} breadcrumbs={[]} />
      <Card>{form}</Card>
    </div>
  )
}
export default PasswordChangeForm
