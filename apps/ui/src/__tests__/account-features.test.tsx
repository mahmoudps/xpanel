import { renderToStaticMarkup } from 'react-dom/server'
import { MemoryRouter } from 'react-router'
import { describe, expect, it, vi } from 'vitest'
import { ToastProvider } from '../components/Toast.tsx'
import { findRouteMatch } from '../surfaces/manifests.ts'
import { EmailAccountsPage } from '../surfaces/xpanel/email/EmailAccountsPage.tsx'
import { BackupWizardPage } from '../surfaces/xpanel/files/BackupWizardPage.tsx'
import { FtpAccountsPage } from '../surfaces/xpanel/files/FtpAccountsPage.tsx'
import { WebStatisticsPage, webStatsEngines } from '../surfaces/xpanel/ops/MetricsPages.tsx'
import { AccountSecurityPage } from '../surfaces/xpanel/ops/SecurityPages.tsx'
import { I18nProvider } from '../lib/i18n.tsx'
import type { RoutePageDef } from '../lib/types.ts'
import { FEATURE_GROUPS, XPANEL_FEATURE_CATALOG } from '../surfaces/xwhm/accounts/feature-catalog.ts'
import { useToolGroups } from '../themes/tools-grid/tools.ts'

const session = vi.hoisted(() => ({ data: {} as unknown, disabledFeatures: [] as string[] }))
vi.mock('../lib/live-resource.ts', async (original) => ({
  ...await original<typeof import('../lib/live-resource.ts')>(),
  useLiveResource: () => ({ data: session.data, loading: false, stale: false }),
}))

vi.mock('../lib/auth-context.tsx', () => ({
  useAuth: () => ({
    surface: 'xpanel',
    me: { principal: { kind: 'user' }, disabledFeatures: session.disabledFeatures },
    canAccessPage: (page: RoutePageDef) => !['git', 'ftp', 'mariadb'].includes(page.id),
  }),
}))

function VisibleTools() {
  const groups = useToolGroups()
  return <>{groups.flatMap(group => group.tools).map(tool => <span key={tool.id}>{tool.id}</span>)}</>
}

function renderAccount(path: string, Page: typeof AccountSecurityPage) {
  const { section, page } = findRouteMatch('xpanel', path)!
  return renderToStaticMarkup(
    <I18nProvider><MemoryRouter><ToastProvider><Page surface="xpanel" section={section} page={page} /></ToastProvider></MemoryRouter></I18nProvider>,
  )
}

describe('account plan features', () => {
  it('uses the enforced ids for both languages and has a filter for every group', () => {
    const ids = XPANEL_FEATURE_CATALOG.map(f => f.key)
    expect(ids).toEqual(expect.arrayContaining(['file-manager', 'email-accounts', 'mysql-databases', 'ssh-access', 'terminal']))
    expect(ids).not.toContain('filemanager')
    expect(new Set(ids).size).toBe(ids.length)
    expect(new Set(XPANEL_FEATURE_CATALOG.map(f => f.groupId))).toEqual(new Set(FEATURE_GROUPS.map(g => g.id)))
  })

  it('removes unavailable tools from the grid and search without hiding other tools in their groups', () => {
    const html = renderToStaticMarkup(<I18nProvider><VisibleTools /></I18nProvider>)
    for (const id of ['git', 'ftp', 'mariadb']) expect(html).not.toContain('>' + id + '<')
    for (const id of ['file-manager', 'postgresql']) expect(html).toContain('>' + id + '<')
  })

  it('hides disabled security counts and token management while keeping session controls', () => {
    const authPersonal = { state: 'ready', canReadSshKeys: false, canReadApiTokens: false, canReadSessions: true }
    session.data = { summary: { authPersonal, accountSecuritySummary: { activeSessions: 1 } }, sessions: [] }
    const html = renderAccount('/security/account', AccountSecurityPage)
    expect(html).toContain('Active sessions')
    expect(html).not.toContain('SSH keys')
    expect(html).not.toContain('API tokens')
    Object.assign(authPersonal, { canReadSshKeys: true, canReadApiTokens: true })
    const allowed = renderAccount('/security/account', AccountSecurityPage)
    expect(allowed).toContain('SSH keys')
    expect(allowed).toContain('API tokens')
  })

  it('keeps Webalizer available without showing disabled AWStats reports or editor', () => {
    session.disabledFeatures = ['metrics-editor', 'web-stats-awstats']
    session.data = {
      engines: { webalizer: { entitled: true, installed: true }, awstats: { entitled: false }, analog: { entitled: false } },
      sites: [{ site: 'example.test', selected: [], schemes: { https: { pendingBytes: 0 }, http: { pendingBytes: 0 } } }],
      months: [], schedule: {}, choice: { choosable: [] }, geoip: {},
    }
    const html = renderAccount('/metrics/web-stats', WebStatisticsPage)
    expect(html).toContain('Webalizer snapshot')
    expect(html).not.toContain('Monthly summary')
    expect(html).not.toContain('Top URLs')
    expect(html).not.toContain('Metrics editor')
    expect(html).not.toContain('Unique visitors')
  })

  it('offers only the statistics engines the server has installed', () => {
    const engines = {
      analog: { entitled: true, installed: true },
      awstats: { entitled: true, installed: true },
      webalizer: { entitled: true, installed: false },
    }
    expect(webStatsEngines(engines)).toEqual({ offered: ['awstats', 'analog'], missing: ['webalizer'] })
    expect(webStatsEngines({ ...engines, awstats: { entitled: false, installed: false } })).toEqual({ offered: ['analog'], missing: ['webalizer'] })
  })

  it('keeps only the permitted tools on shared file and mail pages', () => {
    session.disabledFeatures = ['ftp-connections', 'anonymous-ftp', 'file-restoration', 'cron-jobs', 'website-backups', 'connect-devices', 'domains']
    session.data = null
    const ftp = renderAccount('/files/ftp', FtpAccountsPage)
    expect(ftp).not.toContain('Active FTP sessions')
    expect(ftp).not.toContain('Anonymous FTP')
    expect(ftp).toContain('FTP report')
    const backup = renderAccount('/files/backup', BackupWizardPage)
    expect(backup).toContain('Account archives')
    expect(backup).not.toContain('Partial restore wizard')
    expect(backup).not.toContain('Website backups')
    session.data = { users: [{ id: 'm', login: 'test@example.test', services: { email: true } }], domains: [] }
    const mailbox = renderAccount('/email/accounts', EmailAccountsPage)
    expect(mailbox).toContain('Open Webmail')
    expect(mailbox).not.toContain('Devices')
    session.disabledFeatures = []
    expect(renderAccount('/email/accounts', EmailAccountsPage)).toContain('Devices')
  })

  it('names the other FTP name of a moved login, with the button that removes it', () => {
    session.disabledFeatures = ['ftp-connections', 'anonymous-ftp', 'web-stats-ftp']
    const login = { id: 'f', login: 'bob@bob.example', services: { email: false, ftp: true, webdisk: false }, mailboxQuotaMb: 'unlimited', ftpDir: '' }
    const page = (names: object) => {
      session.data = { users: [{ ...login, ...names }], domains: [], primaryDomain: 'bob.example', sessions: [] }
      return renderAccount('/files/ftp', FtpAccountsPage)
    }
    const moved = page({ ftpLogin: 'bob' })
    expect(moved.replace(/<[^>]+>/g, '')).toContain('Also signs in as bob')
    expect(moved).toContain('aria-label="Remove the name bob"')
    expect(page({})).not.toContain('Also signs in as')
  })
})
