import type { AuthMeResponse, Surface } from './types.ts'

export const ACCOUNT_PASSWORD_ROUTE = '/account/password'

// The server checks interactive sessions again on submission. Mailbox credentials
// belong to the mailbox security page, which is already in the xMail manifest.
export function passwordSettingsRoute(surface: Surface, me: Pick<AuthMeResponse, 'principal' | 'mailbox' | 'impersonation'> | null) {
  if (!me || me.impersonation) return null
  const kind = me.principal.kind
  if (surface === 'xmail') return me.mailbox && kind === 'user' ? '/mail/settings/security' : null
  if (me.mailbox) return null
  const allowed = surface === 'xpanel' ? kind === 'user' : kind === 'root' || kind === 'reseller'
  return allowed ? ACCOUNT_PASSWORD_ROUTE : null
}
