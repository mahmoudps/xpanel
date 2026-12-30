import { describe, expect, it } from 'vitest'
import { goesForGood, leading, mostPressing, needRepair, pastOf, rowsOf, type AreaView, type Done, type Step } from '../surfaces/xwhm/monitoring/repair/repair.ts'

const step = (kind: string, what = '', rest: Partial<Step> = {}): Step =>
  ({ id: `${kind}:${what}`, kind, what, need: 'soon', chosen: true, can: true, undo: false, ...rest })
const area = (id: AreaView['id'], state: AreaView['state'], steps: readonly Step[] = []): AreaView =>
  ({ id, state, checkedAt: null, failed: null, steps, facts: null })
const done = (id: string, at: string, rest: Partial<Done> = {}): Done =>
  ({ id, at, actor: 'system', area: 'sites', kind: 'certificate', what: id, undo: false, ...rest })

describe('the repair center', () => {
  it('opens the area that customers feel, and counts those that need a repair', () => {
    const areas = [area('mail', 'good'), area('space', 'offer'), area('folders', 'soon'), area('databases', 'now')]
    expect(mostPressing(areas)?.id).toBe('databases')
    expect(needRepair(areas)).toBe(2)
    expect(mostPressing([area('mail', 'good'), area('dns', 'unread')])?.id).toBe('dns')
  })

  it('lets the most pressing kind speak for its area', () => {
    const named = leading(area('packages', 'soon', [step('updates-other', '', { need: 'offer' }), step('updates-security')]))
    expect(named?.step.kind).toBe('updates-security')
    expect(named?.same).toHaveLength(2)
    expect(leading(area('mail', 'good'))).toBeNull()
  })

  it('shows the trash of all accounts as one line, before the archives', () => {
    const rows = rowsOf([step('logs', 'web', { bytes: 5 }), step('trash', 'cedar', { bytes: 2 }), step('trash', 'harbor', { bytes: 3 }), step('archive', 'maple/a.zip')])
    expect(rows.map(row => row.kind)).toEqual(['logs', 'trash', 'archive'])
    expect(rows[1]).toMatchObject({ ids: ['trash:cedar', 'trash:harbor'], names: ['cedar', 'harbor'], count: 2, bytes: 5 })
  })

  it('asks before what leaves for good, and only then', () => {
    const asks = (one: Step) => rowsOf([one]).some(goesForGood)
    expect([step('logs', 'web'), step('trash', 'cedar'), step('packages-apt-fix-broken', '', { names: ['old'] })].every(asks)).toBe(true)
    expect([step('package-cache'), step('archive', 'a/b.zip'), step('packages-dpkg-configure'), step('table-repair', 'a.b')].some(asks)).toBe(false)
  })

  it('joins repairs of one night, never one that can be taken back or that failed', () => {
    const joined = pastOf([
      done('c', '2026-12-29T02:06:00Z'), done('b', '2026-12-29T02:05:00Z'),
      done('a', '2026-12-28T02:05:00Z'), done('x', '2026-12-28T02:04:00Z', { failed: 'gone' }), done('y', '2026-12-28T02:03:00Z', { undo: true }),
    ])
    expect(joined.map(entry => [entry.id, entry.together])).toEqual([['c', 2], ['a', 1], ['x', 1], ['y', 1]])
  })
})
