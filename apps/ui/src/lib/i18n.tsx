import { createContext, useCallback, useContext, useLayoutEffect, useMemo, useRef, useState, type ReactNode } from 'react'
import { setReaderLocale } from './api-client.ts'
import { toAsciiDigits } from './formatters.ts'
import { replacePlurals } from './plural-messages.ts'
import type { LocaleCode, OfferedLocale, Surface } from './types.ts'

export const LOCALE_STORAGE_KEY = 'xpanel_ui_locale'

type MessageTree = Record<string, unknown>

/** Values a message's `{name}` placeholders and `{name, plural, …}` forms take; a count may come formatted. */
export type MessageValues = Readonly<Record<string, string | number>>

// The shell's catalog: its messages ship with the first screen.
const CATALOG_LOADERS: Record<LocaleCode, () => Promise<{ readonly default: unknown }>> = {
  en: () => import('./locales/en.json'),
  ar: () => import('./locales/ar.json'),
}

// A namespace's catalogs, one lazy chunk per locale: `locales/<namespace>/<locale>.json` holds the
// keys under `<namespace>.`. A route chunk loads its namespace, so a page brings only its own text.
// No type argument on the call: Vitest keeps a module out of its disk cache only when its text holds
// `import.meta.glob(`, and a cached copy would miss a namespace added later.
const NAMESPACE_LOADERS = import.meta.glob('./locales/*/*.json') as Record<string, () => Promise<{ readonly default: unknown }>>

// Each locale's messages: the shell catalog with every loaded namespace beside its keys.
const catalogs: Partial<Record<LocaleCode, MessageTree>> = {}
// The parts loaded or loading, by `<locale>/<namespace>` (the shell catalog's namespace is '').
const parts = new Map<string, Promise<void>>()
const readyParts = new Set<string>()
// The locales a page shows, or showed, and the namespaces its modules asked for.
const shownLocales = new Set<LocaleCode>()
const shownNamespaces = new Set<string>()

function loadPart(locale: LocaleCode, namespace: string): Promise<void> {
  const id = `${locale}/${namespace}`
  let pending = parts.get(id)
  if (!pending) {
    const loader = namespace === '' ? CATALOG_LOADERS[locale] : NAMESPACE_LOADERS[`./locales/${namespace}/${locale}.json`]
    if (!loader) return Promise.reject(new Error(`No ${locale} catalog for the ${namespace} namespace`))
    pending = loader().then(loaded => {
      const tree = loaded.default as MessageTree
      catalogs[locale] = namespace === '' ? { ...tree, ...catalogs[locale] } : { ...catalogs[locale], [namespace]: tree }
      readyParts.add(id)
    }, (error: unknown) => {
      parts.delete(id)
      throw error
    })
    parts.set(id, pending)
  }
  return pending
}

/** Loads a locale's catalog once: the shell's messages and every namespace asked for so far. */
export async function loadCatalog(locale: LocaleCode): Promise<void> {
  shownLocales.add(locale)
  await Promise.all([loadPart(locale, ''), ...[...shownNamespaces].map(namespace => loadPart(locale, namespace))])
}

/**
 * Loads a namespace in every locale shown so far. A module that shows the namespace's messages awaits
 * this at its top level, so its chunk evaluates only once its text is here.
 */
export async function loadNamespace(namespace: string): Promise<void> {
  shownNamespaces.add(namespace)
  await Promise.all([...shownLocales].map(locale => loadPart(locale, namespace)))
}

function catalogReady(locale: LocaleCode): boolean {
  return readyParts.has(`${locale}/`) && [...shownNamespaces].every(namespace => readyParts.has(`${locale}/${namespace}`))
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

function lookupPath(tree: MessageTree | undefined, key: string): string | null {
  const parts = key.split('.')
  let current: unknown = tree
  for (const part of parts) {
    if (!current || typeof current !== 'object' || Array.isArray(current)) return null
    current = (current as Record<string, unknown>)[part]
  }
  return typeof current === 'string' ? current : null
}

export function pageLabel(locale: LocaleCode, surface: Surface, pageId: string): string | null {
  return lookupPath(catalogs[locale], `nav.pages.${surface}.${pageId}`)
}

function interpolate(locale: LocaleCode, template: string, vars?: MessageValues): string {
  if (!vars) return toAsciiDigits(template)
  const chosen = replacePlurals(template, (name, forms) => {
    const category = new Intl.PluralRules(locale).select(Number(String(vars[name]).replaceAll(',', '')))
    return (forms.get(category) ?? '').replaceAll('#', `{${name}}`)
  })
  const replaced = chosen.replace(/\{([a-zA-Z0-9_]+)\}/g, (_match, name: string) => {
    const val = vars[name]
    return val === undefined ? `{${name}}` : String(val)
  })
  return toAsciiDigits(replaced)
}

/** A key's message in a locale with its placeholders filled, or null when no loaded catalog holds it. */
export function lookupMessage(locale: LocaleCode, key: string, vars?: MessageValues): string | null {
  const template = lookupPath(catalogs[locale], key)
  return template === null ? null : interpolate(locale, template, vars)
}

/** A key's message in a locale with its placeholders filled; the key itself when no catalog holds it. */
export function translate(locale: LocaleCode, key: string, vars?: MessageValues): string {
  return lookupMessage(locale, key, vars) ?? key
}

export interface I18nContextValue {
  readonly locale: LocaleCode
  readonly dir: 'ltr' | 'rtl'
  readonly offeredLocales: readonly OfferedLocale[]
  readonly setLocale: (next: LocaleCode, persistStorage?: boolean) => void
  readonly setOfferedLocales: (locales: readonly OfferedLocale[]) => void
  /** Loads another locale's catalog, for a search that also matches that locale's names. */
  readonly ensureCatalog: (locale: LocaleCode) => void
  readonly t: (key: string, vars?: MessageValues) => string
  readonly tSection: (surface: Surface, sectionId: string, fallback: string) => string
  readonly tPage: (surface: Surface, pageId: string, fallback: string) => string
}

const I18nContext = createContext<I18nContextValue | null>(null)

export function I18nProvider({ children }: { readonly children: ReactNode }) {
  const [locale, setLocaleState] = useState<LocaleCode>(() => resolveInitialLocale())
  // Labels read the catalogs as they stand: a page's namespace arrives with its chunk, after this
  // provider rendered. A new locale's catalog bumps this, so every label looks its key up again.
  const [catalogVersion, setCatalogVersion] = useState(0)
  const requested = useRef(locale)
  // Set while rendering, before any child's effect sends its first request.
  setReaderLocale(locale)
  const [offeredLocales, setOfferedLocales] = useState<readonly OfferedLocale[]>(DEFAULT_OFFERED_LOCALES)

  const dir: 'ltr' | 'rtl' = useMemo(() => {
    const entry = offeredLocales.find(item => item.tag === locale)
    return entry?.dir ?? (locale === 'ar' ? 'rtl' : 'ltr')
  }, [locale, offeredLocales])

  // Before the paint: a frame in the other direction would move everything on it.
  useLayoutEffect(() => {
    document.documentElement.lang = locale
    document.documentElement.dir = dir
  }, [locale, dir])

  // The language and direction change together, once the new catalog is here; until then the
  // page stays whole in the language it shows. The last choice wins over a slower earlier one.
  const setLocale = useCallback((next: LocaleCode, persistStorage = true) => {
    requested.current = next
    const show = () => {
      if (requested.current !== next) return
      setCatalogVersion(version => version + 1)
      setLocaleState(next)
      if (persistStorage && typeof window !== 'undefined') {
        try {
          window.localStorage.setItem(LOCALE_STORAGE_KEY, next)
        } catch {
          // Ignore storage errors.
        }
      }
    }
    if (catalogReady(next)) show()
    else loadCatalog(next).then(show, () => undefined)
  }, [])

  const ensureCatalog = useCallback((wanted: LocaleCode) => {
    if (readyParts.has(`${wanted}/`)) return
    loadPart(wanted, '').then(() => setCatalogVersion(version => version + 1), () => undefined)
  }, [])

  // catalogVersion is a dependency only so that the functions change when a catalog arrives.
  const t = useCallback((key: string, vars?: MessageValues): string => {
    return translate(locale, key, vars)
  }, [catalogVersion, locale])

  const tSection = useCallback((surface: Surface, sectionId: string, fallback: string): string => {
    return lookupPath(catalogs[locale], `nav.sections.${surface}.${sectionId}`) ?? fallback
  }, [catalogVersion, locale])

  const tPage = useCallback((surface: Surface, pageId: string, fallback: string): string => {
    return lookupPath(catalogs[locale], `nav.pages.${surface}.${pageId}`) ?? fallback
  }, [catalogVersion, locale])

  const value = useMemo<I18nContextValue>(() => ({
    locale,
    dir,
    offeredLocales,
    setLocale,
    setOfferedLocales,
    ensureCatalog,
    t,
    tSection,
    tPage,
  }), [locale, dir, offeredLocales, setLocale, ensureCatalog, t, tSection, tPage])

  return <I18nContext.Provider value={value}>{children}</I18nContext.Provider>
}

export function useI18n(): I18nContextValue {
  const ctx = useContext(I18nContext)
  if (!ctx) {
    throw new Error('useI18n must be used within an I18nProvider')
  }
  return ctx
}
