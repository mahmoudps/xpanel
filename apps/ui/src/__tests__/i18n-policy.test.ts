import { describe, expect, it } from 'vitest'
import { bootLocale, DEFAULT_OFFERED_LOCALES, interfaceLocales } from '../lib/i18n.tsx'

const arabicOnly = DEFAULT_OFFERED_LOCALES.filter(item => item.tag === 'ar')

describe('language policy in the interface', () => {
  it('offers only the policy locales the interface ships', () => {
    const copy = { tag: 'fr', name: 'French', nativeName: 'Français', dir: 'ltr' as const, script: 'Latn' }
    expect(interfaceLocales([...arabicOnly, copy]).map(item => item.tag)).toEqual(['ar'])
    expect(interfaceLocales([copy]).map(item => item.tag)).toEqual(['en', 'ar'])
    expect(interfaceLocales(undefined)).toBe(DEFAULT_OFFERED_LOCALES)
  })

  it('never keeps a locale the policy does not offer', () => {
    const pick = (query: string | null, account: string | null, browser: string | null) =>
      bootLocale({ query, account, browser, defaultLocale: 'ar', offered: arabicOnly })
    expect(pick('en', 'en', 'en')).toEqual({ locale: 'ar', source: 'default' })
    expect(pick(null, null, 'AR')).toEqual({ locale: 'ar', source: 'browser' })
    const both = bootLocale({ query: null, account: 'ar', browser: 'en', defaultLocale: 'en', offered: DEFAULT_OFFERED_LOCALES })
    expect(both).toEqual({ locale: 'ar', source: 'account' })
    expect(bootLocale({ query: 'en', account: 'ar', browser: null, defaultLocale: 'ar', offered: DEFAULT_OFFERED_LOCALES }).source).toBe('query')
  })
})
