import type { AuthPrincipal } from './types.ts'

/** A team member without the administrator role: the server gives them their own tools only, not the account's jobs, plugins or keys. */
export const isLimitedMember = (principal: AuthPrincipal | null | undefined): boolean =>
  principal?.kind === 'team' && !principal.roles?.includes('administrator')
