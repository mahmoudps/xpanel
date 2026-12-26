import type { ToastInput } from '../components/Toast.tsx'
import { formatNumber, isolate } from './formatters.ts'
import { translate } from './i18n.tsx'
import type { LocaleCode } from './types.ts'

/** The names a sentence lists before it stops; the count beside them covers the rest. */
const NAMED = 10

/** Names in a sentence, each isolated from the text around it. */
export function nameList(names: readonly string[], locale: LocaleCode): string {
  const shown = names.slice(0, NAMED).map(name => isolate(name, locale))
  return [...shown, ...(names.length > NAMED ? ['…'] : [])].join(translate(locale, 'common.listSeparator'))
}

/**
 * The toast of a change that can succeed for only some of its items: amber as soon as one was left out, with how
 * many and which. Every change whose answer lists what failed reports itself through this.
 */
export function partialResult(
  locale: LocaleCode,
  result: { readonly title: string; readonly description?: string; readonly failed: readonly string[] },
): ToastInput {
  const { title, description, failed } = result
  const left = failed.length > 0 && translate(locale, 'common.failedItems', {
    count: formatNumber(failed.length, locale), names: nameList(failed, locale),
  })
  return { title, description: [description, left].filter(Boolean).join('. ') || undefined, tone: failed.length > 0 ? 'warn' : 'ok' }
}
