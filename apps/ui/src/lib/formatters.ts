import { translate } from './i18n.tsx'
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

/** A quantity with grouped digits. An identifier (UID, port, PID, generation, serial) is not one: print `String(id)`. */
export function formatNumber(value: number | bigint, locale: LocaleCode, options?: Intl.NumberFormatOptions): string {
  if (typeof value === 'number' && !Number.isFinite(value)) return '0'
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

/**
 * In a right-to-left line a Latin unit or zone changes places with the number before it (`KiB 18.0`), so the value
 * is isolated there with U+2066 and U+2069. Text in a left-to-right language stays as it is. An Arabic duration has its
 * units in Arabic: U+2067 keeps `16 ي 23 س` in its order after a Latin name too.
 */
export function isolate(value: string, locale: LocaleCode, mark = '\u2066'): string {
  return locale === 'ar' ? `${mark}${value}\u2069` : value
}

const IEC_UNITS = ['B', 'KiB', 'MiB', 'GiB', 'TiB', 'PiB'] as const
const SI_UNITS = ['B', 'KB', 'MB', 'GB', 'TB', 'PB'] as const

/** The number and its unit stay on one line: the space between them does not break. */
function bytesText(bytes: number, locale: LocaleCode, mode: 'iec' | 'si', fractionDigits: number): string {
  if (!Number.isFinite(bytes) || bytes <= 0) return '0\u00a0B'
  const base = mode === 'iec' ? 1024 : 1000
  const units = mode === 'iec' ? IEC_UNITS : SI_UNITS
  const exponent = Math.min(units.length - 1, Math.floor(Math.log(bytes) / Math.log(base)))
  const scaled = bytes / base ** exponent
  const decimals = exponent === 0 ? 0 : fractionDigits
  const unit = units[exponent] ?? 'B'
  return `${formatNumber(scaled, locale, { maximumFractionDigits: decimals, minimumFractionDigits: decimals })}\u00a0${unit}`
}

export function formatBytes(
  bytes: number,
  locale: LocaleCode,
  mode: 'iec' | 'si' = 'iec',
  fractionDigits = 1,
): string {
  return isolate(bytesText(bytes, locale, mode, fractionDigits), locale)
}

/** A size that is set in MiB, exactly as it is set: `formatBytes` rounds. */
export function formatMib(mib: number, locale: LocaleCode): string {
  return isolate(`${formatNumber(mib, locale)}\u00a0MiB`, locale)
}

/**
 * How full a file system is, as `df` and the disk alerts count it: used of what programs may use.
 * The blocks kept for root are left out, so `usedBytes / totalBytes` is always a little lower.
 */
export function diskUsedPercent(disk: { readonly usedBytes: number; readonly availableBytes: number }): number | null {
  const usable = disk.usedBytes + disk.availableBytes
  return usable > 0 ? (disk.usedBytes / usable) * 100 : null
}

/** The space only root may fill: what is neither used nor available. */
export function diskReservedBytes(disk: { readonly totalBytes: number; readonly usedBytes: number; readonly availableBytes: number }): number {
  return Math.max(0, disk.totalBytes - disk.usedBytes - disk.availableBytes)
}

export function formatRate(bytesPerSec: number, locale: LocaleCode, mode: 'iec' | 'si' = 'iec'): string {
  return isolate(`${bytesText(bytesPerSec, locale, mode, 1)}/s`, locale)
}

export function formatDuration(totalSeconds: number, locale: LocaleCode): string {
  const rounded = Number.isFinite(totalSeconds) && totalSeconds > 0 ? Math.floor(totalSeconds) : 0
  const units = [
    ['days', Math.floor(rounded / 86_400)],
    ['hours', Math.floor((rounded % 86_400) / 3600)],
    ['minutes', Math.floor((rounded % 3600) / 60)],
    ['seconds', rounded % 60],
  ] as const
  const shown = units.filter(([unit, count]) => count > 0 || (unit === 'seconds' && rounded === 0))
  return isolate(shown.slice(0, 2).map(([unit, count]) => translate(locale, `common.duration.${unit}`, { count })).join(' '), locale, '\u2067')
}

/** Owner format `YYYY-MM-DD HH:mm <zone>` with ASCII digits in every locale. No zone means UTC;
 * `local` is the browser's zone; an unknown zone falls back to UTC. */
export function formatDateTime(
  value: string | number | Date | null | undefined,
  locale: LocaleCode,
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
  return isolate(toAsciiDigits(`${p.year}-${p.month}-${p.day} ${p.hour}:${p.minute} ${label}`), locale)
}

/** Short approval windows need second precision in both languages. */
export function formatDeadline(value: string | Date, locale: LocaleCode): string {
  const date = value instanceof Date ? value : new Date(value)
  return Number.isNaN(date.getTime()) ? '—' : isolate(date.toISOString().slice(0, 19).replace('T', ' ') + ' UTC', locale)
}
