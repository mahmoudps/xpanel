import { describe, expect, it } from 'vitest'
import { phpVersionLabel, phpVersionChoices, type PhpVersionChoice } from '../lib/php-versions.ts'

const life = (state: string) => ({ state, activeUntil: '2025-12-31', securityUntil: '2027-12-31' })
const reported: readonly PhpVersionChoice[] = [
  { version: '5.6', lifecycle: life('end-of-life') },
  { version: '8.3', lifecycle: life('security-only') },
  { version: '8.5', lifecycle: life('active') },
]

describe('PHP version choices', () => {
  it('lists what the server reports, newest first, and marks a version past active support', () => {
    expect(phpVersionChoices('en', reported, '8.3')).toEqual([
      { value: '8.5', label: 'PHP 8.5' },
      { value: '8.3', label: 'PHP 8.3 (Security fixes only)' },
      { value: '5.6', label: 'PHP 5.6 (End of life)' },
    ])
    expect(phpVersionChoices('ar', reported, '8.3')[2]?.label).toBe('PHP 5.6 (انتهى دعمه)')
  })

  it('keeps the saved version listed when the server does not report it', () => {
    expect(phpVersionChoices('en', reported, '7.1')[0]).toEqual({ value: '7.1', label: 'PHP 7.1' })
    expect(phpVersionChoices('en', undefined, '8.3')).toEqual([{ value: '8.3', label: 'PHP 8.3' }])
    expect(phpVersionChoices('en', undefined, '')).toEqual([])
  })

  it('labels a version without a known state by its number alone', () => {
    expect(phpVersionLabel('en', '9.0', null)).toBe('PHP 9.0')
    expect(phpVersionLabel('en', '9.0', undefined)).toBe('PHP 9.0')
  })
})
