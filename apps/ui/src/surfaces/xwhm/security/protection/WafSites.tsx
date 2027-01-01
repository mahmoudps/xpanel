import { RotateCcw } from 'lucide-react'
import { useMemo, useState } from 'react'
import { useSearchParams } from 'react-router'
import {
  Bdi, Button, ConfirmDialog, DataTable, ErrorState, Segmented, Skeleton, Sparkline, StatusBadge, type DataTableColumn,
} from '../../../../components/index.ts'
import { apiGet, apiPut } from '../../../../lib/api-client.ts'
import { useLiveResource } from '../../../../lib/live-resource.ts'
import { describeApiError, useSecurityText } from '../i18n.ts'
import '../messages.ts'
import type { Change } from './firewall.ts'
import type { SiteHits } from './history.ts'
import { useLevelNames } from './levels.ts'
import { useNames } from './names.ts'
import type { FrontsView, SensorsView, SensorSummary } from './site.ts'
import { EveryWebsite } from './SiteCards.tsx'
import { SiteView, usePhaseBadge } from './SiteView.tsx'
import { LEVELS, levelNow, ownLevel, withLevel, type Level, type Mode, type SitesView } from './waf.ts'

interface Website {
  readonly name: string
  readonly accountId: string
  readonly account: string
  readonly seen: SiteHits | undefined
  readonly now: Level
  readonly own: boolean
  readonly exceptions: number
  /** Whether its cookies are guarded by a choice of its own. */
  readonly cookies: boolean
  /** Whether AI crawlers are turned away by a choice of its own. */
  readonly crawlers: boolean
  readonly sensor: SensorSummary | undefined
  /** Whether the site is protected together with Cloudflare, and whether that works. */
  readonly front: 'ok' | 'failed' | null
}

/** Every website with how it is protected and what it met; one of them opens as a page of its own. */
export function WafSites({ sites, mode, hits, change, onReload }: {
  readonly sites: SitesView | null
  readonly mode: Mode
  /** What each site met in the time looked at; null when the server kept nothing to read. */
  readonly hits: readonly SiteHits[] | null
  readonly change: Change
  readonly onReload: () => Promise<unknown>
}) {
  const { t, locale, formatNum } = useSecurityText()
  const names = useNames()
  const levels = useLevelNames()
  const [turningOff, setTurningOff] = useState<readonly Website[] | null>(null)
  const badge = usePhaseBadge()
  const [query, setQuery] = useSearchParams()
  const open = query.get('site')
  const setOpen = (site: string | null) => setQuery(before => {
    const next = new URLSearchParams(before)
    if (site) next.set('site', site)
    else next.delete('site')
    return next
  })
  // The rows show what was asked for while it is saved, and take no other press.
  const [asked, setAsked] = useState<{ readonly names: ReadonlySet<string>; readonly level: Level } | null>(null)
  const list = useLiveResource(async signal => {
    const [{ domains }, accounts] = await Promise.all([
      apiGet<{ readonly domains: readonly { readonly name: string; readonly accountId: string; readonly kind: string }[] }>('/api/domains', { signal }),
      // Without it only the name of the account is missing.
      apiGet<{ readonly accounts: readonly { readonly id: string; readonly username: string }[] }>('/api/accounts', { signal }).catch(() => null),
    ])
    const users = new Map(accounts?.accounts.map(account => [account.id, account.username]))
    // An alias answers as the site it stands for.
    return domains.filter(domain => domain.kind !== 'alias')
      .map(({ name, accountId }) => ({ name, accountId, account: users.get(accountId) ?? '' }))
  })
  // What each sensor and Cloudflare do now; the list stands without it.
  const now = useLiveResource(async signal => {
    const rest = <T,>(path: string) => apiGet<T>(path, { signal }).catch(() => null)
    const [sensors, fronts] = await Promise.all([
      rest<SensorsView>('/api/server/sec/waf-sensor'), rest<FrontsView>('/api/server/sec/cloudflare-waf'),
    ])
    return { sensors, fronts }
  }, { everyMs: 30_000 })
  const { sensors = null, fronts = null } = now.data ?? {}
  const policy = sites?.policy
  const entries = policy?.sites
  const rows = useMemo(() => {
    const met = new Map(hits?.map(one => [one.site, one]))
    return (list.data ?? []).map((site): Website => {
      const entry = entries?.[site.name]?.accountId === site.accountId ? entries[site.name] : undefined
      const front = fronts?.sites[site.name]
      return {
        ...site, seen: met.get(site.name), now: levelNow(entry, mode, policy?.adaptive), own: ownLevel(entry) !== null,
        exceptions: entry?.exceptions?.length ?? 0, cookies: (sensors?.cookiesAvailable ?? false) && (entry?.cookies ?? false),
        crawlers: entry?.blockAiCrawlers ?? false,
        sensor: sensors?.sites[site.name], front: front ? front.error ? 'failed' : 'ok' : null,
      }
    }).toSorted((a, b) => (b.seen?.hits ?? 0) - (a.seen?.hits ?? 0) || a.name.localeCompare(b.name))
  }, [list.data, entries, policy, hits, mode, sensors, fronts])

  const give = async (chosen: readonly Website[], level: Level | null) => {
    setAsked({ names: new Set(chosen.map(row => row.name)), level: level ?? levelNow(undefined, mode, policy?.adaptive) })
    await change(
      () => apiPut('/api/server/sec/waf/sites', {
        policy: { ...policy, sites: withLevel(entries ?? {}, chosen, level) }, expectedRevision: sites?.revision,
      }),
      t('xwhmSecurity.protection.levelSaved', { count: chosen.length }),
    )
    setAsked(null)
  }
  const choose = (chosen: readonly Website[], level: Level | null) => {
    if (level === 'off') setTurningOff(chosen)
    else void give(chosen, level)
  }
  const locked = !sites || mode === 'off'

  const columns: readonly DataTableColumn<Website>[] = [
    {
      id: 'site', header: t('xwhmSecurity.protection.website'), sortValue: row => row.name, mobileRole: 'primary',
      cell: row => (
        <div className="min-w-44 max-sm:min-w-0">
          <Bdi className="font-semibold text-text wrap-anywhere">{row.name}</Bdi>
          {row.account && <div className="text-[13px] leading-(--ds-lh-13) text-text-2"><Bdi>{row.account}</Bdi></div>}
          {(row.front || row.cookies || row.crawlers || row.exceptions > 0) && (
            <div className="mt-2 flex flex-wrap gap-2">
              {row.front && <StatusBadge tone={row.front === 'ok' ? 'ok' : 'bad'} label="Cloudflare" />}
              {row.cookies && <StatusBadge tone="ok" label={t('xwhmSecurity.protection.cookies')} />}
              {row.crawlers && <StatusBadge tone="ok" label={t('xwhmSecurity.protection.crawlersBlocked')} />}
              {row.exceptions > 0 && <StatusBadge tone="neutral" label={t('xwhmSecurity.protection.rulesOff', { count: row.exceptions })} />}
            </div>
          )}
        </div>
      ),
    },
    {
      id: 'level', header: t('xwhmSecurity.protection.protection'), sortValue: row => LEVELS.indexOf(row.now), mobileRole: 'detail',
      cell: row => (
        <div className="flex flex-col items-start gap-2">
          <Segmented label={t('xwhmSecurity.protection.protectionOf', { site: row.name })} value={asked?.names.has(row.name) ? asked.level : row.now}
            disabled={locked || asked !== null}
            onChange={level => choose([row], level)}
            options={LEVELS.map(level => ({ value: level, label: levels[level], off: level === 'off' }))} />
          {row.sensor && row.now === 'adaptive' && !asked?.names.has(row.name) && (
            <div className="flex flex-wrap items-center gap-x-3 gap-y-1">
              {badge(row.sensor.phase)}
              {row.sensor.waiting > 0 && <span className="text-[13px] leading-(--ds-lh-13) text-warn">{t('xwhmSecurity.protection.toDecide', { count: row.sensor.waiting })}</span>}
              {row.sensor.held > 0 && <span className="text-[13px] leading-(--ds-lh-13) text-text-2">{t('xwhmSecurity.protection.heldOff', { count: row.sensor.held })}</span>}
            </div>
          )}
          {asked?.names.has(row.name) ? null : row.own && !locked
            ? <button type="button" className="ds-range__back" disabled={asked !== null} onClick={() => choose([row], null)}>
                <RotateCcw className="size-3.5" aria-hidden="true" />{policy?.adaptive ? t('xwhmSecurity.protection.likeEveryWebsite') : t('xwhmSecurity.protection.followServer')}
              </button>
            : <p className="text-[13px] leading-(--ds-lh-13) text-text-2">{policy?.adaptive ? t('xwhmSecurity.protection.asEveryWebsite') : t('xwhmSecurity.protection.asServer')}</p>}
        </div>
      ),
    },
    {
      id: 'attacks', header: t('xwhmSecurity.protection.attacks'), numeric: true, sortValue: row => row.seen?.hits ?? 0, mobileRole: 'metric', phone: 'under', phoneLabel: true,
      cell: row => hits ? formatNum(row.seen?.hits ?? 0) : '—',
    },
    {
      id: 'kind', header: t('xwhmSecurity.protection.mostCommon'), sortValue: row => row.seen?.kind ?? '', mobileRole: 'detail', phone: 'under',
      cell: row => row.seen ? (
        <div className="space-y-1">
          <Sparkline values={row.seen.columns} label={t('xwhmSecurity.protection.attacksOf', { site: row.name })} />
          <p className="text-[13px] leading-(--ds-lh-13) text-text-2">{names.kind(row.seen.kind)}</p>
        </div>
      ) : null,
    },
  ]

  if (list.error) return <ErrorState message={describeApiError(list.error, locale).message} onRetry={() => { void list.reload(); void onReload() }} />
  if (!list.data) return <Skeleton heightClass="h-80" />
  const shown = rows.find(row => row.name === open)
  if (shown && sites) {
    return (
      <SiteView key={shown.name} site={shown.name} account={shown.account} sites={sites} mode={mode} hasCloudflare={(fronts?.accounts ?? 0) > 0} onBack={() => setOpen(null)}
        entry={entries?.[shown.name]?.accountId === shown.accountId ? entries[shown.name] : undefined}
        onChanged={() => Promise.all([onReload(), now.reload()])} />
    )
  }
  return (
    <div className="space-y-6">
      {sites && <EveryWebsite sites={sites} cookiesAvailable={sensors?.cookiesAvailable ?? true} locked={locked} change={change} />}
      <DataTable
        rows={rows}
        columns={columns}
        getRowId={row => row.name}
        getRowLabel={row => row.name}
        rowActions={[{
          id: 'open',
          action: row => <Button variant="secondary" size="sm" onClick={() => setOpen(row.name)}>{t('xwhmSecurity.protection.openSite')}</Button>,
        }]}
        selectable={!locked}
        matchingSelection={{ scope: mode, label: t('xwhmSecurity.protection.everyWebsite') }}
        bulkActions={[
          ...LEVELS.map(level => ({
            id: level, label: levels[level], variant: level === 'off' ? 'danger' as const : 'secondary' as const,
            onAction: (chosen: readonly Website[]) => choose(chosen, level),
          })),
          { id: 'server', label: t('xwhmSecurity.protection.followServer'), onAction: chosen => choose(chosen, null) },
        ]}
        searchPlaceholder={t('xwhmSecurity.protection.searchWebsites')}
        searchMatcher={(row, query) => row.name.includes(query) || row.account.includes(query)}
        emptyTitle={t('xwhmSecurity.protection.noWebsites')}
      />
      <ConfirmDialog open={turningOff !== null} onOpenChange={next => { if (!next) setTurningOff(null) }} destructive reversible
        title={t('xwhmSecurity.protection.turnOffRules')} description={t('xwhmSecurity.protection.turnOffRulesHint')}
        targetLabel={turningOff?.length === 1 ? turningOff[0]!.name : t('xwhmSecurity.protection.websiteCount', { count: turningOff?.length ?? 0 })}
        confirmLabel={t('xwhmSecurity.protection.turnOff')}
        onConfirm={async () => {
          if (turningOff) await give(turningOff, 'off')
          setTurningOff(null)
        }} />
    </div>
  )
}
