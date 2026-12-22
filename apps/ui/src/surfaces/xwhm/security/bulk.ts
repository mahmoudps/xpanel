import type { ToastInput } from '../../../components/Toast.tsx'
import { sendInBatches } from '../../../lib/batches.ts'
import { formatNumber } from '../../../lib/formatters.ts'
import { translate } from '../../../lib/i18n.tsx'
import type { LocaleCode } from '../../../lib/types.ts'
import { describeApiError } from './i18n.ts'
import './messages.ts'

/**
 * Runs an action on every chosen item, `limit` in a request, and says what was done. When a later request fails it
 * names the items without a confirmed result; when the first one fails nothing was done, and the error is thrown.
 */
export async function runOnAll<T, R>(
  chosen: readonly T[],
  limit: number,
  send: (batch: readonly T[]) => Promise<R>,
  nameOf: (item: T) => string,
  done: (replies: readonly R[]) => ToastInput,
  failed: string,
  locale: LocaleCode,
): Promise<ToastInput> {
  const { replies, left, error } = await sendInBatches(chosen, limit, send)
  if (error === undefined) return done(replies)
  const { message, unknownOutcome } = describeApiError(error, locale)
  return {
    tone: 'warn',
    title: unknownOutcome ? translate(locale, 'states.unknownOutcomeTitle') : failed,
    description: translate(locale, 'xwhmSecurity.common.partlyDone', {
      done: formatNumber(chosen.length - left.length, locale),
      total: formatNumber(chosen.length, locale),
      names: left.map(nameOf).join(', '),
      reason: message,
    }),
  }
}
