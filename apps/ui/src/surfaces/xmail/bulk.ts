import type { ToastInput } from '../../components/Toast.tsx'
import { sendInBatches } from '../../lib/batches.ts'
import { translate } from '../../lib/i18n.tsx'
import type { LocaleCode } from '../../lib/types.ts'

/** What a move answers when the mail server does not say where the message is now. */
interface Unconfirmed {
  readonly unknownOutcome?: boolean
  readonly verificationRequired?: boolean
}

export interface EachRun<T> {
  readonly done: number
  /** The items without a confirmed result: the one the run ended at, and those after it. */
  readonly left: readonly T[]
  /** The last answer did not confirm its change. */
  readonly unconfirmed: boolean
  readonly error?: unknown
}

/**
 * Sends one request for each item. The run ends at the first that fails or is not confirmed; the ones before it are
 * done. Throws when the first request fails, because nothing has changed then.
 */
export async function sendEach<T>(items: readonly T[], send: (item: T) => Promise<unknown>): Promise<EachRun<T>> {
  const confirmed = (reply: unknown) => {
    const { unknownOutcome, verificationRequired } = (reply ?? {}) as Unconfirmed
    return !unknownOutcome && !verificationRequired
  }
  const { replies, error } = await sendInBatches(items, 1, ([item]) => send(item as T), confirmed)
  const done = replies.filter(confirmed).length
  return { done, left: items.slice(done), unconfirmed: done < replies.length, error }
}

/** The notice of a run that ended early. `counts` says how many items are done and how many are left. */
export function endedEarly({ unconfirmed, error }: EachRun<unknown>, title: string, counts: string, locale: LocaleCode): ToastInput {
  const reason = unconfirmed ? translate(locale, 'states.unknownOutcomeBody') : error instanceof Error ? error.message : ''
  return {
    title: unconfirmed ? translate(locale, 'states.unknownOutcomeTitle') : title,
    description: `${counts} ${reason}`.trim(),
    tone: 'warn',
  }
}
