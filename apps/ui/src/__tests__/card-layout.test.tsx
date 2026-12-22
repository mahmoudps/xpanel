import type { ReactNode } from 'react'
import { renderToStaticMarkup } from 'react-dom/server'
import { describe, expect, it } from 'vitest'
import { Bdi } from '../components/Bdi.tsx'
import { ScrollRegion } from '../components/ScrollRegion.tsx'
import { StatStrip } from '../components/StatStrip.tsx'

describe('StatStrip', () => {
  const strip = (count: number) => renderToStaticMarkup(
    <StatStrip items={Array.from({ length: count }, (_, i) => ({ id: String(i), label: `Card ${i}`, value: i }))} />,
  ).match(/<dl [^>]*class="([^"]*)"/)?.[1] ?? ''

  it('never leaves one card alone in a row of a wide strip', () => {
    for (let count = 2; count <= 24; count++) {
      const columns = Number(strip(count).match(/@min-\[44rem\]:grid-cols-(\d)/)?.[1])
      expect(columns, `${count} cards`).toBeGreaterThan(1)
      expect(count % columns, `${count} cards in ${columns} columns`).not.toBe(1)
    }
  })

  it('sets a name, a state or a date smaller than a number', () => {
    const large = (value: ReactNode) => renderToStaticMarkup(<StatStrip items={[{ id: 'a', label: 'A', value }]} />).includes('text-[32px]')
    for (const value of [12, '0', '—', '64.9%', '378.9 MiB', '16d 23h', '16 ي 23 س', '3 / 10', '-2.5', <Bdi>1,204</Bdi>]) expect(large(value), JSON.stringify(value)).toBe(true)
    for (const value of ['Enabled', 'مفعّل', 'server1.example.com', 'Ubuntu 26.04', '2026-12-22 03:00 UTC', <Bdi>Business</Bdi>]) expect(large(value), JSON.stringify(value)).toBe(false)
  })

  it('keeps up to five cards in one row', () => {
    for (let count = 2; count <= 5; count++) expect(strip(count)).toContain(`@min-[44rem]:grid-cols-${count}`)
  })
})

describe('ScrollRegion', () => {
  it('is a named region the keyboard can reach and scroll', () => {
    const html = renderToStaticMarkup(<ScrollRegion label="Recent activity"><ul /></ScrollRegion>)
    expect(html).toContain('role="region"')
    expect(html).toContain('aria-label="Recent activity"')
    expect(html).toContain('tabindex="0"')
  })
})
