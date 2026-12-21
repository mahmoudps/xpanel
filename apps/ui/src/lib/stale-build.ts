import { useEffect, useRef } from 'react'
import { useLocation } from 'react-router'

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

const CHECK_MS = 5 * 60_000
const CHECK_SPACING_MS = 60_000

/** The module script a page of a release starts from: each release names its own. */
export function entryScript(html: string): string | null {
  for (const [tag] of html.matchAll(/<script\b[^>]*>/gi)) {
    if (/\btype=["']module["']/i.test(tag)) return /\bsrc=["']([^"']+)["']/i.exec(tag)?.[1] ?? null
  }
  return null
}

/**
 * A page kept open across a release runs the code it already loaded. Once the server's page names
 * another entry script, the next move to another route loads the new release; nothing on the
 * current screen is lost.
 */
export function useReleaseReload(): void {
  const { pathname } = useLocation()
  const changed = useRef(false)
  const shown = useRef(pathname)
  useEffect(() => {
    const running = document.querySelector('script[type="module"][src]')?.getAttribute('src')
    if (!running) return
    let last = 0
    const check = async () => {
      if (changed.current || Date.now() - last < CHECK_SPACING_MS) return
      last = Date.now()
      try {
        const res = await fetch('/', { cache: 'no-store', credentials: 'same-origin' })
        const served = res.ok ? entryScript(await res.text()) : null
        if (served && served !== running) changed.current = true
      } catch {
        // Offline or restarting: the next check asks again.
      }
    }
    const onVisible = () => {
      if (document.visibilityState === 'visible') void check()
    }
    const timer = setInterval(() => void check(), CHECK_MS)
    document.addEventListener('visibilitychange', onVisible)
    return () => {
      clearInterval(timer)
      document.removeEventListener('visibilitychange', onVisible)
    }
  }, [])
  useEffect(() => {
    if (pathname === shown.current) return
    shown.current = pathname
    if (changed.current) window.location.reload()
  }, [pathname])
}
