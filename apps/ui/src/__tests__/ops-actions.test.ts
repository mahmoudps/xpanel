import { describe, expect, it } from 'vitest'
import {
  payload, policyScope, previousPolicy, recommendation, redundantProfile,
  type Advice, type Entry, type Operations, type Policy, type Review,
} from '../surfaces/xwhm/monitoring/ops-actions.ts'
import { operationLabels } from '../surfaces/xwhm/monitoring/ops-labels.ts'

const action = 'archive-logs'
const policy: Policy = { action, module: 'logs', mode: 'approval', trigger: 'request', revision: 3, granted: true }
const review: Review = { action, preview: 'request', expiresAt: 160, impact: { archive: 1 }, canApprove: true }
const entry: Entry = { id: 'event', action, status: 'completed', at: 90, metrics: {}, rollback: action, revision: 3, mode: 'approval' }
const ops: Operations = { actions: [action], policies: [policy], pending: [review], history: [entry] }

describe('Ops Assistant requests', () => {
  it('confirms all granted policies across pages, including denied and suggestion-only exceptions', () => {
    const granted = Array.from({ length: 26 }, (_, revision): Policy => ({
      ...policy, action: `restart:worker-${revision}.service`, revision, module: 'infrastructure',
      mode: revision % 2 ? 'denied' : 'suggestion',
    }))
    const data: Operations = { ...ops, profile: 'custom', policies: [
      policy, ...granted, { ...policy, action: 'backup', granted: false },
    ] }
    const scope = policyScope(data)!
    const request = { kind: 'policy', mode: 'automatic', scope } as const
    const revisions = Object.fromEntries([policy, ...granted].map(p => [p.action, p.revision]))
    expect(payload(data, request, 100)).toEqual({ mode: 'automatic', confirm: 'all', revisions })
    expect(payload({ ...data, policies: [...data.policies].reverse() }, request, 100))
      .toEqual({ mode: 'automatic', confirm: 'all', revisions })
  })

  it('rejects stale global confirmations, empty grants, unknown profiles, no-ops and simulation writes', () => {
    const data: Operations = { ...ops, profile: 'approval' }
    const request = { kind: 'policy', mode: 'suggestion', scope: policyScope(data)! } as const
    expect(payload(data, request, 100)).toEqual({ mode: 'suggestion', confirm: 'all', revisions: { [action]: 3 } })
    expect(payload(data, { ...request, mode: 'approval' }, 100)).toBeNull()
    expect(policyScope(ops)).toBeNull()
    expect(policyScope({ ...data, policies: [{ ...policy, granted: false }] })).toBeNull()
    for (const change of [
      { profile: 'custom' as const }, { simulation: true }, { policies: [] }, { policies: [policy, policy] },
      { policies: [{ ...policy, action: 'backup' }] }, { policies: [policy, { ...policy, action: 'backup' }] },
      { policies: [{ ...policy, revision: 4 }] }, { policies: [{ ...policy, revision: Number.MAX_SAFE_INTEGER + 1 }] },
    ]) expect(payload({ ...data, ...change }, request, 100)).toBeNull()
  })

  it('uses the server profile and disables redundant levels only when every grant is scheduled', () => {
    const model: Policy = { ...policy, action: 'hermes-review', mode: 'automatic', trigger: 'scheduled' }
    const onlyChecks: Operations = { ...ops, profile: 'automatic', policies: [model, { ...policy, granted: false }] }
    const scope = policyScope(onlyChecks)!
    const mixedTriggers: Operations = { ...ops, profile: 'suggestion', policies: [model, { ...policy, mode: 'suggestion' }] }
    expect(policyScope(mixedTriggers)?.profile).toBe('suggestion')
    for (const mode of ['approval', 'suggestion'] as const) {
      expect(redundantProfile(scope, mode)).toBe(true)
      expect(payload(onlyChecks, { kind: 'policy', scope, mode }, 100)).toBeNull()
      expect(redundantProfile(policyScope(mixedTriggers)!, mode)).toBe(false)
    }
    expect(payload(onlyChecks, { kind: 'policy', scope, mode: 'denied' }, 100))
      .toEqual({ mode: 'denied', confirm: 'all', revisions: { 'hermes-review': model.revision } })
  })

  it('requires a ready model for inference while leaving policy changes and local checks independent', () => {
    const model: Policy = { ...policy, trigger: 'scheduled', action: 'hermes-review' }
    const data = { ...ops, actions: [action, model.action], policies: [policy, model] }
    const preview = { kind: 'preview', policy: model } as const
    for (const state of ['unavailable', 'disabled', 'revoked', 'blocked'] as const) {
      const current = { ...data, hermes: { state } }
      expect(payload(current, preview, 100)).toBeNull()
      expect(payload(current, { kind: 'preview', policy }, 100)).toEqual({ action })
      expect(payload(current, { kind: 'policy', policy: model, mode: 'denied' }, 100)).not.toBeNull()
    }
    expect(payload(data, preview, 100)).toBeNull()
    expect(payload({ ...data, hermes: { state: 'ready' } }, preview, 100)).toEqual({ action: model.action })
  })

  it('saves and restores suggestion mode without scheduling or executing anything', () => {
    const scheduled: Policy = { ...policy, trigger: 'condition', proposalsScheduled: true }
    const request = { kind: 'policy', policy: scheduled, mode: 'suggestion' } as const
    const before = { ...ops, policies: [scheduled] }
    expect(payload(before, request, 100)).toEqual({ action, revision: 3, mode: 'suggestion', confirm: action })
    expect(payload(before, { ...request, scheduleProposals: true }, 100)).toBeNull()
    const suggestion: Policy = { ...scheduled, revision: 4, mode: 'suggestion', proposalsScheduled: false }
    const after = { ...ops, policies: [suggestion], actions: [] }
    expect(payload(after, request, 100)).toBeNull()
    const change: Entry = { ...entry, rollback: 'policy', revision: 4, status: 'policy', mode: 'suggestion',
      previousMode: 'approval', metrics: { previousProposals: true, scheduledProposals: false } }
    const restore = previousPolicy(after, change)
    expect(restore).toEqual({ policy: suggestion, mode: 'approval', scheduleProposals: true })
    expect(payload(after, { kind: 'policy', ...restore! }, 100))
      .toEqual({ action, revision: 4, mode: 'approval', confirm: action, scheduleProposals: true })
    expect(previousPolicy(before, { ...entry, status: 'policy', rollback: 'policy', previousMode: 'suggestion' }))
      .toEqual({ policy: scheduled, mode: 'suggestion' })
  })

  it('withdraws approval and run controls even if a suggestion retains stale permissions or a ready model', () => {
    for (const id of [action, 'hermes-review']) {
      const current: Policy = { ...policy, action: id, mode: 'suggestion', trigger: 'condition' }
      const pending = { ...review, action: id }
      const source = { ...entry, action: id, rollback: id }
      const changed: Operations = { actions: [id], policies: [current], pending: [pending], history: [source], hermes: { state: 'ready' } }
      expect(payload(changed, { kind: 'preview', policy: current }, 100)).toBeNull()
      expect(payload(changed, { kind: 'run', policy: current }, 100)).toBeNull()
      expect(payload(changed, { kind: 'execute', review: pending }, 100)).toBeNull()
      expect(payload(changed, { kind: 'reject', review: pending }, 100)).toBeNull()
      expect(payload(changed, { kind: 'rollback', entry: source }, 100)).toBeNull()
      expect(payload(changed, { kind: 'cycle' }, 100)).toBeNull()
    }
  })

  it('schedules proposals without switching to automatic or accepting an obsolete confirmation', () => {
    const conditional: Policy = { ...policy, trigger: 'condition', proposalsScheduled: false }
    const data = { ...ops, policies: [conditional] }
    const enable = { kind: 'policy', policy: conditional, mode: 'approval', scheduleProposals: true } as const
    expect(payload(data, enable, 100)).toEqual({ action, mode: 'approval', revision: 3, confirm: action, scheduleProposals: true })
    expect(payload(data, { ...enable, mode: 'automatic' }, 100)).toBeNull()
    expect(payload(data, { ...enable, scheduleProposals: false }, 100)).toBeNull()
    expect(payload(data, { ...enable, scheduleProposals: undefined }, 100)).toBeNull()
    for (const change of [{ revision: 4 }, { granted: false }, { proposalsScheduled: true },
      { proposalsScheduled: undefined }, { trigger: 'request' as const }, { trigger: 'scheduled' as const }]) {
      expect(payload({ ...data, policies: [{ ...conditional, ...change }] }, enable, 100)).toBeNull()
    }
    expect(payload({ ...data, simulation: true }, enable, 100)).toBeNull()
  })

  it('offers the inverse schedule only for the current conditional policy and its recorded state', () => {
    const scheduled: Policy = { ...policy, trigger: 'condition', proposalsScheduled: true }
    const data = { ...ops, policies: [scheduled] }
    const change: Entry = { ...entry, rollback: 'policy', status: 'policy', previousMode: 'approval',
      metrics: { previousProposals: false, scheduledProposals: true } }
    const undo = previousPolicy(data, change)
    expect(undo).toEqual({ policy: scheduled, mode: 'approval', scheduleProposals: false })
    expect(payload(data, { kind: 'policy', ...undo! }, 100))
      .toEqual({ action, mode: 'approval', revision: 3, confirm: action, scheduleProposals: false })
    expect(previousPolicy(data, { ...change, revision: 2 })).toBeNull()
    expect(previousPolicy(data, { ...change, metrics: {} })).toBeNull()
    expect(previousPolicy(data, { ...change, metrics: { previousProposals: true, scheduledProposals: false } })).toBeNull()
  })

  it('keeps approval and automatic execution distinct and refuses missing server grants', () => {
    expect(payload(ops, { kind: 'preview', policy }, 100)).toEqual({ action })
    expect(payload(ops, { kind: 'run', policy }, 100)).toBeNull()
    const automatic = { ...policy, mode: 'automatic' } as const
    const enabled = { ...ops, policies: [automatic] }
    expect(payload(enabled, { kind: 'run', policy: automatic }, 100)).toEqual({ action, revision: 3 })
    expect(payload(enabled, { kind: 'preview', policy: automatic }, 100)).toBeNull()
    expect(payload(enabled, { kind: 'cycle' }, 100)).toBeNull()
    expect(payload({ ...ops, policies: [{ ...automatic, trigger: 'scheduled' }] }, { kind: 'cycle' }, 100)).toEqual({})
    expect(payload({ ...ops, actions: [] }, { kind: 'preview', policy }, 100)).toBeNull()
    const revoked = { ...ops, policies: [{ ...policy, granted: false }] }
    expect(payload(revoked, { kind: 'policy', policy, mode: 'automatic' }, 100)).toBeNull()
    expect(payload(revoked, { kind: 'execute', review }, 100)).toBeNull()
    expect(payload(revoked, { kind: 'rollback', entry }, 100)).toBeNull()
  })

  it('binds decisions to an active review for this session and disables simulation writes', () => {
    expect(payload(ops, { kind: 'execute', review }, 159)).toEqual({ preview: 'request', confirm: action })
    expect(payload(ops, { kind: 'reject', review }, 159)).toEqual({ preview: 'request' })
    for (const kind of ['execute', 'reject'] as const) {
      expect(payload(ops, { kind, review }, 160)).toBeNull()
      expect(payload({ ...ops, pending: [] }, { kind, review }, 100)).toBeNull()
      expect(payload({ ...ops, pending: [{ ...review, canApprove: false }] }, { kind, review }, 100)).toBeNull()
      expect(payload({ ...ops, simulation: true }, { kind, review }, 100)).toBeNull()
    }
  })

  it('restores a policy only at its current revision and queues other inverses', () => {
    const change = { ...entry, status: 'policy', previousMode: 'denied', rollback: 'policy' } as const
    expect(previousPolicy(ops, change)).toEqual({ policy, mode: 'denied' })
    expect(previousPolicy(ops, { ...change, revision: 2 })).toBeNull()
    expect(payload(ops, { kind: 'policy', policy, mode: 'denied' }, 100))
      .toEqual({ action, confirm: action, mode: 'denied', revision: 3 })
    expect(payload(ops, { kind: 'policy', policy: { ...policy, revision: 2 }, mode: 'denied' }, 100)).toBeNull()
    expect(payload(ops, { kind: 'rollback', entry }, 100)).toEqual({ id: entry.id })
    expect(payload(ops, { kind: 'rollback', entry: change }, 100)).toBeNull()
  })

  it('rechecks the current mode and the source of a rollback before approval', () => {
    const automatic = { ...ops, policies: [{ ...policy, mode: 'automatic' as const }] }
    expect(payload(automatic, { kind: 'execute', review }, 100)).toBeNull()
    const inverse = { ...review, rollbackOf: entry.id }
    const queued = { ...automatic, pending: [inverse] }
    const execute = { kind: 'execute', review: inverse } as const
    expect(payload(queued, execute, 100)).toEqual({ preview: review.preview, confirm: action })
    expect(payload({ ...queued, history: [] }, execute, 100)).toBeNull()
    expect(payload({ ...queued, history: [{ ...entry, rollback: null }] }, execute, 100)).toBeNull()
    expect(payload(queued, { kind: 'execute', review }, 100)).toBeNull()
  })

  it('acknowledges unresolved outcomes without issuing another operation', () => {
    const request = { kind: 'acknowledge', entry } as const
    expect(payload(ops, request, 100)).toBeNull()
    for (const status of ['running', 'verify', 'unconfirmed']) {
      const blocked = { ...ops, history: [{ ...entry, status }] }
      expect(payload(blocked, request, 100)).toEqual({ id: entry.id, confirm: action })
      expect(payload(blocked, { kind: 'preview', policy }, 100)).toBeNull()
      expect(payload(blocked, { kind: 'execute', review }, 100)).toBeNull()
    }
  })

  it('accepts plain recommendations only from Hermes reviews', () => {
    const advice: Advice = { text: 'راجع استهلاك القرص عند بلوغ ٩٠٪.', action, decision: 'review', engine: 'deepseek', problem: null }
    const review = { ...entry, action: 'hermes-review', advice }
    expect(recommendation(review, [policy])).toEqual({ ...advice, text: 'راجع استهلاك القرص عند بلوغ 90٪.' })
    const suggested: Advice = { ...advice, decision: 'suggested' }
    expect(recommendation({ ...review, advice: suggested }, [{ ...policy, mode: 'suggestion' }]))
      .toEqual({ ...suggested, text: 'راجع استهلاك القرص عند بلوغ 90٪.' })
    expect(recommendation({ ...review, status: 'running' }, [policy])).toBeNull()
    // A review the provider refused keeps its reason.
    const refused: Advice = { text: '', action: null, decision: 'none', engine: 'deepseek', problem: 'budget' }
    expect(recommendation({ ...review, status: 'unavailable', advice: refused }, [policy])).toEqual({ ...refused, text: null })
    expect(recommendation({ ...entry, advice }, [policy])).toBeNull()
    expect(recommendation({ ...review, advice: { ...advice, action: 'https://model.invalid' } }, [policy])?.action).toBeNull()
    expect(recommendation({ ...review, advice: { ...advice, decision: 'constructor' as Advice['decision'] } }, [policy])).toBeNull()
  })

  it('withholds model links, markup, hidden controls and oversized advice', () => {
    for (const text of [
      '', ' ', 'x'.repeat(2049), 'https://model.invalid', 'www.example.invalid', 'example。invalid', 'mailto:test@example.invalid',
      'text\u202ehidden', 'text\u2066hidden', 'text\u0000hidden', '<img src=x>', '[go](target)', '**approve**', '# Enable', '1. Run',
    ]) {
      const advice: Advice = { text, action, decision: 'executed', engine: 'deepseek', problem: null }
      expect(recommendation({ ...entry, action: 'hermes-review', advice }, [policy]))
        .toEqual({ ...advice, text: null })
    }
  })

  it('labels every module and distinguishes service operations in both languages', () => {
    const en = operationLabels('en')
    const ar = operationLabels('ar')
    expect(Object.keys(en.modules)).toHaveLength(10)
    for (const [id, label] of Object.entries(en.modules)) expect(ar.modules[id]).not.toBe(label)
    expect(ar.effect('restart:nginx.service')).toContain('تشغيل')
    expect(ar.effect('disable:nginx.service')).not.toBe(ar.effect('restart:nginx.service'))
    expect(ar.effect('unknown')).toBeUndefined()
    for (const id of ['renew-panel-tls', 'quarantine-temp', 'linux-health', 'hermes-review']) {
      expect(ar.effect(id)).toMatch(/[ء-ي]/)
      expect(en.effect(id)).not.toBe(ar.effect(id))
    }
    for (const id of ['flood-protect', 'network-protect', 'network-disable', 'adapt-echo', 'adapt-transport', 'adapt-web']) {
      expect(en.networkChange(id)).toBe(true)
      expect(en.effect(id)).toContain('Flood Protection within 120 seconds')
      expect(en.effect(id)).toContain('same xWHM session')
      expect(ar.effect(id)).toContain('الحماية من الإغراق خلال 120 ثانية')
      expect(ar.effect(id)).toContain('جلسة xWHM نفسها')
    }
    expect(en.networkChange('flood-check')).toBe(false)
    expect(en.effect('quarantine-temp')).toContain('does not free space')
    expect(en.effect('hermes-review')).toContain('one eligible, granted action')
    expect(en.effect('hermes-review')).toContain('AI provider you connect')
    expect(ar.effect('hermes-review')).toContain('مزوّد الذكاء الذي تربطه')
    expect(Object.values(en.modes)).toEqual(['Denied', 'Suggest only', 'Approval', 'Automatic'])
    expect(ar.modes.suggestion).toBe('اقتراح فقط')
    expect(Object.values(en.profiles)).toEqual(['Full autonomy', 'Require my approval', 'Suggest only', 'Deny'])
    expect(Object.values(ar.profiles)).toEqual(['القيادة الذاتية الكاملة', 'طلب موافقتي', 'الاقتراح فقط', 'منع التنفيذ'])
    for (const mode of ['approval', 'suggestion'] as const) {
      expect(en.profileNotes[mode]).toContain('Hermes')
      expect(ar.profileNotes[mode]).toContain('الفحوص المجدولة')
    }
    for (const decision of ['review', 'suggested', 'queued', 'executed', 'deferred', 'none'] as const) {
      expect(ar.decisions[decision]).toMatch(/[ء-ي]/)
      expect(en.decisions[decision]).not.toBe(ar.decisions[decision])
    }
  })
})
