import { loadNamespace, lookupMessage } from './i18n.tsx'
import type { LocaleCode } from './types.ts'

// What each function lets a site do, in lib/locales/phpFunctions.
await loadNamespace('phpFunctions')

/** The PHP functions an administrator can free: PHP_EXCEPTION_FUNCTIONS of xpanel-os. */
export const FREEABLE_PHP_FUNCTIONS = ['exec', 'shell_exec', 'system', 'passthru', 'proc_open', 'popen', 'putenv', 'symlink', 'link'] as const

/** What the function lets a site do, in a few words. */
export function phpFunctionMeaning(locale: LocaleCode, name: string): string | undefined {
  return lookupMessage(locale, `phpFunctions.${name}`) ?? undefined
}

/** Whether a site can run commands on the server with one of these functions. */
export function runsCommands(names: readonly string[]): boolean {
  return names.some(name => name !== 'symlink' && name !== 'link')
}
