import { describe, expect, it } from 'vitest'
import {
  formatBytes,
  formatDateTime,
  formatDeadline,
  formatDuration,
  formatNumber,
  formatPercent,
  formatRate,
  toAsciiDigits,
} from '../lib/formatters.ts'

const NON_ASCII_DIGIT_RE = /[\u0660-\u0669\u06F0-\u06F9]/

describe('formatters', () => {
  it('keeps approval deadlines precise to the second and identifies the UTC zone', () => {
    const time = '2026-12-19T13:02:09+01:00'
    expect(formatDeadline(time, 'en')).toBe('2026-12-19 12:02:09 UTC')
    expect(formatDeadline(new Date(time), 'en')).toBe(formatDeadline(time, 'en'))
    expect(formatDeadline('unavailable', 'ar')).toBe('—')
  })

  it('isolates a value with a Latin unit once in Arabic and never in English', () => {
    const time = '2026-12-22T03:00:09Z'
    const values = (locale: 'en' | 'ar') =>
      [formatBytes(18_432, locale), formatBytes(0, locale), formatRate(18_432, locale), formatDateTime(time, locale), formatDeadline(time, locale)]
    const plain = ['18.0\u00a0KiB', '0\u00a0B', '18.0\u00a0KiB/s', '2026-12-22 03:00 UTC', '2026-12-22 03:00:09 UTC']
    expect(values('en')).toEqual(plain)
    // The text inside is whole, so a search for it still works.
    expect(values('ar')).toEqual(plain.map(value => `\u2066${value}\u2069`))
  })

  it('normalizes Arabic-Indic and Extended Arabic-Indic numerals to strict ASCII 0-9', () => {
    expect(toAsciiDigits('٠١٢٣٤٥٦٧٨٩')).toBe('0123456789')
    expect(toAsciiDigits('۰۱۲۳۴۵۶۷۸۹')).toBe('0123456789')
    expect(toAsciiDigits('CPU: ٤٢.٥% · ٢٬٠٤٨ MiB')).toBe('CPU: 42.5% · 2٬048 MiB')
    expect(NON_ASCII_DIGIT_RE.test(toAsciiDigits('٩٨٧٦٥٤٣٢١٠ / ۱۲۳'))).toBe(false)
  })

  it.each([
    { locale: 'en' as const, value: 0, expected: '0' },
    { locale: 'en' as const, value: 12345, expected: '12,345' },
    { locale: 'ar' as const, value: 0, expected: '0' },
    { locale: 'ar' as const, value: 12345, expectedDigits: '12' },
  ])('formats numbers with ASCII 0-9 digits in $locale ($value)', ({ locale, value, expected, expectedDigits }) => {
    const out = formatNumber(value, locale)
    expect(out).not.toMatch(NON_ASCII_DIGIT_RE)
    if (expected !== undefined) expect(out).toBe(expected)
    if (expectedDigits !== undefined) expect(out).toContain(expectedDigits)
  })

  it('handles non-finite numbers and percent formatting safely with ASCII digits', () => {
    expect(formatNumber(Number.NaN, 'ar')).toBe('0')
    expect(formatNumber(Number.POSITIVE_INFINITY, 'en')).toBe('0')
    expect(formatPercent(Number.NaN, 'ar')).toBe('0%')
    expect(formatPercent(87.5, 'en', 1)).toBe('87.5%')

    const arPct = formatPercent(87.5, 'ar', 1)
    expect(arPct).not.toMatch(NON_ASCII_DIGIT_RE)
    expect(arPct.endsWith('%')).toBe(true)
    expect(arPct).toContain('87')
    expect(arPct).toContain('5')
  })

  it.each([
    { bytes: 0, mode: 'iec' as const, expected: '0\u00a0B' },
    { bytes: -1024, mode: 'iec' as const, expected: '0\u00a0B' },
    { bytes: Number.NaN, mode: 'iec' as const, expected: '0\u00a0B' },
    { bytes: 512, mode: 'iec' as const, expected: '512\u00a0B' },
    { bytes: 1024, mode: 'iec' as const, expected: '1.0\u00a0KiB' },
    { bytes: 1536, mode: 'iec' as const, expected: '1.5\u00a0KiB' },
    { bytes: 1024 ** 2, mode: 'iec' as const, expected: '1.0\u00a0MiB' },
    { bytes: 1024 ** 3 * 2.5, mode: 'iec' as const, expected: '2.5\u00a0GiB' },
    { bytes: 1024 ** 4, mode: 'iec' as const, expected: '1.0\u00a0TiB' },
    { bytes: 1024 ** 5, mode: 'iec' as const, expected: '1.0\u00a0PiB' },
    { bytes: 1000, mode: 'si' as const, expected: '1.0\u00a0KB' },
    { bytes: 1_500_000, mode: 'si' as const, expected: '1.5\u00a0MB' },
  ])('formats $bytes bytes ($mode) in en and ar without non-ASCII digits', ({ bytes, mode, expected }) => {
    expect(formatBytes(bytes, 'en', mode)).toBe(expected)

    const arOut = formatBytes(bytes, 'ar', mode)
    expect(arOut).not.toMatch(NON_ASCII_DIGIT_RE)
    expect(arOut).toMatch(/\d/)
  })

  it('formats transfer rates with /s suffix and ASCII digits', () => {
    expect(formatRate(2048, 'en')).toBe('2.0\u00a0KiB/s')
    expect(formatRate(2000, 'en', 'si')).toBe('2.0\u00a0KB/s')

    const arRate = formatRate(2048, 'ar')
    expect(arRate).toBe('\u20662.0\u00a0KiB/s\u2069')
    expect(arRate).not.toMatch(NON_ASCII_DIGIT_RE)
  })

  it.each([
    { seconds: -5, en: '0s', ar: '0 ث' },
    { seconds: Number.NaN, en: '0s', ar: '0 ث' },
    { seconds: 0, en: '0s', ar: '0 ث' },
    { seconds: 42, en: '42s', ar: '42 ث' },
    { seconds: 125, en: '2m 5s', ar: '2 د 5 ث' },
    { seconds: 3600, en: '1h', ar: '1 س' },
    { seconds: 3665, en: '1h 1m', ar: '1 س 1 د' },
    { seconds: 90_061, en: '1d 1h', ar: '1 ي 1 س' },
  ])('formats duration $seconds s across en and ar with at most two units', ({ seconds, en, ar }) => {
    expect(formatDuration(seconds, 'en')).toBe(en)
    const arOut = formatDuration(seconds, 'ar')
    expect(arOut).toBe(`\u2067${ar}\u2069`)
    expect(arOut).not.toMatch(NON_ASCII_DIGIT_RE)
  })

  it('formats timestamps safely with timezone fallback and ASCII digits', () => {
    expect(formatDateTime(null, 'en')).toBe('—')
    expect(formatDateTime(undefined, 'ar')).toBe('—')
    expect(formatDateTime('', 'en')).toBe('—')
    expect(formatDateTime('not-a-date', 'ar')).toBe('—')

    const iso = '2026-12-14T15:30:00.000Z'
    expect(formatDateTime(iso, 'en')).toBe('2026-12-14 15:30 UTC')
    expect(formatDateTime(iso, 'ar')).toBe('\u20662026-12-14 15:30 UTC\u2069')
    expect(formatDateTime(iso, 'en', 'UTC')).toBe('2026-12-14 15:30 UTC')
    expect(formatDateTime(iso, 'ar', 'Asia/Amman')).toBe('\u20662026-12-14 18:30 Asia/Amman\u2069')
    expect(formatDateTime('2026-12-14T00:05:00.000Z', 'en')).toBe('2026-12-14 00:05 UTC')
    expect(formatDateTime(iso, 'ar', 'Invalid/Zone_Name')).toBe('\u20662026-12-14 15:30 UTC\u2069')
    expect(formatDateTime(iso, 'ar', 'local')).not.toMatch(NON_ASCII_DIGIT_RE)
  })
})
