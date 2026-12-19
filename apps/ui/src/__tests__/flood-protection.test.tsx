import { renderToStaticMarkup } from 'react-dom/server'
import { describe, expect, it, vi } from 'vitest'
import { ToastProvider } from '../components/Toast.tsx'
import { ApiError, apiPost, apiPut } from '../lib/api-client.ts'
import { I18nProvider } from '../lib/i18n.tsx'
import { findRouteMatch } from '../surfaces/manifests.ts'
import { FirewallPage } from '../surfaces/xwhm/security/FirewallPage.tsx'
import { FloodProtectionPage } from '../surfaces/xwhm/security/FloodProtectionPage.tsx'
import {
  floodDraft, hasFloodState, requestFloodChange, validateLimits, type FloodResponse,
} from '../surfaces/xwhm/security/flood-policy.ts'

const observation = vi.hoisted(() => ({ data: null as unknown, stale: false, error: null as Error | null }))
vi.mock('../lib/live-resource.ts', async original => ({
  ...await original<typeof import('../lib/live-resource.ts')>(),
  useLiveResource: () => ({ ...observation, loading: false }),
}))
vi.mock('../lib/api-client.ts', async original => ({
  ...await original<typeof import('../lib/api-client.ts')>(),
  apiPost: vi.fn(),
  apiPut: vi.fn(),
}))

const policy = {
  enabled: true, adaptive: true, pingPerSecond: null, connectionsPerAddress: null,
  newConnectionsPerSecond: null, newConnectionsBurst: null, udpPacketsPerSecond: null,
  webConnectionsPerAddress: null, webRequestsPerSecond: null, webRequestBurst: 0,
}
const view: FloodResponse = {
  state: 'saved', revision: 'r', policy, effective: { ...policy, webRequestsPerSecond: 317 },
  confirmWindowSeconds: 120, pending: null,
}
const pending = { id: 'change', kind: 'flood', deadline: '2027-01-01T00:02:00Z' }

function render(data: unknown, { stale = false, error = null, firewall = false }: { stale?: boolean; error?: Error | null; firewall?: boolean } = {}) {
  Object.assign(observation, { data, stale, error })
  const { section, page } = findRouteMatch('xwhm', firewall ? '/whm/security/firewall' : '/whm/security/flood')!
  const Page = firewall ? FirewallPage : FloodProtectionPage
  return renderToStaticMarkup(
    <I18nProvider><ToastProvider><Page surface="xwhm" section={section} page={page} /></ToastProvider></I18nProvider>,
  )
}

describe('flood protection', () => {
  it('uses the server limits without mistaking automatic values or a zero burst for overrides', () => {
    const draft = floodDraft(view)
    expect(draft.webRequestBurst).toBe('0')
    expect(draft.webRequestsPerSecond).toBe('')
    expect(validateLimits(draft).policy).toEqual(policy)
    const html = render(view)
    expect(html).toContain('317')
    expect(html).toContain('Adaptive limits')
    expect(html).toContain('proxy or NAT')
    expect(html).not.toContain('Tracked addresses')
    expect(render({ ...view, effective: { ...view.effective, enabled: false } })).not.toContain('317')
  })

  it('checks decimal integers, burst dependencies and both boundaries before review', () => {
    const draft = { ...floodDraft(view), adaptive: false, newConnectionsBurst: '0' }
    expect(validateLimits(draft).errors).toEqual({ webRequestBurst: 'rate', newConnectionsBurst: 'rate' })
    const empty = { ...draft, newConnectionsBurst: '', webRequestBurst: '' }
    expect(validateLimits(empty).noLimits).toBe(true)
    expect(validateLimits({ ...empty, enabled: false }).policy).not.toBeNull()
    const ready = { ...draft, newConnectionsPerSecond: '100000', webRequestsPerSecond: '1' }
    expect(validateLimits(ready).policy?.newConnectionsBurst).toBe(0)
    for (const pingPerSecond of ['0', '100001', '-5', '12.3', '1e3', 'N/A']) {
      expect(validateLimits({ ...ready, pingPerSecond }).policy).toBeNull()
    }
    expect(validateLimits({ ...ready, webRequestBurst: '-1' }).errors.webRequestBurst).toBe('burst')
  })

  it('reviews both saves and resets without sending an apply or client defaults', async () => {
    const save = { expectedRevision: 'r', policy }
    const reset = { expectedRevision: 'r' }
    await requestFloodChange(save, true)
    await requestFloodChange(reset, true)
    expect(apiPut).toHaveBeenCalledExactlyOnceWith('/api/server/sec/flood', { ...save, dryRun: true })
    expect(apiPost).toHaveBeenCalledExactlyOnceWith('/api/server/sec/flood/reset', { ...reset, dryRun: true })
    await requestFloodChange(save, false)
    await requestFloodChange(reset, false)
    expect(apiPut).toHaveBeenLastCalledWith('/api/server/sec/flood', save)
    expect(apiPost).toHaveBeenLastCalledWith('/api/server/sec/flood/reset', reset)
  })

  it('confirms only the change under review and links to the other page', () => {
    const active = render({ ...view, pending })
    expect(active).toContain('Confirm connectivity')
    expect(active).toContain('Automatic rollback')
    expect(active).toMatch(/<button[^>]+disabled=""[^>]*>.*?Review changes/)
    const rules = render({ ...view, pending: { ...pending, kind: 'rules' } })
    expect(rules).not.toContain('Confirm connectivity')
    expect(rules).toContain('href="/whm/security/firewall"')
    const firewall = render({ fw: { rules: [], session: {}, pending }, bans: null }, { firewall: true })
    expect(firewall).toContain('href="/whm/security/flood"')
    expect(firewall).not.toContain('Confirm connectivity')
    expect(firewall).not.toContain('Temporary bans (0)')
  })

  it('blocks changes on missing, incomplete, stale and failed responses', () => {
    expect(hasFloodState({ ...view, effective: undefined } as unknown as FloodResponse)).toBe(false)
    expect(hasFloodState({ ...view, pending: { ...pending, kind: 'rules', deadline: '' } })).toBe(false)
    for (const html of [
      render(null), render({}), render({ ...view, pending }, { stale: true }),
      render(null, { error: new ApiError(503, 'Unavailable') }),
    ]) {
      expect(html).toContain('Unverified')
      expect(html).not.toContain('Confirm connectivity')
      expect(html).not.toContain('317')
      expect(html).toMatch(/<button[^>]+disabled=""[^>]*>.*?Review changes/)
    }
  })
})
