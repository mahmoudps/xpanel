import type { LocaleCode } from './types.ts'

const ARABIC_INDIC_DIGIT_RE = /[\u0660-\u0669]/g
const EXTENDED_ARABIC_INDIC_DIGIT_RE = /[\u06F0-\u06F9]/g

/** Enforces strict ASCII 0-9 digits across all formatted values. */
export function toAsciiDigits(input: string): string {
  return input
    .replace(ARABIC_INDIC_DIGIT_RE, ch => String(ch.charCodeAt(0) - 0x0660))
    .replace(EXTENDED_ARABIC_INDIC_DIGIT_RE, ch => String(ch.charCodeAt(0) - 0x06f0))
}

function resolveNumberLocale(locale: LocaleCode): string {
  return locale === 'ar' ? 'ar-u-nu-latn' : 'en-US'
}

function resolveDateLocale(locale: LocaleCode): string {
  return locale === 'ar' ? 'ar-u-ca-gregory-nu-latn' : 'en-US'
}

export function formatNumber(value: number, locale: LocaleCode, options?: Intl.NumberFormatOptions): string {
  if (!Number.isFinite(value)) return '0'
  const formatted = new Intl.NumberFormat(resolveNumberLocale(locale), options).format(value)
  return toAsciiDigits(formatted)
}

export function formatPercent(value: number, locale: LocaleCode, fractionDigits = 0): string {
  if (!Number.isFinite(value)) return '0%'
  const normalized = toAsciiDigits(
    new Intl.NumberFormat(resolveNumberLocale(locale), {
      minimumFractionDigits: fractionDigits,
      maximumFractionDigits: fractionDigits,
    }).format(value),
  )
  return `${normalized}%`
}

const IEC_UNITS = ['B', 'KiB', 'MiB', 'GiB', 'TiB', 'PiB'] as const
const SI_UNITS = ['B', 'KB', 'MB', 'GB', 'TB', 'PB'] as const

export function formatBytes(
  bytes: number,
  locale: LocaleCode,
  mode: 'iec' | 'si' = 'iec',
  fractionDigits = 1,
): string {
  if (!Number.isFinite(bytes) || bytes <= 0) return '0 B'
  const base = mode === 'iec' ? 1024 : 1000
  const units = mode === 'iec' ? IEC_UNITS : SI_UNITS
  const exponent = Math.min(units.length - 1, Math.floor(Math.log(bytes) / Math.log(base)))
  const scaled = bytes / base ** exponent
  const decimals = exponent === 0 ? 0 : fractionDigits
  const unit = units[exponent] ?? 'B'
  return `${formatNumber(scaled, locale, { maximumFractionDigits: decimals, minimumFractionDigits: decimals })} ${unit}`
}

export function formatRate(bytesPerSec: number, locale: LocaleCode, mode: 'iec' | 'si' = 'iec'): string {
  return `${formatBytes(bytesPerSec, locale, mode, 1)}/s`
}

export function formatDuration(totalSeconds: number, locale: LocaleCode): string {
  if (!Number.isFinite(totalSeconds) || totalSeconds < 0) return locale === 'ar' ? '0 ث' : '0s'
  const rounded = Math.floor(totalSeconds)
  const days = Math.floor(rounded / 86_400)
  const hours = Math.floor((rounded % 86_400) / 3600)
  const minutes = Math.floor((rounded % 3600) / 60)
  const seconds = rounded % 60

  if (locale === 'ar') {
    const parts: string[] = []
    if (days > 0) parts.push(`${days} ي`)
    if (hours > 0) parts.push(`${hours} س`)
    if (minutes > 0) parts.push(`${minutes} د`)
    if (seconds > 0 || parts.length === 0) parts.push(`${seconds} ث`)
    return toAsciiDigits(parts.slice(0, 2).join(' '))
  }

  const parts: string[] = []
  if (days > 0) parts.push(`${days}d`)
  if (hours > 0) parts.push(`${hours}h`)
  if (minutes > 0) parts.push(`${minutes}m`)
  if (seconds > 0 || parts.length === 0) parts.push(`${seconds}s`)
  return parts.slice(0, 2).join(' ')
}

/** Owner format `YYYY-MM-DD HH:mm <zone>` with ASCII digits in every locale. No zone means UTC;
 * `local` is the browser's zone; an unknown zone falls back to UTC. */
export function formatDateTime(
  value: string | number | Date | null | undefined,
  _locale: LocaleCode,
  timeZone?: string | null,
): string {
  if (value === null || value === undefined || value === '') return '—'
  const date = value instanceof Date ? value : new Date(value)
  if (Number.isNaN(date.getTime())) return '—'

  const wanted = !timeZone ? 'UTC' : timeZone === 'local' ? Intl.DateTimeFormat().resolvedOptions().timeZone : timeZone
  const partsIn = (zone: string) =>
    new Intl.DateTimeFormat('en-US-u-nu-latn', {
      year: 'numeric',
      month: '2-digit',
      day: '2-digit',
      hour: '2-digit',
      minute: '2-digit',
      hourCycle: 'h23',
      timeZone: zone,
    }).formatToParts(date)
  let zone = wanted
  let parts: Intl.DateTimeFormatPart[]
  try {
    parts = partsIn(zone)
  } catch {
    zone = 'UTC'
    parts = partsIn(zone)
  }
  const p = Object.fromEntries(parts.map((part) => [part.type, part.value]))
  const label = zone === 'Etc/UTC' ? 'UTC' : zone
  return toAsciiDigits(`${p.year}-${p.month}-${p.day} ${p.hour}:${p.minute} ${label}`)
}

/** Short approval windows need second precision in both languages. */
export function formatDeadline(value: string | Date): string {
  const date = value instanceof Date ? value : new Date(value)
  return Number.isNaN(date.getTime()) ? '—' : date.toISOString().slice(0, 19).replace('T', ' ') + ' UTC'
}

export function formatRelativeTime(value: string | number | Date, locale: LocaleCode): string {
  const date = value instanceof Date ? value : new Date(value)
  if (Number.isNaN(date.getTime())) return '—'
  const diffSec = Math.round((date.getTime() - Date.now()) / 1000)
  const absSec = Math.abs(diffSec)
  const rtf = new Intl.RelativeTimeFormat(resolveDateLocale(locale), { numeric: 'auto' })

  if (absSec < 60) return toAsciiDigits(rtf.format(diffSec, 'second'))
  if (absSec < 3600) return toAsciiDigits(rtf.format(Math.round(diffSec / 60), 'minute'))
  if (absSec < 86_400) return toAsciiDigits(rtf.format(Math.round(diffSec / 3600), 'hour'))
  return toAsciiDigits(rtf.format(Math.round(diffSec / 86_400), 'day'))
}
