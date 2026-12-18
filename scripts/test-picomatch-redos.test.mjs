import assert from 'node:assert/strict'
import { createRequire } from 'node:module'
import { resolve } from 'node:path'
import { performance } from 'node:perf_hooks'
import { describe, it } from 'node:test'

const requireFromUi = createRequire(resolve(import.meta.dirname, '../apps/ui/package.json'))
const requireFromVitest = createRequire(requireFromUi.resolve('vitest/package.json'))
const picomatch = requireFromVitest('picomatch')

describe('picomatch GHSA-fc5q-39xc-vjpf mitigation', () => {
  it('completes long near-miss inputs on single-branch repeated wildcard extglobs in bounded linear time', () => {
    const patterns = [
      '+(*)',
      '+(*a)',
      '*(*a)',
      '+(*)b',
      '+(a*)b',
      '+(a*b)',
      '*(a*b)c',
      '+(*.js)x',
      '+(?*)',
      '+([a-z]*)',
      '+(@(*a))',
      '+(a*a)',
    ]
    const optionsList = [
      {},
      { dot: true },
      { windows: true },
      { bash: true },
      { nocase: true },
      { capture: true },
      { contains: true },
      { maxExtglobRecursion: false },
    ]
    const nearMiss = `${'a'.repeat(5000)}!`
    const started = performance.now()
    for (const options of optionsList) {
      for (const pattern of patterns) {
        const matcher = picomatch(pattern, options)
        assert.equal(typeof matcher(nearMiss), 'boolean')
      }
    }
    const elapsed = performance.now() - started
    // Catastrophic backtracking on a 5000-character near miss takes seconds; linear matching
    // takes tens of milliseconds, so this bound separates the two even on a loaded machine.
    assert.ok(elapsed < 1000, `Expected < 1000ms, took ${elapsed.toFixed(2)}ms`)
  })

  it('preserves ordinary matching semantics and blocks unsafe compileRe option switching', () => {
    const cases = [
      ['+(*a)', /^(?:(?=.)(?:[^/]*?a)+)$/],
      ['*(*a)', /^(?:(?=.)(?:[^/]*?a)*)$/],
      ['+(a*b)', /^(?:(?=.)(?:a[^/]*?b)+)$/],
      ['+(*)', /^(?:(?=.)(?:[^/]*?)+)$/],
      ['x*(*a)y', /^(?:x(?:[^/]*?a)*y)$/],
    ]
    const alphabet = ['a', 'b', '/']
    const inputs = ['']
    for (let length = 0; length < 4; length++) {
      for (const value of inputs.filter(item => item.length === length)) {
        for (const ch of alphabet) inputs.push(value + ch)
      }
    }
    for (const [pattern, reference] of cases) {
      const compiled = picomatch.makeRe(pattern)
      for (const input of inputs) {
        assert.equal(compiled.test(input), reference.test(input), `${pattern} on ${JSON.stringify(input)}`)
      }
    }
    const parsed = picomatch.parse('+(*a)')
    assert.throws(() => picomatch.compileRe(parsed, { contains: true }), /Reparse repeated wildcard/)
    assert.throws(() => picomatch.compileRe(parsed, { capture: true }), /Reparse repeated wildcard/)
    assert.equal(picomatch.compileRe(parsed).test('aaaa'), true)
  })
})
