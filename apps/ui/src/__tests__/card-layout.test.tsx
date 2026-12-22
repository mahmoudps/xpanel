import { renderToStaticMarkup } from 'react-dom/server'
import { describe, expect, it } from 'vitest'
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
