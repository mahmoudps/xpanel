import { loadNamespace, lookupMessage } from './i18n.tsx'
import type { LocaleCode } from './types.ts'

// Readable text for the reason codes the agent gives when containers cannot be read or run, in
// lib/locales/containerReasons.
await loadNamespace('containerReasons')

/** The reason in words, or the code itself when it is one this screen does not know yet. */
export function containerReasonLabel(locale: LocaleCode, reason: string | null | undefined): string | undefined {
  if (!reason) return undefined
  return lookupMessage(locale, `containerReasons.${reason}`) ?? reason
}
