import { describe, expect, it } from 'vitest'
import { removalOf } from '../surfaces/xpanel/ops/SoftwarePages.tsx'

const app = {
  domainId: 'd1', domain: 'shop.example.com', path: 'blog', appId: 'wordpress', version: '6.9', previousVersion: null,
  database: 'shop_wp1', updatedAt: '2026-12-22T08:00:00.000Z',
}

describe('the question before an installed application is removed', () => {
  it('names the application with its address', () => {
    expect(removalOf('en', app).target).toBe('wordpress (shop.example.com/blog)')
    expect(removalOf('en', { ...app, path: '' }).target).toBe('wordpress (shop.example.com)')
  })

  it.each(['en', 'ar'] as const)('says in %s what happens to the files, and to the database only when there is one', (locale) => {
    const { effect } = removalOf(locale, app)
    const files = removalOf(locale, { ...app, database: null }).effect
    expect(effect).toContain('shop_wp1')
    expect(effect.startsWith(`${files} `)).toBe(true)
    expect(files).not.toMatch(/xpanelOps|\{database\}/)
  })
})
