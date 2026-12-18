import { describe, expect, it } from 'vitest'
import { reloadOnceForStaleBuild } from '../lib/stale-build.ts'

const memory = () => {
  const map = new Map<string, string>()
  return { getItem: (k: string) => map.get(k) ?? null, setItem: (k: string, v: string) => void map.set(k, v) }
}

describe('reloadOnceForStaleBuild', () => {
  it('reloads once, then leaves a repeated failure to the error screen', () => {
    const storage = memory()
    let reloads = 0
    expect(reloadOnceForStaleBuild(storage, () => reloads++, 100_000)).toBe(true)
    expect(reloadOnceForStaleBuild(storage, () => reloads++, 105_000)).toBe(false)
    expect(reloads).toBe(1)
    expect(reloadOnceForStaleBuild(storage, () => reloads++, 120_000)).toBe(true)
    expect(reloads).toBe(2)
  })
})
