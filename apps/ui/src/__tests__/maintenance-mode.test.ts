import { describe, expect, it } from 'vitest'
import { closedForMaintenance, DEFAULT_AUTH_CONTEXT } from '../lib/auth-context.tsx'
import type { AuthMeResponse, Surface } from '../lib/types.ts'

const context = (surface: Surface, offlineMode = true) => ({ ...DEFAULT_AUTH_CONTEXT, surface, offlineMode })
const me = (kind: string) => ({ principal: { kind } }) as unknown as AuthMeResponse

describe('maintenance mode', () => {
  it('closes the panels for everyone but root', () => {
    expect(closedForMaintenance(context('xwhm'), me('root'))).toBe(false)
    expect(closedForMaintenance(context('xwhm'), me('reseller'))).toBe(true)
    expect(closedForMaintenance(context('xpanel'), me('user'))).toBe(true)
    expect(closedForMaintenance(context('xpanel', false), me('user'))).toBe(false)
  })

  it('keeps the sign-in page open only where root signs in', () => {
    expect(closedForMaintenance(context('xwhm'), null)).toBe(false)
    expect(closedForMaintenance(context('xpanel'), null)).toBe(true)
    expect(closedForMaintenance(context('xmail'), null)).toBe(true)
  })
})
