import { stateLabel } from './state-labels.ts'
import type { LocaleCode } from './types.ts'

// Where a PHP version stands upstream on the day the server answered.
export interface PhpLifecycle {
  readonly state: string
  readonly activeUntil: string | null
  readonly securityUntil: string | null
}

export interface PhpVersionChoice {
  readonly version: string
  readonly lifecycle: PhpLifecycle | null
}

// `Node.js 24`, followed by its support state once the version is past active support.
export function versionLabel(locale: LocaleCode, name: string, lifecycle: PhpLifecycle | null | undefined): string {
  const state = lifecycle?.state
  return state && state !== 'active' ? `${name} (${stateLabel(locale, state)})` : name
}

export function phpVersionLabel(
  locale: LocaleCode,
  version: string,
  lifecycle: PhpLifecycle | null | undefined,
): string {
  return versionLabel(locale, `PHP ${version}`, lifecycle)
}

// The choices of a version selector as the server reports them, newest first. The saved
// version stays listed when the server does not report it.
export function phpVersionChoices(
  locale: LocaleCode,
  versions: readonly PhpVersionChoice[] | undefined,
  saved: string,
): { value: string; label: string }[] {
  const listed = [...(versions ?? [])].reverse()
  const rows = !saved || listed.some(v => v.version === saved) ? listed : [{ version: saved, lifecycle: null }, ...listed]
  return rows.map(v => ({ value: v.version, label: phpVersionLabel(locale, v.version, v.lifecycle) }))
}
