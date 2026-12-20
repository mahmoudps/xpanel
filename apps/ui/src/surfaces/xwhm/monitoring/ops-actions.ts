import { toAsciiDigits } from '../../../lib/formatters.ts'

export const reportPath = '/api/server/ops-assistant'

export type Mode = 'denied' | 'suggestion' | 'approval' | 'automatic'
export interface Policy {
  action: string
  module: string
  mode: Mode
  revision: number
  granted: boolean
  proposalsScheduled?: boolean
  trigger: 'scheduled' | 'condition' | 'request'
}

export type Impact = Record<string, number | boolean> | null
export interface Review {
  preview: string
  action: string
  impact: Impact
  expiresAt: number
  rollbackOf?: string | null
  canApprove: boolean
}

export interface Advice {
  text: string
  action: string | null
  decision: 'none' | 'suggested' | 'review' | 'queued' | 'executed' | 'deferred'
  /** The provider that was asked. `local` is in entries from before 0.1.220. */
  engine: 'local' | 'anthropic' | 'openai' | 'deepseek' | 'gemini'
  /** Why the provider gave no review. */
  problem: 'budget' | 'declined' | 'unreachable' | 'invalid' | null
}

export interface Entry {
  id: string
  action: string
  status: string
  at: number
  metrics: Record<string, number | boolean>
  rollback: string | null
  rollbackOf?: string | null
  mode: string
  previousMode?: Mode | null
  revision: number
  advice?: Advice | null
}

export interface Operations {
  simulation?: boolean
  profile?: Mode | 'custom'
  hermes?: {
    state: 'ready' | 'disabled' | 'unavailable' | 'blocked' | 'revoked'
    sources?: number
    eligibleAt?: number | null
    engine?: { provider: string; model: string } | null
  }
  actions: string[]
  policies: Policy[]
  pending: Review[]
  history: Entry[]
}

interface Scope {
  profile: NonNullable<Operations['profile']>
  revisions: Record<string, number>
  scheduledOnly: boolean
}

// Use the full server grant set. Execution permissions, table filters and pages cover subsets.
export function policyScope(ops: Operations): Scope | null {
  const { profile } = ops
  if (!profile || !['automatic', 'approval', 'suggestion', 'denied', 'custom'].includes(profile)) return null
  const revisions = new Map<string, number>()
  let scheduledOnly = true
  for (const policy of ops.policies) {
    if (policy.granted === false) continue
    const { action, revision } = policy
    if (policy.granted !== true || typeof action !== 'string' || !action || revisions.has(action) ||
      !Number.isSafeInteger(revision) || revision < 0) return null
    revisions.set(action, revision)
    if (policy.trigger !== 'scheduled') scheduledOnly = false
  }
  return revisions.size ? { profile, revisions: Object.fromEntries(revisions), scheduledOnly } : null
}

export function redundantProfile(scope: Scope, mode: string) {
  return scope.scheduledOnly && (mode === 'approval' || mode === 'suggestion')
}

function modelText(value: string) {
  if (typeof value !== 'string' || value.length > 2048) return null
  const text = toAsciiDigits(value.normalize('NFKC'))
  const markup = /[\p{C}\p{Zl}\p{Zp}<>\[\]*_~`#|\\]|^\s*(?:[-+=]|\d+[.)])\s/u
  const links = /\/\/|(?:https?|ftp|mailto|tel|data|javascript|file):|[\p{L}\d][.。]\p{L}|(?:\d+\.){3}\d+/iu
  return text.trim() && !markup.test(text) && !links.test(text) ? text.trim() : null
}

// Keep the server's decision visible even when the model text is withheld.
export function recommendation(entry: Entry, policies: Policy[]) {
  const advice = entry.advice
  if (entry.action !== 'hermes-review' || !['completed', 'unavailable'].includes(entry.status) || !advice ||
    !['none', 'suggested', 'review', 'queued', 'executed', 'deferred'].includes(advice.decision)) return null
  const action = policies.find(p => p.action === advice.action)?.action ?? null
  return { text: modelText(advice.text), action, decision: advice.decision, engine: advice.engine, problem: advice.problem }
}

export type Request =
  | { kind: 'policy'; policy: Policy; mode: Mode; scheduleProposals?: boolean }
  | { kind: 'policy'; scope: Scope; mode: Mode }
  | { kind: 'run'; policy: Policy }
  | { kind: 'preview'; policy: Policy }
  | { kind: 'execute'; review: Review }
  | { kind: 'reject'; review: Review }
  | { kind: 'rollback'; entry: Entry }
  | { kind: 'acknowledge'; entry: Entry }
  | { kind: 'cycle' }

export function unresolved(entry: Entry) {
  return entry.status === 'unconfirmed' || entry.status === 'running' || entry.status === 'verify'
}

export function blocked(ops: Operations, action: string) {
  const inverse = action.replace(/^(enable|disable):/, verb => verb === 'enable:' ? 'disable:' : 'enable:')
  return ops.history.some(e => unresolved(e) && (e.action === action || e.action === inverse))
}

export function enabled(ops: Operations, action: string) {
  return ops.actions.includes(action) &&
    ops.policies.some(p => p.action === action && p.granted && (p.mode === 'approval' || p.mode === 'automatic'))
}

export function permitted(ops: Operations, action: string) {
  return enabled(ops, action) && (action !== 'hermes-review' || ops.hermes?.state === 'ready') && !blocked(ops, action)
}

export function previousPolicy(ops: Operations, entry: Entry) {
  const policy = ops.policies.find(p => p.action === entry.action)
  const mode = entry.previousMode
  if (entry.rollback !== 'policy' || !mode || !policy?.granted ||
    policy.revision !== entry.revision || policy.mode !== entry.mode) return null
  const previous = entry.metrics.previousProposals
  if (policy.trigger === 'condition' && mode === 'approval' && typeof previous === 'boolean') {
    if (policy.mode === mode && (policy.proposalsScheduled !== entry.metrics.scheduledProposals ||
      policy.proposalsScheduled === previous)) return null
    return { policy, mode, scheduleProposals: previous }
  }
  return mode !== policy.mode ? { policy, mode } : null
}

// Keep a confirmation bound to the exact revision or approval the operator saw.
export function payload(ops: Operations, request: Request, now: number) {
  if (ops.simulation) return null
  switch (request.kind) {
    case 'policy':
    case 'preview':
    case 'run': {
      if ('scope' in request) {
        const current = policyScope(ops)
        const { scope, mode } = request
        if (!current || current.profile !== scope.profile || mode === current.profile || redundantProfile(current, mode) ||
          Object.keys(current.revisions).length !== Object.keys(scope.revisions).length ||
          Object.entries(current.revisions).some(([id, revision]) => scope.revisions[id] !== revision)) return null
        return { mode, confirm: 'all', revisions: current.revisions }
      }
      const { action, revision, mode } = request.policy
      const current = ops.policies.find(p => p.action === action)
      if (!current?.granted || current.revision !== revision || current.mode !== mode) return null
      if (request.kind === 'policy') {
        const change = { action, mode: request.mode, revision, confirm: action }
        if (request.scheduleProposals !== undefined) {
          if (current.trigger !== 'condition' || request.mode !== 'approval' ||
            current.proposalsScheduled !== request.policy.proposalsScheduled ||
            (mode === 'approval' && (typeof current.proposalsScheduled !== 'boolean' ||
              current.proposalsScheduled === request.scheduleProposals))) return null
          return { ...change, scheduleProposals: request.scheduleProposals }
        }
        return request.mode !== mode ? change : null
      }
      if (!permitted(ops, action)) return null
      if (request.kind === 'preview') return mode === 'approval' ? { action } : null
      return mode === 'automatic' ? { action, revision } : null
    }
    case 'execute':
    case 'reject': {
      const { preview, action, expiresAt, rollbackOf } = request.review
      const active = ops.pending.some(p => p.preview === preview && p.action === action &&
        p.canApprove && p.expiresAt === expiresAt && p.expiresAt > now && p.rollbackOf === rollbackOf)
      if (!active || !enabled(ops, action)) return null
      if (request.kind === 'reject') return { preview }
      if (!permitted(ops, action)) return null
      if (rollbackOf) {
        const source = ops.history.find(e => e.id === rollbackOf)
        if (source?.rollback !== action || !permitted(ops, source.action)) return null
      } else if (!ops.policies.some(p => p.action === action && p.mode === 'approval')) return null
      return { preview, confirm: action }
    }
    case 'rollback': {
      const { id, rollback } = request.entry
      return rollback && rollback !== 'policy' && permitted(ops, rollback) && permitted(ops, request.entry.action) &&
        ops.history.some(e => e.id === id && e.action === request.entry.action && e.rollback === rollback)
        ? { id } : null
    }
    case 'acknowledge': {
      const { id, action } = request.entry
      return ops.history.some(e => e.id === id && e.action === action && unresolved(e))
        ? { id, confirm: action } : null
    }
    case 'cycle':
      return ops.policies.some(p => (p.trigger === 'condition' || (p.trigger === 'scheduled' && p.mode === 'automatic')) &&
        permitted(ops, p.action)) ? {} : null
  }
}
