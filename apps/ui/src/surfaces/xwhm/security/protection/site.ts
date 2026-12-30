import type { Exception } from './waf.ts'

/** What the sensor of a site does now: it learns what is usual, stops attacks, or stands against many of them. */
export type Phase = 'learning' | 'guarding' | 'raised'
export type Verdict = 'harmless' | 'attack' | 'unclear'

/** A sensor in the list of websites. */
export interface SensorSummary {
  readonly phase: Phase
  /** When the learning began, in milliseconds. */
  readonly started: number
  readonly requests: number
  readonly attacks: number
  /** Attacks in the last ten minutes and in usual ten minutes, and who made them. */
  readonly now: number
  readonly nowVisitors: number
  readonly usual: number
  readonly held: number
  /** Rules that are probably wrong about the site and wait for a decision. */
  readonly waiting: number
}

/** One rule and the part of the request it matched, with whom it met. */
export interface Found {
  readonly id: string
  readonly rule: number
  readonly field: string | null
  readonly message: string
  readonly kind: string
  readonly hits: number
  readonly last: number
  readonly paths: readonly string[]
  readonly pathCount: number
  readonly morePaths: boolean
  readonly visitors: number
  readonly ordinary: number
  /** An address the firewall trusts met it. */
  readonly trusted: boolean
  readonly verdict: Verdict
  /** The administrator said what it is. */
  readonly decided: boolean
  /** Let through until the administrator decides. */
  readonly open: boolean
  readonly exceptions: readonly Exception[]
}

export interface HeldVisitor {
  readonly address: string
  readonly until: number
  readonly times: number
  readonly hits: number
  readonly kinds: readonly string[]
}

export interface SensorEvent {
  readonly at: number
  readonly what: 'learning' | 'guarding' | 'raised' | 'calm' | 'held' | 'released'
  readonly address?: string
  readonly minutes?: number
  readonly count?: number
}

export interface Sensor extends SensorSummary {
  readonly learning: { readonly requests: number; readonly days: number; readonly daysMax: number }
  readonly heldVisitors: readonly HeldVisitor[]
  readonly found: readonly Found[]
  readonly log: readonly SensorEvent[]
}

export interface SensorsView {
  readonly cookiesAvailable: boolean
  readonly sites: Readonly<Record<string, SensorSummary>>
}

export interface SensorView {
  readonly cookiesAvailable: boolean
  /** In milliseconds, by the clock of the server. */
  readonly observedAt: number
  readonly sensor: Sensor | null
}

export interface SiteCookie {
  readonly name: string
  readonly httpOnly: boolean
  readonly secure: boolean
  readonly sameSite: string | null
}

export interface CookiesView { readonly state: 'read' | 'unavailable'; readonly cookies: readonly SiteCookie[] }

export type FrontCheck = 'proxied' | 'ssl' | 'always_use_https' | 'min_tls_version' | 'browser_check' | 'security_level'

export interface FrontView {
  readonly site: string
  readonly state: 'no_account' | 'no_zone' | 'found' | 'connected'
  readonly zone?: string
  /** Why Cloudflare could not be asked. */
  readonly reason?: string
  readonly active?: boolean
  readonly proxied?: boolean
  readonly checks?: readonly {
    readonly id: FrontCheck
    readonly state: 'good' | 'weak' | 'missing' | 'unknown'
    readonly now?: string
    readonly names?: readonly string[]
  }[]
  /** Names of the zone that Cloudflare sends to another server. */
  readonly elsewhere?: readonly string[]
  readonly events?: {
    readonly state: 'read' | 'unavailable'
    readonly count?: number
    readonly more?: boolean
    readonly rows?: readonly {
      readonly at: string
      readonly action: string
      readonly address: string
      readonly country: string
      readonly path: string
    }[]
  }
  readonly blocking?: {
    readonly addresses: number
    readonly leftOut: number
    readonly countries: number
    readonly sentAt: number
    readonly error: string | null
    readonly attack: boolean
  }
  readonly only?: boolean
}

export interface FrontsView {
  readonly accounts: number
  readonly sites: Readonly<Record<string, { readonly zone: string; readonly error: string | null; readonly only: boolean }>>
}

const DAY_MS = 86_400_000

/** How far the learning of a site is, from 0 to 1: it needs both the days and the requests, or the longest time. */
export function learned(sensor: Pick<Sensor, 'started' | 'requests' | 'learning'>, now: number): number {
  const days = Math.max(0, now - sensor.started) / DAY_MS
  const { days: needed, daysMax, requests } = sensor.learning
  return Math.min(1, Math.max(Math.min(days / needed, sensor.requests / requests), days / daysMax))
}

/** What waits for a decision first, then what is not clear, then attacks; the most frequent first in each. */
export function byNeed(found: readonly Found[]): readonly Found[] {
  const need = (one: Found) => one.decided ? 3 : one.verdict === 'harmless' ? 0 : one.verdict === 'unclear' ? 1 : 2
  return found.toSorted((a, b) => need(a) - need(b) || b.hits - a.hits)
}

/** The exceptions that let through what a rule found: the narrowest ones, as one change. */
export const allowing = ({ rule, field, exceptions }: Pick<Found, 'rule' | 'field' | 'exceptions'>) => {
  const paths = exceptions.flatMap(one => one.path ?? [])
  return { rule, ...(field && { field }), ...(paths.length > 0 && { path: paths }) }
}
