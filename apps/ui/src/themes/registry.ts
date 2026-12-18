// UI theme registry: the one seam between the theme-agnostic core and the theme packages.
// `data-theme` stays the light/dark colour scheme; the UI theme is `data-ui-theme`, and the
// standard theme sets no attribute so its rendered output is unchanged. A UI theme is one built-in
// theme (`tools-grid`, the default, changes the layout) or one installed package, a colour
// stylesheet over the standard layout that the server names.

// Matches `BUILT_INS` in `rust/crates/xpanel-api/src/theme_packages.rs`.
export const UI_THEME_IDS = ['tools-grid', 'standard'] as const

export type UiThemeId = (typeof UI_THEME_IDS)[number]

export const DEFAULT_UI_THEME: UiThemeId = 'tools-grid'

// The layout every theme package colours.
export const STANDARD_UI_THEME: UiThemeId = 'standard'

export const UI_THEME_STORAGE_KEY = 'xpanel_interface'

export const UI_THEME_QUERY_PARAM = 'ui'

export function isUiThemeId(value: unknown): value is UiThemeId {
  return typeof value === 'string' && (UI_THEME_IDS as readonly string[]).includes(value)
}

// Resolution order mirrors the locale: `?ui=` names a theme and is saved, then the saved choice, then the default.
export function resolveInitialUiTheme(): UiThemeId {
  if (typeof window === 'undefined') return DEFAULT_UI_THEME
  const fromQuery = new URLSearchParams(window.location.search).get(UI_THEME_QUERY_PARAM)?.trim().toLowerCase()
  if (isUiThemeId(fromQuery)) {
    persistUiTheme(fromQuery)
    return fromQuery
  }
  try {
    const saved = window.localStorage.getItem(UI_THEME_STORAGE_KEY)?.trim().toLowerCase()
    if (isUiThemeId(saved)) return saved
  } catch {
    // Storage can be unavailable in restricted contexts; the default theme applies.
  }
  return DEFAULT_UI_THEME
}

// The signed-in account's copy of the choice; it follows the account to every browser.
export const ACCOUNT_UI_PREFERENCES_PATH = '/api/auth/ui-preferences'

export interface AccountUiPreferences {
  /** A built-in theme or an installed package. */
  readonly uiTheme: string
  /** The package's token stylesheet; null for a built-in theme. */
  readonly stylesheet: string | null
  readonly saved: boolean
  readonly revision: string
}

// Reads the server's view; null when it is not one, so the browser's choice stands.
export function parseAccountUiPreferences(view: unknown): AccountUiPreferences | null {
  if (typeof view !== 'object' || view === null) return null
  const { uiTheme, stylesheet, state, revision } = view as Record<string, unknown>
  if (typeof uiTheme !== 'string' || uiTheme === '' || typeof revision !== 'string') return null
  if (stylesheet !== undefined && stylesheet !== null && typeof stylesheet !== 'string') return null
  return { uiTheme, stylesheet: stylesheet ?? null, saved: state === 'saved', revision }
}

// True while the address names a theme: an explicit choice, so it is saved to the account too.
export function hasUiThemeQuery(): boolean {
  return typeof window !== 'undefined' && new URLSearchParams(window.location.search).has(UI_THEME_QUERY_PARAM)
}

// A package needs the server's stylesheet, so only a built-in theme other than the default dresses the
// screens before sign-in.
export function persistUiTheme(id: string): void {
  try {
    if (id === DEFAULT_UI_THEME || !isUiThemeId(id)) window.localStorage.removeItem(UI_THEME_STORAGE_KEY)
    else window.localStorage.setItem(UI_THEME_STORAGE_KEY, id)
  } catch {
    // Storage can be unavailable in restricted contexts; the choice then lasts for this page only.
  }
}

const STYLESHEET_LINK_ID = 'xpanel-ui-theme'

// Marks the document with the theme and loads a package's stylesheet, whose rules need `data-ui-theme`; the
// standard theme keeps neither, so its output stays unchanged.
export function applyUiTheme(id: string, stylesheet: string | null): void {
  const root = document.documentElement
  if (id === STANDARD_UI_THEME) delete root.dataset.uiTheme
  else root.dataset.uiTheme = id
  const current = document.getElementById(STYLESHEET_LINK_ID)
  if (!stylesheet) {
    current?.remove()
    return
  }
  const link = current instanceof HTMLLinkElement ? current : document.createElement('link')
  link.id = STYLESHEET_LINK_ID
  link.rel = 'stylesheet'
  if (link.getAttribute('href') !== stylesheet) link.href = stylesheet
  if (!link.isConnected) document.head.append(link)
}
