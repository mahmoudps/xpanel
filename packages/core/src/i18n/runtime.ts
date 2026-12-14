import { readFileSync } from 'node:fs'
import { dirname, join } from 'node:path'
import { fileURLToPath } from 'node:url'
import {
  LOCALES,
  SOURCE_LOCALE,
  isLocale,
  localeDirection,
  localeInfo,
  lookupLocale,
  negotiateLocale,
  parseAcceptLanguage,
  registerLocale,
  type Locale,
  type LocaleInfo,
} from './locales.ts'
import { messageArguments, type MessageValues } from './message.ts'
import { catalogKey, formatPo, parsePo, type PoCatalog, type PoEntry } from './po.ts'
import {
  catalogFromEntries,
  createTranslator,
  msgctxt as coreMsgctxt,
  msgid as coreMsgid,
  type Catalog,
  type Translate,
} from './translator.ts'

declare global {
  /** Marks a stored source message for extraction (identity). */
  function msgid(message: string): string
  /** A context-qualified message key (gettext pgettext). */
  function msgctxt(context: string, message: string): string
}

// Install global markers so server modules using msgid/msgctxt work cleanly.
Object.assign(globalThis, { msgid: coreMsgid, msgctxt: coreMsgctxt })

export const CORE_LOCALE_DIR = join(dirname(fileURLToPath(import.meta.url)), 'locales')

export const readShippedLocalePo = (locale: Locale): string =>
  readFileSync(join(CORE_LOCALE_DIR, `${locale}.po`), 'utf8')

const readCatalog = (dir: string, locale: Locale): Catalog =>
  locale === SOURCE_LOCALE ? new Map() : catalogFromEntries(parsePo(readFileSync(join(dir, `${locale}.po`), 'utf8')).entries)

const CATALOGS = new Map<Locale, Catalog>()
const ASCII_DIGITS = (text: string): string => text.replace(/[\u0660-\u0669\u06F0-\u06F9]/g, digit => String(digit.charCodeAt(0) & 0xf))
const asciiTranslator = (base: Translate): Translate =>
  Object.assign((message: string, values?: MessageValues) => ASCII_DIGITS(base(message, values)), { locale: base.locale })
const TRANSLATORS = new Map<Locale, Translate>()

const ensureCatalog = (locale: Locale): Catalog => {
  let catalog = CATALOGS.get(locale)
  if (!catalog) {
    if (!LOCALES.some(info => info.tag === locale)) return undefined!
    catalog = readCatalog(CORE_LOCALE_DIR, locale)
    CATALOGS.set(locale, catalog)
  }
  return catalog
}

const ensureTranslator = (locale: Locale): Translate => {
  let fn = TRANSLATORS.get(locale)
  if (!fn) {
    const catalog = ensureCatalog(locale)
    if (!catalog) return undefined!
    fn = asciiTranslator(createTranslator(locale, catalog))
    TRANSLATORS.set(locale, fn)
  }
  return fn
}

const RUNTIME_PO = new Map<Locale, string>()

/** Which registry locales the panels offer and which one answers a request that names none of them. */
export interface LocalePolicy {
  readonly offered: readonly Locale[]
  readonly defaultLocale: Locale
}

let POLICY: LocalePolicy | null = null

/** Installs the server's locale policy (null restores the release default: every locale, source fallback). */
export function setLocalePolicy(policy: LocalePolicy | null): void {
  if (policy && (!policy.offered.length || !policy.offered.every(tag => LOCALES.some(info => info.tag === tag)) || !policy.offered.includes(policy.defaultLocale))) {
    throw new Error('invalid_locale_policy')
  }
  POLICY = policy && { offered: LOCALES.map(info => info.tag).filter(tag => policy.offered.includes(tag)), defaultLocale: policy.defaultLocale }
}

/** The policy in force; without a saved policy every registry locale is offered and the source locale is the fallback. */
export const localePolicy = (): LocalePolicy => POLICY ?? { offered: LOCALES.map(info => info.tag), defaultLocale: SOURCE_LOCALE }

export const isOfferedLocale = (tag: Locale): boolean => !POLICY || POLICY.offered.includes(tag)

/** The offered locale named by `?lang=`, if any. */
export const requestedLocale = (url: URL): Locale | undefined => {
  const tag = lookupLocale(url.searchParams.get('lang') ?? '')
  return tag && isOfferedLocale(tag) ? tag : undefined
}

/** The page locale: an explicit `?lang=` that names an offered locale, else the browser's Accept-Language among offered ones. */
export const requestLocale = (url: URL, request: Request): Locale => {
  if (!POLICY) return negotiateLocale({ requested: url.searchParams.get('lang'), acceptLanguage: request.headers.get('accept-language') })
  const explicit = requestedLocale(url)
  if (explicit) return explicit
  for (const range of parseAcceptLanguage(request.headers.get('accept-language'))) {
    const match = lookupLocale(range)
    if (match && isOfferedLocale(match)) return match
  }
  return POLICY.defaultLocale
}

/** Largest catalog upload, in UTF-8 bytes. */
export const MAX_CATALOG_BYTES = 4 * 1024 * 1024

export interface CatalogProblem {
  readonly field: 'catalog' | 'Language' | 'msgstr'
  readonly code: 'source_locale' | 'too_large' | 'encoding' | 'syntax' | 'language_mismatch' | 'empty' | 'unknown_message' | 'invalid_message' | 'placeholder_mismatch' | 'non_ascii_digits'
  readonly line?: number
  readonly msgid?: string
  readonly msgctxt?: string
}

export interface CatalogValidation {
  readonly entries: readonly PoEntry[]
  readonly problems: readonly CatalogProblem[]
  readonly problemCount: number
}

const shippedPo = (locale: Locale): PoCatalog => parsePo(RUNTIME_PO.get(locale) ?? readShippedLocalePo(locale))
const translatedLocales = (): Locale[] => LOCALES.map(info => info.tag).filter(tag => tag !== SOURCE_LOCALE)
const NON_ASCII_DIGIT = /(?![0-9])\p{Nd}/u
const REPORTED_PROBLEMS = 20

function entryLines(text: string, count: number): number[] | undefined {
  const lines = text.split(/\r?\n/)
  const out: number[] = []
  lines.forEach((raw, index) => {
    const line = raw.trim()
    if (!/^msgid\s/.test(line)) return
    const previous = lines[index - 1]?.trim() ?? ''
    const next = lines[index + 1]?.trim() ?? ''
    if (line === 'msgid ""' && /^msgstr\s/.test(next) && !/^(msgctxt\s|")/.test(previous)) return
    out.push(index + 1)
  })
  return out.length === count ? out : undefined
}

/**
 * Checks an uploaded PO catalog against the shipped catalog of the same locale: its Language header, known
 * messages only, valid ICU on both sides, the same placeholders and ASCII digits. An empty msgstr is allowed
 * and leaves the shipped translation in place.
 */
export function validateLocaleCatalog(locale: Locale, text: string): CatalogValidation {
  const refuse = (problem: CatalogProblem): CatalogValidation => ({ entries: [], problems: [problem], problemCount: 1 })
  if (locale === SOURCE_LOCALE) return refuse({ field: 'catalog', code: 'source_locale' })
  if (Buffer.byteLength(text, 'utf8') > MAX_CATALOG_BYTES) return refuse({ field: 'catalog', code: 'too_large' })
  if (text.includes('\uFFFD') || /[\uD800-\uDBFF](?![\uDC00-\uDFFF])|(?<![\uD800-\uDBFF])[\uDC00-\uDFFF]/.test(text)) {
    return refuse({ field: 'catalog', code: 'encoding' })
  }
  let catalog: PoCatalog
  try {
    catalog = parsePo(text)
  } catch (error) {
    const line = /line (\d+)/.exec((error as Error).message)?.[1]
    return refuse({ field: 'catalog', code: 'syntax', ...(line ? { line: Number(line) } : {}) })
  }
  const charset = /charset=([^;\s]+)/i.exec(catalog.header['Content-Type'] ?? '')?.[1]
  if (charset && charset.toLowerCase() !== 'utf-8') return refuse({ field: 'catalog', code: 'encoding' })
  if (catalog.header.Language !== locale) return refuse({ field: 'Language', code: 'language_mismatch' })
  if (!catalog.entries.length) return refuse({ field: 'catalog', code: 'empty' })
  const known = new Set(shippedPo(locale).entries.map(entry => catalogKey(entry.id, entry.context)))
  const lines = entryLines(text, catalog.entries.length)
  const problems: CatalogProblem[] = []
  let problemCount = 0
  catalog.entries.forEach((entry, index) => {
    const problem = (code: CatalogProblem['code']): void => {
      if (problemCount++ >= REPORTED_PROBLEMS) return
      problems.push({
        field: 'msgstr',
        code,
        ...(lines ? { line: lines[index]! } : {}),
        msgid: entry.id.slice(0, 200),
        ...(entry.context !== undefined ? { msgctxt: entry.context.slice(0, 200) } : {}),
      })
    }
    if (!known.has(catalogKey(entry.id, entry.context))) return problem('unknown_message')
    if (entry.translation === '') return
    try {
      const source = [...messageArguments(entry.id)].sort().join()
      const target = [...messageArguments(entry.translation)].sort().join()
      if (source !== target) return problem('placeholder_mismatch')
    } catch {
      return problem('invalid_message')
    }
    if (NON_ASCII_DIGIT.test(entry.translation)) problem('non_ascii_digits')
  })
  return { entries: problemCount ? [] : catalog.entries, problems, problemCount }
}

const mergedCatalog = (shipped: PoCatalog, entries: readonly PoEntry[]): Map<string, string> => {
  const merged = new Map(catalogFromEntries(shipped.entries))
  for (const entry of entries) if (entry.translation !== '') merged.set(catalogKey(entry.id, entry.context), entry.translation)
  return merged
}

/**
 * Rebuilds every translated catalog from the release files and merges the given uploaded catalogs over them.
 */
export function installLocaleOverrides(overrides: Partial<Record<Locale, string>>): { applied: Locale[]; rejected: Locale[] } {
  const applied: Locale[] = []
  const rejected: Locale[] = []
  for (const tag of translatedLocales()) {
    const text = overrides[tag]
    let entries: readonly PoEntry[] = []
    if (text !== undefined) {
      const check = validateLocaleCatalog(tag, text)
      if (check.problemCount) rejected.push(tag)
      else {
        entries = check.entries
        applied.push(tag)
      }
    }
    const catalog = mergedCatalog(shippedPo(tag), entries)
    CATALOGS.set(tag, catalog)
    TRANSLATORS.set(tag, asciiTranslator(createTranslator(tag, catalog)))
  }
  return { applied, rejected }
}

/** Adds a saved copy of a locale to this process. */
export function installRuntimeLocale(info: LocaleInfo & { base: Locale }, po: string): boolean {
  let entries: readonly PoEntry[]
  try {
    const parsed = parsePo(po)
    if (parsed.header.Language !== info.tag || !isLocale(info.base)) return false
    entries = parsed.entries
  } catch {
    return false
  }
  registerLocale(info)
  const tag = info.tag as Locale
  const catalog = new Map(catalogFromEntries(entries))
  RUNTIME_PO.set(tag, po)
  CATALOGS.set(tag, catalog)
  TRANSLATORS.set(tag, asciiTranslator(createTranslator(tag, catalog)))
  return true
}

/** A new PO catalog for `tag` with every string of `source`; the source locale's strings translate to themselves. */
export function copiedLocalePo(source: Locale, tag: string, overrideText?: string): { po: string; messages: number } {
  const catalog = parsePo(localeCatalogPo(source, overrideText))
  const entries = catalog.entries.map(entry => ({ ...entry, translation: entry.translation || entry.id }))
  return { po: formatPo({ header: { ...catalog.header, Language: tag }, entries }), messages: entries.length }
}

let sourceCount: number | undefined
/** Translated messages in effect for a locale; for the source locale, the number of source messages. */
export const effectiveMessageCount = (locale: Locale): number =>
  locale !== SOURCE_LOCALE
    ? catalogFor(locale).size
    : (sourceCount ??= new Set(translatedLocales().flatMap(tag => shippedPo(tag).entries.map(entry => catalogKey(entry.id, entry.context)))).size)

/**
 * A downloadable catalog. For a translated locale: the release catalog with the uploaded override merged in.
 * For the source locale: a template with every message and empty translations, to start a new translation.
 */
export function localeCatalogPo(locale: Locale, overrideText?: string): string {
  if (locale === SOURCE_LOCALE) {
    const entries = new Map<string, PoEntry>()
    for (const tag of translatedLocales()) {
      for (const entry of shippedPo(tag).entries) {
        const key = catalogKey(entry.id, entry.context)
        if (!entries.has(key)) entries.set(key, { ...entry, translation: '' })
      }
    }
    const header = {
      'Project-Id-Version': 'xPanel',
      Language: '',
      'MIME-Version': '1.0',
      'Content-Type': 'text/plain; charset=UTF-8',
      'Content-Transfer-Encoding': '8bit',
      'X-Message-Format': 'ICU MessageFormat',
    }
    return formatPo({ header, entries: [...entries.values()] })
  }
  const shipped = shippedPo(locale)
  const override = overrideText === undefined ? [] : validateLocaleCatalog(locale, overrideText).entries
  const merged = mergedCatalog(shipped, override)
  return formatPo({
    header: shipped.header,
    entries: shipped.entries.map(entry => ({ ...entry, translation: merged.get(catalogKey(entry.id, entry.context)) ?? '' })),
  })
}

const languageNames = new Map<string, Intl.DisplayNames>()

/** A language's name in the reading locale, from CLDR. */
export function languageName(tag: Locale, inLocale: Locale): string {
  let names = languageNames.get(inLocale)
  if (!names) {
    names = new Intl.DisplayNames([inLocale], { type: 'language' })
    languageNames.set(inLocale, names)
  }
  return names.of(tag) ?? localeInfo(tag).name
}

/** The other offered locales, in registry order, for language switchers. */
export const alternateLocales = (locale: Locale): readonly (typeof LOCALES)[number][] =>
  LOCALES.filter(info => info.tag !== locale && isOfferedLocale(info.tag))

/** The translator for a supported locale. */
export const translator = (locale: Locale = SOURCE_LOCALE): Translate => ensureTranslator(locale)

/** The catalog of a supported locale (empty for the source locale). */
export const catalogFor = (locale: Locale): Catalog => ensureCatalog(locale)

/** Authored content (not UI copy) keyed by locale tag; the source locale is always present. */
export type LocalizedText = Readonly<Partial<Record<Locale, string>> & Record<typeof SOURCE_LOCALE, string>>

export const localizedText = (text: LocalizedText, locale: Locale): string => text[locale] ?? text[SOURCE_LOCALE]

/**
 * Browser text in a right-to-left locale: a technical value (date-time, path, file name, command, address,
 * "number unit") keeps its own order inside the sentence, wrapped in LRI ... PDI.
 */
export function isolateClientValues(locale: string, values?: MessageValues): MessageValues | undefined {
  if (!values) return values
  let rtl = false
  try {
    const info = new Intl.Locale(locale) as unknown as { getTextInfo?: () => { direction?: string }; textInfo?: { direction?: string } }
    rtl = (info.getTextInfo ? info.getTextInfo() : info.textInfo)?.direction === 'rtl'
  } catch {
    rtl = false
  }
  if (!rtl) return values
  const out: Record<string, unknown> = {}
  for (const [key, value] of Object.entries(values)) {
    out[key] =
      typeof value === 'string' &&
      !/^[\u2066-\u2068]/.test(value) &&
      !/[\u0590-\u08ff\ufb1d-\ufdff\ufe70-\ufeff]/.test(value) &&
      /[A-Za-z0-9/~@._:-]/.test(value) &&
      !/^-?\d+(?:\.\d+)?$/.test(value)
        ? '\u2066' + value + '\u2069'
        : value
  }
  return out as MessageValues
}

export { localeDirection, localeInfo, negotiateLocale }
