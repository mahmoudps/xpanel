import { loadNamespace, lookupMessage } from './i18n.tsx'
import { stateLabel } from './state-labels.ts'
import type { LocaleCode } from './types.ts'

// Readable text for the reason codes the agent gives when containers cannot be read or run, in
// lib/locales/containerReasons.
await loadNamespace('containerReasons')

export function containerEngineName(engine: string): string {
  return engine === 'podman' ? 'Podman' : engine === 'docker' ? 'Docker' : engine
}

/** The reason in words, naming the engine it is about (accounts run theirs on Podman). */
export function containerReasonLabel(locale: LocaleCode, reason: string | null | undefined, engine = 'podman'): string | undefined {
  if (!reason) return undefined
  return lookupMessage(locale, `containerReasons.${reason}`, { engine: containerEngineName(engine) }) ?? stateLabel(locale, reason)
}
