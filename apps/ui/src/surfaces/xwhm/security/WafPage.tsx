import { Ban, Gauge, RefreshCw, ScanSearch, ShieldAlert, ShieldCheck, UserCheck } from 'lucide-react'
import { useCallback, useMemo, useState } from 'react'
import { useNavigate } from 'react-router'
import { Button, RunningBadge, runningState, Segmented, StatusBadge, Tabs } from '../../../components/index.ts'
import { apiGet } from '../../../lib/api-client.ts'
import { networkHolds } from '../../../lib/form-rules.ts'
import { useLiveResource } from '../../../lib/live-resource.ts'
import { useSecurityText } from './i18n.ts'
import './messages.ts'
import { useArrangement } from './protection/Arrange.tsx'
import { AttackBand, AttackDialog } from './protection/AttackMode.tsx'
import { useBlocked } from './protection/Blocked.tsx'
import { useChange } from './protection/change.ts'
import { Decisions } from './protection/Decisions.tsx'
import { Explorer } from './protection/Explorer.tsx'
import type { Bans, Firewall } from './protection/firewall.ts'
import { useFlood } from './protection/FloodLimits.tsx'
import { GatePath } from './protection/GatePath.tsx'
import { RANGES, stoppedBy, useHistory, useRemembered, useTab, withFilter, type History, type WafHit } from './protection/history.ts'
import { useNames } from './protection/names.ts'
import { decisions, exceptionFor, isNames, knownAddress, modeOf, type RulesView, type SitesView, type WafView } from './protection/waf.ts'
import { EventDrawer, WafEvents } from './protection/WafEvents.tsx'
import { BlockedVisitors, useWafForm, WafLimits } from './protection/WafPolicyForms.tsx'
import { putInForce, waitingRules, WafRules } from './protection/WafRules.tsx'
import { WafSites } from './protection/WafSites.tsx'
import { ConfirmationBand, SecurityPageShell } from './shared.tsx'
import type { WorkspacePageProps } from './types.ts'
import { WafVendors } from './WafVendors.tsx'

const TABS = ['overview', 'events', 'websites', 'rules', 'blocked', 'limits'] as const
/** The gates that stop a request, in the order it meets them. */
const GATES = ['listed', 'speed', 'check', 'rules'] as const
const NOTHING_SETTLED: readonly string[] = []
/** Answers older than these are asked again; the list stays short. */
const SETTLED_KEPT = 200

/** The columns of the chart hold two numbers: what was stopped, and what was only written down. */
const summed = (history: History): History => ({
  ...history,
  columns: history.columns.map(column => ({
    ...column, values: { stopped: stoppedBy({ totals: column.values }, GATES), watched: column.values.watched ?? 0 },
  })),
})

export function WafPage(props: WorkspacePageProps) {
  const { t, formatNum } = useSecurityText()
  const navigate = useNavigate()
  const names = useNames()
  const [tab, setTab] = useTab(TABS, 'overview')
  const [attackOpen, setAttackOpen] = useState(false)
  const [looking, setLooking] = useState<WafHit | null>(null)
  const [settled, setSettled] = useRemembered('waf_settled', NOTHING_SETTLED, isNames)

  const { data, loading, error, reload: readWaf } = useLiveResource(async signal => {
    // Without the others the policy still shows and saves; what needs them says so.
    const rest = <T,>(path: string) => apiGet<T>(path, { signal }).catch(() => null)
    const [waf, rules, sites, fw, bans] = await Promise.all([
      apiGet<WafView>('/api/server/sec/waf', { signal }),
      rest<RulesView>('/api/server/sec/waf-rules'), rest<SitesView>('/api/server/sec/waf/sites'),
      rest<Firewall>('/api/firewall'), rest<Bans>('/api/firewall/bans'),
    ])
    return { waf, rules, sites, fw, bans }
  }, { everyMs: 30_000 })
  const flood = useFlood()
  const history = useHistory()
  const { reload: readFlood } = flood
  const { reload: readHistory } = history
  const reload = useCallback(async () => { await Promise.all([readWaf(), readFlood()]) }, [readWaf, readFlood])
  const { saving, change } = useChange(reload)

  const { waf = null, rules = null, sites = null, fw = null } = data ?? {}
  const blocked = useBlocked(fw, data?.bans ?? null)
  const wafForm = useWafForm(waf, change)
  const locked = saving || !waf

  const seen = waf?.observation
  // Why the attack rules cannot run here.
  const gated = seen?.modsecurity?.state === 'host_gated' ? seen.modsecurity.message ?? t('xwhmSecurity.common.notInstalled') : null
  const mode = gated ? 'off' : modeOf(waf?.policy?.modsecurity ?? true, rules?.policy?.deployedEngine ?? seen?.active.engine)
  const running = runningState(waf?.policy?.modsecurity ?? true, seen?.active.modsecurity)
  const attack = flood.data?.attack ?? null

  const { whole, shown, past, span, filters, onFilters } = history
  const chart = useMemo(() => shown && summed(shown), [shown])
  const requests = whole?.totals.requests ?? null
  const reached = whole && requests !== null ? Math.max(0, requests - stoppedBy(whole, GATES)) : null
  const gate = filters.find(filter => filter.field === 'gate' && !filter.not)?.value ?? null
  const top = (field: string) => shown?.top[field] ?? []
  const counted = (id: string) => whole ? whole.totals[id] ?? 0 : null
  const isBlocked = useCallback((address: string) => blocked?.some(row => networkHolds(row.address, address)) ?? false, [blocked])
  const waiting = useMemo(() => whole && fw ? decisions(whole.waf, {
    known: address => knownAddress(fw, address), blocked: isBlocked, settled, excepted: hit => exceptionFor(sites, hit) !== null,
  }) : [], [whole, fw, sites, settled, isBlocked])
  const settle = (id: string) => setSettled([...settled, id].slice(-SETTLED_KEPT))

  const arrangement = useArrangement('waf', [
    { id: 'path', name: t('xwhmSecurity.protection.cardRequestPath') },
    { id: 'decide', name: t('xwhmSecurity.protection.needsDecision') },
    { id: 'explore', name: t('xwhmSecurity.protection.attacks') },
  ])
  const listed = waf?.policy ? waf.policy.denyIps.length + waf.policy.denyPaths.length + waf.policy.denyUserAgents.length : 0
  const limited = flood.data?.effective.enabled ? flood.data.effective.webRequestsPerSecond : null
  const slow = [waf?.policy?.requestsPerSecond, limited].filter(rate => rate !== null && rate !== undefined)

  const cards = {
    path: (
      <GatePath key="path" label={t('xwhmSecurity.protection.cardRequestPath')} chosen={gate}
        onChoose={next => onFilters(next
          ? withFilter(filters, { field: 'gate', value: next, not: false })
          : filters.filter(filter => filter.field !== 'gate'))}
        start={{ name: t('xwhmSecurity.protection.requests'), note: t('xwhmSecurity.protection.toAllWebsites'), count: requests }}
        gates={[
          {
            id: 'listed', icon: <Ban className="size-5" />, name: names.gate('listed'), count: counted('listed'),
            note: listed ? t('xwhmSecurity.protection.listedCount', { count: listed }) : t('xwhmSecurity.protection.nobodyListed'), off: listed === 0 && !counted('listed'),
          },
          {
            id: 'speed', icon: <Gauge className="size-5" />, name: names.gate('speed'), count: counted('speed'),
            note: slow.length ? t('xwhmSecurity.protection.atMostPerSecond', { count: Math.min(...slow) }) : t('xwhmSecurity.protection.off'), off: slow.length === 0,
          },
          {
            id: 'check', icon: <UserCheck className="size-5" />, name: names.gate('check'), count: counted('check'),
            note: attack?.checkVisitors ? t('xwhmSecurity.protection.checksBrowsers') : t('xwhmSecurity.protection.offUntilAttack'), off: !attack?.checkVisitors,
          },
          {
            id: 'rules', icon: <ScanSearch className="size-5" />, name: names.gate('rules'), count: counted('rules'),
            note: gated ? t('xwhmSecurity.common.notInstalled') : mode === 'off' ? t('xwhmSecurity.protection.off')
              : mode === 'watch' ? t('xwhmSecurity.protection.onlyWatching') : t('xwhmSecurity.protection.stopping'),
            off: mode === 'off',
          },
        ]}
        end={{
          name: t('xwhmSecurity.protection.reachedWebsites'), count: reached,
          note: requests && reached !== null
            ? t('xwhmSecurity.protection.ofRequests', { share: formatNum(reached / requests, { style: 'percent', maximumFractionDigits: 1 }) })
            : t('xwhmSecurity.protection.passedEveryGate'),
        }} />
    ),
    decide: waiting.length > 0 && (
      <Decisions key="decide" waiting={waiting} sitesRevision={sites?.revision} change={change} onSettle={settle} onLook={setLooking}
        onAttacks={address => { onFilters([{ field: 'address', value: address, not: false }]); setTab('events') }} />
    ),
    explore: (
      <Explorer key="explore" page="waf" title={t('xwhmSecurity.protection.attacks')} history={chart}
        before={past?.totals.requests ? stoppedBy(past, [...GATES, 'watched']) : null}
        parts={[
          { id: 'stopped', label: t('xwhmSecurity.protection.stopped') },
          { id: 'watched', label: t('xwhmSecurity.protection.onlyWritten'), quiet: true },
        ]}
        span={span} zoomed={history.zoomed} onZoom={history.onZoom} filters={filters} onFilters={onFilters}
        views={[
          { name: t('xwhmSecurity.protection.everything'), filters: [] },
          { name: names.gate('rules'), filters: [{ field: 'gate', value: 'rules', not: false }] },
          { name: t('xwhmSecurity.protection.onlyWritten'), filters: [{ field: 'gate', value: 'watched', not: false }] },
        ]}
        sides={[
          { field: 'kind', label: t('xwhmSecurity.protection.attack'), values: top('kind'), name: names.kind },
          { field: 'site', label: t('xwhmSecurity.protection.website'), values: top('site'), name: value => value, technical: true },
          { field: 'country', label: t('xwhmSecurity.protection.country'), values: top('wafCountry'), name: names.country },
          { field: 'address', label: t('xwhmSecurity.protection.visitor'), values: top('wafAddress'), name: value => value, technical: true },
          {
            field: 'gate', label: t('xwhmSecurity.protection.gate'), name: names.gate,
            values: [...GATES, 'watched'].map(value => ({ value, hits: shown?.totals[value] ?? 0 })).filter(one => one.hits > 0).toSorted((a, b) => b.hits - a.hits),
          },
        ]} />
    ),
  }
  const inTime = tab === 'overview' || tab === 'events' || tab === 'websites'

  return (
    <SecurityPageShell
      {...props}
      statusPill={
        gated ? <StatusBadge tone="warn" label={t('xwhmSecurity.common.notInstalled')} />
          : waf && running === 'running' && mode === 'watch' ? <StatusBadge tone="warn" label={t('xwhmSecurity.protection.onlyWatching')} />
          : waf ? <RunningBadge state={running} running={t('xwhmSecurity.protection.stopping')} off={t('xwhmSecurity.protection.rulesAreOff')} />
          : <StatusBadge tone="warn" label={t('xwhmSecurity.common.unverified')} />
      }
      loading={loading}
      error={error}
      onRetry={() => void reload()}
      tools={waf && inTime && (
        <>
          <Segmented label={t('xwhmSecurity.protection.timeRange')} value={String(history.hours)} onChange={next => history.setHours(Number(next))}
            options={[
              { value: String(RANGES[0]), label: t('xwhmSecurity.protection.oneDay') },
              { value: String(RANGES[1]), label: t('xwhmSecurity.protection.sevenDays') },
              { value: String(RANGES[2]), label: t('xwhmSecurity.protection.thirtyDays') },
            ]} />
          {tab === 'overview' && arrangement.button}
        </>
      )}
      primaryAction={attack ? undefined : {
        label: t('xwhmSecurity.protection.attackMode'),
        icon: <ShieldAlert className="size-4" aria-hidden="true" />,
        disabled: !fw || saving,
        onClick: () => setAttackOpen(true),
      }}
      secondaryActions={[{
        id: 'refresh',
        label: t('common.refresh'),
        icon: <RefreshCw className="size-4" aria-hidden="true" />,
        onSelect: () => { void reload(); void readHistory() },
      }]}
    >
      {attack && <AttackBand attack={attack} change={change} />}
      {gated ? (
        <ConfirmationBand title={t('xwhmSecurity.protection.rulesNotInstalled')} action={
          <Button variant="primary" onClick={() => navigate('/whm/software/catalog')}>{t('xwhmSecurity.common.install')}</Button>
        }>
          <p>{gated}</p>
          <p>{t('xwhmSecurity.protection.restStillWorks')}</p>
        </ConfirmationBand>
      ) : waf && rules?.policy && mode !== 'stop' && tab !== 'rules' && (
        <ConfirmationBand title={mode === 'off' ? t('xwhmSecurity.protection.rulesAreOff') : t('xwhmSecurity.protection.rulesOnlyWatch')} action={
          <Button variant="primary" disabled={locked} leadingIcon={<ShieldCheck className="size-4" aria-hidden="true" />}
            onClick={() => {
              // Rules that wait would go out with it unread.
              if (waitingRules(rules.policy!)) setTab('rules')
              else void change(() => putInForce(waf, rules, mode === 'off' ? 'watch' : 'stop'), t('xwhmSecurity.protection.rulesInForce'))
            }}>
            {mode === 'off' ? t('xwhmSecurity.protection.startWatching') : t('xwhmSecurity.protection.startStopping')}
          </Button>
        }>
          <p>{mode === 'off' ? t('xwhmSecurity.protection.rulesAreOffHint') : t('xwhmSecurity.protection.rulesOnlyWatchHint')}</p>
        </ConfirmationBand>
      )}

      {waf && (
        <Tabs
          value={tab}
          onValueChange={next => setTab(next as typeof tab)}
          items={[
            {
              value: 'overview',
              label: t('xwhmSecurity.protection.tabOverview'),
              content: <div className="space-y-6">{arrangement.shown.map(id => cards[id as keyof typeof cards])}</div>,
            },
            {
              value: 'events',
              label: t('xwhmSecurity.protection.tabEvents'),
              content: <WafEvents rows={shown?.waf ?? []} filters={filters} onFilters={onFilters} onLook={setLooking} />,
            },
            {
              value: 'websites',
              label: t('xwhmSecurity.protection.tabWebsites'),
              content: <WafSites sites={sites} mode={mode} hits={whole?.sites ?? null} change={change} onReload={reload} />,
            },
            {
              value: 'rules',
              label: t('xwhmSecurity.protection.tabRules'),
              keep: true,
              content: (
                <div className="space-y-6">
                  <WafRules waf={waf} rules={rules} gated={gated !== null} locked={locked || !rules?.policy} change={change} />
                  <WafVendors />
                </div>
              ),
            },
            {
              value: 'blocked',
              label: t('xwhmSecurity.protection.tabBlockedVisitors'),
              content: <BlockedVisitors waf={wafForm} locked={locked} />,
            },
            {
              value: 'limits',
              label: t('xwhmSecurity.protection.tabLimits'),
              content: <WafLimits waf={wafForm} view={waf} floodRate={limited ?? null} locked={locked} />,
            },
          ]}
        />
      )}

      {looking && (
        <EventDrawer hit={looking} sites={sites} blocked={isBlocked(looking.address)} change={change} onClose={() => setLooking(null)}
          onSettle={() => settle(`visitor ${looking.site} ${looking.path} ${looking.rule}`)} />
      )}
      {attackOpen && <AttackDialog visitorCheck={fw?.observation?.visitorCheck} change={change} onClose={() => setAttackOpen(false)} />}
    </SecurityPageShell>
  )
}
