import { afterEach, describe, expect, it, vi } from 'vitest'
import {
  hasUiThemeQuery,
  isUiThemeId,
  parseAccountUiPreferences,
  resolveInitialUiTheme,
  UI_THEME_IDS,
  UI_THEME_STORAGE_KEY,
} from './registry.ts'

function stubWindow(search: string, saved: string | null) {
  const store = new Map<string, string>(saved === null ? [] : [[UI_THEME_STORAGE_KEY, saved]])
  vi.stubGlobal('window', {
    location: { search },
    localStorage: {
      getItem: (key: string) => store.get(key) ?? null,
      setItem: (key: string, value: string) => void store.set(key, value),
      removeItem: (key: string) => void store.delete(key),
    },
  })
  return store
}

afterEach(() => {
  vi.unstubAllGlobals()
})

describe('UI theme registry', () => {
  it('reads the account copy, a built-in theme or a package with its stylesheet, only with a revision', () => {
    expect(parseAccountUiPreferences({ uiTheme: 'tools-grid', stylesheet: null, state: 'saved', revision: 'r1' }))
      .toEqual({ uiTheme: 'tools-grid', stylesheet: null, saved: true, revision: 'r1' })
    expect(parseAccountUiPreferences({ uiTheme: 'default', state: 'default', revision: 'r0' }))
      .toEqual({ uiTheme: 'default', stylesheet: null, saved: false, revision: 'r0' })
    expect(parseAccountUiPreferences({ uiTheme: 'acme', stylesheet: '/api/auth/ui-themes/acme/tokens.css?v=1', state: 'saved', revision: 'r2' }))
      .toEqual({ uiTheme: 'acme', stylesheet: '/api/auth/ui-themes/acme/tokens.css?v=1', saved: true, revision: 'r2' })
    expect(parseAccountUiPreferences({ uiTheme: '', state: 'saved', revision: 'r1' })).toBeNull()
    expect(parseAccountUiPreferences({ uiTheme: 'acme', stylesheet: 7, state: 'saved', revision: 'r1' })).toBeNull()
    expect(parseAccountUiPreferences({ uiTheme: 'default', state: 'saved' })).toBeNull()
    expect(parseAccountUiPreferences(null)).toBeNull()
  })

  it('treats ?ui= as an explicit choice', () => {
    stubWindow('?ui=default', null)
    expect(hasUiThemeQuery()).toBe(true)
    stubWindow('?view=overview', null)
    expect(hasUiThemeQuery()).toBe(false)
  })

  it('accepts only registered theme ids', () => {
    expect(UI_THEME_IDS).toEqual(['default', 'tools-grid'])
    expect(isUiThemeId('tools-grid')).toBe(true)
    expect(isUiThemeId('TOOLS-GRID')).toBe(false)
    expect(isUiThemeId('unknown')).toBe(false)
  })

  it('takes ?ui= first and saves it', () => {
    const store = stubWindow('?ui=tools-grid', null)
    expect(resolveInitialUiTheme()).toBe('tools-grid')
    expect(store.get(UI_THEME_STORAGE_KEY)).toBe('tools-grid')
  })

  it('returns to the default theme through ?ui=default and forgets the saved choice', () => {
    const store = stubWindow('?ui=default', 'tools-grid')
    expect(resolveInitialUiTheme()).toBe('default')
    expect(store.has(UI_THEME_STORAGE_KEY)).toBe(false)
  })

  it('uses the saved choice, and the default for unknown values', () => {
    stubWindow('', 'tools-grid')
    expect(resolveInitialUiTheme()).toBe('tools-grid')
    stubWindow('?ui=other', 'other')
    expect(resolveInitialUiTheme()).toBe('default')
  })

  // A theme imports only core; core reaches a theme package only through the registry seam.
  it('keeps theme packages isolated', () => {
    // Every source file of the SPA, keyed by its path from this folder (`../lib/i18n.tsx`, `./registry.ts`).
    const sources = import.meta.glob<string>(['../**/*.{ts,tsx}', '!../**/*.test.{ts,tsx}'], { query: '?raw', import: 'default', eager: true })
    const themePackages = ['tools-grid']
    expect(Object.keys(sources).length).toBeGreaterThan(100)
    for (const [path, source] of Object.entries(sources)) {
      const rel = path.startsWith('./') ? `themes/${path.slice(2)}` : path.replace(/^\.\.\//, '')
      const imports = [...source.matchAll(/from '([^']+)'|import\('([^']+)'\)/g)].map(m => m[1] ?? m[2] ?? '')
      const owner = themePackages.find(pkg => rel.startsWith(`themes/${pkg}/`))
      for (const spec of imports) {
        for (const pkg of themePackages) {
          if (pkg === owner || !spec.includes(`/${pkg}/`)) continue
          expect(rel, `${rel} imports ${spec}`).toBe('themes/UiThemeShell.tsx')
        }
      }
    }
  })
})
