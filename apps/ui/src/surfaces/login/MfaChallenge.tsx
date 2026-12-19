import { useState, type FormEvent } from 'react'
import { Button } from '../../components/Button.tsx'
import { ApiError, apiPost } from '../../lib/api-client.ts'
import { useI18n } from '../../lib/i18n.tsx'
import type { LoginSuccessResponse } from '../../lib/types.ts'
import { AuthFailure, AuthField, useAuthFields } from './AuthField.tsx'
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
  const [useRecovery, setUseRecovery] = useState(false)
  const [code, setCode] = useState('')
  const [submitting, setSubmitting] = useState(false)
  const [error, setError] = useState<{ message: string; unknownOutcome: boolean } | null>(null)

  const codeName = useRecovery ? 'recoveryCode' : 'totpCode'
  const fields = useAuthFields({
    [codeName]: code.trim() ? null : useRecovery ? t('auth.recoveryPlaceholder') : t('auth.totpRequired'),
  })

  const handleSubmit = async (e: FormEvent<HTMLFormElement>) => {
    e.preventDefault()
    if (submitting) return
    const trimmed = code.trim()
    if (!fields.validate(e.currentTarget)) return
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
      subtitle={useRecovery ? t('auth.recoveryHint') : t('auth.mfaSubtitle')}
    >
      <form className="ds-form" aria-busy={submitting} onSubmit={(e) => { void handleSubmit(e) }} noValidate>
        <AuthFailure title={t('auth.verificationFailed')} error={error} />
        <AuthField
          key={codeName}
          {...fields.field(codeName)}
          label={useRecovery ? t('auth.recoveryLabel') : t('auth.totpLabel')}
          inputMode={useRecovery ? 'text' : 'numeric'}
          autoComplete={useRecovery ? 'off' : 'one-time-code'}
          value={code}
          onChange={event => setCode(event.target.value)}
          disabled={submitting}
          technicalLtr
          autoFocus
        />

        <Button
          type="submit"
          variant="primary"
          size="lg"
          loading={submitting}
          disabled={submitting}
          className="w-full"
        >
          {submitting ? t('auth.verifying') : t('auth.verifyButton')}
        </Button>

        <div className="flex flex-col gap-2 pt-2 border-t border-line">
          <Button
            type="button"
            variant="secondary"
            size="sm"
            onClick={() => {
              fields.reset()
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
