import { useAuth } from '../lib/auth-context.tsx'
import { useI18n } from '../lib/i18n.tsx'
import type { Surface } from '../lib/types.ts'

/** The way back from a session another panel opened: to xWHM from an account, to the account from a mailbox. */
export function ReturnLink({ surface }: { readonly surface: Surface }) {
  const { t } = useI18n()
  const { me } = useAuth()
  const to = me?.impersonation?.returnUrl
  if (!to) return null
  return (
    <a className="ds-btn ds-btn--secondary ds-btn--sm" href={to}>
      {t('shell.returnTo', { panel: t(surface === 'xmail' ? 'shell.surfaceXpanel' : 'shell.surfaceXwhm') })}
    </a>
  )
}
