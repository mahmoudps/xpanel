import { describe, expect, it } from 'vitest'
import { atStep, stepOf } from '../components/RangeField.tsx'
import { moved } from '../components/SortableList.tsx'

describe('the steps of a limit slider', () => {
  it('runs from the smallest number to its end and never back', () => {
    for (const [min, reach] of [[0, 800], [1, 400], [5, 600], [1, 5000]] as const) {
      const values = Array.from({ length: 201 }, (_, step) => atStep(step, min, reach))
      expect(values[0]).toBe(min)
      expect(values[200]).toBe(reach)
      expect(values.every((value, step) => step === 0 || value >= values[step - 1]!)).toBe(true)
    }
  })

  it('finds the place of a number again, and holds one beyond its end there', () => {
    for (const value of [1, 12, 45, 120, 400]) expect(Math.abs(atStep(stepOf(value, 1, 400), 1, 400) - value) / value).toBeLessThan(0.05)
    expect(stepOf(100_000, 1, 400)).toBe(200)
    expect(stepOf(0, 0, 800)).toBe(0)
  })
})

describe('moving a row', () => {
  const ids = ['a', 'b', 'c', 'd']
  it.each([['a', 2, 'bcad'], ['d', 0, 'dabc'], ['b', 1, 'abcd'], ['b', 9, 'acdb'], ['c', -1, 'cabd']] as const)('%s to %i', (id, to, order) => {
    expect(moved(ids, id, to).join('')).toBe(order)
  })
})
