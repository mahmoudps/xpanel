import { useState, type FormEvent } from 'react'
import { Button } from '../../components/Button.tsx'
import { ErrorState } from '../../components/ErrorState.tsx'
import { Field } from '../../components/Field.tsx'
import { Input } from '../../components/Input.tsx'
import { ApiError, apiPost } from '../../lib/api-client.ts'
import { useAuth } from '../../lib/auth-context.tsx'
import { useI18n } from '../../lib/i18n.tsx'
import type { LoginSuccessResponse } from '../../lib/types.ts'
import { AuthLayout } from './AuthLayout.tsx'

export interface MfaChallengeProps {
  readonly username: string
  readonly password: string
  readonly externalSignIn?: boolean
  readonly oidcToken?: string
  readonly onCancel: () => void
  readonly onSuccess: (res: LoginSuccessResponse) => Promise<void>
}

export function MfaChallenge({
  username,
  password,
  externalSignIn = false,
  oidcToken,
  onCancel,
  onSuccess,
}: MfaChallengeProps) {
  const { t } = useI18n()
  const { surface } = useAuth()
  const [useRecovery, setUseRecovery] = useState(false)
  const [code, setCode] = useState('')
  const [submitting, setSubmitting] = useState(false)
  const [error, setError] = useState<{ message: string; unknownOutcome: boolean } | null>(null)

  const handleSubmit = async (e: FormEvent) => {
    e.preventDefault()
    if (submitting) return
    const trimmed = code.trim()
    if (!trimmed) {
      setError({ message: useRecovery ? t('auth.recoveryPlaceholder') : t('auth.totpPlaceholder'), unknownOutcome: false })
      return
    }
    setSubmitting(true)
    setError(null)
    try {
      const payload = externalSignIn
        ? {
            ...(oidcToken ? { oidcToken } : { external: true }),
            ...(useRecovery ? { recoveryCode: trimmed } : { totpCode: trimmed }),
          }
        : {
            username,
            password,
            ...(useRecovery ? { recoveryCode: trimmed } : { totpCode: trimmed }),
          }
      const res = await apiPost<LoginSuccessResponse>('/api/auth/login', payload, { silentAuth: true })
      setCode('')
      await onSuccess(res)
    } catch (err) {
      setCode('')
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
    <AuthLayout
      title={t('auth.mfaTitle')}
      subtitle={`${t('auth.mfaSubtitle')} (${surface.toUpperCase()})`}
    >
      <form className="ds-form" onSubmit={(e) => { void handleSubmit(e) }} noValidate>
        {error && <ErrorState message={error.message} unknownOutcome={error.unknownOutcome} />}

        <Field label={useRecovery ? t('auth.recoveryLabel') : t('auth.totpLabel')} required>
          {({ id, describedBy, invalid }) => (
            <Input
              id={id}
              name={useRecovery ? 'recoveryCode' : 'totpCode'}
              type="text"
              inputMode={useRecovery ? 'text' : 'numeric'}
              autoComplete={useRecovery ? 'off' : 'one-time-code'}
              value={code}
              onChange={(e) => setCode(e.target.value)}
              placeholder={useRecovery ? t('auth.recoveryPlaceholder') : t('auth.totpPlaceholder')}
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

        <Button
          type="submit"
          variant="primary"
          size="lg"
          loading={submitting}
          disabled={submitting}
          className="w-full"
        >
          {t('auth.verifyButton')}
        </Button>

        <div className="flex flex-wrap items-center justify-between gap-2 pt-2">
          <Button
            type="button"
            variant="ghost"
            size="sm"
            onClick={() => {
              setUseRecovery(prev => !prev)
              setCode('')
              setError(null)
            }}
            disabled={submitting}
          >
            {useRecovery ? t('auth.useAuthenticatorCode') : t('auth.useRecoveryCode')}
          </Button>
          <Button type="button" variant="ghost" size="sm" onClick={onCancel} disabled={submitting}>
            {t('auth.backToSignIn')}
          </Button>
        </div>
      </form>
    </AuthLayout>
  )
}
