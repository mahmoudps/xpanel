const RELOADED_AT = 'xpanel:stale-build-reload'
const WINDOW_MS = 10_000

/**
 * A page opened before a release asks for code files the new release no longer serves. Load
 * the new release once instead of showing an error; a second failure within the window is a
 * real error and is left to the error screen, so a broken file never loops reloads.
 */
export function reloadOnceForStaleBuild(
  storage: Pick<Storage, 'getItem' | 'setItem'>,
  reload: () => void,
  now: number,
): boolean {
  const last = Number(storage.getItem(RELOADED_AT) ?? 0)
  if (now - last < WINDOW_MS) return false
  storage.setItem(RELOADED_AT, String(now))
  reload()
  return true
}

export function installStaleBuildReload(target: Window): void {
  target.addEventListener('vite:preloadError', (event) => {
    if (reloadOnceForStaleBuild(target.sessionStorage, () => target.location.reload(), Date.now())) {
      event.preventDefault()
    }
  })
}
