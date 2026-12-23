import type { ReactNode } from 'react'
import { renderToStaticMarkup } from 'react-dom/server'
import { describe, expect, it, vi } from 'vitest'
import { Bdi } from '../components/Bdi.tsx'
import { ScrollRegion } from '../components/ScrollRegion.tsx'
import { StatStrip } from '../components/StatStrip.tsx'
import { formatBytes, formatDateTime } from '../lib/formatters.ts'
import { I18nProvider } from '../lib/i18n.tsx'

const render = (node: ReactNode) => renderToStaticMarkup(<I18nProvider>{node}</I18nProvider>)

describe('StatStrip', () => {
  const strip = (count: number) => renderToStaticMarkup(
    <StatStrip items={Array.from({ length: count }, (_, i) => ({ id: String(i), label: `Card ${i}`, value: i }))} />,
  ).match(/<dl [^>]*class="([^"]*)"/)?.[1] ?? ''

  it('never leaves one card alone in a row of a wide strip', () => {
    for (let count = 2; count <= 24; count++) {
      const columns = Number(strip(count).match(/@min-\[(?:44|56)rem\]:grid-cols-(\d)/)?.[1])
      expect(columns, `${count} cards`).toBeGreaterThan(1)
      expect(count % columns, `${count} cards in ${columns} columns`).not.toBe(1)
    }
  })

  it('sets a name, a state or a date smaller than a number', () => {
    const large = (value: ReactNode) => renderToStaticMarkup(<StatStrip items={[{ id: 'a', label: 'A', value }]} />).includes('text-[32px]')
    for (const value of [12, '0', '—', '64.9%', '378.9 MiB', formatBytes(2 ** 30, 'ar'), '16d 23h', '16 ي 23 س', 'PHP 8.4', 'PHP 8.4.12', '3 / 10', '-2.5', <Bdi>1,204</Bdi>]) expect(large(value), JSON.stringify(value)).toBe(true)
    for (const value of ['Enabled', 'مفعّل', 'server1.example.com', 'Ubuntu 26.04', '2026-12-22', '2026-12-22 03:00 UTC', formatDateTime('2026-12-22T03:00:00Z', 'ar'), <Bdi>Business</Bdi>]) expect(large(value), JSON.stringify(value)).toBe(false)
  })

  it('writes a badge once, between its label and the number', () => {
    const html = render(<StatStrip items={[{ id: 'a', label: 'HTTP errors', value: 80, helper: '120 sites read', badge: { tone: 'warn', label: 'Errors seen' } }]} />)
    expect(html.match(/Errors seen/g)).toHaveLength(1)
    const order = ['HTTP errors', 'Errors seen', '>80<', '120 sites read'].map(text => html.indexOf(text))
    expect(order).toEqual([...order].sort((a, b) => a - b))
  })

  it('keeps up to five cards in one row', () => {
    for (let count = 2; count <= 4; count++) expect(strip(count)).toContain(`@min-[44rem]:grid-cols-${count}`)
    // Five narrow cards cut their labels on a tablet: they stand two in a row there, the last over both columns.
    expect(strip(5)).toContain('@min-[56rem]:grid-cols-5')
    expect(strip(5)).toContain('@max-[56rem]:[&amp;&gt;:last-child:nth-child(odd)]:col-span-2')
  })
})

describe('ScrollRegion', () => {
  it('is a named region the keyboard can reach and scroll', () => {
    const html = render(<ScrollRegion label="Recent activity"><ul /></ScrollRegion>)
    expect(html).toContain('role="region"')
    expect(html).toContain('aria-label="Recent activity"')
    expect(html).toContain('tabindex="0"')
    expect(html).not.toContain('type="search"')
  })

  const list = (count: number, query = '') => render(
    <ScrollRegion label="Addresses" count={count} query={query} onQuery={vi.fn()}><ul>{count > 0 && <li>item</li>}</ul></ScrollRegion>,
  )

  it('offers a search from ten items on', () => {
    expect(list(9)).not.toContain('type="search"')
    expect(list(10)).toContain('type="search"')
    expect(list(10)).toContain('aria-label="Search — Addresses"')
  })

  it('keeps the search while it leaves fewer items and says how many', () => {
    expect(list(3, 'shop')).toMatch(/type="search"[^>]*value="shop"/)
    expect(list(3, 'shop')).toContain('role="status" class="sr-only">Showing 1-3 of 3<')
    expect(list(3, 'shop')).toContain('role="region"')
  })

  it('says that nothing matches in place of the list', () => {
    const html = list(0, 'shop')
    expect(html).toMatch(/role="status" class="(?!sr-only)[^"]*">No matching records</)
    expect(html).not.toContain('role="region"')
  })
})
