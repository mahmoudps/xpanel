import { describe, expect, it, vi } from 'vitest'

describe('locale catalogs', () => {
  it('load one locale at a time, so a first load holds only the locale it shows', async () => {
    vi.resetModules()
    const i18n = await import('../lib/i18n.tsx')
    expect(i18n.pageLabel('ar', 'xwhm', 'audit-log')).toBeNull()
    expect(i18n.pageLabel('en', 'xwhm', 'audit-log')).toBeNull()

    await i18n.loadCatalog('ar')
    expect(i18n.pageLabel('ar', 'xwhm', 'audit-log')).toBe('سجل التدقيق')
    expect(i18n.pageLabel('en', 'xwhm', 'audit-log')).toBeNull()

    await i18n.loadCatalog('en')
    expect(i18n.pageLabel('en', 'xwhm', 'audit-log')).toBe('Audit log')
  })
})
