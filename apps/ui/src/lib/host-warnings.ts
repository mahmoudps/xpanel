import type { ToastInput } from '../components/Toast.tsx'
import { isolate } from './formatters.ts'
import { translate } from './i18n.tsx'
import { nameList } from './partial-result.ts'
import type { LocaleCode } from './types.ts'

/** Something the server left out of a change it saved and applied. */
export type HostWarning =
  | {
    readonly code: 'account_part_failed'
    /** The service of the account, or the folder in its home. */
    readonly unit: string
    readonly message: string
  }
  | {
    readonly code: 'disk_limit_not_in_force'
    /** `quota_off`: the filesystem enforces no quota. `quota_not_set`: the server refused the limit. */
    readonly reason: 'quota_off' | 'quota_not_set'
    readonly message: string | null
    readonly usernames: readonly string[]
  }

/** What was left out and what to do about it, one sentence each. */
export function hostWarningLines(warnings: readonly HostWarning[], locale: LocaleCode): readonly string[] {
  return warnings.map((warning) => {
    if (warning.code === 'account_part_failed') return `${isolate(warning.unit, locale)}: ${warning.message}`
    const names = nameList(warning.usernames, locale)
    return warning.reason === 'quota_off'
      ? translate(locale, 'states.diskQuotaOff', { names })
      : translate(locale, 'states.diskQuotaNotSet', { names, reason: isolate(warning.message ?? '—', locale) })
  })
}

/** It stays until it is read: the page's own message says that the change was saved. */
export function hostWarningToast(warnings: readonly HostWarning[], locale: LocaleCode): ToastInput {
  const onlyDiskLimits = warnings.every(({ code }) => code === 'disk_limit_not_in_force')
  return {
    tone: 'warn',
    durationMs: 0,
    title: translate(locale, onlyDiskLimits ? 'states.diskLimitNotInForce' : 'states.partNotApplied'),
    description: hostWarningLines(warnings, locale).join('. '),
  }
}
