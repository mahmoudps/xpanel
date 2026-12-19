import { type ReactNode } from 'react'
import { renderToStaticMarkup } from 'react-dom/server'
import { describe, expect, it } from 'vitest'
import { I18nProvider } from '../../../lib/i18n.tsx'
import { AssistantWorkspace } from './AssistantPage.tsx'
import { PendingChanges, RunDetails } from './AssistantHistory.tsx'
import {
  blockedReason, changeProvider, changeScope, draftFrom, settingsRequest, specialties,
  type AssistantSnapshot, type HistoryItem, type Proposal,
} from './assistant.ts'

const model = { id: 'example-model', label: 'Example model', inputPrice: 500000, outputPrice: 2000000, maxOutput: 8192 }
const provider = { id: 'sample', label: 'Sample provider', models: [model] }
const snapshot: AssistantSnapshot = {
  revision: 'revision-a', keyConfigured: true, providers: [provider],
  scopes: ['search:write', 'server:read'], allowList: [{ id: 'search.rebuild', scope: 'search:write', summary: 'Rebuild search index' }],
  settings: {
    provider: provider.id, model: model.id, enabled: true, language: 'en', specialties: ['server'],
    scopes: ['search:write', 'server:read'], allowList: ['search.rebuild'],
    budget: { dailyCost: 1234567, dailyTokens: 20000, maxSteps: 5, maxOutputTokens: 4096 },
    autorun: { enabled: false, task: '', specialties: ['server'], everyHours: 24, lastRunAt: null },
  },
  history: [], spend: { day: '2026-12-19', tokens: 25, cost: 200, requests: 1 },
}
const at = '2026-12-19T13:00:00Z'
const proposal: Proposal = {
  id: 'proposal-a', callId: 'call-a', risk: 'sensitive', reason: 'Enable a service', operation: 'service.enable',
  method: 'POST', path: '/example', arguments: { service: 'web' }, state: 'pending',
}
const item: HistoryItem = {
  id: 'record-a', actor: 'root', at, run: {
    provider: provider.id, model: model.id, mode: 'fix', specialties: ['server'], steps: 2, status: 'done',
    usage: { input: 20, output: 5 }, proposals: [proposal],
    events: [{ kind: 'assistant', at, text: '<img src="example.test">' }],
    findings: [{ title: 'Service down', area: 'web', detail: 'Unreachable', recommendation: 'Check the logs',
      evidence: ['call-a'], severity: 'high' }],
  },
}
const render = (node: ReactNode) => renderToStaticMarkup(<I18nProvider>{node}</I18nProvider>)

describe('Server assistant', () => {
  it('only posts editable settings, exact micro-USD, and the original revision', () => {
    const settings = { ...snapshot.settings, keySealed: 'omit', updatedBy: 'omit', updatedAt: at,
      autorun: { ...snapshot.settings.autorun, owner: 'omit', lastRunAt: at } }
    const draft = draftFrom({ ...snapshot, settings })
    const body = settingsRequest(draft)
    expect(body.expectedRevision).toBe(snapshot.revision)
    expect(body).not.toHaveProperty('key')
    expect(body.settings.budget.dailyCost).toBe(1234567)
    expect(body.settings.autorun).not.toHaveProperty('lastRunAt')
    expect(JSON.stringify(body)).not.toContain('omit')
    expect(settingsRequest({ ...draft, dailyUsd: '0.010001' }).settings.budget.dailyCost).toBe(10001)
    expect(settingsRequest({ ...draft, key: 'typed' }).key).toBe('typed')
    const changed = changeProvider({ ...draft, key: 'typed' }, { ...provider, id: 'other' })
    expect(settingsRequest(changed)).not.toHaveProperty('key')
  })

  it('removes automatic actions when the required scope is revoked', () => {
    const next = changeScope(draftFrom(snapshot), 'search:write', snapshot.allowList)
    expect(next.scopes).toEqual(['server:read'])
    expect(next.allowList).toEqual([])
    expect(changeScope(next, 'search:write', snapshot.allowList).allowList).toEqual([])
  })

  it('guards disabled, unconfigured, running and exhausted runs', () => {
    expect(blockedReason(snapshot)).toBeNull()
    expect(blockedReason({ ...snapshot, settings: { ...snapshot.settings, enabled: false } })).toBe('off')
    expect(blockedReason({ ...snapshot, keyConfigured: false })).toBe('missingKey')
    expect(blockedReason({ ...snapshot, history: [{ ...item, run: { ...item.run, status: 'running' } }] })).toBe('running')
    expect(blockedReason({ ...snapshot, spend: { ...snapshot.spend, cost: snapshot.settings.budget.dailyCost } })).toBe('spent')
    expect(blockedReason({ ...snapshot, spend: { ...snapshot.spend, tokens: snapshot.settings.budget.dailyTokens } })).toBe('spent')
  })

  it('renders the nine manual and scheduled areas and a blank password input on first setup', () => {
    const html = render(<AssistantWorkspace snapshot={{ ...snapshot, settings: { ...snapshot.settings, enabled: false } }} reload={async () => {}} />)
    expect(specialties).toHaveLength(9)
    expect(html.match(/Server administration/g)).toHaveLength(2)
    expect(html).toContain('type="password"')
    expect(html).toContain('Leave this blank')
    expect(html).toContain('1.234567')
    expect(html).toContain('search.rebuild')
    expect(html).not.toContain('serverAssistant.')
  })

  it('displays external text as text, links findings to evidence and keeps actions in the review tab', () => {
    const html = render(<RunDetails item={item} />)
    expect(html).toContain('&lt;img')
    expect(html).not.toContain('<img')
    expect(html).toContain('call-a')
    expect(html).toContain('Check the logs')
    expect(html).not.toContain('Approve and apply')
    const pending = render(<PendingChanges snapshot={{ ...snapshot, history: [item] }} decide={async () => {}} />)
    expect(pending).toContain('Approve and apply')
    expect(pending).toContain('Reject')
    expect(pending).toContain('service.enable')
    const unknown = { ...proposal, state: 'unknown' as const }
    expect(render(<RunDetails item={{ ...item, run: { ...item.run, proposals: [unknown] } }} />)).toContain('Unverified outcome')
  })
})
