import { runningState, type RunningState } from '../../../components/RunningBadge.tsx'
import { readFirewall, type FirewallObservation } from './types.ts'
import { apiPost, apiPut } from '../../../lib/api-client.ts'
import { hasPendingState, type PendingChange } from './firewall-confirmation.ts'

export const floodPath = '/api/server/sec/flood'

const networkLimits = [
  'pingPerSecond', 'udpPacketsPerSecond', 'connectionsPerAddress', 'newConnectionsPerSecond',
  'newConnectionsBurst',
] as const
export const limitNames = [...networkLimits, 'webConnectionsPerAddress', 'webRequestsPerSecond', 'webRequestBurst'] as const

export type LimitName = typeof limitNames[number]
interface Switches { enabled: boolean; adaptive: boolean }
export type FloodPolicy = Switches & Record<LimitName, number | null>
export type FloodDraft = Switches & Record<LimitName, string> & { revision: string }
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
    if (policy[key] === data.policy[key]) continue
    if (!(key in signalFields)) return null
    const protocol = signalFields[key as keyof typeof signalFields]
    const next = policy[key]
    const current = effective[key]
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

function isPolicy(policy: FloodPolicy | undefined): policy is FloodPolicy {
  return typeof policy?.enabled === 'boolean' && typeof policy.adaptive === 'boolean'
    && limitNames.every(name => {
      const n = policy[name]
      return n === null || (Number.isInteger(n) && n >= (burstRate[name] ? 0 : 1) && n <= 100000)
    })
}

/** A missing policy or pending marker is never a clean, disabled firewall. */
export function hasFloodState(data: FloodResponse | null | undefined): data is FloodResponse {
  if (!data || !['saved', 'default'].includes(data.state) || !isPolicy(data.policy) || !isPolicy(data.effective)
    || typeof data.revision !== 'string' || !data.revision || !Number.isSafeInteger(data.confirmWindowSeconds)
    || data.confirmWindowSeconds < 1) return false
  return hasPendingState(data.pending)
}

export function floodDraft({ policy, revision }: FloodResponse): FloodDraft {
  const values = Object.fromEntries(limitNames.map(key => [key, String(policy[key] ?? '')])) as Record<LimitName, string>
  return { enabled: policy.enabled, adaptive: policy.adaptive, revision, ...values }
}

export function validateLimits(draft: FloodDraft) {
  const errors: Partial<Record<LimitName, 'rate' | 'range' | 'burst'>> = {}
  const limits = {} as Record<LimitName, number | null>
  for (const key of limitNames) {
    const field = draft[key].trim()
    const value = field ? Number(field) : null
    const rate = burstRate[key]
    if (value !== null) {
      if (!/^[0-9]+$/.test(field) || value < (rate ? 0 : 1) || value > 100000) {
        errors[key] = rate ? 'burst' : 'range'
      } else if (rate && !draft.adaptive && !draft[rate].trim()) {
        errors[key] = 'rate'
      }
    }
    limits[key] = value
  }
  const noLimits = draft.enabled && !draft.adaptive && limitNames.every(key => limits[key] === null)
  const policy = noLimits || Object.keys(errors).length ? null : { enabled: draft.enabled, adaptive: draft.adaptive, ...limits }
  return { policy, errors, noLimits }
}

/** Apply exactly the revision and overrides that produced the review. Reset sends no overrides. */
export function requestFloodChange(change: FloodChange, preview: boolean) {
  const body = preview ? { ...change, dryRun: true } : change
  return change.policy ? apiPut<FloodResponse>(floodPath, body) : apiPost<FloodResponse>(floodPath + '/reset', body)
}
