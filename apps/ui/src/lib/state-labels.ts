import { loadNamespace, lookupMessage } from './i18n.tsx'
import type { LocaleCode } from './types.ts'

// The words people read for the state codes the API sends (`not_installed`, `rolled-back`), in
// lib/locales/stateLabels. `-` and `_` spell the same code. An unknown code reads as its words, never as the raw code.
await loadNamespace('stateLabels')

export function stateLabel(locale: LocaleCode, code: string): string {
  const key = code.trim().toLowerCase().replace(/-/g, '_')
  const label = lookupMessage(locale, `stateLabels.${key}`)
  if (label !== null) return label
  const words = key.replace(/_/g, ' ')
  return words.charAt(0).toUpperCase() + words.slice(1)
}

// A `reason` field carries a code or a sentence the server wrote. A code (`config_missing`, `not-installed`, or
// one known state word) gets its words; a sentence stays as it is.
export function reasonLabel(locale: LocaleCode, reason: string | null | undefined): string | undefined {
  if (!reason) return undefined
  const text = reason.trim()
  const code = /^[a-z0-9]+(?:[_-][a-z0-9]+)+$/i.test(text) || lookupMessage(locale, `stateLabels.${text.toLowerCase()}`) !== null
  return code ? stateLabel(locale, text) : reason
}
