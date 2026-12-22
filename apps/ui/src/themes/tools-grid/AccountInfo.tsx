import { useCallback, useEffect, useState, type ReactNode } from 'react'
import { Link } from 'react-router'
import { Bdi } from '../../components/Bdi.tsx'
import { ErrorState } from '../../components/ErrorState.tsx'
import { Skeleton } from '../../components/Skeleton.tsx'
import { apiGet, ApiError } from '../../lib/api-client.ts'
import { PluginAnchor, usePluginLinks } from '../../surfaces/PluginLinks.tsx'
import { formatBytes, formatDateTime, formatNumber } from '../../lib/formatters.ts'
import { useAuth } from '../../lib/auth-context.tsx'
import { useI18n } from '../../lib/i18n.tsx'
import type { AccountHomePayload, LimitValue } from '../../surfaces/xpanel/general/shared.tsx'
import { OVERVIEW_VIEW } from './catalog.ts'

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

function buildStats(data: AccountHomePayload | null, t: (key: string) => string, bytes: (n: number) => string, count: (n: number) => string): StatRow[] {
  const domainsOf = (kind: string) => data?.domains.filter(domain => domain.kind === kind).length ?? null
  const usersOf = (service: 'email' | 'ftp') => data?.serviceUsers.filter(user => user.services[service]).length ?? null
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
    { id: 'databases', label: t('toolsGrid.info.databases'), used: data?.databases.filter(db => db.trashedAt === null).length ?? null, limit: limitCount(caps?.databases), format: count },
  ]
}

// The account panel's right-hand column: General Information, then Statistics.
export function AccountInfo() {
  const { locale, t } = useI18n()
  const { me } = useAuth()
  const plugins = usePluginLinks()
  const [data, setData] = useState<AccountHomePayload | null>(null)
  const [error, setError] = useState<string | null>(null)

  const load = useCallback(async (signal?: AbortSignal) => {
    setError(null)
    try {
      const payload = await apiGet<AccountHomePayload>('/api/account/home', { signal })
      if (!signal?.aborted) setData(payload)
    } catch (err) {
      if (err instanceof DOMException && err.name === 'AbortError') return
      setError(err instanceof ApiError && err.message ? err.message : t('states.errorDefaultBody'))
    }
  }, [t])

  useEffect(() => {
    const controller = new AbortController()
    void load(controller.signal)
    return () => controller.abort()
  }, [load])

  if (error) {
    return (
      <section className="tg-panel" aria-labelledby="tg-info-general">
        <h2 id="tg-info-general" className="tg-panel__title">{t('toolsGrid.info.general')}</h2>
        <ErrorState message={error} onRetry={() => load()} />
      </section>
    )
  }

  // The first load shows the same panels with the values left out: the tools home packs its
  // columns by height, so a shorter placeholder would move the tool groups when the data comes.
  const bytes = (value: number) => formatBytes(value, locale)
  const count = (value: number) => formatNumber(value, locale)
  const stats = buildStats(data, t, bytes, count)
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
      {data && data.announcements.length > 0 ? (
        <section className="tg-panel" aria-labelledby="tg-info-notices">
          <h2 id="tg-info-notices" className="tg-panel__title">{t('toolsGrid.info.notices')}</h2>
          <ul className="tg-notices">
            {data.announcements.map(item => (
              <li key={item.id} className="tg-notice" data-severity={item.severity}>
                <p className="tg-notice__title">{item.title[locale] || item.title.en}</p>
                <p className="tg-notice__body">{item.body[locale] || item.body.en}</p>
              </li>
            ))}
          </ul>
        </section>
      ) : null}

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

      {plugins.length > 0 && (
        <section className="tg-panel" aria-labelledby="tg-info-plugins">
          <h2 id="tg-info-plugins" className="tg-panel__title">{locale === 'ar' ? 'الإضافات' : 'Plugins'}</h2>
          <ul className="tg-panel__links">
            {plugins.map(link => <li key={`${link.plugin}/${link.id}`}><PluginAnchor link={link} className="gap-2" /></li>)}
          </ul>
        </section>
      )}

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
    </>
  )
}
