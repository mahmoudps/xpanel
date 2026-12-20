import type { Review } from './AssistantReview.tsx'

export const specialties = ['server', 'system', 'devops', 'database', 'security', 'web', 'mail', 'dns', 'performance'] as const
export const manualModes = ['chat', 'investigate', 'fix'] as const
export type ManualMode = typeof manualModes[number]

interface Model {
  id: string
  label: string
  maxOutput: number
  inputPrice: number
  outputPrice: number
}

interface Settings {
  enabled: boolean
  provider: string
  model: string
  language: string
  budget: { dailyTokens: number; dailyCost: number; maxSteps: number; maxOutputTokens: number }
  scopes: string[]
  allowList: string[]
  specialties: string[]
  review: { enabled: boolean; everyHours: number; share: boolean }
  hermes: boolean
  autorun: { enabled: boolean; everyHours: number; task: string; specialties: string[]; lastRunAt?: string | null }
}

export interface Proposal {
  id: string
  callId: string
  operation: string
  method: string
  path: string
  risk: 'read' | 'write' | 'sensitive' | 'destructive'
  reason: string
  arguments: unknown
  state: 'pending' | 'rejected' | 'applied' | 'failed' | 'unknown'
  decidedAt?: string | null
  decidedBy?: string | null
  result?: unknown
  recheck?: unknown
}

interface ToolCall {
  id: string
  tool: string
  operation?: string | null
  arguments: unknown
  outcome: string
  status?: number | null
  output: string
}

export interface HistoryItem {
  id: string
  at: string
  actor: string
  run: {
    provider: string
    model: string
    mode: ManualMode | 'autorun'
    specialties: string[]
    status: 'running' | 'done' | 'stopped' | 'failed'
    stopReason?: string | null
    steps: number
    usage: { input: number; output: number }
    events: { at: string; kind: string; text: string; call?: ToolCall }[]
    findings: { title: string; severity: string; area: string; detail: string; recommendation: string; evidence: string[] }[]
    proposals: Proposal[]
  }
}

export interface AssistantSnapshot {
  settings: Settings
  keyConfigured: boolean
  revision: string
  providers: { id: string; label: string; models: Model[] }[]
  scopes: string[]
  allowList: { id: string; scope: string; summary: string }[]
  spend: { day: string; tokens: number; cost: number; requests: number }
  history: HistoryItem[]
  reviews: Review[]
}

export function draftFrom({ settings, revision }: AssistantSnapshot) {
  // Select the editable fields. Provider credentials and schedule identity never round-trip.
  const { provider, model, language, enabled, scopes, allowList, specialties, autorun, budget } = settings
  return {
    revision, provider, model, language, enabled, scopes, allowList, specialties,
    localSchedule: settings.review.enabled, reviewHours: String(settings.review.everyHours), shareReview: settings.review.share,
    hermes: settings.hermes, key: '', everyHours: String(autorun.everyHours), scheduled: autorun.enabled, scheduledTask: autorun.task,
    scheduledAreas: autorun.specialties, dailyTokens: String(budget.dailyTokens),
    dailyUsd: String(budget.dailyCost / 1_000_000), maxSteps: String(budget.maxSteps),
    maxOutputTokens: String(budget.maxOutputTokens),
  }
}

export type AssistantDraft = ReturnType<typeof draftFrom>

export function settingsRequest(draft: AssistantDraft) {
  const { provider, model, language, enabled, scopes, allowList, specialties } = draft
  return {
    expectedRevision: draft.revision,
    ...(draft.key ? { key: draft.key } : {}),
    settings: {
      provider, model, language, enabled, scopes, allowList, specialties,
      hermes: draft.hermes && enabled,
      review: {
        enabled: draft.localSchedule, everyHours: Number(draft.reviewHours),
        share: draft.shareReview && enabled && scopes.includes('server:read'),
      },
      autorun: {
        enabled: draft.scheduled, everyHours: Number(draft.everyHours), task: draft.scheduledTask,
        specialties: draft.scheduledAreas,
      },
      budget: {
        dailyTokens: Number(draft.dailyTokens), dailyCost: Math.round(Number(draft.dailyUsd) * 1_000_000),
        maxSteps: Number(draft.maxSteps), maxOutputTokens: Number(draft.maxOutputTokens),
      },
    },
  }
}

export function changeProvider(draft: AssistantDraft, provider: AssistantSnapshot['providers'][number]): AssistantDraft {
  return { ...draft, provider: provider.id, model: provider.models[0]?.id ?? '', key: '', shareReview: false, hermes: false }
}

export function toggle(values: string[], id: string) {
  return values.includes(id) ? values.filter(value => value !== id) : [...values, id]
}

export function changeScope(draft: AssistantDraft, scope: string, operations: AssistantSnapshot['allowList']): AssistantDraft {
  const scopes = toggle(draft.scopes, scope)
  const allowList = draft.allowList.filter(id => operations.some(op => op.id === id && scopes.includes(op.scope)))
  return { ...draft, scopes, allowList, shareReview: draft.shareReview && scopes.includes('server:read') }
}

export function blockedReason({ settings, spend, keyConfigured, history }: AssistantSnapshot) {
  if (!settings.enabled) return 'off'
  if (!keyConfigured) return 'missingKey'
  if (spend.tokens >= settings.budget.dailyTokens || spend.cost >= settings.budget.dailyCost) return 'spent'
  if (history.some(item => item.run.status === 'running')) return 'running'
  return null
}
