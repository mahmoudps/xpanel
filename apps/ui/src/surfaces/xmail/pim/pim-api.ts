import { apiDelete, apiGet, apiPatch, apiPost, apiPut } from '../../../lib/api-client.ts'
import { toAsciiDigits } from '../../../lib/formatters.ts'

export interface PimCalendarShare {
  readonly principal: string
  readonly permission: 'read' | 'read-write'
  readonly sharedAt: string
  readonly effective?: boolean
}

export interface PimCalendarEvent {
  readonly id: string
  readonly uid: string
  readonly summary: string
  readonly description: string
  readonly location: string
  readonly dtstart: string
  readonly dtend: string
  readonly timezone: string
}

export interface PimCalendar {
  readonly id: string
  readonly owner: string
  readonly name: string
  readonly color: string
  readonly timezone: string
  readonly revision: string
  readonly storedBytes: number
  readonly canWrite: boolean
  readonly canManage: boolean
  readonly createdAt: string
  readonly events: readonly PimCalendarEvent[]
  readonly shares: readonly PimCalendarShare[]
}

export interface PimCalendarWorkspace {
  readonly context?: { readonly mailbox: string }
  readonly calendars: readonly PimCalendar[]
  readonly revision: string
  readonly limits: {
    readonly calendars: number
    readonly events: number
    readonly shares: number
    readonly icsBytes: number
    readonly calendarBytes: number
  }
}

export interface PimContact {
  readonly id: string
  readonly owner: string
  readonly fullName: string
  readonly email: string
  readonly phone: string
  readonly organization: string
  readonly title: string
  readonly groups: readonly string[]
  readonly shares: readonly {
    readonly principal: string
    readonly permission: 'read' | 'read-write'
    readonly sharedAt: string
  }[]
  readonly vcard: string
  readonly createdAt: string
  readonly revision: string
}

export interface PimContactGroup {
  readonly name: string
  readonly contactIds: readonly string[]
  readonly revision: string
}

export interface PimContactGroupsSnapshot {
  readonly context: { readonly mailbox: string }
  readonly groups: readonly PimContactGroup[]
  readonly revision: string
  readonly capacity: {
    readonly ownedContacts: number
    readonly maxContacts: number
    readonly groups: number
    readonly maxGroups: number
    readonly maxGroupsPerContact: number
  }
}

export interface PimDavConfig {
  readonly mailbox: string
  readonly port: number
  readonly kind: 'main' | 'mailbox'
  readonly login: string
  readonly server: string | null
  readonly principal: string | null
  readonly calendar: string | null
  readonly addressBook: string | null
  readonly profile: string | null
  readonly authentication: 'basic-over-tls'
  readonly discovery: 'srv-and-well-known'
}

export type RecurrenceRule = 'none' | 'daily' | 'weekly' | 'monthly' | 'yearly'
export type ReminderLead = 'none' | '5m' | '15m' | '30m' | '1h' | '1d'

export interface ParsedEventNotes {
  readonly notes: string
  readonly recurrence: RecurrenceRule
  readonly attendees: readonly string[]
  readonly reminder: ReminderLead
}

export interface CalendarColorPreset {
  readonly id: 'jade' | 'blue' | 'green' | 'amber' | 'red' | 'slate'
  readonly oklch: string
  readonly badgeClass: string
  readonly dotClass: string
}

export const CALENDAR_COLOR_PRESETS: readonly CalendarColorPreset[] = [
  { id: 'jade', oklch: 'oklch(0.50 0.12 175)', badgeClass: 'bg-accent-soft text-accent border-accent-line', dotClass: 'bg-accent' },
  { id: 'blue', oklch: 'oklch(0.55 0.16 255)', badgeClass: 'bg-info-soft text-info border-info-line', dotClass: 'bg-info' },
  { id: 'green', oklch: 'oklch(0.52 0.14 155)', badgeClass: 'bg-ok-soft text-ok border-ok-line', dotClass: 'bg-ok' },
  { id: 'amber', oklch: 'oklch(0.62 0.15 70)', badgeClass: 'bg-warn-soft text-warn border-warn-line', dotClass: 'bg-warn' },
  { id: 'red', oklch: 'oklch(0.55 0.18 25)', badgeClass: 'bg-bad-soft text-bad border-bad-line', dotClass: 'bg-bad' },
  { id: 'slate', oklch: 'oklch(0.52 0.03 250)', badgeClass: 'bg-subtle text-text-2 border-line', dotClass: 'bg-text-2' },
]

export function resolveCalendarColorPreset(color: string): CalendarColorPreset {
  const normalized = color.trim().toLowerCase()
  const exact = CALENDAR_COLOR_PRESETS.find(preset => preset.oklch.toLowerCase() === normalized)
  if (exact) return exact

  const oklchMatch = /^oklch\(\s*[\d.]+\s+([\d.]+)\s+([\d.]+)\s*\)$/.exec(normalized)
  if (oklchMatch) {
    const chroma = Number(oklchMatch[1])
    const hue = Number(oklchMatch[2])
    if (chroma < 0.05) return CALENDAR_COLOR_PRESETS[5]!
    if (hue < 45 || hue >= 330) return CALENDAR_COLOR_PRESETS[4]!
    if (hue < 105) return CALENDAR_COLOR_PRESETS[3]!
    if (hue < 165) return CALENDAR_COLOR_PRESETS[2]!
    if (hue < 210) return CALENDAR_COLOR_PRESETS[0]!
    return CALENDAR_COLOR_PRESETS[1]!
  }

  let hash = 0
  for (let i = 0; i < normalized.length; i++) {
    hash = (hash * 31 + normalized.charCodeAt(i)) >>> 0
  }
  return CALENDAR_COLOR_PRESETS[hash % CALENDAR_COLOR_PRESETS.length]!
}

export const COMMON_TIMEZONES: readonly string[] = [
  'UTC',
  'Asia/Hebron',
  'Asia/Gaza',
  'Asia/Jerusalem',
  'Asia/Riyadh',
  'Asia/Dubai',
  'Asia/Amman',
  'Africa/Cairo',
  'Europe/London',
  'Europe/Paris',
  'Europe/Berlin',
  'America/New_York',
  'America/Chicago',
  'America/Los_Angeles',
]

const RECURRENCE_RE = /^\[Repeat:\s*(daily|weekly|monthly|yearly)\]$/i
const ATTENDEES_RE = /^\[Attendees:\s*(.+)\]$/i
const REMINDER_RE = /^\[Reminder:\s*(5m|15m|30m|1h|1d)\]$/i

export function parseEventNotes(rawDescription: string): ParsedEventNotes {
  const lines = rawDescription.replace(/\r\n|\r/g, '\n').split('\n')
  let recurrence: RecurrenceRule = 'none'
  let attendees: string[] = []
  let reminder: ReminderLead = 'none'
  const kept: string[] = []

  for (const line of lines) {
    const trimmed = line.trim()
    const rec = RECURRENCE_RE.exec(trimmed)
    if (rec) {
      recurrence = rec[1]!.toLowerCase() as RecurrenceRule
      continue
    }
    const att = ATTENDEES_RE.exec(trimmed)
    if (att) {
      attendees = att[1]!
        .split(',')
        .map(item => item.trim().toLowerCase())
        .filter(Boolean)
      continue
    }
    const rem = REMINDER_RE.exec(trimmed)
    if (rem) {
      reminder = rem[1]!.toLowerCase() as ReminderLead
      continue
    }
    kept.push(line)
  }

  while (kept.length > 0 && kept[kept.length - 1]!.trim() === '') {
    kept.pop()
  }

  return {
    notes: kept.join('\n'),
    recurrence,
    attendees,
    reminder,
  }
}

export function composeEventDescription(input: {
  readonly notes: string
  readonly recurrence: RecurrenceRule
  readonly attendees: readonly string[]
  readonly reminder: ReminderLead
}): string {
  const cleanNotes = input.notes.replace(/\r\n|\r/g, '\n').trim()
  const metaLines: string[] = []
  if (input.recurrence !== 'none') {
    metaLines.push(`[Repeat: ${input.recurrence}]`)
  }
  if (input.attendees.length > 0) {
    metaLines.push(`[Attendees: ${input.attendees.join(', ')}]`)
  }
  if (input.reminder !== 'none') {
    metaLines.push(`[Reminder: ${input.reminder}]`)
  }
  if (metaLines.length === 0) return cleanNotes
  if (!cleanNotes) return metaLines.join('\n')
  return `${cleanNotes}\n\n${metaLines.join('\n')}`
}

// ------------------------------------------------------------------ Date/Time Helpers (ASCII 0-9, UTC day numbers)

export function dayNumberFromYmd(value: string): number {
  const match = /^(\d{4})(\d{2})(\d{2})/.exec(value)
  if (!match) return NaN
  const year = Number(match[1])
  const month = Number(match[2])
  const day = Number(match[3])
  const d = new Date(0)
  d.setUTCFullYear(year, month - 1, day)
  if (year < 1 || d.getUTCFullYear() !== year || d.getUTCMonth() !== month - 1 || d.getUTCDate() !== day) {
    return NaN
  }
  return Math.floor(d.getTime() / 86_400_000)
}

export function ymdFromDayNumber(day: number): string {
  const d = new Date(day * 86_400_000)
  const y = String(d.getUTCFullYear()).padStart(4, '0')
  const m = String(d.getUTCMonth() + 1).padStart(2, '0')
  const dd = String(d.getUTCDate()).padStart(2, '0')
  return `${y}${m}${dd}`
}

export function isoDateFromDayNumber(day: number): string {
  const ymd = ymdFromDayNumber(day)
  return `${ymd.slice(0, 4)}-${ymd.slice(4, 6)}-${ymd.slice(6, 8)}`
}

export function dateFromDayNumber(day: number): Date {
  return new Date(day * 86_400_000)
}

/** ISO weekday: 0 = Monday .. 6 = Sunday */
export function weekdayFromDayNumber(day: number): number {
  return (((day + 3) % 7) + 7) % 7
}

export function todayDayNumber(): number {
  const now = new Date()
  const d = new Date(Date.UTC(now.getFullYear(), now.getMonth(), now.getDate()))
  return Math.floor(d.getTime() / 86_400_000)
}

export function shiftMonthDayNumber(anchor: number, deltaMonths: number): number {
  const ymd = ymdFromDayNumber(anchor)
  const totalMonths = Number(ymd.slice(0, 4)) * 12 + (Number(ymd.slice(4, 6)) - 1) + deltaMonths
  const year = Math.floor(totalMonths / 12)
  const month = totalMonths - year * 12
  const lastDay = new Date(Date.UTC(year, month + 1, 0)).getUTCDate()
  const targetDay = Math.min(Number(ymd.slice(6, 8)), lastDay)
  return Math.floor(Date.UTC(year, month, targetDay) / 86_400_000)
}

export function monthGridRange(anchorDay: number): { readonly first: number; readonly last: number } {
  const ymd = ymdFromDayNumber(anchorDay)
  const monthStart = dayNumberFromYmd(`${ymd.slice(0, 6)}01`)
  const monthEnd = shiftMonthDayNumber(monthStart, 1) - 1
  return {
    first: monthStart - weekdayFromDayNumber(monthStart),
    last: monthEnd + (6 - weekdayFromDayNumber(monthEnd)),
  }
}

export function weekRange(anchorDay: number): { readonly first: number; readonly last: number } {
  const first = anchorDay - weekdayFromDayNumber(anchorDay)
  return { first, last: first + 6 }
}

const tzCache = new Map<string, Intl.DateTimeFormat>()

function zoneParts(instantMs: number, zone: string): { readonly day: number; readonly minutes: number } {
  let fmt = tzCache.get(zone)
  if (!fmt) {
    fmt = new Intl.DateTimeFormat('en-US-u-ca-gregory-nu-latn', {
      timeZone: zone,
      year: 'numeric',
      month: '2-digit',
      day: '2-digit',
      hour: '2-digit',
      minute: '2-digit',
      second: '2-digit',
      hourCycle: 'h23',
    })
    tzCache.set(zone, fmt)
  }
  const map: Record<string, string> = {}
  for (const part of fmt.formatToParts(instantMs)) {
    map[part.type] = part.value
  }
  const y = toAsciiDigits(map.year ?? '1970').padStart(4, '0')
  const m = toAsciiDigits(map.month ?? '01')
  const d = toAsciiDigits(map.day ?? '01')
  const hh = Number(toAsciiDigits(map.hour ?? '0'))
  const mm = Number(toAsciiDigits(map.minute ?? '0'))
  return {
    day: dayNumberFromYmd(`${y}${m}${d}`),
    minutes: hh * 60 + mm,
  }
}

function parseIcalInstant(stamp: string, zone: string): number {
  const match = /^(\d{8})T(\d{2})(\d{2})(\d{2})(Z?)$/.exec(stamp)
  if (!match) return NaN
  const day = dayNumberFromYmd(match[1]!)
  if (Number.isNaN(day)) return NaN
  const hh = Number(match[2])
  const mm = Number(match[3])
  const ss = Number(match[4])
  const desired = day * 86_400_000 + ((hh * 60 + mm) * 60 + ss) * 1000
  if (match[5] === 'Z' || zone === 'UTC') return desired
  try {
    const wall = (ms: number): number => {
      const p = zoneParts(ms, zone)
      return p.day * 86_400_000 + p.minutes * 60_000
    }
    const offsets = new Set<number>()
    for (let h = -36; h <= 36; h += 6) {
      offsets.add(wall(desired + h * 3_600_000) - desired - h * 3_600_000)
    }
    const candidates = [...offsets]
      .map(off => desired - off)
      .filter(ms => Math.abs(wall(ms) - desired) < 60_000)
    return candidates.length > 0 ? Math.min(...candidates) : desired
  } catch {
    return desired
  }
}

export interface EventPlacement {
  readonly allDay: boolean
  readonly startDay: number
  readonly endDay: number
  readonly startMinutes: number
  readonly endMinutes: number
}

export function resolveEventPlacement(event: PimCalendarEvent, viewerZone: string): EventPlacement | null {
  if (event.dtstart.length !== event.dtend.length) return null
  if (event.dtstart.length === 8) {
    const startDay = dayNumberFromYmd(event.dtstart)
    const rawEndDay = dayNumberFromYmd(event.dtend)
    if (Number.isNaN(startDay) || Number.isNaN(rawEndDay) || rawEndDay < startDay) return null
    const endDay = rawEndDay > startDay ? rawEndDay - 1 : startDay
    return { allDay: true, startDay, endDay, startMinutes: 0, endMinutes: 1440 }
  }
  const startMs = parseIcalInstant(event.dtstart, event.timezone)
  const endMs = parseIcalInstant(event.dtend, event.timezone)
  if (Number.isNaN(startMs) || Number.isNaN(endMs) || endMs < startMs) return null
  try {
    const from = zoneParts(startMs, viewerZone)
    const to = zoneParts(endMs, viewerZone)
    const endsAtMidnight = to.day > from.day && to.minutes === 0
    return {
      allDay: false,
      startDay: from.day,
      endDay: endsAtMidnight ? to.day - 1 : to.day,
      startMinutes: from.minutes,
      endMinutes: endsAtMidnight ? 1440 : to.minutes,
    }
  } catch {
    const from = zoneParts(startMs, 'UTC')
    const to = zoneParts(endMs, 'UTC')
    return {
      allDay: false,
      startDay: from.day,
      endDay: to.day,
      startMinutes: from.minutes,
      endMinutes: to.minutes,
    }
  }
}

export interface CalendarOccurrence {
  readonly key: string
  readonly calendar: PimCalendar
  readonly event: PimCalendarEvent
  readonly parsed: ParsedEventNotes
  readonly placement: EventPlacement
  readonly isRecurrenceInstance: boolean
}

export function expandEventsForRange(
  calendars: readonly PimCalendar[],
  rangeFirst: number,
  rangeLast: number,
  viewerZone: string,
): CalendarOccurrence[] {
  const occurrences: CalendarOccurrence[] = []
  for (const calendar of calendars) {
    for (const event of calendar.events) {
      const base = resolveEventPlacement(event, viewerZone)
      if (!base) continue
      const parsed = parseEventNotes(event.description)
      const spanDays = base.endDay - base.startDay

      if (parsed.recurrence === 'none') {
        if (base.endDay >= rangeFirst && base.startDay <= rangeLast) {
          occurrences.push({
            key: `${calendar.id}:${event.id}:0`,
            calendar,
            event,
            parsed,
            placement: base,
            isRecurrenceInstance: false,
          })
        }
        continue
      }

      // Bounded occurrence expansion within [rangeFirst, rangeLast] (max 120 steps).
      let currentStart = base.startDay
      const baseYmd = ymdFromDayNumber(base.startDay)
      const baseYear = Number(baseYmd.slice(0, 4))
      const baseMonth = Number(baseYmd.slice(4, 6)) - 1
      const baseDom = Number(baseYmd.slice(6, 8))

      for (let step = 0; step < 120; step++) {
        if (step > 0) {
          if (parsed.recurrence === 'daily') {
            currentStart = base.startDay + step
          } else if (parsed.recurrence === 'weekly') {
            currentStart = base.startDay + step * 7
          } else if (parsed.recurrence === 'monthly') {
            const totalMonths = baseYear * 12 + baseMonth + step
            const y = Math.floor(totalMonths / 12)
            const m = totalMonths - y * 12
            const lastDom = new Date(Date.UTC(y, m + 1, 0)).getUTCDate()
            currentStart = Math.floor(Date.UTC(y, m, Math.min(baseDom, lastDom)) / 86_400_000)
          } else {
            const y = baseYear + step
            const lastDom = new Date(Date.UTC(y, baseMonth + 1, 0)).getUTCDate()
            currentStart = Math.floor(Date.UTC(y, baseMonth, Math.min(baseDom, lastDom)) / 86_400_000)
          }
        }
        if (currentStart > rangeLast) break
        const currentEnd = currentStart + spanDays
        if (currentEnd >= rangeFirst) {
          occurrences.push({
            key: `${calendar.id}:${event.id}:${step}`,
            calendar,
            event,
            parsed,
            placement: {
              ...base,
              startDay: currentStart,
              endDay: currentEnd,
            },
            isRecurrenceInstance: step > 0,
          })
        }
      }
    }
  }

  return occurrences.sort((a, b) => {
    if (a.placement.startDay !== b.placement.startDay) return a.placement.startDay - b.placement.startDay
    if (a.placement.allDay !== b.placement.allDay) return a.placement.allDay ? -1 : 1
    if (a.placement.startMinutes !== b.placement.startMinutes) return a.placement.startMinutes - b.placement.startMinutes
    return a.event.summary.localeCompare(b.event.summary)
  })
}

export function eventToFormInputs(event: PimCalendarEvent): {
  readonly allDay: boolean
  readonly startDate: string
  readonly startTime: string
  readonly endDate: string
  readonly endTime: string
} {
  if (event.dtstart.length === 8) {
    const startDay = dayNumberFromYmd(event.dtstart)
    const rawEnd = dayNumberFromYmd(event.dtend)
    const inclusiveEnd = rawEnd > startDay ? rawEnd - 1 : startDay
    return {
      allDay: true,
      startDate: Number.isNaN(startDay) ? isoDateFromDayNumber(todayDayNumber()) : isoDateFromDayNumber(startDay),
      startTime: '09:00',
      endDate: Number.isNaN(inclusiveEnd) ? isoDateFromDayNumber(todayDayNumber()) : isoDateFromDayNumber(inclusiveEnd),
      endTime: '10:00',
    }
  }
  const s = /^(\d{4})(\d{2})(\d{2})T(\d{2})(\d{2})/.exec(event.dtstart)
  const e = /^(\d{4})(\d{2})(\d{2})T(\d{2})(\d{2})/.exec(event.dtend)
  const today = isoDateFromDayNumber(todayDayNumber())
  return {
    allDay: false,
    startDate: s ? `${s[1]}-${s[2]}-${s[3]}` : today,
    startTime: s ? `${s[4]}:${s[5]}` : '09:00',
    endDate: e ? `${e[1]}-${e[2]}-${e[3]}` : today,
    endTime: e ? `${e[4]}:${e[5]}` : '10:00',
  }
}

export function formInputsToIcalDates(input: {
  readonly allDay: boolean
  readonly startDate: string
  readonly startTime: string
  readonly endDate: string
  readonly endTime: string
  readonly timezone: string
}): { readonly dtstart: string; readonly dtend: string } | null {
  const sDate = input.startDate.replaceAll('-', '')
  const eDate = (input.endDate || input.startDate).replaceAll('-', '')
  if (!/^\d{8}$/.test(sDate) || !/^\d{8}$/.test(eDate)) return null
  if (input.allDay) {
    const startDay = dayNumberFromYmd(sDate)
    const endDay = dayNumberFromYmd(eDate)
    if (Number.isNaN(startDay) || Number.isNaN(endDay) || endDay < startDay) return null
    // RFC 5545 VALUE=DATE uses exclusive DTEND.
    return {
      dtstart: sDate,
      dtend: ymdFromDayNumber(endDay + 1),
    }
  }
  const sTime = (input.startTime || '09:00').replaceAll(':', '').slice(0, 4).padEnd(4, '0')
  const eTime = (input.endTime || '10:00').replaceAll(':', '').slice(0, 4).padEnd(4, '0')
  if (!/^\d{4}$/.test(sTime) || !/^\d{4}$/.test(eTime)) return null
  const suffix = input.timezone === 'UTC' ? 'Z' : ''
  const dtstart = `${sDate}T${sTime}00${suffix}`
  const dtend = `${eDate}T${eTime}00${suffix}`
  if (dtend < dtstart) return null
  return { dtstart, dtend }
}

export function resolveViewerTimezone(): string {
  try {
    return Intl.DateTimeFormat().resolvedOptions().timeZone || 'UTC'
  } catch {
    return 'UTC'
  }
}

export function downloadTextFile(filename: string, content: string, mimeType: string): void {
  const blob = new Blob([content], { type: mimeType })
  const url = URL.createObjectURL(blob)
  const link = document.createElement('a')
  link.href = url
  link.download = filename
  link.rel = 'noopener'
  document.body.append(link)
  link.click()
  link.remove()
  window.setTimeout(() => URL.revokeObjectURL(url), 1000)
}

// ------------------------------------------------------------------ API Calls

function normalizeCalendar(raw: PimCalendar): PimCalendar {
  return {
    ...raw,
    events: Array.isArray(raw.events) ? raw.events : [],
    shares: Array.isArray(raw.shares) ? raw.shares : [],
    canWrite: raw.canWrite ?? true,
    canManage: raw.canManage ?? true,
    storedBytes: raw.storedBytes ?? 0,
    revision: raw.revision ?? '',
  }
}

export async function fetchCalendarsWorkspace(): Promise<PimCalendarWorkspace> {
  const data = await apiGet<PimCalendarWorkspace>('/api/webmail/calendars')
  return {
    ...data,
    calendars: (data.calendars ?? []).map(normalizeCalendar),
    revision: data.revision ?? '',
    limits: data.limits ?? {
      calendars: 25,
      events: 10000,
      shares: 100,
      icsBytes: 262144,
      calendarBytes: 6291456,
    },
  }
}

export async function createCalendar(payload: {
  readonly name: string
  readonly color: string
  readonly timezone: string
  readonly expectedRevision?: string
}): Promise<PimCalendar> {
  const body = {
    name: payload.name,
    color: payload.color,
    timezone: payload.timezone,
    ...(payload.expectedRevision ? { expectedRevision: payload.expectedRevision } : {}),
  }
  const res = await apiPost<{ readonly calendar: PimCalendar }>('/api/webmail/calendars', body)
  return normalizeCalendar(res.calendar)
}

export async function updateCalendar(
  calendarId: string,
  payload: {
    readonly name?: string
    readonly color?: string
    readonly timezone?: string
    readonly expectedRevision?: string
  },
): Promise<PimCalendar> {
  const res = await apiPatch<{ readonly calendar: PimCalendar }>(
    `/api/webmail/calendars/${encodeURIComponent(calendarId)}`,
    payload,
  )
  return normalizeCalendar(res.calendar)
}

export async function deleteCalendar(calendarId: string, expectedRevision?: string): Promise<void> {
  await apiDelete(
    `/api/webmail/calendars/${encodeURIComponent(calendarId)}`,
    expectedRevision ? { expectedRevision } : {},
  )
}

export async function createCalendarEvent(
  calendarId: string,
  payload: {
    readonly summary: string
    readonly description: string
    readonly location: string
    readonly dtstart: string
    readonly dtend: string
    readonly timezone: string
    readonly expectedRevision: string
  },
): Promise<{ readonly calendar: PimCalendar; readonly event: PimCalendarEvent }> {
  const res = await apiPost<{ readonly calendar: PimCalendar; readonly event: PimCalendarEvent }>(
    `/api/webmail/calendars/${encodeURIComponent(calendarId)}/events`,
    payload,
  )
  return { calendar: normalizeCalendar(res.calendar), event: res.event }
}

export async function updateCalendarEvent(
  calendarId: string,
  eventId: string,
  payload: {
    readonly summary: string
    readonly description: string
    readonly location: string
    readonly dtstart: string
    readonly dtend: string
    readonly timezone: string
    readonly expectedRevision: string
  },
): Promise<{ readonly calendar: PimCalendar; readonly event: PimCalendarEvent }> {
  const res = await apiPatch<{ readonly calendar: PimCalendar; readonly event: PimCalendarEvent }>(
    `/api/webmail/calendars/${encodeURIComponent(calendarId)}/events/${encodeURIComponent(eventId)}`,
    payload,
  )
  return { calendar: normalizeCalendar(res.calendar), event: res.event }
}

export async function deleteCalendarEvent(
  calendarId: string,
  eventId: string,
  expectedRevision: string,
): Promise<PimCalendar> {
  const res = await apiDelete<{ readonly calendar: PimCalendar }>(
    `/api/webmail/calendars/${encodeURIComponent(calendarId)}/events/${encodeURIComponent(eventId)}`,
    { expectedRevision },
  )
  return normalizeCalendar(res.calendar)
}

export async function shareCalendar(
  calendarId: string,
  payload: {
    readonly principal: string
    readonly permission: 'read' | 'read-write'
    readonly expectedRevision?: string
  },
): Promise<PimCalendar> {
  const res = await apiPost<{ readonly calendar: PimCalendar }>(
    `/api/webmail/calendars/${encodeURIComponent(calendarId)}/share`,
    payload,
  )
  return normalizeCalendar(res.calendar)
}

export async function revokeCalendarShare(
  calendarId: string,
  payload: { readonly principal: string; readonly expectedRevision?: string },
): Promise<PimCalendar> {
  const res = await apiDelete<{ readonly calendar: PimCalendar }>(
    `/api/webmail/calendars/${encodeURIComponent(calendarId)}/share`,
    payload,
  )
  return normalizeCalendar(res.calendar)
}

export async function exportCalendarIcs(calendarId: string): Promise<{
  readonly calendarId: string
  readonly ics: string
  readonly eventsCount: number
}> {
  return apiGet(`/api/webmail/calendars/${encodeURIComponent(calendarId)}/export`)
}

export async function importCalendarIcs(
  calendarId: string,
  payload: { readonly ics: string; readonly expectedRevision?: string },
): Promise<{ readonly calendar: PimCalendar; readonly importedCount: number }> {
  const res = await apiPost<{ readonly calendar: PimCalendar; readonly importedCount: number }>(
    `/api/webmail/calendars/${encodeURIComponent(calendarId)}/import`,
    payload,
  )
  return { calendar: normalizeCalendar(res.calendar), importedCount: res.importedCount }
}

export async function fetchContacts(): Promise<{
  readonly mailbox: string | null
  readonly contacts: readonly PimContact[]
}> {
  const res = await apiGet<{
    readonly context?: { readonly mailbox: string }
    readonly contacts: readonly PimContact[]
  }>('/api/webmail/contacts')
  return {
    mailbox: res.context?.mailbox ?? null,
    contacts: (res.contacts ?? []).map(contact => ({
      ...contact,
      groups: Array.isArray(contact.groups) ? contact.groups : [],
      shares: Array.isArray(contact.shares) ? contact.shares : [],
    })),
  }
}

export async function shareContact(
  contactId: string,
  payload: {
    readonly principal: string
    readonly permission: 'read' | 'read-write'
    readonly expectedRevision: string
  },
): Promise<PimContact> {
  const res = await apiPost<{ readonly contact: PimContact }>(
    `/api/webmail/contacts/${encodeURIComponent(contactId)}/share`,
    payload,
  )
  return res.contact
}

export async function revokeContactShare(
  contactId: string,
  payload: { readonly principal: string; readonly expectedRevision: string },
): Promise<PimContact> {
  const res = await apiDelete<{ readonly contact: PimContact }>(
    `/api/webmail/contacts/${encodeURIComponent(contactId)}/share`,
    payload,
  )
  return res.contact
}

export async function fetchContactGroups(): Promise<PimContactGroupsSnapshot> {
  return apiGet<PimContactGroupsSnapshot>('/api/webmail/contact-groups')
}

export async function createContact(fields: {
  readonly fullName: string
  readonly email: string
  readonly phone: string
  readonly organization: string
  readonly title: string
}): Promise<PimContact> {
  const res = await apiPost<{ readonly contact: PimContact }>('/api/webmail/contacts', fields)
  return res.contact
}

export async function updateContact(
  contactId: string,
  fields: {
    readonly fullName: string
    readonly email: string
    readonly phone: string
    readonly organization: string
    readonly title: string
    readonly expectedRevision: string
  },
): Promise<PimContact> {
  const res = await apiPatch<{ readonly contact: PimContact }>(
    `/api/webmail/contacts/${encodeURIComponent(contactId)}`,
    fields,
  )
  return res.contact
}

export async function deleteContact(contactId: string, expectedRevision: string): Promise<void> {
  await apiDelete(`/api/webmail/contacts/${encodeURIComponent(contactId)}`, { expectedRevision })
}

export async function setContactGroups(
  contactId: string,
  groups: readonly string[],
  expectedRevision: string,
): Promise<PimContact> {
  const res = await apiPut<{ readonly contact: PimContact }>(
    `/api/webmail/contacts/${encodeURIComponent(contactId)}/groups`,
    { groups: [...groups], expectedRevision },
  )
  return res.contact
}

export async function createContactGroup(
  name: string,
  contactIds: readonly string[],
  expectedRevision: string,
): Promise<PimContactGroupsSnapshot> {
  return apiPost<PimContactGroupsSnapshot>('/api/webmail/contact-groups', {
    name,
    contactIds: [...contactIds],
    expectedRevision,
  })
}

export async function updateContactGroup(
  currentName: string,
  nextName: string,
  contactIds: readonly string[],
  expectedRevision: string,
): Promise<PimContactGroupsSnapshot> {
  return apiPatch<PimContactGroupsSnapshot>(
    `/api/webmail/contact-groups/${encodeURIComponent(currentName)}`,
    {
      name: nextName,
      contactIds: [...contactIds],
      expectedRevision,
    },
  )
}

export async function deleteContactGroup(groupName: string, expectedRevision: string): Promise<void> {
  await apiDelete(`/api/webmail/contact-groups/${encodeURIComponent(groupName)}`, { expectedRevision })
}

export async function exportAllContactsVcard(): Promise<{ readonly vcard: string; readonly count: number }> {
  return apiGet('/api/webmail/contacts/export')
}

export async function exportContactVcard(contactId: string): Promise<{ readonly contactId: string; readonly vcard: string }> {
  return apiGet(`/api/webmail/contacts/${encodeURIComponent(contactId)}/export`)
}

export async function importContactsVcard(vcard: string): Promise<{ readonly contacts: readonly PimContact[]; readonly importedCount: number }> {
  return apiPost('/api/webmail/contacts/import', { vcard })
}

export async function fetchWebmailDavConfig(): Promise<PimDavConfig> {
  return apiGet<PimDavConfig>('/api/webmail/dav-config')
}
