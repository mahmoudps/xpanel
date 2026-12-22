import { toAsciiDigits } from '../../../lib/formatters.ts'
import type { LocaleCode } from '../../../lib/types.ts'

function dateLocale(locale: LocaleCode): string {
  return locale === 'ar' ? 'ar-u-ca-gregory-nu-latn' : 'en-US'
}

export function formatDayMonthYear(date: Date, locale: LocaleCode): string {
  return toAsciiDigits(
    new Intl.DateTimeFormat(dateLocale(locale), {
      timeZone: 'UTC',
      year: 'numeric',
      month: 'short',
      day: '2-digit',
    }).format(date),
  )
}

export function formatMonthYearTitle(date: Date, locale: LocaleCode): string {
  return toAsciiDigits(
    new Intl.DateTimeFormat(dateLocale(locale), {
      timeZone: 'UTC',
      year: 'numeric',
      month: 'long',
    }).format(date),
  )
}

export function formatWeekdayName(dayIndexFromMon: number, locale: LocaleCode, style: 'short' | 'long' = 'short'): string {
  // 2024-01-01 was a Monday.
  const base = new Date(Date.UTC(2024, 0, 1 + dayIndexFromMon))
  return toAsciiDigits(
    new Intl.DateTimeFormat(dateLocale(locale), {
      timeZone: 'UTC',
      weekday: style,
    }).format(base),
  )
}

export function formatAsciiTimeMinutes(minutes: number): string {
  const clamped = Math.max(0, Math.min(1439, Math.floor(minutes)))
  const hh = String(Math.floor(clamped / 60)).padStart(2, '0')
  const mm = String(clamped % 60).padStart(2, '0')
  return `${hh}:${mm}`
}
