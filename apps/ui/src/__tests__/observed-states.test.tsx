import type { ComponentType } from 'react'
import { renderToStaticMarkup } from 'react-dom/server'
import { MemoryRouter } from 'react-router'
import { afterEach, describe, expect, it, vi } from 'vitest'
import { DataTable } from '../components/DataTable.tsx'
import { runningState } from '../components/RunningBadge.tsx'
import { ToastProvider } from '../components/Toast.tsx'
import { I18nProvider } from '../lib/i18n.tsx'
import type { WorkspacePageProps } from '../surfaces/xwhm/security/types.ts'
import { findRouteMatch } from '../surfaces/manifests.ts'
import AuditLogPage from '../surfaces/xwhm/monitoring/AuditLogPage.tsx'
import JobsPage from '../surfaces/xwhm/monitoring/JobsPage.tsx'
import { AccountIsolationPage } from '../surfaces/xwhm/security/AccountIsolationPage.tsx'
import { FirewallPage } from '../surfaces/xwhm/security/FirewallPage.tsx'
import { SecurityAdvisorPage } from '../surfaces/xwhm/security/SecurityAdvisorPage.tsx'
import { WafPage } from '../surfaces/xwhm/security/WafPage.tsx'
import { newerReleases, type ReleaseChannelView } from '../surfaces/xwhm/server/ReleaseChannel.tsx'
import UpgradePage from '../surfaces/xwhm/server/UpgradePage.tsx'
import { renderLoaded } from './live-loaders.ts'

vi.mock('../lib/live-resource.ts', async original =>
  (await import('./live-loaders.ts')).withRecordedLoaders(await original()))
vi.mock('../lib/auth-context.tsx', async original => ({
  ...await original<typeof import('../lib/auth-context.tsx')>(),
  useAuth: () => ({ principal: { kind: 'root', id: 'r', username: 'root' }, surface: 'xwhm', me: null }),
}))

/** Renders `Page` at `route`; `replies` answers each path (without its query), anything else fails. */
function page(Page: ComponentType<WorkspacePageProps>, route: string) {
  const { section, page: found } = findRouteMatch('xwhm', route)!
  return () => renderToStaticMarkup(
    <MemoryRouter initialEntries={[route]}>
      <I18nProvider>
        <ToastProvider><Page surface="xwhm" section={section} page={found} /></ToastProvider>
      </I18nProvider>
    </MemoryRouter>,
  )
}

/** The page's text without its markup: numbers sit in elements of their own. */
const text = (html: string) => html.replaceAll(/<[^>]+>/g, '')

const asked: string[] = []
function reply(replies: Readonly<Record<string, unknown>>) {
  vi.spyOn(globalThis, 'fetch').mockImplementation(async (input) => {
    const url = String(input)
    asked.push(url)
    const body = replies[url.split('?')[0]!]
    return new Response(JSON.stringify(body ?? { code: 'NOT_FOUND', detail: 'missing' }), {
      status: body === undefined ? 404 : 200,
      headers: { 'Content-Type': 'application/json' },
    })
  })
}

afterEach(() => {
  asked.length = 0
  vi.restoreAllMocks()
})

const gated = 'ModSecurity is not installed on this server'
const waf = (saved: boolean, active: boolean | null) => ({
  state: 'saved',
  revision: 'r',
  clientMaxBodyMb: 128,
  policy: {
    requestsPerSecond: null, burst: null, deniedResponse: 403, denyIps: [], denyPaths: [],
    denyUserAgents: [], modsecurity: saved,
  },
  observation: {
    observedAt: '2026-12-22T00:00:00.000Z',
    modsecurity: active ? { state: 'verified' } : { state: 'host_gated', message: gated },
    active: { lists: false, modsecurity: active, engine: active ? 'On' : null },
  },
})
const firewall = (enabled: boolean, filtering: boolean) => ({
  rules: [], prefixLists: [], revision: 'r', enabled, blockPing: false, doors: {}, countries: null, trusted: [], everyPort: true,
  session: { ip: null }, pending: null,
  confirmWindowSeconds: 90, staged: null,
  observation: { state: 'read', filtering, trafficLimits: false, bans: false, observedAt: '2026-12-22T00:00:00.000Z' },
})

describe('a status is what the host runs, not what is saved', () => {
  it('reads a saved switch against the observation', () => {
    expect(runningState(true, true)).toBe('running')
    expect(runningState(true, false)).toBe('not-running')
    expect(runningState(false, false)).toBe('off')
    expect(runningState(false, true)).toBe('running')
    expect(runningState(true, null)).toBe('unknown')
    expect(runningState(false, undefined)).toBe('unknown')
  })

  it('names a firewall engine that is saved on but not installed, and why it cannot run', async () => {
    reply({ '/api/server/sec/waf': waf(true, false) })
    const html = await renderLoaded(page(WafPage, '/whm/security/waf'))
    expect(html).toContain('Not installed')
    expect(html).toContain(gated)
    expect(html).toContain('The attack rules are not installed')
    expect(html).not.toContain('Stopping attacks')
    reply({ '/api/server/sec/waf': waf(true, true) })
    expect(await renderLoaded(page(WafPage, '/whm/security/waf'))).toContain('Stopping attacks')
  })

  it('shows the firewall as active only while its rules are loaded', async () => {
    reply({ '/api/firewall': firewall(true, false), '/api/firewall/bans': { state: 'read', bans: [], observedAt: '' } })
    expect(await renderLoaded(page(FirewallPage, '/whm/security/firewall'))).toContain('Saved on, not running')
  })

  it('counts the account limits the host enforces instead of "Verified"', async () => {
    const isolation = (on: boolean, application: string) => ({
      '/api/server/security-tools/isolation/policy': {
        revision: 'j', policy: { privateTmp: true, hiddenHomes: true, systemView: on, exceptions: [] }, observation: { application: 'applied' },
      },
      '/api/server/sec/compiler-access': {
        revision: 'c', policy: { restricted: on, accountIds: [] }, accounts: [],
        observation: { application: on ? 'applied' : 'unmanaged', commands: [], hook: { available: true, installed: on } },
      },
      '/api/server/sec/fork-bomb': {
        revision: 'f', policy: { enabled: true }, observation: { application, expectedUsers: 1, limitedUsers: 0, slices: null },
      },
      '/api/server/sec/php-functions': {
        revision: 'p', disabled: [], available: [], alwaysDisabled: [], observation: { application: 'no_sites', files: 0, matching: 0 },
      },
    })
    const render = page(AccountIsolationPage, '/whm/security/isolation')
    reply(isolation(false, 'drift'))
    const some = await renderLoaded(render)
    expect(text(some)).toContain('Limits in force: 2 of 5')
    expect(some).not.toContain('>Verified<')
    reply(isolation(true, 'applied'))
    expect(text(await renderLoaded(render))).toContain('Limits in force: 5 of 5')
  })

  it('counts nothing in the advisor before its checks ran', () => {
    const html = page(SecurityAdvisorPage, '/whm/security')()
    expect(html).toContain('Running the checks')
    expect(html).not.toContain('0 protected')
  })

  it('counts a control the host does not run as a problem and recommends a second factor', async () => {
    reply({
      '/api/server/ssh': { host: { signIn: { passwordAuth: false, rootLogin: 'prohibit-password' } } },
      '/api/firewall': firewall(true, false),
      '/api/server/sec/waf': waf(true, false),
      '/api/server/sec/ssh-autoban': { enforcement: 'not_enforced', policy: { enabled: true, failures: 5 }, banned: [] },
      '/api/server/root-password': { canChange: true, requiredStrength: 0, secondFactor: false },
    })
    const html = await renderLoaded(page(SecurityAdvisorPage, '/whm/security'))
    expect(html).toContain('2 protected')
    expect(html).toContain('4 attention')
    expect(html).toContain(`Saved on, not running: ${gated}`)
    expect(html).toContain('its rules are not loaded on the server')
    expect(html).toContain('does not refuse the banned addresses')
    expect(html).toContain('The administrator has no second factor')
  })

  it('names why an upgrade cannot run instead of "Verified"', async () => {
    const plan = {
      revision: 'r', current: { version: '0.1.222' }, staged: [], availability: { available: true }, trust: { publicKeyPresent: true },
    }
    const render = async (change: object) => {
      reply({ '/api/server/update-preferences': { revision: 'p', tier: 'stable', updates: 'manual', majorDelayDays: 0 }, '/api/server/upgrade': { ...plan, ...change } })
      return renderLoaded(page(UpgradePage as ComponentType<WorkspacePageProps>, '/whm/server/upgrade'))
    }
    expect(await render({})).toContain('Ready to upgrade')
    const blocked = await render({ availability: { available: false, reason: 'the service did not answer' } })
    expect(blocked).toContain('Upgrades cannot run now')
    expect(blocked).toContain('the service did not answer')
    expect(blocked).not.toContain('>Verified<')
    expect(await render({ trust: { publicKeyPresent: false } })).toContain('No publisher key')
  })

  it('lists published and staged releases together, and marks a security fix', async () => {
    const release = { date: '2027-01-12', security: false, staged: false }
    const channel = {
      state: 'read', reason: null, checkedAt: '2027-01-14T02:47:12Z', nextCheckAt: null,
      releases: [{ ...release, version: '0.1.10' }, { ...release, version: '0.1.9', security: true, staged: true }],
    }
    const plan = {
      revision: 'r', current: { version: '0.1.8' }, staged: ['0.1.11', '0.1.9'], channel, availability: { available: true }, trust: { publicKeyPresent: true },
    }
    expect(newerReleases(channel as ReleaseChannelView, plan.staged).map(({ version, staged, date }) => [version, staged, date])).toEqual([
      ['0.1.11', true, null], ['0.1.10', false, '2027-01-12'], ['0.1.9', true, '2027-01-12'],
    ])
    const render = async (change: object) => {
      reply({
        '/api/server/update-preferences': { revision: 'p', tier: 'stable', updates: 'security', majorDelayDays: 0 },
        '/api/server/upgrade': { ...plan, channel: { ...channel, ...change } },
      })
      return text(await renderLoaded(page(UpgradePage as ComponentType<WorkspacePageProps>, '/whm/server/upgrade')))
    }
    const shown = await render({})
    expect(shown).toContain('Security fix')
    expect(shown).toContain('Automatic for security releases only')
    expect(shown).toContain('Last check 2027-01-14 02:47')
    expect(shown.match(/Fetch(?!ed)/g)).toHaveLength(1)
    expect(shown.match(/Start upgrade/g)).toHaveLength(2)
    expect(await render({ reason: 'index_older' })).toContain('The list of releases is older than the last accepted one')
  })

  it('names the last change of the release with its versions, result and reason', async () => {
    const change = {
      id: 'c1', fromVersion: '0.1.284', toVersion: '0.1.285', status: 'failed', error: 'the panel did not answer',
      actor: 'root', createdAt: '2026-12-31T08:00:00.000Z', finishedAt: '2026-12-31T08:04:00.000Z',
    }
    const render = async (latest: object | null) => {
      reply({
        '/api/server/update-preferences': { revision: 'p', tier: 'stable', updates: 'manual', majorDelayDays: 0 },
        '/api/server/upgrade': { revision: 'r', current: { version: '0.1.284' }, staged: [], availability: { available: true }, trust: { publicKeyPresent: true } },
        '/api/server/upgrade/status': { latest, history: latest ? [latest] : [] },
      })
      return text(await renderLoaded(page(UpgradePage as ComponentType<WorkspacePageProps>, '/whm/server/upgrade')))
    }
    const failed = await render(change)
    expect(failed).toMatch(/Last change: 0\.1\.284 to 0\.1\.285, 2026-12-31 \d\d:\d\d.*\. Failed/)
    expect(failed).toContain('the panel did not answer')
    expect(failed).toContain('Upgrade statusFailed')
    expect(await render({ ...change, status: 'succeeded', error: null })).toMatch(/0\.1\.284 to 0\.1\.285.*\. Succeeded/)
    const never = await render(null)
    expect(never).toContain('Upgrade statusIdle')
    expect(never).not.toContain('Last change')
  })
})

describe('lists the server pages and searches', () => {
  const entry = {
    id: '8740', at: '2026-12-22T00:00:00.000Z', actor: 'root', action: 'handoff.issued', label: 'Opened an account',
    target: 'account:x', detail: {}, outcome: 'ok',
  }
  const auditPage = page(AuditLogPage as ComponentType<WorkspacePageProps>, '/whm/audit')
  const audit = (chain: object) => ({
    '/api/audit': { entries: [entry], total: 8740 },
    '/api/audit/integrity': { chain: { lastSeq: 1, brokenAtSeq: null, entriesVerified: 0, totalEntries: 8740, ...chain } },
  })

  it('shows the state of the audit chain and the size of the whole log', async () => {
    reply(audit({ status: 'verified', entriesVerified: 8740 }))
    const html = await renderLoaded(auditPage)
    expect(html).toContain('Integrity verified: 8,740 entries')
    expect(text(html)).toContain('1-25 of 8,740')
    expect(asked).toContain('/api/audit?limit=25&offset=0')
    reply(audit({ status: 'unverified', entriesVerified: 8585 }))
    expect(await renderLoaded(auditPage)).toContain('8,585 entries verified, 155 have no seal')
    reply(audit({ status: 'broken', brokenAtSeq: 17 }))
    expect(await renderLoaded(auditPage)).toContain('The chain is broken at entry 17')
    expect(auditPage()).toContain('Checking the integrity of the log')
  })

  it('asks for one page of jobs and shows how many there are', async () => {
    reply({ '/api/jobs': { jobs: [], total: 53 } })
    expect(text(await renderLoaded(page(JobsPage as ComponentType<WorkspacePageProps>, '/whm/jobs')))).toContain('1-25 of 53')
    expect(asked).toContain('/api/jobs?limit=25&offset=0')
  })

  it('shows every row the server answered and never sorts a part of the list', () => {
    const rows = Array.from({ length: 10 }, (_, n) => ({ id: `row-${n}` }))
    const html = renderToStaticMarkup(
      <I18nProvider>
        <DataTable
          rows={rows}
          columns={[{ id: 'id', header: 'Id', cell: row => row.id, sortValue: row => row.id }]}
          getRowId={row => row.id}
          serverPage={{ page: 3, pageSize: 25, total: 60, query: '', onChange: () => {} }}
        />
      </I18nProvider>,
    )
    for (const row of rows) expect(html).toContain(row.id)
    expect(text(html)).toContain('51-60 of 60')
    expect(html).not.toContain('Sort by')
  })
})
