import { useEffect, useState, type ReactNode } from 'react'
import { Link } from 'react-router'
import { Bdi } from '../../components/Bdi.tsx'
import { ErrorState } from '../../components/ErrorState.tsx'
import { Skeleton } from '../../components/Skeleton.tsx'
import { apiGet, ApiError } from '../../lib/api-client.ts'
import { PluginAnchor, usePluginLinks, type PluginLink } from '../../surfaces/PluginLinks.tsx'
import { formatBytes, formatDateTime, formatNumber } from '../../lib/formatters.ts'
import { useAuth } from '../../lib/auth-context.tsx'
import { useI18n } from '../../lib/i18n.tsx'
import { useLiveResource } from '../../lib/live-resource.ts'
import type { AccountHomePayload, LimitValue } from '../../surfaces/xpanel/general/shared.tsx'
import { OVERVIEW_VIEW } from './catalog.ts'
import { ToolsHome } from './ToolsHome.tsx'
import { useColumnCount } from './tools.ts'

const MIB = 1024 * 1024

interface StatRow {
  readonly id: string
  readonly label: string
  // null when the server reports no observation; shown as such, never as zero.
  readonly used: number | null
  // undefined when the plan sets no limit for the value.
  readonly limit: number | 'unlimited' | undefined
  readonly format: (value: number) => string
}

function limitInBytes(value: LimitValue | undefined, unitBytes: number): number | 'unlimited' | undefined {
  if (value === undefined) return undefined
  return value === 'unlimited' ? 'unlimited' : value * unitBytes
}

function limitCount(value: LimitValue | undefined): number | 'unlimited' | undefined {
  return value === undefined ? undefined : value
}

// The pages a count belongs to. It is left out when they are all closed to the reader.
const COUNT_PAGES: Readonly<Record<string, readonly string[]>> = {
  'addon-domains': ['domains'], subdomains: ['domains'], aliases: ['domains'],
  mailboxes: ['email-accounts'], ftp: ['ftp'], databases: ['mariadb', 'postgresql'],
}

export const isStatShown = (id: string, disabledPages: readonly string[] | undefined) =>
  !COUNT_PAGES[id]?.every(page => disabledPages?.includes(page))

function buildStats(data: AccountHomePayload | null, t: (key: string) => string, bytes: (n: number) => string, count: (n: number) => string): StatRow[] {
  const domainsOf = (kind: string) => data?.domains.filter(domain => domain.kind === kind).length ?? null
  // The plan does not count the account's own FTP login, which has the account's name.
  const counted = (service: 'email' | 'ftp', name?: string) => service !== 'ftp' || name !== data?.account.username
  const usersOf = (service: 'email' | 'ftp') => data?.serviceUsers?.filter(user => user.services[service] && counted(service, user.ftpLogin)).length ?? null
  const usage = data?.usage
  const caps = data?.plan.caps
  const resources = data?.plan.resources
  return [
    { id: 'disk', label: t('toolsGrid.info.diskUsage'), used: usage?.diskBytes ?? null, limit: limitInBytes(resources?.diskMb, MIB), format: bytes },
    { id: 'addon-domains', label: t('toolsGrid.info.addonDomains'), used: domainsOf('addon'), limit: limitCount(caps?.addonDomains), format: count },
    { id: 'processes', label: t('toolsGrid.info.processes'), used: usage?.processCount ?? null, limit: limitCount(resources?.maxProcesses), format: count },
    { id: 'bandwidth', label: t('toolsGrid.info.bandwidth'), used: usage?.bandwidthMonth?.totalBytes ?? null, limit: usage?.bandwidthMonth?.limitBytes ?? limitInBytes(resources?.bandwidthMbMonth, MIB), format: bytes },
    { id: 'memory', label: t('toolsGrid.info.memory'), used: usage?.memoryBytes ?? null, limit: limitInBytes(resources?.memoryMb, MIB), format: bytes },
    { id: 'subdomains', label: t('toolsGrid.info.subdomains'), used: domainsOf('subdomain'), limit: limitCount(caps?.subdomains), format: count },
    { id: 'aliases', label: t('toolsGrid.info.aliases'), used: domainsOf('alias'), limit: limitCount(caps?.aliases), format: count },
    { id: 'mailboxes', label: t('toolsGrid.info.emailAccounts'), used: usersOf('email'), limit: limitCount(caps?.mailboxes), format: count },
    { id: 'ftp', label: t('toolsGrid.info.ftpAccounts'), used: usersOf('ftp'), limit: limitCount(caps?.ftpAccounts), format: count },
    { id: 'databases', label: t('toolsGrid.info.databases'), used: data?.databases?.filter(db => db.trashedAt === null).length ?? null, limit: limitCount(caps?.databases), format: count },
  ]
}

// The heights of the panels, from what they hold: two facts, two statistics and two plugins to a row, and the lines a
// notice needs at about 80 letters each. tools-grid.css draws exactly this; an Arabic line is 2px higher.
const NOTICE_LETTERS = 80
const PLUGINS_IN_ROW = 2
const PANEL = 70
const rows = (count: number, height: number, gap: number) => count * height + Math.max(0, count - 1) * gap

const STATS_IN_ROW = 2
export interface PanelContent {
  readonly notices: readonly { readonly title: string; readonly body: string }[]
  readonly stats: number
  readonly plugins: number
}

export function panelsHeight({ notices, stats, plugins }: PanelContent, locale: string): number {
  const line = (height: number) => height + (locale === 'ar' ? 2 : 0)
  const lines = (text: string) => Math.max(1, Math.ceil(text.length / NOTICE_LETTERS))
  const notice = notices.reduce((sum, item) => sum + line(22) * lines(item.title) + 4 + line(20) * lines(item.body), 0)
  const panels = [
    ...(notices.length ? [PANEL + notice + (notices.length - 1) * 12] : []),
    PANEL + rows(3, line(18) + 8 + line(22), 16) + 56,
    ...(plugins ? [PANEL + rows(Math.ceil(plugins / PLUGINS_IN_ROW), 44, 4)] : []),
    PANEL + rows(Math.ceil(stats / STATS_IN_ROW), line(20) + 8 + line(20) + 8 + 8, 16),
  ]
  return panels.reduce((sum, height) => sum + height, 0) + (panels.length - 1) * 16
}
const ERROR_HEIGHT = 200

// What the panels took on the last visit is reserved on the next, so the sections stand still while the data loads.
const RESERVED_KEY = 'xpanel_tools_grid_panels'
function readReserved(): number | null {
  try {
    return Number(window.localStorage.getItem(RESERVED_KEY)) || null
  } catch {
    return null
  }
}
function keepReserved(height: number): void {
  try {
    window.localStorage.setItem(RESERVED_KEY, String(height))
  } catch {
    // Storage can be unavailable; the usual height is reserved then.
  }
}

/** How long one column holds its tools back for the notices that stand above them. */
const NOTICES_WAIT_MS = 3000

/**
 * The account's tools home. Its panels report their content together once both reads have answered; until then the
 * height of the last visit is reserved. A later live update changes a panel, never the columns of the tools beside it.
 * In one column the notices stand above the tools, which are drawn once it is known whether there are any; an account
 * that does not answer in time gets its tools first and the notices under them.
 */
export function AccountHome() {
  const { locale, t } = useI18n()
  const { me } = useAuth()
  const plugins = usePluginLinks()
  const { data, error: failure, reload } = useLiveResource(signal => apiGet<AccountHomePayload>('/api/account/home', { signal }))
  const error = failure && (failure instanceof ApiError && failure.message ? failure.message : t('states.errorDefaultBody'))
  const stats = buildStats(null, t, String, String).filter(row => isStatShown(row.id, me?.disabledPages)).length

  const state = error ? 'error' : data && plugins ? 'read' : 'reserved'
  const [reserved, setReserved] = useState(() => ({ state: 'reserved', height: readReserved() ?? panelsHeight({ notices: [], stats, plugins: 0 }, locale) }))
  if (state !== 'reserved' && reserved.state !== state) {
    const notices = (data?.announcements ?? []).map(item => ({ title: item.title[locale] || item.title.en, body: item.body[locale] || item.body.en }))
    setReserved({ state, height: state === 'error' ? ERROR_HEIGHT : panelsHeight({ notices, stats, plugins: plugins?.length ?? 0 }, locale) })
  }

  useEffect(() => {
    if (reserved.state === 'read') keepReserved(reserved.height)
  }, [reserved])

  const oneColumn = useColumnCount() === 1
  const [noticesAt, setNoticesAt] = useState<'open' | 'above' | 'below'>('open')
  if (noticesAt === 'open' && state !== 'reserved') setNoticesAt(state === 'read' ? 'above' : 'below')
  useEffect(() => {
    const timer = window.setTimeout(() => setNoticesAt(at => (at === 'open' ? 'below' : at)), NOTICES_WAIT_MS)
    return () => window.clearTimeout(timer)
  }, [])

  const read = state === 'read' ? data : null
  const notices = read && read.announcements.length > 0 ? <Notices items={read.announcements} /> : null
  const above = oneColumn && noticesAt === 'above'

  return (
    <ToolsHome
      title={t('toolsGrid.homeTitle')}
      lead={above ? notices : null}
      waiting={oneColumn && noticesAt === 'open'}
      aside={<>{above ? null : notices}<AccountInfo data={read} plugins={plugins ?? []} error={error} onRetry={reload} /></>}
      asideHeight={reserved.height}
    />
  )
}

function Notices({ items }: { readonly items: AccountHomePayload['announcements'] }) {
  const { locale, t } = useI18n()
  return (
    <section className="tg-panel" aria-labelledby="tg-info-notices">
      <h2 id="tg-info-notices" className="tg-panel__title">{t('toolsGrid.info.notices')}</h2>
      <ul className="tg-notices">
        {items.map(item => (
          <li key={item.id} className="tg-notice" data-severity={item.severity}>
            <p className="tg-notice__title">{item.title[locale] || item.title.en}</p>
            <p className="tg-notice__body">{item.body[locale] || item.body.en}</p>
          </li>
        ))}
      </ul>
    </section>
  )
}

// The panels at the head of the last column, under the notices: General Information, Statistics, then the plugins.
function AccountInfo({ data, plugins, error, onRetry }: {
  readonly data: AccountHomePayload | null
  readonly plugins: readonly PluginLink[]
  readonly error: string | null
  readonly onRetry: () => Promise<void>
}) {
  const { locale, t } = useI18n()
  const { me } = useAuth()

  if (error) {
    return (
      <section className="tg-panel" aria-labelledby="tg-info-general">
        <h2 id="tg-info-general" className="tg-panel__title">{t('toolsGrid.info.general')}</h2>
        <ErrorState message={error} onRetry={onRetry} />
      </section>
    )
  }

  // The first load shows the same panels with the values left out: a shorter placeholder would move
  // the sections under them when the data comes.
  const bytes = (value: number) => formatBytes(value, locale)
  const count = (value: number) => formatNumber(value, locale)
  const stats = buildStats(data, t, bytes, count).filter(row => isStatShown(row.id, me?.disabledPages))
  const pending = <Skeleton heightClass="h-lh" />
  const facts: readonly { readonly id: string, readonly label: ReactNode, readonly value: string | undefined }[] = [
    { id: 'user', label: t('toolsGrid.info.currentUser'), value: data?.account.username },
    { id: 'domain', label: t('toolsGrid.info.primaryDomain'), value: data?.account.primaryDomain },
    { id: 'ip', label: data ? t(data.plan.dedicatedIp ? 'toolsGrid.info.dedicatedIp' : 'toolsGrid.info.sharedIp') : pending, value: data?.account.ipv4 },
    { id: 'home', label: t('toolsGrid.info.homeDirectory'), value: data?.account.home },
    { id: 'plan', label: t('toolsGrid.info.plan'), value: data?.plan.name },
    { id: 'last-sign-in', label: t('toolsGrid.info.lastSignIn'), value: data ? formatDateTime(data.lastSignInAt, locale) : undefined },
  ]

  return (
    <>
      <section className="tg-panel" aria-labelledby="tg-info-general" aria-busy={!data}>
        <h2 id="tg-info-general" className="tg-panel__title">{t('toolsGrid.info.general')}</h2>
        <dl className="tg-facts tg-facts--account">
          {facts.map(fact => (
            <div key={fact.id} className="tg-fact">
              <dt>{fact.label}</dt>
              <dd>{data ? <Bdi>{fact.value}</Bdi> : pending}</dd>
            </div>
          ))}
        </dl>
        <ul className="tg-panel__links">
          <li><Link to={`/home?view=${OVERVIEW_VIEW}`}>{t('toolsGrid.info.accountOverview')}</Link></li>
          {!me?.disabledPages?.includes('server-information') && (
            <li><Link to="/server-information">{t('toolsGrid.info.serverInformation')}</Link></li>
          )}
        </ul>
      </section>

      <section className="tg-panel" aria-labelledby="tg-info-stats" aria-busy={!data}>
        <h2 id="tg-info-stats" className="tg-panel__title">{t('toolsGrid.info.statistics')}</h2>
        <ul className="tg-stats">
          {stats.map((row) => {
            const labelId = `tg-stat-${row.id}`
            if (!data) {
              return (
                <li key={row.id} className="tg-stat">
                  <span className="tg-stat__label">{row.label}</span>
                  <div className="tg-stat__value">{pending}</div>
                  <Skeleton heightClass="h-2" />
                </li>
              )
            }
            const used = row.used === null ? t('toolsGrid.info.notMeasured') : row.format(row.used)
            const limit = row.limit === undefined
              ? null
              : row.limit === 'unlimited' ? t('toolsGrid.info.unlimited') : row.format(row.limit)
            const meterMax = typeof row.limit === 'number' && row.limit > 0 ? row.limit : null
            return (
              <li key={row.id} className="tg-stat">
                <span id={labelId} className="tg-stat__label">{row.label}</span>
                <span className="tg-stat__value" dir={row.used !== null && typeof row.limit === 'number' ? 'ltr' : undefined}>
                  {row.used === null ? <span className="tg-stat__pending">{used}</span> : <Bdi>{used}</Bdi>}
                  {limit !== null && (
                    <span className="tg-stat__limit"> / {row.limit === 'unlimited' ? limit : <Bdi>{limit}</Bdi>}</span>
                  )}
                </span>
                {meterMax !== null && row.used !== null ? (
                  <meter
                    className="tg-stat__meter"
                    aria-labelledby={labelId}
                    min={0}
                    max={meterMax}
                    low={meterMax * 0.8}
                    high={meterMax * 0.95}
                    optimum={0}
                    value={Math.min(row.used, meterMax)}
                  />
                ) : null}
              </li>
            )
          })}
        </ul>
      </section>

      {data && plugins.length > 0 && (
        <section className="tg-panel" aria-labelledby="tg-info-plugins">
          <h2 id="tg-info-plugins" className="tg-panel__title">{t('toolsGrid.info.plugins')}</h2>
          <ul className="tg-panel__plugins">
            {plugins.map(link => <li key={`${link.plugin}/${link.id}`}><PluginAnchor link={link} className="tg-tool" iconClassName="tg-tool__icon" /></li>)}
          </ul>
        </section>
      )}
    </>
  )
}
