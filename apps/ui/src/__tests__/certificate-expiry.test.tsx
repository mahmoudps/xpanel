import { renderToStaticMarkup } from 'react-dom/server'
import { afterEach, describe, expect, it, vi } from 'vitest'
import { I18nProvider } from '../lib/i18n.tsx'
import { CertExpiry } from '../surfaces/SslStore.tsx'

const DAY = 86_400_000

function show(language: string, days: number) {
  vi.stubGlobal('window', { location: { search: `?lang=${language}` } })
  const notAfter = new Date(Date.now() + days * DAY).toISOString()
  return renderToStaticMarkup(<I18nProvider><CertExpiry notAfter={notAfter} /></I18nProvider>)
}

afterEach(() => { vi.unstubAllGlobals() })

describe('a certificate end date', () => {
  it.each([['en', 'Expired'], ['ar', 'منتهي الصلاحية']])('says expired in words once it has passed, and only then (%s)', (language, word) => {
    expect(show(language, -1)).toContain(word)
    expect(show(language, -1)).toContain('ds-badge--bad')
    for (const [days, tone] of [[10, 'warn'], [90, 'ok']] as const) {
      expect(show(language, days)).not.toContain(word)
      expect(show(language, days)).toContain(`ds-badge--${tone}`)
    }
  })
})
