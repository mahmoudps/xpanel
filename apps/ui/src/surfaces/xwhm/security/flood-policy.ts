import { runningState, type RunningState } from '../../../components/RunningBadge.tsx'
import { readFirewall, type FirewallObservation } from './types.ts'
import { apiPost, apiPut } from '../../../lib/api-client.ts'
import { hasPendingState, type PendingChange } from './firewall-confirmation.ts'

export const floodPath = '/api/server/sec/flood'

const networkLimits = [
  'pingPerSecond', 'udpPacketsPerSecond', 'connectionsPerAddress', 'newConnectionsPerSecond',
  'newConnectionsBurst',
] as const
/** What came with the levels: a policy saved before them does not name it, and it stays off. */
const levelLimits = ['networkConnectionsPerSecond', 'signInPerMinute', 'quietSeconds', 'blockMinutes'] as const
export const limitNames = [
  ...networkLimits, 'webConnectionsPerAddress', 'webRequestsPerSecond', 'webRequestBurst', ...levelLimits,
] as const

export type LimitName = typeof limitNames[number]
export const floodLevels = ['light', 'balanced', 'strict'] as const
export type FloodLevel = typeof floodLevels[number]
export type Limits = Readonly<Record<LimitName, number | null>>
type SavedLimits = Readonly<Record<Exclude<LimitName, typeof levelLimits[number]>, number | null>
  & Partial<Record<typeof levelLimits[number], number | null>>>
export type FloodPolicy = SavedLimits & {
  readonly enabled: boolean
  /** An empty limit takes the number of the level; without it an empty limit is no limit. */
  readonly adaptive: boolean
  readonly level?: FloodLevel
}
/** `earlier` was saved before the levels; `own` holds only the numbers that are set. */
export type LevelChoice = FloodLevel | 'earlier' | 'own'
export interface FloodDraft {
  readonly enabled: boolean
  readonly level: LevelChoice
  readonly limits: Limits
  readonly revision: string
}

/** What each limit takes, and where its slider ends. */
export const LIMIT_RANGE: Readonly<Record<LimitName, { readonly min: number; readonly max: number; readonly reach: number }>> = {
  pingPerSecond: { min: 1, max: 100_000, reach: 200 },
  udpPacketsPerSecond: { min: 1, max: 100_000, reach: 1000 },
  connectionsPerAddress: { min: 1, max: 100_000, reach: 2000 },
  newConnectionsPerSecond: { min: 1, max: 100_000, reach: 500 },
  newConnectionsBurst: { min: 0, max: 100_000, reach: 1000 },
  networkConnectionsPerSecond: { min: 1, max: 100_000, reach: 5000 },
  webConnectionsPerAddress: { min: 1, max: 100_000, reach: 1000 },
  webRequestsPerSecond: { min: 1, max: 100_000, reach: 400 },
  webRequestBurst: { min: 0, max: 100_000, reach: 800 },
  signInPerMinute: { min: 1, max: 100_000, reach: 240 },
  quietSeconds: { min: 5, max: 3600, reach: 600 },
  blockMinutes: { min: 0, max: 1440, reach: 1440 },
}

/** A stronger answer to an attack that is running: the strictest limits for a while. */
export interface Attack {
  readonly startedMs: number
  readonly untilMs: number
  readonly actor: string
  readonly checkVisitors: boolean
  readonly openSites: readonly string[]
}
export const adjustments = ['adapt-echo', 'adapt-transport', 'adapt-web'] as const
export type Adjustment = typeof adjustments[number]
export const protocols = ['echo', 'tcp', 'udp', 'web'] as const
export type Protocol = typeof protocols[number]
type Signal = {
  state: 'missing' | 'stale' | 'learning' | 'steady' | 'spike' | 'sustained'
  rate: number | null
  baseline: number | null
  limit: number | null
}
export type TrafficReport = Record<Protocol, Signal> & {
  observedAt: number | null
  samples: number
  proposals: Partial<Record<Adjustment, FloodPolicy>>
}
export interface FloodResponse {
  readonly state: 'saved' | 'default'
  readonly policy: FloodPolicy & { readonly networkReviewed?: boolean }
  readonly effective: FloodPolicy
  readonly levels?: Readonly<Record<FloodLevel, SavedLimits>>
  readonly attack?: Attack | null
  readonly revision: string
  readonly pending: PendingChange | null
  readonly confirmWindowSeconds: number
  readonly dryRun?: boolean
  readonly traffic?: TrafficReport
  readonly observation?: FirewallObservation | null
}

/** Whether the limits run: the kernel answers for packets and connections; web limits are nginx's. */
export function floodRunning(data: FloodResponse): RunningState {
  const { effective, policy } = data
  const kernel = Boolean(policy.networkReviewed) && networkLimits.some(key => effective[key] !== null)
  return runningState(
    effective.enabled,
    kernel ? readFirewall(data.observation)?.trafficLimits : effective.enabled,
  )
}

export type FloodChange = { readonly expectedRevision: string; readonly policy?: FloodPolicy; readonly adapt?: Adjustment }

const signalFields = {
  pingPerSecond: 'echo', newConnectionsPerSecond: 'tcp', udpPacketsPerSecond: 'udp', webRequestsPerSecond: 'web',
} as const
const scope: Record<Adjustment, readonly Protocol[]> = {
  'adapt-echo': ['echo'], 'adapt-transport': ['tcp', 'udp'], 'adapt-web': ['web'],
}

export function hasTrafficReport(value?: TrafficReport): value is TrafficReport {
  if (!value || !Number.isSafeInteger(value.samples) || value.samples < 0 || !value.proposals
    || (value.observedAt !== null && !Number.isSafeInteger(value.observedAt))) return false
  return protocols.every(key => {
    const row = value[key]
    if (!row) return false
    if (['missing', 'stale', 'learning'].includes(row.state)) return true
    return ['steady', 'spike', 'sustained'].includes(row.state)
      && [row.rate, row.baseline].every(n => n !== null && Number.isSafeInteger(n) && n >= 0)
  })
}

/** Recheck the layer at click time. The server independently re-evaluates it under the firewall lock. */
export function trafficChange(data: FloodResponse, adapt: Adjustment, now: number): FloodChange | null {
  const { traffic, pending, revision, effective } = data
  if (pending || !hasTrafficReport(traffic) || !traffic.observedAt
    || now < traffic.observedAt || now - traffic.observedAt > 90) return null
  const policy = traffic.proposals[adapt]
  if (!isPolicy(policy) || !policy.enabled || policy.adaptive !== data.policy.adaptive) return null
  let changed = false
  for (const key of limitNames) {
    if ((policy[key] ?? null) === (data.policy[key] ?? null)) continue
    if (!(key in signalFields)) return null
    const protocol = signalFields[key as keyof typeof signalFields]
    const next = policy[key] ?? null
    const current = effective[key] ?? null
    if (!scope[adapt].includes(protocol) || traffic[protocol].state !== 'sustained' || next === null
      || next !== traffic[protocol].limit || (current !== null && current <= next)) return null
    changed = true
  }
  return changed ? { expectedRevision: revision, policy, adapt } : null
}

export function needsNetworkReview({ policy, effective }: FloodResponse): boolean {
  return policy.enabled && policy.networkReviewed === false && networkLimits.some(key =>
    (policy[key] !== null || policy.adaptive) && (!effective.enabled || effective[key] === null))
}

const burstRate: Partial<Record<LimitName, LimitName>> = {
  newConnectionsBurst: 'newConnectionsPerSecond',
  webRequestBurst: 'webRequestsPerSecond',
}

const fits = (name: LimitName, value: number | null | undefined) => {
  const { min, max } = LIMIT_RANGE[name]
  return value === null || (value !== undefined && Number.isInteger(value) && value >= min && value <= max)
}

function isPolicy(policy: FloodPolicy | undefined): policy is FloodPolicy {
  const later: readonly LimitName[] = levelLimits
  return typeof policy?.enabled === 'boolean' && typeof policy.adaptive === 'boolean'
    && limitNames.every(name => fits(name, later.includes(name) ? policy[name] ?? null : policy[name]))
}

/** A missing policy or pending marker is never a clean, disabled firewall. */
export function hasFloodState(data: FloodResponse | null | undefined): data is FloodResponse {
  if (!data || !['saved', 'default'].includes(data.state) || !isPolicy(data.policy) || !isPolicy(data.effective)
    || typeof data.revision !== 'string' || !data.revision || !Number.isSafeInteger(data.confirmWindowSeconds)
    || data.confirmWindowSeconds < 1) return false
  return hasPendingState(data.pending)
}

export function floodDraft({ state, policy, revision }: FloodResponse): FloodDraft {
  return {
    enabled: policy.enabled, revision,
    // Nothing was chosen yet: the level for most servers is offered.
    level: state === 'default' ? 'balanced' : policy.adaptive ? policy.level ?? 'earlier' : 'own',
    limits: Object.fromEntries(limitNames.map(name => [name, policy[name] ?? null])) as Limits,
  }
}

/** The number a limit has without an own one; null when nothing is limited then. */
export function baseLimit(data: Pick<FloodResponse, 'levels'>, level: LevelChoice, name: LimitName): number | null {
  const later: readonly LimitName[] = levelLimits
  if (level === 'own' || (level === 'earlier' && later.includes(name))) return null
  return data.levels?.[level === 'earlier' ? 'balanced' : level][name] ?? null
}

/** The policy a draft saves, or what keeps it from being one. */
export function policyOf({ enabled, level, limits }: FloodDraft): { readonly policy: FloodPolicy | null; readonly problem: 'none' | 'rate' | null } {
  if (level === 'own') {
    if (enabled && limitNames.every(name => limits[name] === null)) return { policy: null, problem: 'none' }
    // More at once than the rate allows needs a rate.
    if (limitNames.some(name => burstRate[name] && limits[name] !== null && limits[burstRate[name]] === null)) return { policy: null, problem: 'rate' }
  }
  if (limitNames.some(name => !fits(name, limits[name]))) return { policy: null, problem: 'none' }
  const own = level === 'own'
  return { policy: { enabled, adaptive: !own, ...(own || level === 'earlier' ? {} : { level }), ...limits }, problem: null }
}

/** Apply exactly the revision and overrides that produced the review. Reset sends no overrides. */
export function requestFloodChange(change: FloodChange, preview: boolean) {
  const body = preview ? { ...change, dryRun: true } : change
  return change.policy ? apiPut<FloodResponse>(floodPath, body) : apiPost<FloodResponse>(floodPath + '/reset', body)
}
