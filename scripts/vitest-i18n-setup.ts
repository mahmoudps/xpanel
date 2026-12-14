// Browser-like test environments get the client translator (`packages/core/src/i18n`):
// `xpT` follows the document language, as it does in a page. Node environments deliberately have no
// `xpT`, so server-rendered code that calls the browser global fails its tests. Importing core i18n
// also installs the msgid/msgctxt globals that runtime translation code uses.
if (typeof document !== 'undefined') {
  const { isLocale, isolateClientValues, translator } = await import('../packages/core/src/i18n/index.ts')
  ;(globalThis as unknown as Record<string, unknown>).xpT = (message: string, values?: Readonly<Record<string, string | number>>): string => {
    const lang = document.documentElement.lang
    const locale = isLocale(lang) ? lang : undefined
    // The page runtime isolates technical values in right-to-left locales; tests read the same text.
    return translator(locale)(message, locale ? isolateClientValues(locale, values) : values)
  }
}

export {}
