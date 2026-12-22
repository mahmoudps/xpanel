import { useState } from 'react'
import { Button, Dialog, ErrorState, Field, Input, useToast } from '../../../components/index.ts'
import { apiGet, apiPut } from '../../../lib/api-client.ts'
import { useLiveResource } from '../../../lib/live-resource.ts'
import { passwordStrength } from '../../../lib/password-strength.ts'
import { describeApiError, useSecurityText } from './i18n.ts'
import './messages.ts'

const ROUTE = '/api/server/root-password'

/** Sets the password root signs in with over SSH and on the console, not the xWHM password. */
export function RootPasswordDialog({ onClose }: { readonly onClose: () => void }) {
  const { locale, t, formatNum } = useSecurityText()
  const { pushToast } = useToast()
  const { data, error: loadError } = useLiveResource(signal =>
    apiGet<{ readonly canChange: boolean; readonly requiredStrength: number; readonly secondFactor: boolean }>(ROUTE, { signal }))
  const [current, setCurrent] = useState('')
  const [code, setCode] = useState('')
  const [password, setPassword] = useState('')
  const [confirm, setConfirm] = useState('')
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<{ message: string; unknownOutcome: boolean } | null>(null)

  const required = data?.requiredStrength ?? 0
  const strength = passwordStrength(password)
  const weak = password.length < 8
    ? t('auth.passwordMinLength')
    : strength < required
      ? t('xwhmSecurity.rootPasswordDialog.strengthStrengthRequiredRequired', {
          strength: formatNum(strength),
          required: formatNum(required),
        })
      : null
  const mismatch = confirm !== password ? t('auth.passwordMismatch') : null

  const save = async () => {
    setBusy(true)
    setError(null)
    try {
      await apiPut(
        ROUTE,
        { currentPassword: current, password, ...(data?.secondFactor && { totpCode: code.trim() }) },
        { silentAuth: true },
      )
      pushToast({ tone: 'ok', title: t('xwhmSecurity.rootPasswordDialog.rootPasswordChanged') })
      onClose()
    } catch (err) {
      setCurrent('')
      setCode('')
      setError(describeApiError(err, locale))
    } finally {
      setBusy(false)
    }
  }

  return (
    <Dialog
      open
      onOpenChange={open => { if (!open) onClose() }}
      busy={busy}
      title={t('xwhmSecurity.common.changeRootPassword')}
      description={t('xwhmSecurity.rootPasswordDialog.passwordRootUsesOverSsh')}
      footer={
        <>
          <Button variant="secondary" disabled={busy} onClick={onClose}>{t('common.cancel')}</Button>
          <Button
            variant="primary"
            loading={busy}
            disabled={!data?.canChange || !current || (data.secondFactor && !code.trim()) || weak !== null || mismatch !== null}
            onClick={() => void save()}
          >
            {t('xwhmSecurity.rootPasswordDialog.changePassword')}
          </Button>
        </>
      }
    >
      <div className="ds-form">
        {(error || loadError) && (
          <ErrorState
            message={error?.message ?? describeApiError(loadError, locale).message}
            unknownOutcome={error?.unknownOutcome}
          />
        )}
        {data && !data.canChange && (
          <ErrorState tone="warn" message={t('xwhmSecurity.rootPasswordDialog.signXwhmDirectlyRootChange')} />
        )}
        <Field label={t('xwhmSecurity.rootPasswordDialog.xwhmPassword')} required>
          {({ id }) => (
            <Input id={id} type="password" value={current} autoComplete="current-password" allowPasswordToggle required
              data-dialog-initial onChange={e => setCurrent(e.target.value)} />
          )}
        </Field>
        {data?.secondFactor && (
          <Field label={t('auth.totpLabel')} required>
            {({ id }) => (
              <Input id={id} value={code} inputMode="numeric" autoComplete="one-time-code" technicalLtr required maxLength={8}
                onChange={e => setCode(e.target.value)} />
            )}
          </Field>
        )}
        <Field label={t('xwhmSecurity.rootPasswordDialog.newRootPassword')} error={password ? weak : null} required>
          {({ id, describedBy, invalid }) => (
            <Input id={id} type="password" value={password} autoComplete="new-password" required
              aria-describedby={describedBy} aria-invalid={invalid || undefined} onChange={e => setPassword(e.target.value)}
              onGenerate={generated => {
                setPassword(generated)
                setConfirm(generated)
              }} />
          )}
        </Field>
        <Field label={t('auth.confirmPasswordLabel')} error={confirm ? mismatch : null} required>
          {({ id, describedBy, invalid }) => (
            <Input id={id} type="password" value={confirm} autoComplete="new-password" allowPasswordToggle required
              aria-describedby={describedBy} aria-invalid={invalid || undefined} onChange={e => setConfirm(e.target.value)} />
          )}
        </Field>
      </div>
    </Dialog>
  )
}
