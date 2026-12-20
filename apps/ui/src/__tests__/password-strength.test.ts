import { expect, it } from 'vitest'
import { passwordStrength } from '../lib/password-strength.ts'

it('scores a password like the API does', () => {
  expect(passwordStrength('')).toBe(0)
  expect(passwordStrength('password')).toBe(32)
  expect(passwordStrength('aaaaaaaa')).toBe(4)
  expect(passwordStrength('Tr0ub4dor&3x')).toBe(78)
  expect(passwordStrength('CorrectHorseBatteryStaple1!')).toBe(100)
  expect(passwordStrength('كلمةسرية')).toBe(53)
})
