import { renderToStaticMarkup } from 'react-dom/server'
import { describe, expect, it, vi } from 'vitest'
import { ToastProvider } from '../components/Toast.tsx'
import { ApiError, apiPost, apiPut } from '../lib/api-client.ts'
import { I18nProvider } from '../lib/i18n.tsx'
import { findRouteMatch } from '../surfaces/manifests.ts'
import { FirewallPage } from '../surfaces/xwhm/security/FirewallPage.tsx'
import { FloodProtectionPage } from '../surfaces/xwhm/security/FloodProtectionPage.tsx'
import { confirmChange, hasPendingState, type PendingChange } from '../surfaces/xwhm/security/firewall-confirmation.ts'
import {
  floodDraft, hasFloodState, requestFloodChange, trafficChange, validateLimits, type FloodResponse, type TrafficReport,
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
const pending: PendingChange = { id: 'change', kind: 'flood', deadline: new Date(Date.now() + 120000).toISOString(), canConfirm: true }

function render(data: unknown, { stale = false, error = null, firewall = false }: { stale?: boolean; error?: Error | null; firewall?: boolean } = {}) {
  Object.assign(observation, { data, stale, error })
  const { section, page } = findRouteMatch('xwhm', firewall ? '/whm/security/firewall' : '/whm/security/flood')!
  const Page = firewall ? FirewallPage : FloodProtectionPage
  return renderToStaticMarkup(
    <I18nProvider><ToastProvider><Page surface="xwhm" section={section} page={page} /></ToastProvider></I18nProvider>,
  )
}

describe('flood protection', () => {
  it('reviews a sustained rate through the same revision and rejects expired or cross-layer suggestions', async () => {
    const now = Math.floor(Date.now() / 1000)
    const steady = { state: 'steady', rate: 10, baseline: 5, limit: null } as const
    const target = { ...policy, webRequestsPerSecond: 28 }
    const traffic: TrafficReport = {
      samples: 16, observedAt: now, echo: steady, tcp: steady, udp: steady,
      web: { state: 'sustained', rate: 520, baseline: 14, limit: 28 },
      proposals: { 'adapt-web': target },
    }
    const measured = { ...view, traffic }
    const html = render(measured)
    expect(html).toContain('Sustained increase')
    expect(html).toContain('Review website limit')
    expect(html).not.toContain('Review ICMP limit')
    expect(render(measured, { stale: true })).not.toContain('Sustained increase')
    const action = 'adapt-web'
    expect(trafficChange(measured, action, now + 91)).toBeNull()
    expect(trafficChange(measured, action, now - 1)).toBeNull()
    expect(trafficChange({ ...measured, pending }, action, now)).toBeNull()
    expect(trafficChange({ ...measured, effective: { ...policy, webRequestsPerSecond: 12 } }, action, now)).toBeNull()
    const mixed = { ...traffic, proposals: { [action]: { ...target, pingPerSecond: 5 } } }
    expect(trafficChange({ ...view, traffic: mixed }, action, now)).toBeNull()
    for (const state of ['missing', 'spike', 'learning', 'stale'] as const) {
      const partial = { ...traffic, web: { ...traffic.web, state } }
      expect(render({ ...view, traffic: partial })).not.toContain('Review website limit')
    }
    const change = trafficChange(measured, action, now)!
    expect(change).toEqual({ expectedRevision: 'r', policy: target, adapt: action })
    vi.mocked(apiPut).mockClear()
    await requestFloodChange(change, true)
    expect(apiPut).toHaveBeenCalledExactlyOnceWith('/api/server/sec/flood', { ...change, dryRun: true })
    vi.mocked(apiPut).mockClear()
  })

  it('uses the server limits without mistaking automatic values or a zero burst for overrides', () => {
    const draft = floodDraft(view)
    expect(draft.webRequestBurst).toBe('0')
    expect(draft.webRequestsPerSecond).toBe('')
    expect(validateLimits(draft).policy).toEqual(policy)
    const html = render(view)
    expect(html).toContain('317')
    expect(html).toContain('Adaptive limits')
    expect(html).toContain('Manual limits drop excess traffic.')
    expect(html).toContain('Adaptive mode also blocks that traffic from the source for 20 seconds.')
    expect(html).toContain('A firewall ping block overrides the echo limit.')
    expect(html).toContain('proxy or NAT')
    expect(html).not.toContain('Tracked addresses')
    expect(render({ ...view, effective: { ...view.effective, enabled: false } })).not.toContain('317')
  })

  it('distinguishes inactive saved network limits from effective protection', () => {
    const saved = { ...policy, adaptive: false, networkReviewed: false, pingPerSecond: 238, webRequestBurst: null }
    const effective = { ...saved, pingPerSecond: null, enabled: false }
    const inactive = { ...view, policy: saved, effective }
    const html = render(inactive)
    const warning = 'Some saved network limits are inactive'
    expect(html).toContain(warning)
    expect(html).toContain('Disabled')
    expect(html).toContain('value="238"')
    expect(html).not.toContain('>238<')
    expect(validateLimits(floodDraft(inactive)).policy).not.toHaveProperty('networkReviewed')
    expect(render({ ...inactive, effective: saved })).not.toContain(warning)
    expect(render({ ...inactive, policy: { ...saved, enabled: false } })).not.toContain(warning)
    expect(render({ ...inactive, policy: { ...saved, pingPerSecond: null, webConnectionsPerAddress: 10 } })).not.toContain(warning)
    expect(render(inactive, { stale: true })).not.toContain(warning)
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

  it.each(['rules', 'flood'] as const)('only offers and sends %s confirmation in the applying session', async kind => {
    const owner = { ...pending, kind }
    const other = { ...owner, canConfirm: false }
    const expired = { ...owner, deadline: new Date(Date.now() - 1000).toISOString() }
    const page = (change: PendingChange, stale = false) => kind === 'rules'
      ? render({ fw: { rules: [], session: {}, pending: change }, bans: null }, { firewall: true, stale })
      : render({ ...view, pending: change }, { stale })
    vi.mocked(apiPost).mockClear()
    expect(page(owner)).toContain('Confirm connectivity')
    expect(page(owner)).toContain(owner.deadline.slice(11, 19) + ' UTC')
    expect(page(owner, true)).not.toContain('Confirm connectivity')
    for (const change of [other, { ...owner, canConfirm: undefined }, { ...owner, canConfirm: 'true' }] as PendingChange[]) {
      const html = page(change)
      expect(html).toContain('Only the xWHM session')
      expect(html).not.toContain('Confirm connectivity')
      expect(await confirmChange(change, kind)).toBe(false)
    }
    expect(page(expired)).toContain('The confirmation window has closed')
    expect(page(expired)).not.toContain('Confirm connectivity')
    expect(await confirmChange(expired, kind)).toBe(false)
    expect(await confirmChange(owner, kind === 'rules' ? 'flood' : 'rules')).toBe(false)
    expect(apiPost).not.toHaveBeenCalled()
    vi.mocked(apiPost).mockResolvedValueOnce({ confirmed: true, pending: null })
    expect(await confirmChange(owner, kind)).toBe(true)
    expect(apiPost).toHaveBeenCalledExactlyOnceWith('/api/firewall/confirm', { id: owner.id })
    vi.mocked(apiPost).mockResolvedValueOnce({ confirmed: true, pending: owner })
    expect(await confirmChange(owner, kind)).toBe(false)
  })

  it('blocks changes on missing, incomplete, stale and failed responses', () => {
    expect(hasPendingState(undefined)).toBe(false)
    expect(hasPendingState({ ...pending, id: '' })).toBe(false)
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
