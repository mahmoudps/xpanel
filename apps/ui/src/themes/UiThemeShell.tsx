import { createContext, lazy, Suspense, useCallback, useContext, useEffect, useLayoutEffect, useRef, useState, type ReactNode } from 'react'
import { AppShell } from '../components/AppShell.tsx'
import { apiGet, apiPut } from '../lib/api-client.ts'
import {
  ACCOUNT_UI_PREFERENCES_PATH,
  applyUiTheme,
  DEFAULT_UI_THEME,
  hasUiThemeQuery,
  parseAccountUiPreferences,
  persistUiTheme,
  resolveInitialUiTheme,
  type UiThemeId,
} from './registry.ts'

// Theme packages other than the default load on demand, so the default theme's start-up path does not grow.
const ToolsGridShell = lazy(() => import('./tools-grid/ToolsGridShell.tsx'))

export interface UiThemeShellProps {
  readonly children: ReactNode
}

interface ActiveUiTheme {
  readonly id: string
  readonly stylesheet: string | null
}

// Takes an account view a page saved itself (the preferences form), so the interface follows it at once.
const AdoptUiThemeContext = createContext<(view: unknown) => void>(() => undefined)

export function useAdoptUiTheme(): (view: unknown) => void {
  return useContext(AdoptUiThemeContext)
}

export function UiThemeShell({ children }: UiThemeShellProps) {
  const [active, setActive] = useState<ActiveUiTheme>(() => ({ id: resolveInitialUiTheme(), stylesheet: null }))
  const initialUiTheme = useRef(active.id)
  // The account copy's revision, which every save must send; null until the account is read.
  const accountRevision = useRef<string | null>(null)

  useLayoutEffect(() => {
    applyUiTheme(active.id, active.stylesheet)
  }, [active])

  // Signing out unmounts the shell: the screens go back to this browser's choice, without a package stylesheet.
  useEffect(() => () => applyUiTheme(resolveInitialUiTheme(), null), [])

  const adopt = useCallback((view: unknown) => {
    const account = parseAccountUiPreferences(view)
    if (!account) return
    accountRevision.current = account.revision
    persistUiTheme(account.uiTheme)
    setActive((prev) =>
      prev.id === account.uiTheme && prev.stylesheet === account.stylesheet
        ? prev
        : { id: account.uiTheme, stylesheet: account.stylesheet })
  }, [])

  const saveToAccount = useCallback((id: string) => {
    const expectedRevision = accountRevision.current
    if (expectedRevision === null) return
    // Best effort: on failure the choice still holds in this browser.
    apiPut<unknown>(ACCOUNT_UI_PREFERENCES_PATH, { uiTheme: id, expectedRevision })
      .then(adopt)
      .catch(() => undefined)
  }, [adopt])

  // The account holds the choice; this browser's copy dresses the screens before sign-in. A saved account choice
  // wins over the browser's, except a `?ui=` in the address, which is new and is saved to the account. A browser
  // choice the account has never saved is saved to it.
  useEffect(() => {
    const controller = new AbortController()
    const local = initialUiTheme.current
    const explicit = hasUiThemeQuery()
    apiGet<unknown>(ACCOUNT_UI_PREFERENCES_PATH, { signal: controller.signal })
      .then((view) => {
        const account = parseAccountUiPreferences(view)
        if (!account) return
        accountRevision.current = account.revision
        if (explicit || (!account.saved && local !== DEFAULT_UI_THEME)) {
          if (account.uiTheme !== local || !account.saved) saveToAccount(local)
        } else if (account.saved) {
          adopt(view)
        }
      })
      // Best effort: unread, the account copy changes nothing and this browser's choice stays applied.
      .catch(() => undefined)
    return () => controller.abort()
  }, [adopt, saveToAccount])

  const selectUiTheme = useCallback((next: UiThemeId) => {
    persistUiTheme(next)
    setActive({ id: next, stylesheet: null })
    saveToAccount(next)
  }, [saveToAccount])

  return (
    <AdoptUiThemeContext.Provider value={adopt}>
      {active.id === 'tools-grid' ? (
        <Suspense fallback={null}>
          <ToolsGridShell onSelectUiTheme={selectUiTheme}>{children}</ToolsGridShell>
        </Suspense>
      ) : (
        <AppShell onUseToolsInterface={() => selectUiTheme('tools-grid')}>{children}</AppShell>
      )}
    </AdoptUiThemeContext.Provider>
  )
}
