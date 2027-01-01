// A script or style of the start page that does not arrive, as when the network changes while the
// page opens, leaves it empty. Load the page again, five times at most with growing pauses. What a
// started panel fetches later is stale-build.ts's.
const KEY = 'xpanel:start-tries'
let lost = false
const retry = ({ target }) => {
  if (lost || !target?.matches?.('head > script, head > link[rel="stylesheet"]')) return
  lost = true
  const tried = Number(sessionStorage.getItem(KEY) ?? 0)
  if (tried >= 5) return
  sessionStorage.setItem(KEY, String(tried + 1))
  setTimeout(() => location.reload(), 500 * 2 ** tried)
}
addEventListener('error', retry, true)
addEventListener('load', () => {
  removeEventListener('error', retry, true)
  if (!lost) sessionStorage.removeItem(KEY)
})
