import { describe, expect, it } from 'vitest'
import { isStatShown, panelsHeight } from './AccountInfo.tsx'
import { SECTION_GAP, sectionHeight, shareColumns } from './tools.ts'

// The sections of the account home, in catalog order, by how many tools each has.
const SECTIONS = [10, 7, 6, 9, 6, 8, 8, 9, 5]
const text = 'Mail that matches this rule is moved to the archive folder and kept for thirty days.'
const LONG = panelsHeight({ notices: [{ title: 'Notice', body: 'Text' }, { title: 'Notice', body: 'Text' }, { title: text, body: text }], stats: 10, plugins: 5 }, 'en')
const SHORT = panelsHeight({ notices: [{ title: 'Notice', body: 'Text' }], stats: 10, plugins: 2 }, 'en')
const EMPTY = panelsHeight({ notices: [], stats: 10, plugins: 0 }, 'en')

function apart(heights: readonly number[], split: readonly (readonly number[])[], top: number): number {
  const ends = split.map((indexes, column) => indexes.reduce((end, index) => end + SECTION_GAP + (heights[index] ?? 0), column === split.length - 1 && top ? top : -SECTION_GAP))
  return Math.max(...ends) - Math.min(...ends)
}
const open = SECTIONS.map(count => sectionHeight(count, true))

describe('shareColumns', () => {
  it('ends two columns within 65px of each other with long, short and usual panels', () => {
    for (const top of [LONG, SHORT, EMPTY]) {
      expect(apart(open, shareColumns(open, 2, top), top), `panels of ${top}px`).toBeLessThanOrEqual(65)
    }
  })

  it('leaves the panels their own column of a wide page while the page ends level enough', () => {
    const split = shareColumns(open, 3, LONG)
    expect(split[2]).toEqual([])
    expect(apart(open, split, LONG)).toBeLessThanOrEqual(120)
    // The tools' own two columns end together.
    expect(apart(open, split.slice(0, 2), 0)).toBeLessThanOrEqual(33)
  })

  it('puts sections under shorter panels, and then ends the columns as close as any split can', () => {
    for (const top of [SHORT, EMPTY]) {
      let best = Infinity
      for (let code = 0; code < 3 ** 8; code++) {
        const split: number[][] = [[0], [], []]
        for (let index = 1, rest = code; index < 9; index++, rest = Math.floor(rest / 3)) split[rest % 3]?.push(index)
        best = Math.min(best, apart(open, split, top))
      }
      const split = shareColumns(open, 3, top)
      expect(split.every(column => column.length > 0), `panels of ${top}px`).toBe(true)
      expect(apart(open, split, top)).toBeLessThanOrEqual(best + 24)
    }
  })

  it('weighs a closed section as its heading', () => {
    const closed = SECTIONS.map((count, index) => sectionHeight(count, index !== 0 && index !== 3))
    expect(apart(closed, shareColumns(closed, 2, LONG), LONG)).toBeLessThanOrEqual(65)
    // With every section closed the panels are taller than all headings: nothing is put under them.
    const all = SECTIONS.map(count => sectionHeight(count, false))
    expect(shareColumns(all, 2, LONG)).toEqual([[0, 1, 2, 3, 4, 5, 6, 7, 8], []])
  })

  it('keeps Email first, the catalog order inside a column, and every section once', () => {
    for (const columns of [1, 2, 3]) {
      const split = shareColumns(open, columns, SHORT)
      expect(split[0]?.[0]).toBe(0)
      for (const column of split) expect(column).toEqual([...column].sort((a, b) => a - b))
      expect(split.flat().sort((a, b) => a - b)).toEqual(SECTIONS.map((_count, index) => index))
    }
  })

  it('levels a directory of any length at once', () => {
    // The server's tools home: comparing every split of its 26 sections would never end.
    const server = [10, 1, 2, 11, 1, 3, 10, 2, 4, 1, 4, 4, 2, 3, 1, 2, 3, 9, 1, 11, 11, 11, 2, 2, 2, 3]
    for (const heights of [server.map(count => sectionHeight(count, true, 'list')), server.map(count => sectionHeight(count, false, 'list'))]) {
      for (const columns of [2, 3, 4, 5]) {
        const split = shareColumns(heights, columns, 0)
        expect(apart(heights, split, 0), `${columns} columns`).toBeLessThanOrEqual(140)
        expect(split[0]?.[0]).toBe(0)
        for (const column of split) expect(column).toEqual([...column].sort((a, b) => a - b))
        expect(split.flat().sort((a, b) => a - b)).toEqual(heights.map((_height, index) => index))
      }
    }
  })

  it('prefers the catalog order between splits that look equally level', () => {
    // [0, 1] and [2, 3] end together; so do [0, 2] and [1, 3].
    expect(shareColumns([100, 100, 100, 100], 2, 0)).toEqual([[0, 1], [2, 3]])
    expect(shareColumns([], 2, 0)).toEqual([[], []])
  })
})

describe('the statistics of the account home', () => {
  it('leave out a count when every page it belongs to is closed', () => {
    const closed = ['domains', 'ftp', 'mariadb']
    expect(['disk', 'aliases', 'ftp', 'mailboxes', 'databases'].filter(id => isStatShown(id, closed))).toEqual(['disk', 'mailboxes', 'databases'])
    expect(isStatShown('databases', [...closed, 'postgresql'])).toBe(false)
    expect(isStatShown('aliases', undefined)).toBe(true)
  })
  it('take a row less when two are left out', () => {
    expect(panelsHeight({ notices: [], stats: 10, plugins: 0 }, 'en')).toBeGreaterThan(panelsHeight({ notices: [], stats: 8, plugins: 0 }, 'en'))
  })
})
