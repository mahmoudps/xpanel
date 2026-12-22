export interface BatchRun<T, R> {
  readonly replies: readonly R[]
  /** The items without a confirmed result: those never sent, and those of a request that failed. */
  readonly left: readonly T[]
  /** Why the run ended early, when a request failed. */
  readonly error?: unknown
}

/**
 * Sends a selection larger than one request takes, one request after the other. The run ends at the first failed
 * request, or at a reply `goOn` refuses, so nothing more runs after a result nobody can vouch for. When the first
 * request fails nothing is confirmed, and the error is thrown.
 */
export async function sendInBatches<T, R>(
  items: readonly T[],
  limit: number,
  send: (batch: readonly T[]) => Promise<R>,
  goOn: (reply: R) => boolean = () => true,
): Promise<BatchRun<T, R>> {
  const replies: R[] = []
  for (let at = 0; at < items.length; at += limit) {
    try {
      const reply = await send(items.slice(at, at + limit))
      replies.push(reply)
      if (!goOn(reply)) return { replies, left: items.slice(at + limit) }
    } catch (error) {
      if (at === 0) throw error
      return { replies, left: items.slice(at), error }
    }
  }
  return { replies, left: [] }
}
