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
export interface FloodResponse {
  readonly state: 'saved' | 'default'
  readonly policy: FloodPolicy & { readonly networkReviewed?: boolean }
  readonly effective: FloodPolicy
  readonly revision: string
  readonly pending: PendingChange | null
  readonly confirmWindowSeconds: number
  readonly dryRun?: boolean
}

export type FloodChange = { readonly expectedRevision: string; readonly policy?: FloodPolicy }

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
