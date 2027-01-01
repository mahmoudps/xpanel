import { KeyRound } from 'lucide-react'
import { useState } from 'react'
import { Button } from '../../components/Button.tsx'
import { apiPost } from '../../lib/api-client.ts'
import { useAuth } from '../../lib/auth-context.tsx'
import { loadNamespace, useI18n } from '../../lib/i18n.tsx'
import { askPasskey, passkeysWork, type RequestOptions } from '../../lib/passkeys.ts'
import type { LoginSuccessResponse } from '../../lib/types.ts'

await loadNamespace('signInSecurity')

/** The ways to sign in without typing a password here: a passkey of this device, or an outside provider. */
export default function OtherSignIn({ disabled, onSuccess, onError }: {
  readonly disabled: boolean
  readonly onSuccess: (res: LoginSuccessResponse) => Promise<void>
  readonly onError: (error: unknown) => void
}) {
  const { t } = useI18n()
  const { context, surface, clearNotices } = useAuth()
  const [busy, setBusy] = useState(false)
  const providers = surface === 'xmail' ? [] : context.externalProviders
  const passkeys = passkeysWork(context)
  if (!passkeys && providers.length === 0) return null
  const signIn = async () => {
    clearNotices()
    onError(null)
    setBusy(true)
    try {
      const passkey = await askPasskey(await apiPost<RequestOptions>('/api/auth/passkeys/sign-in', {}, { silentAuth: true }))
      if (passkey) await onSuccess(await apiPost<LoginSuccessResponse>('/api/auth/login', { passkey }, { silentAuth: true }))
    } catch (err) {
      onError(err)
    } finally {
      setBusy(false)
    }
  }
  return (
    <div className="grid gap-2 sm:gap-4">
      <p className="flex items-center justify-center gap-3 text-center text-[13px] leading-(--ds-lh-13) text-muted">
        <span className="grow border-t border-line" aria-hidden="true" />
        {t('auth.orContinueWith')}
        <span className="grow border-t border-line" aria-hidden="true" />
      </p>
      <div className="space-y-2">
        {passkeys && (
          <Button variant="secondary" size="lg" className="w-full" loading={busy} disabled={disabled || busy}
            leadingIcon={<KeyRound className="size-5" aria-hidden="true" />} onClick={() => void signIn()}>
            {t('signInSecurity.passkeySignIn')}
          </Button>
        )}
        {providers.map(provider => (
          <a key={provider.id} href={`/api/auth/oidc/start?provider=${encodeURIComponent(provider.id)}`} className="ds-btn ds-btn--secondary ds-btn--lg w-full">
            <span>{t('auth.signInWithProvider', { provider: provider.label })}</span>
          </a>
        ))}
      </div>
    </div>
  )
}
