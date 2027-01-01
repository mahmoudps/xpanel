import { apiGet, apiPatch } from '../../../../lib/api-client.ts'

export type SiteState = 'infected' | 'look' | 'cleaned' | 'unchecked' | 'clean'

/** What needs a hand first stands first. */
export const STATES: readonly SiteState[] = ['infected', 'look', 'cleaned', 'unchecked', 'clean']

export interface SiteSummary {
  readonly domain: string
  readonly account: string
  readonly state: SiteState
  readonly count: number
  readonly checkedAt: string | null
  readonly failed: string | null
}

export interface Work {
  readonly kind: 'check' | 'clean' | 'update'
  readonly at: string | null
  readonly startedAt: string
  readonly done: number
  readonly total: number
}

export interface Day {
  readonly day: string
  readonly found: number
  readonly cleaned: number
}

export interface CleanerView {
  readonly revision: string
  readonly policy: { readonly nightly: boolean; readonly clean: boolean; readonly arrival: boolean }
  /** The watch that reads files as they arrive. */
  readonly arrival: {
    readonly state: 'off' | 'watching' | 'unavailable'
    readonly reason: 'kernel' | 'refused' | null
    readonly since: string | null
    readonly files: number
    readonly missedAt: string | null
  }
  readonly work: Work | null
  readonly checkedAt: string | null
  readonly nextAt: string | null
  readonly sites: readonly SiteSummary[]
  readonly days: readonly Day[]
}

/** How a finding is taken out, or that a program got a newer version. */
export type Way = 'original' | 'cut' | 'taken' | 'script' | 'updated'

export interface FoundFile {
  readonly id: string
  readonly path: string
  readonly reason: string
  /** Whether no honest website holds this; otherwise a person looks at it. */
  readonly certain: boolean
  readonly line: number
  readonly bytes: number
  readonly changedAt: string | null
  readonly foundAt: string
  readonly way: Way
  /** The administrator's own rules that name the file, and what the first says of itself. */
  readonly rules: readonly string[]
  readonly note: string | null
}

export interface HonestFile {
  readonly id: string
  readonly path: string
  readonly reason: string
  readonly at: string
  readonly actor: string
}

export interface KeptOriginal {
  readonly id: string
  readonly path: string
  readonly reason: string
  readonly way: Way
  readonly at: string
  readonly keepUntil: string
  readonly actor: string
  readonly program: { readonly name: string; readonly version: string } | null
  /** The version an update gave the program. */
  readonly version: string | null
}

export interface Outcome {
  readonly at: string
  readonly cleaned: number
  readonly left: readonly { readonly path: string; readonly reason: string }[]
  /** The program an update was for. */
  readonly program: string | null
}

export interface SiteFiles {
  readonly domain: string
  readonly account: string
  readonly state: SiteState
  readonly checkedAt: string | null
  readonly files: number
  readonly failed: string | null
  readonly found: readonly FoundFile[]
  readonly honest: readonly HonestFile[]
  readonly originals: readonly KeptOriginal[]
  readonly last: Outcome | null
}

/** Some lines of a file, around those a cleaning is about. */
export interface Lines {
  readonly first: number
  readonly of: number
  readonly lines: readonly { readonly text: string; readonly marked: boolean }[]
}

export interface FileView {
  readonly id: string
  readonly way: Way
  readonly now?: Lines
  readonly after?: Lines
  /** Why it cannot be cleaned without a person. */
  readonly problem?: string
}

export type TraceEvent =
  | { readonly kind: 'request'; readonly at: string; readonly method: string; readonly path: string; readonly ip: string; readonly times: number }
  | { readonly kind: 'appeared'; readonly at: string; readonly path: string | null; readonly times: number }
  | { readonly kind: 'opened'; readonly at: string; readonly path: string; readonly times: number; readonly visitors: number }
  | { readonly kind: 'cleaned'; readonly at: string; readonly times: number }

export type TraceStep =
  | { readonly step: 'update'; readonly install: string; readonly slug: string | null; readonly name: string; readonly version: string; readonly newest: string }
  | { readonly step: 'media'; readonly domainId: string; readonly accountId: string; readonly directory: string; readonly extensions: readonly string[]; readonly done: boolean }
  | { readonly step: 'keys'; readonly install: string; readonly done: boolean }

export interface Trace {
  readonly events: readonly TraceEvent[]
  readonly steps: readonly TraceStep[]
  /** Whether the visits of that time are still kept. */
  readonly logReaches: boolean
}

export const counted = (sites: readonly SiteSummary[]) => {
  const counts: Record<SiteState, number> = { infected: 0, look: 0, cleaned: 0, unchecked: 0, clean: 0 }
  for (const site of sites) counts[site.state] += 1
  return counts
}

/** The websites that hold every word, those that need a hand first. */
export const inOrder = (sites: readonly SiteSummary[], query = '') => {
  const words = query.trim().toLowerCase()
  return sites.filter(site => site.domain.includes(words) || site.account.toLowerCase().includes(words))
    .toSorted((a, b) => STATES.indexOf(a.state) - STATES.indexOf(b.state) || b.count - a.count || a.domain.localeCompare(b.domain))
}

interface SavedDomain {
  readonly id: string
  readonly site?: { readonly denyRules?: readonly { readonly name: string; readonly directory: string; readonly extensions: readonly string[] }[] }
}

/** Has the website refuse every program in the folder of its pictures, beside the rules it has. */
export async function stopPrograms({ domainId, accountId, directory, extensions }: Extract<TraceStep, { step: 'media' }>) {
  const { domains, revision } = await apiGet<{ readonly domains: readonly SavedDomain[]; readonly revision: string }>(`/api/domains?workspace=1&accountId=${encodeURIComponent(accountId)}`)
  const domain = domains.find(one => one.id === domainId)
  const rules = domain?.site?.denyRules ?? []
  const free = (name: string, n = 2): string => rules.some(rule => rule.name === name) ? free(`no-programs-${n}`, n + 1) : name
  await apiPatch(`/api/domains/${domainId}`, {
    expectedRevision: revision,
    site: { ...domain?.site, denyRules: [...rules, { name: free('no-programs'), directory, extensions }] },
  })
}
