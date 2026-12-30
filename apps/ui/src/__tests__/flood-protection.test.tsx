import { renderToStaticMarkup } from 'react-dom/server'
import { MemoryRouter } from 'react-router'
import { describe, expect, it, vi } from 'vitest'
import { ToastProvider } from '../components/Toast.tsx'
import { ApiError, apiPost, apiPut } from '../lib/api-client.ts'
import { I18nProvider } from '../lib/i18n.tsx'
import { findRouteMatch } from '../surfaces/manifests.ts'
import { FirewallPage } from '../surfaces/xwhm/security/FirewallPage.tsx'
import { confirmChange, hasPendingState, type PendingChange } from '../surfaces/xwhm/security/firewall-confirmation.ts'
import {
  baseLimit, floodDraft, hasFloodState, policyOf, requestFloodChange, trafficChange, type FloodResponse, type TrafficReport,
} from '../surfaces/xwhm/security/flood-policy.ts'
import { FloodLimits } from '../surfaces/xwhm/security/protection/FloodLimits.tsx'

// The page asks for the rules, the limits and the history, in this order.
const page = vi.hoisted(() => ({ answers: [] as unknown[], stale: false, call: 0 }))
vi.mock('../lib/live-resource.ts', async original => ({
  ...await original<typeof import('../lib/live-resource.ts')>(),
  useLiveResource: () => ({ data: page.answers[page.call++] ?? null, stale: page.stale, error: null, loading: false, reload: async () => {} }),
}))
vi.mock('../lib/auth-context.tsx', async original => ({
  ...await original<typeof import('../lib/auth-context.tsx')>(),
  useAuth: () => ({ principal: { kind: 'root', id: 'r', username: 'root' }, surface: 'xwhm', me: null }),
}))
vi.mock('../lib/api-client.ts', async original => ({
  ...await original<typeof import('../lib/api-client.ts')>(),
  apiPost: vi.fn(),
  apiPut: vi.fn(),
}))

const none = {
  pingPerSecond: null, connectionsPerAddress: null, newConnectionsPerSecond: null, newConnectionsBurst: null,
  udpPacketsPerSecond: null, webConnectionsPerAddress: null, webRequestsPerSecond: null, webRequestBurst: null,
  networkConnectionsPerSecond: null, signInPerMinute: null, quietSeconds: null, blockMinutes: null,
}
const balanced = {
  pingPerSecond: 25, connectionsPerAddress: 240, newConnectionsPerSecond: 60, newConnectionsBurst: 120,
  udpPacketsPerSecond: 120, webConnectionsPerAddress: 100, webRequestsPerSecond: 45, webRequestBurst: 90,
  networkConnectionsPerSecond: 600, signInPerMinute: 30, quietSeconds: 20, blockMinutes: 10,
}
const levels = { light: { ...balanced, webRequestsPerSecond: 90 }, balanced, strict: { ...balanced, webRequestsPerSecond: 20 } }
const policy = { ...none, enabled: true, adaptive: true, level: 'balanced' as const, webRequestBurst: 0 }
const view: FloodResponse = {
  state: 'saved', revision: 'r', policy, levels, effective: { ...policy, ...balanced, webRequestBurst: 0 },
  confirmWindowSeconds: 120, pending: null,
}
const pending: PendingChange = { id: 'change', kind: 'flood', deadline: new Date(Date.now() + 120000).toISOString(), canConfirm: true }

const limits = (data: unknown, { stale = false, error = null, waits = false }: { stale?: boolean; error?: Error | null; waits?: boolean } = {}) =>
  renderToStaticMarkup(
    <MemoryRouter><I18nProvider><ToastProvider>
      <FloodLimits flood={{ data: data as FloodResponse, stale, error, loading: false, reload: async () => {}, apply: () => {} }}
        pending={waits} change={async () => true} onAttack={() => {}} />
    </ToastProvider></I18nProvider></MemoryRouter>,
  )

function firewall(change: PendingChange | null, { stale = false, fw = {} }: { stale?: boolean; fw?: object } = {}) {
  const rules = {
    rules: [], prefixLists: [], revision: 'r', enabled: true, blockPing: false, doors: {}, countries: null, trusted: [], everyPort: true,
    observation: null, session: { ip: null }, pending: change, confirmWindowSeconds: 120, staged: null, ...fw,
  }
  Object.assign(page, { answers: [{ fw: rules, bans: null }, view], stale, call: 0 })
  const { section, page: found } = findRouteMatch('xwhm', '/whm/security/firewall')!
  return renderToStaticMarkup(
    <MemoryRouter initialEntries={['/whm/security/firewall']}><I18nProvider><ToastProvider>
      <FirewallPage surface="xwhm" section={section} page={found} />
    </ToastProvider></I18nProvider></MemoryRouter>,
  )
}
const reviewDisabled = (html: string) => /<button(?=[^>]* disabled="")[^>]*>(?:(?!<\/button>).)*Review changes/.test(html)

describe('flood limits', () => {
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
    const html = limits(measured)
    expect(html).toContain('Sustained increase')
    expect(html).toContain('Review website limit')
    expect(html).not.toContain('Review ICMP limit')
    expect(limits(measured, { stale: true })).not.toContain('Sustained increase')
    const action = 'adapt-web'
    expect(trafficChange(measured, action, now + 91)).toBeNull()
    expect(trafficChange(measured, action, now - 1)).toBeNull()
    expect(trafficChange({ ...measured, pending }, action, now)).toBeNull()
    expect(trafficChange({ ...measured, effective: { ...policy, webRequestsPerSecond: 12 } }, action, now)).toBeNull()
    const mixed = { ...traffic, proposals: { [action]: { ...target, pingPerSecond: 5 } } }
    expect(trafficChange({ ...view, traffic: mixed }, action, now)).toBeNull()
    const longer = { ...traffic, proposals: { [action]: { ...target, blockMinutes: 1440 } } }
    expect(trafficChange({ ...view, traffic: longer }, action, now)).toBeNull()
    for (const state of ['missing', 'spike', 'learning', 'stale'] as const) {
      const partial = { ...traffic, web: { ...traffic.web, state } }
      expect(limits({ ...view, traffic: partial })).not.toContain('Review website limit')
    }
    const change = trafficChange(measured, action, now)!
    expect(change).toEqual({ expectedRevision: 'r', policy: target, adapt: action })
    vi.mocked(apiPut).mockClear()
    await requestFloodChange(change, true)
    expect(apiPut).toHaveBeenCalledExactlyOnceWith('/api/server/sec/flood', { ...change, dryRun: true })
    vi.mocked(apiPut).mockClear()
  })

  it('shows the numbers of the level in the fields and counts only what is not one of them', () => {
    const html = limits(view)
    // The rate of the level stands in its field; the burst of 0 is a number of its own, not an empty one.
    expect(html).toMatch(/<input[^>]* value="45"/)
    expect(html.replaceAll(/<[^>]+>/g, '')).toContain('1 number is your own.')
    expect(floodDraft(view)).toMatchObject({ level: 'balanced', limits: { webRequestBurst: 0, webRequestsPerSecond: null } })
    expect(policyOf(floodDraft(view))).toEqual({ policy, problem: null })
    expect(baseLimit(view, 'strict', 'webRequestsPerSecond')).toBe(20)
    expect(baseLimit(view, 'own', 'webRequestsPerSecond')).toBeNull()
  })

  it('keeps what was saved before the levels, without what came with them', () => {
    const { level: _level, networkConnectionsPerSecond: _n, signInPerMinute: _s, quietSeconds: _q, blockMinutes: _b, ...earlier } = policy
    const old = { ...view, policy: earlier }
    expect(hasFloodState(old)).toBe(true)
    expect(floodDraft(old).level).toBe('earlier')
    expect(baseLimit(view, 'earlier', 'webRequestsPerSecond')).toBe(45)
    expect(baseLimit(view, 'earlier', 'blockMinutes')).toBeNull()
    expect(policyOf(floodDraft(old)).policy).not.toHaveProperty('level')
    expect(limits(old)).toContain('saved before the levels existed')
    // A server where nobody chose anything is offered the level for most servers.
    expect(floodDraft({ ...old, state: 'default' }).level).toBe('balanced')
  })

  it('refuses own numbers that limit nothing, a burst without its rate and a number outside its range', () => {
    const own = { ...floodDraft(view), level: 'own' as const, limits: none }
    expect(policyOf(own)).toEqual({ policy: null, problem: 'none' })
    expect(policyOf({ ...own, enabled: false }).policy).toEqual({ ...none, enabled: false, adaptive: false })
    expect(policyOf({ ...own, limits: { ...none, newConnectionsBurst: 5 } }).problem).toBe('rate')
    expect(policyOf({ ...own, limits: { ...none, newConnectionsPerSecond: 5, newConnectionsBurst: 0 } }).policy).not.toBeNull()
    for (const pingPerSecond of [0, 100_001, -5, 12.3]) {
      expect(policyOf({ ...own, limits: { ...none, pingPerSecond } }).policy).toBeNull()
    }
    expect(policyOf({ ...own, limits: { ...none, pingPerSecond: 1, blockMinutes: 1441 } }).policy).toBeNull()
  })

  it('tells saved network limits that do not run from effective ones', () => {
    const saved = { ...policy, adaptive: false, networkReviewed: false, pingPerSecond: 238, webRequestBurst: null }
    const inactive = { ...view, policy: saved, effective: { ...saved, pingPerSecond: null, enabled: false } }
    const warning = 'Some saved network limits are inactive'
    const html = limits(inactive)
    expect(html).toContain(warning)
    expect(html).toContain('Disabled')
    expect(html).toContain('value="238"')
    expect(policyOf(floodDraft(inactive)).policy).not.toHaveProperty('networkReviewed')
    expect(limits({ ...inactive, effective: saved })).not.toContain(warning)
    expect(limits({ ...inactive, policy: { ...saved, enabled: false } })).not.toContain(warning)
    expect(limits({ ...inactive, policy: { ...saved, pingPerSecond: null, webConnectionsPerAddress: 10 } })).not.toContain(warning)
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

  it('takes no change while one waits, and shows none of an incomplete or failed answer', () => {
    expect(reviewDisabled(limits(view, { waits: true }))).toBe(true)
    expect(hasFloodState({ ...view, effective: undefined } as unknown as FloodResponse)).toBe(false)
    expect(hasFloodState({ ...view, pending: { ...pending, kind: 'rules', deadline: '' } })).toBe(false)
    for (const html of [limits(null), limits({}), limits(null, { error: new ApiError(503, 'Unavailable') })]) {
      expect(html).not.toContain('Review changes')
      expect(html).not.toMatch(/value="45"/)
    }
  })
})

describe('a change of the firewall that waits for its confirmation', () => {
  it.each(['rules', 'flood'] as const)('is offered and sent only in the session that applied it: %s', async kind => {
    const owner = { ...pending, kind }
    const expired = { ...owner, deadline: new Date(Date.now() - 1000).toISOString() }
    vi.mocked(apiPost).mockClear()
    expect(firewall(owner)).toContain('Confirm connectivity')
    expect(firewall(owner)).toContain('Automatic rollback')
    expect(firewall(owner)).toContain(owner.deadline.slice(11, 19) + ' UTC')
    expect(firewall(owner, { stale: true })).not.toContain('Confirm connectivity')
    for (const change of [{ ...owner, canConfirm: false }, { ...owner, canConfirm: undefined }, { ...owner, canConfirm: 'true' }] as PendingChange[]) {
      const html = firewall(change)
      expect(html).toContain('Only the xWHM session')
      expect(html).not.toContain('Confirm connectivity')
      expect(await confirmChange(change, kind)).toBe(false)
    }
    expect(firewall(expired)).toContain('The confirmation window has closed')
    expect(firewall(expired)).not.toContain('Confirm connectivity')
    expect(await confirmChange(expired, kind)).toBe(false)
    expect(await confirmChange(owner, kind === 'rules' ? 'flood' : 'rules')).toBe(false)
    expect(apiPost).not.toHaveBeenCalled()
    vi.mocked(apiPost).mockResolvedValueOnce({ confirmed: true, pending: null })
    expect(await confirmChange(owner, kind)).toBe(true)
    expect(apiPost).toHaveBeenCalledExactlyOnceWith('/api/firewall/confirm', { id: owner.id })
    vi.mocked(apiPost).mockResolvedValueOnce({ confirmed: true, pending: owner })
    expect(await confirmChange(owner, kind)).toBe(false)
  })

  it('is known only with an id and a deadline', () => {
    expect(hasPendingState(null)).toBe(true)
    expect(hasPendingState(undefined)).toBe(false)
    expect(hasPendingState({ ...pending, id: '' })).toBe(false)
  })
})

describe('block rules of an earlier version', () => {
  const block = { id: 'b', port: '22', protocol: 'tcp', source: '203.0.113.7', list: null, action: 'deny', enabled: true, note: '' }
  const offer = 'Block on every port'

  it('offer to hold on every port only while they do not', () => {
    expect(firewall(null, { fw: { rules: [block], everyPort: false } })).toContain(offer)
    expect(firewall(null, { fw: { rules: [block], everyPort: true } })).not.toContain(offer)
    expect(firewall(null, { fw: { rules: [{ ...block, enabled: false }], everyPort: false } })).not.toContain(offer)
  })
})
