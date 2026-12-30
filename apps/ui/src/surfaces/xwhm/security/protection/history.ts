import { useCallback, useState } from 'react'
import { useSearchParams } from 'react-router'
import { apiGet } from '../../../../lib/api-client.ts'
import { useAuth } from '../../../../lib/auth-context.tsx'
import { useLiveResource } from '../../../../lib/live-resource.ts'

/** The longest the server keeps the history, in hours. */
export const KEPT_HOURS = 720
export const RANGES = [24, 168, KEPT_HOURS] as const

export interface Counted { readonly value: string; readonly hits: number }

export interface HistoryColumn {
  /** The start of its first hour. */
  readonly at: string
  readonly hours: number
  readonly values: Readonly<Record<string, number>>
}

export interface Refusal {
  readonly gate: string
  readonly address: string
  readonly port: number
  readonly protocol: string
  readonly country?: string
  readonly hits: number
}

export interface WafHit {
  readonly site: string
  readonly path: string
  readonly method: string
  readonly address: string
  readonly country?: string
  readonly rule: number
  /** The part of the request the rule matched, as in `ARGS:text`. */
  readonly field?: string
  readonly message: string
  readonly kind: string
  readonly stopped: boolean
  readonly hits: number
  readonly last: string
}

/** What one site met: its attacks, how many in each column, and the most common kind. */
export interface SiteHits {
  readonly site: string
  readonly hits: number
  readonly kind: string
  readonly columns: readonly number[]
}

export interface History {
  readonly hours: number
  readonly columns: readonly HistoryColumn[]
  readonly totals: Readonly<Record<string, number>>
  readonly top: Readonly<Record<string, readonly Counted[]>>
  readonly refusals: readonly Refusal[]
  readonly waf: readonly WafHit[]
  readonly sites: readonly SiteHits[]
}

/** The time looked at: so many hours, ended so many hours ago. */
export interface Span { readonly hours: number; readonly ago: number }

export interface Filter { readonly field: string; readonly value: string; readonly not: boolean }

export interface View { readonly name: string; readonly filters: readonly Filter[] }

export function historyUrl({ hours, ago }: Span, filters: readonly Filter[] = []): string {
  const query = new URLSearchParams({ hours: String(hours) })
  if (ago > 0) query.set('ago', String(ago))
  for (const { field, value, not } of filters) if (!not) query.set(field, value)
  const without = filters.filter(filter => filter.not).map(filter => `${filter.field}:${filter.value}`)
  if (without.length > 0) query.set('without', without.join('\n'))
  return `/api/firewall/history?${query}`
}

export const readHistory = (span: Span, filters: readonly Filter[], signal: AbortSignal) =>
  apiGet<History>(historyUrl(span, filters), { signal })

/** The same time, one period earlier; null when the server no longer keeps it. */
export const before = ({ hours, ago }: Span): Span | null => ago + hours * 2 > KEPT_HOURS ? null : { hours, ago: ago + hours }

/** One value of a field at a time: a new one takes the place of the old. Leaving out adds up. */
export function withFilter(filters: readonly Filter[], next: Filter): readonly Filter[] {
  const rest = filters.filter(f => f.field !== next.field || (next.not && f.not && f.value !== next.value))
  return [...rest, next]
}

export const sameFilters = (a: readonly Filter[], b: readonly Filter[]) =>
  a.length === b.length && a.every(x => b.some(y => x.field === y.field && x.value === y.value && x.not === y.not))

/** The span of the columns `from` to `to` of an answer for `span`. */
export function spanOf(columns: readonly HistoryColumn[], span: Span, from: number, to: number): Span {
  const [first, last] = from < to ? [from, to] : [to, from]
  const sum = (part: readonly HistoryColumn[]) => part.reduce((all, column) => all + column.hours, 0)
  return { hours: sum(columns.slice(first, last + 1)), ago: span.ago + sum(columns.slice(last + 1)) }
}

/** The end of the scale over `most`: an even, round number, so that its half is one too. */
export function scaleEnd(most: number): number {
  const unit = 10 ** Math.floor(Math.log10(Math.max(most, 1)))
  return [1, 2, 4, 5, 10].map(step => step * unit).find(end => end >= most && end % 2 === 0) ?? 2
}

/** What the gates named in `stops` stopped together. */
export const stoppedBy = ({ totals }: Pick<History, 'totals'>, stops: readonly string[]) =>
  stops.reduce((all, gate) => all + (totals[gate] ?? 0), 0)

const NOTHING_LEFT_OUT: readonly Filter[] = []

/** The time and the filters a page looks through, and what the server kept for them. */
export function useHistory() {
  const [hours, setHours] = useState<number>(RANGES[0])
  const [zoom, onZoom] = useState<Span | null>(null)
  const [filters, onFilters] = useState(NOTHING_LEFT_OUT)
  const span = zoom ?? { hours, ago: 0 }
  const { data, error, reload } = useLiveResource(async signal => {
    const earlier = zoom ? null : before(span)
    const [whole, shown, past] = await Promise.all([
      readHistory(span, NOTHING_LEFT_OUT, signal),
      filters.length ? readHistory(span, filters, signal) : null,
      // Without it only the comparison is missing.
      earlier ? readHistory(earlier, filters, signal).catch(() => null) : null,
    ])
    return { whole, shown: shown ?? whole, past }
  }, { deps: [hours, zoom, filters], everyMs: 60_000 })
  return {
    hours, span, zoomed: zoom !== null, onZoom, filters, onFilters, reload,
    setHours: (next: number) => { setHours(next); onZoom(null) },
    /** Everything in the time looked at. */
    whole: data?.whole ?? null,
    /** What the filters leave of it. */
    shown: data?.shown ?? null,
    past: data?.past ?? null,
    failed: error !== null,
  }
}

/** The open tab stands in the address, so a link leads to it and a reload stays on it. */
export function useTab<T extends string>(tabs: readonly T[], first: T): readonly [T, (tab: T) => void] {
  const [query, setQuery] = useSearchParams()
  const asked = query.get('tab')
  const open = (tab: T) => setQuery(before => {
    const next = new URLSearchParams(before)
    if (tab === first) next.delete('tab')
    else next.set('tab', tab)
    return next
  }, { replace: true })
  return [tabs.find(tab => tab === asked) ?? first, open]
}

/** What a page remembers for one person in this browser: the order of its cards, hidden ones, saved views. */
export function useRemembered<T>(name: string, first: T, valid: (value: unknown) => value is T): readonly [T, (next: T) => void] {
  const { principal } = useAuth()
  const key = `xpanel_ui_${name}_${principal?.username ?? ''}`
  const [value, setValue] = useState<T>(() => {
    try {
      const saved: unknown = JSON.parse(window.localStorage.getItem(key) ?? 'null')
      return valid(saved) ? saved : first
    } catch {
      return first
    }
  })
  const keep = useCallback((next: T) => {
    setValue(next)
    try {
      window.localStorage.setItem(key, JSON.stringify(next))
    } catch {
      // Storage can be unavailable; the choice still holds on the open page.
    }
  }, [key])
  return [value, keep]
}

export const isViews = (value: unknown): value is readonly View[] => Array.isArray(value) && value.every(view =>
  typeof view?.name === 'string' && Array.isArray(view.filters) && view.filters.every((f: Partial<Filter> | null) =>
    typeof f?.field === 'string' && typeof f.value === 'string' && typeof f.not === 'boolean'))

export interface Arrangement { readonly order: readonly string[]; readonly hidden: readonly string[] }

export const isArrangement = (value: unknown): value is Arrangement => {
  const { order, hidden } = (value ?? {}) as Partial<Arrangement>
  return [order, hidden].every(ids => Array.isArray(ids) && ids.every(id => typeof id === 'string'))
}

/** The cards of a page in the order one person chose; a card the page got since then stands at its own place. */
export function arranged(cards: readonly string[], order: readonly string[]): readonly string[] {
  const known = order.filter(id => cards.includes(id))
  cards.forEach((id, place) => {
    if (!known.includes(id)) known.splice(Math.min(place, known.length), 0, id)
  })
  return known
}
