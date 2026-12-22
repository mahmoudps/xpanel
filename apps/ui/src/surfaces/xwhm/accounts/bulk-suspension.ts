import type { ToastInput } from '../../../components/Toast.tsx'
import { sendInBatches } from '../../../lib/batches.ts'
import { formatNumber } from '../../../lib/formatters.ts'
import { translate } from '../../../lib/i18n.tsx'
import type { LocaleCode } from '../../../lib/types.ts'
import { BULK_LIMIT, type BulkResult } from './BulkChangeDialog.tsx'
import { extractErrorMessage, type AccountRecord } from './shared.tsx'
import './messages.ts'

type Chosen = Pick<AccountRecord, 'id' | 'username'>

/** What one request names. Each request is its own operation. */
export interface BulkTargets {
  readonly operationId: string
  readonly accounts: readonly { readonly id: string }[]
}

/**
 * Suspends or unsuspends every chosen account, `BULK_LIMIT` in a request, and says what was done. The next request
 * goes out only while every account so far has a known result. Throws when the first request fails.
 */
export async function changeSuspension(
  chosen: readonly Chosen[],
  send: (targets: BulkTargets) => Promise<BulkResult>,
  titles: { readonly finished: string; readonly failed: string },
  locale: LocaleCode,
): Promise<ToastInput> {
  const { replies, left, error } = await sendInBatches(
    chosen,
    BULK_LIMIT,
    batch => send({ operationId: crypto.randomUUID(), accounts: batch.map(({ id }) => ({ id })) }),
    ({ summary }) => summary.reviewRequired === 0 && summary.notAttempted === 0,
  )
  const failure = error === undefined ? null : extractErrorMessage(error, locale)
  const results = replies.flatMap(reply => reply.results)
  const outcomes = new Map(results.map(row => [row.accountId, row.outcome]))
  // Nobody can vouch for the accounts of a request whose answer was lost.
  const lost = new Set(failure?.unknownOutcome ? left.slice(0, BULK_LIMIT).map(({ id }) => id) : [])
  const unconfirmed = chosen.filter(({ id }) => lost.has(id) || outcomes.get(id) === 'review-required')
  const unchanged = chosen.filter(account => outcomes.get(account.id) !== 'applied' && !unconfirmed.includes(account))
  const names = (accounts: readonly Chosen[]) => accounts.map(({ username }) => username).join(', ')
  const counts = translate(locale, 'xwhmAccounts.accounts.appliedAppliedRefusedNotApplied', {
    applied: formatNumber(replies.reduce((sum, { summary }) => sum + summary.applied, 0), locale),
    refused: formatNumber(unchanged.length, locale),
  })
  const reason = failure?.message ?? results.find(row => row.message)?.message
  return {
    title: failure?.unknownOutcome ? translate(locale, 'states.unknownOutcomeTitle') : failure ? titles.failed : titles.finished,
    description: [
      unchanged.length ? `${counts}: ${names(unchanged)}` : counts,
      unconfirmed.length && `${translate(locale, 'xwhmAccounts.bulkChangeDialog.needsReview')}: ${names(unconfirmed)}`,
      reason,
    ].filter(Boolean).join('. '),
    tone: failure || unconfirmed.length || unchanged.length ? 'warn' : 'ok',
  }
}
