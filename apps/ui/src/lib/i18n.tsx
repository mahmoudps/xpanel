import { createContext, useCallback, useContext, useEffect, useMemo, useState, type ReactNode } from 'react'
import { setReaderLocale } from './api-client.ts'
import { toAsciiDigits } from './formatters.ts'
import arMessages from './locales/ar.json'
import enMessages from './locales/en.json'
import type { LocaleCode, OfferedLocale, Surface } from './types.ts'

export const LOCALE_STORAGE_KEY = 'xpanel_ui_locale'

type MessageTree = Record<string, unknown>

const CATALOGS: Record<LocaleCode, MessageTree> = {
  en: enMessages as MessageTree,
  ar: arMessages as MessageTree,
}

export const DEFAULT_OFFERED_LOCALES: readonly OfferedLocale[] = [
  { tag: 'en', name: 'English', nativeName: 'English', dir: 'ltr', script: 'Latn' },
  { tag: 'ar', name: 'Arabic', nativeName: 'العربية', dir: 'rtl', script: 'Arab' },
]

export function isSupportedLocale(value: unknown): value is LocaleCode {
  return value === 'en' || value === 'ar'
}

export function resolveInitialLocale(fallback?: string): LocaleCode {
  if (typeof window !== 'undefined') {
    const params = new URLSearchParams(window.location.search)
    const queryLang = params.get('lang')?.trim().toLowerCase()
    if (isSupportedLocale(queryLang)) return queryLang

    try {
      const saved = window.localStorage.getItem(LOCALE_STORAGE_KEY)?.trim().toLowerCase()
      if (isSupportedLocale(saved)) return saved
    } catch {
      // Ignore storage errors in restricted contexts.
    }

    if (isSupportedLocale(fallback)) return fallback

    const navLang = window.navigator.language?.split('-')[0]?.toLowerCase()
    if (isSupportedLocale(navLang)) return navLang
  }
  return isSupportedLocale(fallback) ? fallback : 'en'
}

/** The interface locales the server offers; the release set when it names none the interface ships. */
export function interfaceLocales(offered: readonly OfferedLocale[] | undefined): readonly OfferedLocale[] {
  const shipped = (offered ?? []).filter(item => isSupportedLocale(item.tag))
  return shipped.length > 0 ? shipped : DEFAULT_OFFERED_LOCALES
}

/**
 * The locale to show after boot: the URL's, the account's saved choice, this browser's saved
 * choice, then the server default, each only when the server offers it.
 */
export function bootLocale(input: {
  readonly query: string | null | undefined
  readonly account: string | null | undefined
  readonly browser: string | null | undefined
  readonly defaultLocale: string | undefined
  readonly offered: readonly OfferedLocale[]
}): { readonly locale: LocaleCode; readonly source: 'query' | 'account' | 'browser' | 'default' } {
  const offeredTag = (value: string | null | undefined): LocaleCode | null => {
    const tag = value?.trim().toLowerCase()
    return isSupportedLocale(tag) && input.offered.some(item => item.tag === tag) ? tag : null
  }
  const query = offeredTag(input.query)
  if (query) return { locale: query, source: 'query' }
  const account = offeredTag(input.account)
  if (account) return { locale: account, source: 'account' }
  const browser = offeredTag(input.browser)
  if (browser) return { locale: browser, source: 'browser' }
  const first = input.offered.find(item => isSupportedLocale(item.tag))?.tag
  return { locale: offeredTag(input.defaultLocale) ?? (isSupportedLocale(first) ? first : 'en'), source: 'default' }
}

function lookupPath(tree: MessageTree, key: string): string | null {
  const parts = key.split('.')
  let current: unknown = tree
  for (const part of parts) {
    if (!current || typeof current !== 'object' || Array.isArray(current)) return null
    current = (current as Record<string, unknown>)[part]
  }
  return typeof current === 'string' ? current : null
}

export function pageLabel(locale: LocaleCode, surface: Surface, pageId: string): string | null {
  return lookupPath(CATALOGS[locale], `nav.pages.${surface}.${pageId}`)
}

function interpolate(template: string, vars?: Record<string, string | number>): string {
  if (!vars) return toAsciiDigits(template)
  const replaced = template.replace(/\{([a-zA-Z0-9_]+)\}/g, (_match, name: string) => {
    const val = vars[name]
    return val === undefined ? `{${name}}` : String(val)
  })
  return toAsciiDigits(replaced)
}

export interface I18nContextValue {
  readonly locale: LocaleCode
  readonly dir: 'ltr' | 'rtl'
  readonly offeredLocales: readonly OfferedLocale[]
  readonly setLocale: (next: LocaleCode, persistStorage?: boolean) => void
  readonly setOfferedLocales: (locales: readonly OfferedLocale[]) => void
  readonly t: (key: string, vars?: Record<string, string | number>) => string
  readonly tSection: (surface: Surface, sectionId: string, fallback: string) => string
  readonly tPage: (surface: Surface, pageId: string, fallback: string) => string
}

const I18nContext = createContext<I18nContextValue | null>(null)

export function I18nProvider({ children }: { readonly children: ReactNode }) {
  const [locale, setLocaleState] = useState<LocaleCode>(() => resolveInitialLocale())
  // Set while rendering, before any child's effect sends its first request.
  setReaderLocale(locale)
  const [offeredLocales, setOfferedLocales] = useState<readonly OfferedLocale[]>(DEFAULT_OFFERED_LOCALES)

  const dir: 'ltr' | 'rtl' = useMemo(() => {
    const entry = offeredLocales.find(item => item.tag === locale)
    return entry?.dir ?? (locale === 'ar' ? 'rtl' : 'ltr')
  }, [locale, offeredLocales])

  useEffect(() => {
    document.documentElement.lang = locale
    document.documentElement.dir = dir
  }, [locale, dir])

  const setLocale = useCallback((next: LocaleCode, persistStorage = true) => {
    setLocaleState(next)
    if (persistStorage && typeof window !== 'undefined') {
      try {
        window.localStorage.setItem(LOCALE_STORAGE_KEY, next)
      } catch {
        // Ignore storage errors.
      }
    }
  }, [])

  const t = useCallback((key: string, vars?: Record<string, string | number>): string => {
    const localized = lookupPath(CATALOGS[locale], key)
    if (localized !== null) return interpolate(localized, vars)
    const fallback = lookupPath(CATALOGS.en, key)
    if (fallback !== null) return interpolate(fallback, vars)
    return key
  }, [locale])

  const tSection = useCallback((surface: Surface, sectionId: string, fallback: string): string => {
    const key = `nav.sections.${surface}.${sectionId}`
    const localized = lookupPath(CATALOGS[locale], key) ?? lookupPath(CATALOGS.en, key)
    return localized ?? fallback
  }, [locale])

  const tPage = useCallback((surface: Surface, pageId: string, fallback: string): string => {
    return pageLabel(locale, surface, pageId) ?? pageLabel('en', surface, pageId) ?? fallback
  }, [locale])

  const value = useMemo<I18nContextValue>(() => ({
    locale,
    dir,
    offeredLocales,
    setLocale,
    setOfferedLocales,
    t,
    tSection,
    tPage,
  }), [locale, dir, offeredLocales, setLocale, t, tSection, tPage])

  return <I18nContext.Provider value={value}>{children}</I18nContext.Provider>
}

export function useI18n(): I18nContextValue {
  const ctx = useContext(I18nContext)
  if (!ctx) {
    throw new Error('useI18n must be used within an I18nProvider')
  }
  return ctx
}
