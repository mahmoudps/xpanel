import type { AuthMeResponse, Surface } from '../../../lib/types.ts'

export function opsAssistantRoute(surface: Surface, me: AuthMeResponse | null): string | null {
  return surface === 'xwhm' && me?.principal.kind === 'root' && me.opsAssistant === true
    ? '/whm/monitoring/health/ops-assistant'
    : null
}

/** A product name, the same in every language. */
export const OPS_ASSISTANT_TITLE = 'xPanel Ops Assistant'
