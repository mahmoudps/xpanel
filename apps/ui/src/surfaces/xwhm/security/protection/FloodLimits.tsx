import { RotateCcw, ShieldAlert, ShieldCheck } from 'lucide-react'
import { useEffect, useMemo, useState } from 'react'
import {
  Button, Card, CardBody, CardFooter, CardHeader, Dialog, ErrorState, Form, LiveFormNotice, OptionCards, RangeField, RunningBadge, Skeleton, Switch,
} from '../../../../components/index.ts'
import { apiGet } from '../../../../lib/api-client.ts'
import { useLiveForm, useLiveResource } from '../../../../lib/live-resource.ts'
import {
  baseLimit, floodDraft, floodPath, floodRunning, hasFloodState, hasTrafficReport, LIMIT_RANGE, limitNames, needsNetworkReview, policyOf, protocols, requestFloodChange,
  trafficChange,
  type Adjustment, type FloodChange, type FloodDraft, type FloodPolicy, type FloodResponse, type LevelChoice, type LimitName, type Limits,
} from '../flood-policy.ts'
import { describeApiError, useSecurityText } from '../i18n.ts'
import '../messages.ts'
import { TrafficEvidence } from '../TrafficEvidence.tsx'
import { AttackBand } from './AttackMode.tsx'
import type { Change } from './firewall.ts'

interface Review {
  readonly change: FloodChange
  readonly proposed: FloodResponse
}

const NOTHING = Object.fromEntries(limitNames.map(name => [name, null])) as unknown as Limits
const EMPTY: FloodDraft = { enabled: false, level: 'balanced', limits: NOTHING, revision: '' }

/** The flood limits, read again whenever the traffic is measured. */
export function useFlood() {
  const { t } = useSecurityText()
  return useLiveResource(async signal => {
    const view = await apiGet<FloodResponse>(floodPath, { signal })
    if (!hasFloodState(view) || view.dryRun) throw new Error(t('xwhmSecurity.floodProtection.couldNotVerifyCurrentFlood'))
    return view
  }, { topics: ['state', 'job', 'host:metrics'] })
}

/** The names of the limits, their units, and what each one is for. */
function useLimitTexts(): Readonly<Record<LimitName, { readonly label: string; readonly unit: string; readonly hint: string }>> {
  const { t } = useSecurityText()
  return useMemo(() => {
    const second = t('xwhmSecurity.protection.perSecond')
    const atOnce = t('xwhmSecurity.protection.atOnce')
    return {
      newConnectionsPerSecond: { label: t('xwhmSecurity.protection.limitNew'), unit: second, hint: t('xwhmSecurity.protection.limitNewHint') },
      newConnectionsBurst: { label: t('xwhmSecurity.protection.limitNewBurst'), unit: atOnce, hint: t('xwhmSecurity.protection.limitNewBurstHint') },
      connectionsPerAddress: { label: t('xwhmSecurity.protection.limitOpen'), unit: atOnce, hint: t('xwhmSecurity.protection.limitOpenHint') },
      networkConnectionsPerSecond: { label: t('xwhmSecurity.protection.limitNetwork'), unit: second, hint: t('xwhmSecurity.protection.limitNetworkHint') },
      udpPacketsPerSecond: { label: t('xwhmSecurity.protection.limitUdp'), unit: second, hint: t('xwhmSecurity.protection.limitUdpHint') },
      pingPerSecond: { label: t('xwhmSecurity.protection.limitPing'), unit: second, hint: t('xwhmSecurity.protection.limitPingHint') },
      webRequestsPerSecond: { label: t('xwhmSecurity.protection.limitWeb'), unit: second, hint: t('xwhmSecurity.protection.limitWebHint') },
      webRequestBurst: { label: t('xwhmSecurity.protection.limitWebBurst'), unit: atOnce, hint: t('xwhmSecurity.protection.limitWebBurstHint') },
      webConnectionsPerAddress: { label: t('xwhmSecurity.protection.limitWebOpen'), unit: atOnce, hint: t('xwhmSecurity.protection.limitWebOpenHint') },
      signInPerMinute: { label: t('xwhmSecurity.protection.limitSignIn'), unit: t('xwhmSecurity.protection.perMinute'), hint: t('xwhmSecurity.protection.limitSignInHint') },
      quietSeconds: { label: t('xwhmSecurity.protection.limitQuiet'), unit: t('xwhmSecurity.protection.seconds'), hint: t('xwhmSecurity.protection.limitQuietHint') },
      blockMinutes: { label: t('xwhmSecurity.protection.limitBlock'), unit: t('xwhmSecurity.protection.minutes'), hint: t('xwhmSecurity.protection.limitBlockHint') },
    }
  }, [t])
}

export interface FloodLimitsProps {
  readonly flood: ReturnType<typeof useFlood>
  /** A change of the rules or of the limits still waits for its confirmation. */
  readonly pending: boolean
  readonly change: Change
  readonly onAttack: () => void
}

export function FloodLimits({ flood, pending, change, onAttack }: FloodLimitsProps) {
  const { locale, t, formatDur } = useSecurityText()
  const { error, stale, reload } = flood
  const data = hasFloodState(flood.data) ? flood.data : null
  const texts = useLimitTexts()
  const unavailable = t('xwhmSecurity.floodProtection.couldNotVerifyCurrentFlood')
  const now = useClock(data?.traffic?.observedAt)
  const saved = useMemo(() => data ? floodDraft(data) : null, [data])
  const form = useLiveForm<FloodDraft>(saved, EMPTY)
  const { enabled, level, limits } = form.values
  const [review, setReview] = useState<Review | null>(null)
  const [busy, setBusy] = useState(false)
  const [message, setMessage] = useState<string | null>(null)
  const locked = !data || stale || pending || busy
  const canReview = !locked && !form.changedUnderneath && form.values.revision === data?.revision

  if (!data) {
    return error ? <Card><ErrorState message={describeApiError(error, locale).message} onRetry={() => void reload()} /></Card> : <Skeleton heightClass="h-64" />
  }
  const { policy, problem } = policyOf(form.values)

  const preview = async (reset: boolean, adapt?: Adjustment) => {
    if (locked || (!reset && !canReview)) return
    setMessage(null)
    if (!reset && !adapt && !policy) {
      setMessage(problem === 'rate' ? t('xwhmSecurity.protection.burstNeedsRate') : t('xwhmSecurity.protection.setOneLimit'))
      return
    }
    const next: FloodChange | null = adapt
      ? trafficChange(data, adapt, Math.floor(Date.now() / 1000))
      : !reset && policy ? { expectedRevision: form.values.revision, policy } : { expectedRevision: data.revision }
    if (!next || (adapt && form.dirty)) {
      setMessage(unavailable)
      await reload()
      return
    }
    setBusy(true)
    try {
      const proposed = await requestFloodChange(next, true)
      if (!hasFloodState(proposed) || !proposed.dryRun || proposed.pending || proposed.revision !== next.expectedRevision) throw new Error(unavailable)
      setReview({ change: next, proposed })
    } catch (err) {
      setMessage(describeApiError(err, locale).message)
      await reload()
    } finally {
      setBusy(false)
    }
  }

  const current = review && !stale && !pending && review.change.expectedRevision === data.revision ? review : null
  const expired = current !== null && !sameProposal(current.change, data, now)
  const apply = async () => {
    if (!current || locked) return
    if (current.change.adapt && (form.dirty || !sameProposal(current.change, data, Math.floor(Date.now() / 1000)))) {
      setReview(null)
      setMessage(unavailable)
      await reload()
      return
    }
    setBusy(true)
    await change(async () => {
      const response = await requestFloodChange(current.change, false)
      if (!hasFloodState(response) || response.dryRun || response.pending?.kind !== 'flood') {
        throw new Error(t('xwhmSecurity.floodProtection.outcomeCouldNotVerifiedCheck'))
      }
      form.discard()
    })
    setReview(null)
    await reload()
    setBusy(false)
  }

  const field = (name: LimitName) => (
    <RangeField key={name} {...texts[name]} {...LIMIT_RANGE[name]} value={limits[name]} disabled={locked || !enabled}
      base={baseLimit(data, level, name)} start={data.levels?.balanced[name] ?? LIMIT_RANGE[name].min}
      onChange={value => form.set('limits', { ...limits, [name]: value })} />
  )
  // Three columns of equal limits: two in the first one, four beside them, six under them.
  const group = (title: string, names: readonly LimitName[], place: string, columns: string) => (
    <fieldset className={`min-w-0 space-y-4 ${place}`}>
      <legend className="text-[16px] leading-(--ds-lh-16) font-semibold text-text">{title}</legend>
      <div className={`grid gap-6 @min-[44rem]/page:grid-cols-2 ${columns}`}>{names.map(field)}</div>
    </fieldset>
  )
  const evidence = !stale && (
    <TrafficEvidence data={data} now={now} dirty={form.dirty} disabled={!canReview} review={action => { void preview(false, action) }} />
  )
  const rising = hasTrafficReport(data.traffic) && protocols.some(protocol => data.traffic?.[protocol].state === 'sustained')
  const own = limitNames.filter(name => limits[name] !== null && limits[name] !== baseLimit(data, level, name))
  const chosen: readonly { readonly value: LevelChoice; readonly title: string; readonly note: string }[] = [
    { value: 'light', title: t('xwhmSecurity.protection.levelLight'), note: t('xwhmSecurity.protection.levelLightHint') },
    { value: 'balanced', title: t('xwhmSecurity.protection.levelBalanced'), note: t('xwhmSecurity.protection.levelBalancedHint') },
    { value: 'strict', title: t('xwhmSecurity.protection.levelStrict'), note: t('xwhmSecurity.protection.levelStrictHint') },
    { value: 'own', title: t('xwhmSecurity.protection.levelOwn'), note: t('xwhmSecurity.protection.levelOwnHint') },
  ]
  return (
    <div className="space-y-6">
      {data.attack && <AttackBand attack={data.attack} change={change} />}
      {rising && evidence}
      <Form onSubmit={event => { event.preventDefault(); void preview(false) }}>
        <Card>
          <CardHeader title={t('xwhmSecurity.protection.tabFlood')} subtitle={t('xwhmSecurity.protection.floodHint')}
            actions={<>
              <RunningBadge state={floodRunning(data)} running={t('xwhmSecurity.floodProtection.enabled')} off={t('xwhmSecurity.floodProtection.disabled')} />
              {!data.attack && (
                <Button variant="secondary" size="sm" leadingIcon={<ShieldAlert className="size-4" aria-hidden="true" />} onClick={onAttack}>
                  {t('xwhmSecurity.protection.attackMode')}
                </Button>
              )}
            </>} />
          <CardBody>
            <div className="space-y-8">
              <LiveFormNotice form={form} />
              {needsNetworkReview(data) && (
                <p className="text-[14px] font-medium text-warn" role="status">{t('xwhmSecurity.floodProtection.someSavedNetworkLimitsInactive')}</p>
              )}
              <Switch checked={enabled} disabled={locked} onCheckedChange={on => form.set('enabled', on)}
                label={t('xwhmSecurity.floodProtection.enableFloodProtection')} description={t('xwhmSecurity.floodProtection.limitsApplyPerSourceAddress')} />
              <div className="space-y-3">
                <OptionCards inRow legend={t('xwhmSecurity.protection.level')} value={level === 'earlier' ? null : level} options={chosen}
                  disabled={locked || !enabled} onChange={next => form.set('level', next)} />
                {level === 'earlier' && <p className="text-[13px] leading-(--ds-lh-13) text-text-2">{t('xwhmSecurity.protection.levelEarlier')}</p>}
                {own.length > 0 && level !== 'own' && (
                  <p className="flex flex-wrap items-center gap-2 text-[13px] leading-(--ds-lh-13) text-text-2">
                    {t('xwhmSecurity.protection.ownNumbers', { count: own.length })}
                    <Button type="button" variant="ghost" size="sm" disabled={locked} leadingIcon={<RotateCcw className="size-4" aria-hidden="true" />}
                      onClick={() => form.set('limits', NOTHING)}>
                      {t('xwhmSecurity.protection.useLevelNumbers')}
                    </Button>
                  </p>
                )}
              </div>
              <div className="grid gap-x-6 gap-y-8 @min-[56rem]/page:grid-cols-3">
                {group(t('xwhmSecurity.protection.groupPassed'), ['quietSeconds', 'blockMinutes'], '', '@min-[56rem]/page:grid-cols-1')}
                {group(t('xwhmSecurity.protection.groupWeb'), ['webRequestsPerSecond', 'webRequestBurst', 'webConnectionsPerAddress', 'signInPerMinute'], '@min-[56rem]/page:col-span-2', '')}
                {group(t('xwhmSecurity.protection.groupNetwork'), [
                  'newConnectionsPerSecond', 'newConnectionsBurst', 'connectionsPerAddress', 'networkConnectionsPerSecond', 'udpPacketsPerSecond', 'pingPerSecond',
                ], '@min-[56rem]/page:col-span-3', '@min-[56rem]/page:grid-cols-3')}
              </div>
              {message && <p role="alert" className="text-[14px] text-bad">{message}</p>}
            </div>
          </CardBody>
          <CardFooter>
            <Button type="button" variant="secondary" disabled={locked} onClick={() => void preview(true)}>
              {t('xwhmSecurity.floodProtection.reviewDefaults')}
            </Button>
            <Button type="submit" variant="primary" loading={busy} disabled={!canReview || !form.dirty}
              leadingIcon={<ShieldCheck className="size-4" aria-hidden="true" />}>
              {t('xwhmSecurity.floodProtection.reviewChanges')}
            </Button>
          </CardFooter>
        </Card>
      </Form>
      {!rising && evidence}

      <Dialog open={current !== null} onOpenChange={open => { if (!open && !busy) setReview(null) }} busy={busy}
        title={current?.change.policy ? t('xwhmSecurity.floodProtection.reviewFloodLimits') : t('xwhmSecurity.floodProtection.restoreServerDefaults')}
        description={t('xwhmSecurity.floodProtection.peopleBehindProxyNatMay')}
        footer={<>
          <Button disabled={busy} onClick={() => setReview(null)}>{t('common.cancel')}</Button>
          <Button variant="primary" loading={busy} disabled={!current || expired} onClick={() => void apply()}>{t('xwhmSecurity.floodProtection.applyChange')}</Button>
        </>}>
        {current && (
          <div className="space-y-4 text-[14px] leading-(--ds-lh-14)">
            {expired && <p role="alert" className="text-bad">{t('xwhmSecurity.floodProtection.trafficChangedSampleExpiredClose')}</p>}
            {!current.proposed.effective.enabled && <p className="font-medium">{t('xwhmSecurity.floodProtection.protectionOff')}</p>}
            <Differences from={data.effective} to={current.proposed.effective} names={name => texts[name].label} />
            <p className="text-text-2">{t('xwhmSecurity.floodProtection.confirmConnectivityXwhmSessionWithin', { duration: formatDur(current.proposed.confirmWindowSeconds) })}</p>
          </div>
        )}
      </Dialog>
    </div>
  )
}

/** Only what a change alters: the number in force and the one after it. */
function Differences({ from, to, names }: { readonly from: FloodPolicy; readonly to: FloodPolicy; readonly names: (name: LimitName) => string }) {
  const { t, formatNum } = useSecurityText()
  const shown = (policy: FloodPolicy, name: LimitName) => {
    const value = policy.enabled ? policy[name] ?? null : null
    return value === null ? t('xwhmSecurity.floodProtection.noLimit') : formatNum(value)
  }
  const changed = limitNames.filter(name => shown(from, name) !== shown(to, name))
  if (!changed.length) return <p>{t('xwhmSecurity.protection.sameNumbers')}</p>
  return (
    <table className="w-full text-start">
      <thead className="text-[13px] text-text-2">
        <tr>
          <th scope="col" className="py-2 text-start font-medium">{t('xwhmSecurity.protection.limit')}</th>
          <th scope="col" className="py-2 ps-4 text-end font-medium">{t('xwhmSecurity.protection.nowIs')}</th>
          <th scope="col" className="py-2 ps-4 text-end font-medium">{t('xwhmSecurity.protection.willBe')}</th>
        </tr>
      </thead>
      <tbody className="divide-y divide-line">
        {changed.map(name => (
          <tr key={name}>
            <th scope="row" className="py-2 text-start font-normal">{names(name)}</th>
            <td className="py-2 ps-4 text-end text-text-2 tabular-nums">{shown(from, name)}</td>
            <td className="py-2 ps-4 text-end font-semibold tabular-nums">{shown(to, name)}</td>
          </tr>
        ))}
      </tbody>
    </table>
  )
}

/** The time in seconds, new once a measurement is too old to act on. */
function useClock(observedAt: number | null | undefined): number {
  const [now, setNow] = useState(() => Math.floor(Date.now() / 1000))
  useEffect(() => {
    if (!observedAt || !Number.isSafeInteger(observedAt)) return
    const clock = Date.now()
    setNow(Math.floor(clock / 1000))
    const untilStale = (observedAt + 91) * 1000 - clock
    if (untilStale <= 0 || untilStale > 91_000) return
    const timer = window.setTimeout(() => setNow(Math.floor(Date.now() / 1000)), untilStale)
    return () => window.clearTimeout(timer)
  }, [observedAt])
  return now
}

function sameProposal(change: FloodChange, data: FloodResponse, now: number) {
  if (!change.adapt) return true
  const latest = trafficChange(data, change.adapt, now)?.policy
  return Boolean(latest && latest.enabled === change.policy?.enabled && latest.adaptive === change.policy?.adaptive
    && limitNames.every(name => (latest[name] ?? null) === (change.policy?.[name] ?? null)))
}
