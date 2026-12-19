import { LiveRefreshController, type LiveEventSource, type VisibilitySource } from './live-refresh.ts'
import type { AuthMeResponse } from './types.ts'

/** Re-read only this account's session. A background probe must not keep an idle session alive. */
export function watchAccountFeatures(
  accountId: string,
  source: LiveEventSource,
  refresh: () => Promise<void>,
  visibility?: VisibilitySource,
) {
  let connected = false
  return new LiveRefreshController({
    topics: ['state.changed'],
    visibility,
    source: {
      connect: () => source.connect(),
      subscribe: listener => source.subscribe(event => {
        if (event.scope === 'account' && event.accountId === accountId && event.payload?.op === 'account.features.changed') {
          listener(event)
        }
      }),
      subscribeStatus: listener => source.subscribeStatus(status => {
        // The initial session came from bootstrap. Catch up on a reconnect only.
        if (!connected && status === 'offline') return
        connected = status === 'connected'
        listener(status)
      }),
    },
    refresh: () => connected ? refresh() : undefined,
  }).start()
}

/** A delayed response must never replace a login or transfer another account's permissions. */
export function applyAccountFeatures(current: AuthMeResponse, next: AuthMeResponse): AuthMeResponse {
  if (!next || (next.surface ?? next.entryPoint) !== 'xpanel' || !current.principal.accountId
    || next.principal?.accountId !== current.principal.accountId || next.principal.id !== current.principal.id
    || next.principal.kind !== current.principal.kind || next.mailbox
    || !Array.isArray(next.disabledPages) || !next.disabledPages.every(key => typeof key === 'string')
    || !(next.disabledFeatures === null || (Array.isArray(next.disabledFeatures) && next.disabledFeatures.every(key => typeof key === 'string')))) return current
  const { disabledPages, disabledFeatures } = next
  if (JSON.stringify(disabledPages) === JSON.stringify(current.disabledPages)
    && JSON.stringify(disabledFeatures) === JSON.stringify(current.disabledFeatures)) return current
  return { ...current, disabledPages, disabledFeatures }
}
