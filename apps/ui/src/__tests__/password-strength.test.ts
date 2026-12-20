import { expect, it } from 'vitest'
import { generatePassword, passwordStrength } from '../lib/password-strength.ts'

it('scores a password like the API does', () => {
  expect(passwordStrength('')).toBe(0)
  expect(passwordStrength('password')).toBe(32)
  expect(passwordStrength('aaaaaaaa')).toBe(4)
  expect(passwordStrength('Tr0ub4dor&3x')).toBe(78)
  expect(passwordStrength('CorrectHorseBatteryStaple1!')).toBe(100)
  expect(passwordStrength('كلمةسرية')).toBe(53)
})

it('generates distinct full-strength passwords with one character of each set', () => {
  expect(generatePassword(24)).toHaveLength(24)
  // Many draws, because a weak result (a repeated neighbour) is a matter of chance.
  const passwords = Array.from({ length: 200 }, () => generatePassword())
  expect(new Set(passwords).size).toBe(passwords.length)
  for (const password of passwords) {
    expect(password).toHaveLength(16)
    for (const set of [/[A-Z]/, /[a-z]/, /[2-9]/, /[!@#$%^&*\-_=+]/]) expect(password).toMatch(set)
    expect(password).not.toMatch(/[0O1lI]/)
    expect(passwordStrength(password)).toBe(100)
  }
})
