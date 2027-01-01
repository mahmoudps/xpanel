import type { AiCrawlerList } from '../../../AiCrawlers.tsx'
import { networkHolds } from '../../../../lib/form-rules.ts'
import type { Firewall } from './firewall.ts'
import type { WafHit } from './history.ts'

export type RuleEngine = 'On' | 'DetectionOnly'
/** What the attack rules do on the whole server. */
export type Mode = 'off' | 'watch' | 'stop'
/** What they do on one site. */
export type Level = 'off' | 'watch' | 'adaptive' | 'normal' | 'strict'
export const LEVELS: readonly Level[] = ['off', 'watch', 'adaptive', 'normal', 'strict']

export interface WafPolicy {
  readonly requestsPerSecond: number | null
  readonly burst: number | null
  readonly deniedResponse: 403 | 444
  readonly denyIps: readonly string[]
  readonly denyPaths: readonly string[]
  readonly denyUserAgents: readonly string[]
  readonly modsecurity: boolean
}

export interface WafView {
  readonly state: 'default' | 'saved' | 'invalid'
  readonly revision: string
  readonly policy: WafPolicy | null
  /** The web server's setting, shown here read-only. */
  readonly clientMaxBodyMb: number
  readonly observation?: {
    readonly observedAt: string
    readonly modsecurity: { readonly state: 'verified' | 'off' | 'host_gated'; readonly message?: string } | null
    readonly active: { readonly lists: boolean | null; readonly modsecurity: boolean | null; readonly engine: RuleEngine | null }
  } | null
}

export interface OwnRule {
  readonly id: number
  readonly text: string
  readonly note: string
  readonly enabled: boolean
}

export interface RulesPolicy {
  readonly engine: RuleEngine
  readonly deployedEngine: RuleEngine
  /** The rules as they are written, and as the websites have them. */
  readonly staged: readonly OwnRule[]
  readonly deployed: readonly OwnRule[]
}

export interface RulesView { readonly revision: string; readonly policy: RulesPolicy | null }

/** A rule a site does without: everywhere, on one page, or for one part of the request, as in `ARGS:text`. */
export interface Exception { readonly rule: number; readonly path?: string; readonly field?: string }

/** The parts of a request an exception can name. */
export const isField = (field: string) => /^(?:ARGS|ARGS_NAMES|FILES|REQUEST_COOKIES|REQUEST_HEADERS):[\w.[\]$-]{1,80}$/.test(field)

export interface SiteEntry {
  readonly accountId: string
  readonly modsecurity: boolean
  readonly level?: Level
  readonly exceptions?: readonly Exception[]
  /** Whether its cookies are guarded; not there where it does what every site does. */
  readonly cookies?: boolean
  /** Whether AI crawlers are turned away; not there where it does what every site does. */
  readonly blockAiCrawlers?: boolean
}

export interface SitesPolicy {
  readonly sites: Readonly<Record<string, SiteEntry>>
  /** What the sites without a choice of their own do. */
  readonly adaptive?: boolean
  readonly cookies?: boolean
  readonly blockAiCrawlers?: boolean
}

export interface SitesView {
  readonly revision: string
  readonly policy: SitesPolicy | null
  readonly aiCrawlers: AiCrawlerList
}

/** What a server without a saved policy does. */
export const AS_SHIPPED: WafPolicy = {
  requestsPerSecond: null, burst: null, deniedResponse: 403, denyIps: [], denyPaths: [], denyUserAgents: [], modsecurity: true,
}

export const modeOf = (modsecurity: boolean, engine: RuleEngine | null | undefined): Mode =>
  !modsecurity ? 'off' : engine === 'On' ? 'stop' : 'watch'

/** The level a site chose for itself; null when it does what the server does. */
export const ownLevel = (entry: SiteEntry | undefined): Level | null =>
  entry ? entry.level ?? (entry.modsecurity ? null : 'off') : null

/** What happens on a site now: its own level, that of every site, or the server's mode. With the rules off, they are off everywhere. */
export const levelNow = (entry: SiteEntry | undefined, mode: Mode, adaptive = false): Level =>
  mode === 'off' ? 'off' : ownLevel(entry) ?? (adaptive ? 'adaptive' : mode === 'stop' ? 'normal' : 'watch')

/** The entries of all sites after `level` was given to some of them; null lets them follow the server. */
export function withLevel(
  sites: Readonly<Record<string, SiteEntry>>,
  chosen: readonly { readonly name: string; readonly accountId: string }[],
  level: Level | null,
): Readonly<Record<string, SiteEntry>> {
  const next = { ...sites }
  for (const { name, accountId } of chosen) {
    // What an account before this one did without is not handed on.
    const before = next[name]?.accountId === accountId ? next[name] : undefined
    const kept = {
      ...(before?.exceptions?.length && { exceptions: before.exceptions }),
      ...(before?.cookies !== undefined && { cookies: before.cookies }),
      ...(before?.blockAiCrawlers !== undefined && { blockAiCrawlers: before.blockAiCrawlers }),
    }
    if (level === null && Object.keys(kept).length === 0) delete next[name]
    else next[name] = { accountId, modsecurity: level !== 'off', ...(level && { level }), ...kept }
  }
  return next
}

/** The exception that covers a hit: on its page, or on the whole site. */
export const exceptionFor = (sites: Pick<SitesView, 'policy'> | null, hit: Pick<WafHit, 'site' | 'rule' | 'path' | 'field'>): Exception | null =>
  sites?.policy?.sites[hit.site]?.exceptions?.find(one => one.rule === hit.rule
    && (!one.path || hit.path.startsWith(one.path)) && (!one.field || one.field === hit.field)) ?? null

/** Whether the operator knows an address: it is trusted, works in the panel now, or may use a door that others may not. */
export function knownAddress(fw: Pick<Firewall, 'trusted' | 'session' | 'doors'>, address: string): boolean {
  const chosen = Object.values(fw.doors).flatMap(door => door.mode === 'chosen' ? door.sources : [])
  return address === fw.session.ip || [...fw.trusted, ...chosen].some(network => networkHolds(network, address))
}

/** One question the page asks, with the facts it rests on. */
export type Decision =
  | { readonly kind: 'visitor'; readonly id: string; readonly hit: WafHit; readonly hits: number; readonly visitors: number; readonly known: boolean }
  | { readonly kind: 'attacker'; readonly id: string; readonly address: string; readonly hits: number; readonly sites: number; readonly last: string }

/** Attacks no visitor makes by mistake. */
const NEVER_BY_MISTAKE = new Set(['scanner', 'file', 'command', 'php', 'listed', 'speed', 'check'])
const SAVES = new Set(['POST', 'PUT', 'PATCH'])
/** So many visitors, or websites, are no accident. */
const SEVERAL = 3
const MANY_HITS = 100

const grouped = <T,>(rows: readonly T[], key: (row: T) => string) => {
  const groups = new Map<string, T[]>()
  for (const row of rows) groups.set(key(row), [...groups.get(key(row)) ?? [], row])
  return groups
}
const sum = (rows: readonly WafHit[]) => rows.reduce((all, row) => all + row.hits, 0)

/**
 * What needs a decision. A rule that catches a known address, or several visitors who save the same page and do nothing
 * else wrong, may be mistaken; an address that attacks several websites, or goes on and on, can be shut out. While the
 * rules only watch, the same questions come before anybody is stopped.
 */
export function decisions(rows: readonly WafHit[], { known, blocked, settled, excepted }: {
  readonly known: (address: string) => boolean
  readonly blocked: (address: string) => boolean
  /** The questions already answered. */
  readonly settled: readonly string[]
  readonly excepted: (hit: WafHit) => boolean
}): readonly Decision[] {
  const byAddress = grouped(rows, row => row.address)
  const pageOf = (row: WafHit) => `${row.site} ${row.path} ${row.rule}`

  const visitors = [...grouped(rows.filter(row => row.rule > 0 && !NEVER_BY_MISTAKE.has(row.kind)), pageOf)].flatMap(([page, hits]): readonly Decision[] => {
    const hit = hits[0]!
    const friend = hits.find(row => known(row.address))
    const clean = [...new Set(hits.filter(row => SAVES.has(row.method)).map(row => row.address))]
      .filter(address => byAddress.get(address)!.every(row => pageOf(row) === page))
    if (excepted(hit) || (!friend && clean.length < SEVERAL)) return []
    return [{ kind: 'visitor', id: `visitor ${page}`, hit: friend ?? hit, hits: sum(hits), visitors: clean.length, known: friend !== undefined }]
  })
  const attackers = [...byAddress].flatMap(([address, hits]): readonly Decision[] => {
    const sites = new Set(hits.map(row => row.site)).size
    if (known(address) || blocked(address) || (sites < SEVERAL && sum(hits.filter(row => row.stopped)) < MANY_HITS)) return []
    return [{
      kind: 'attacker', id: `attacker ${address}`, address, hits: sum(hits), sites,
      last: hits.map(row => row.last).toSorted().at(-1)!,
    }]
  })
  const most = (a: Decision, b: Decision) => b.hits - a.hits
  return [...visitors.toSorted(most), ...attackers.toSorted(most)].filter(one => !settled.includes(one.id))
}

export const isNames = (value: unknown): value is readonly string[] => Array.isArray(value) && value.every(one => typeof one === 'string')
