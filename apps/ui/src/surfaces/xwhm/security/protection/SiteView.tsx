import { ArrowLeft, Ban, Check, Eye, GraduationCap, LogIn, RotateCcw, ShieldAlert, ShieldCheck } from 'lucide-react'
import { useCallback, useState, type ReactNode } from 'react'
import {
  Bdi, Button, Card, CardBody, CardHeader, Column, Columns, ConfirmDialog, DataTable, DateCell, ErrorState, OptionCards,
  ScrollRegion, Skeleton, StatusBadge, type DataTableColumn, type StatusTone,
} from '../../../../components/index.ts'
import { ProgressBar } from '../../../../components/ProgressMeter.tsx'
import { apiGet, apiPost } from '../../../../lib/api-client.ts'
import { useLiveResource } from '../../../../lib/live-resource.ts'
import { describeApiError, useSecurityText } from '../i18n.ts'
import '../messages.ts'
import { useChange } from './change.ts'
import { useLevelNames } from './levels.ts'
import { useNames } from './names.ts'
import { allowing, byNeed, learned, type Found, type FrontView, type HeldVisitor, type Phase, type Sensor, type SensorEvent, type SensorView } from './site.ts'
import { CookiesCard, CrawlersCard, ExceptionsCard, saveSite } from './SiteCards.tsx'
import { FrontCard } from './SiteFront.tsx'
import { LEVELS, levelNow, ownLevel, type Level, type Mode, type SiteEntry, type SitesView } from './waf.ts'

const DAY_MS = 86_400_000

export function usePhaseBadge() {
  const { t } = useSecurityText()
  const tones: Readonly<Record<Phase, readonly [StatusTone, string]>> = {
    learning: ['info', t('xwhmSecurity.protection.sensorLearning')],
    guarding: ['ok', t('xwhmSecurity.protection.sensorGuarding')],
    raised: ['bad', t('xwhmSecurity.protection.sensorRaised')],
  }
  return (phase: Phase) => <StatusBadge tone={tones[phase][0]} label={tones[phase][1]} />
}

/** One website: how it is protected, what its sensor found, whom it holds off, and what it does without. */
export function SiteView({ site, account, entry, sites, mode, hasCloudflare, onBack, onChanged }: {
  readonly site: string
  readonly account: string
  readonly entry: SiteEntry | undefined
  readonly sites: SitesView
  /** What the server does; off also where the rules cannot run. */
  readonly mode: Mode
  /** Whether a Cloudflare account is saved on this server. */
  readonly hasCloudflare: boolean
  readonly onBack: () => void
  /** Reads the choices of all sites again. */
  readonly onChanged: () => Promise<unknown>
}) {
  const { t, locale } = useSecurityText()
  const levels = useLevelNames()
  const { data, error, reload: readSensor } = useLiveResource(
    signal => apiGet<SensorView>(`/api/server/sec/waf-sensor?site=${encodeURIComponent(site)}`, { signal }), { everyMs: 15_000 })
  const front = useLiveResource(
    signal => apiGet<FrontView>(`/api/server/sec/cloudflare-waf?site=${encodeURIComponent(site)}`, { signal }), { everyMs: 120_000 })
  const reload = useCallback(async () => { await Promise.all([onChanged(), readSensor()]) }, [onChanged, readSensor])
  const { saving, change } = useChange(reload)
  const [turningOff, setTurningOff] = useState(false)
  const now = levelNow(entry, mode, sites.policy?.adaptive)
  const own = ownLevel(entry)
  const locked = saving || mode === 'off'
  // The choice shows at once, and goes back if the server refuses it.
  const [asked, setAsked] = useState<Level | null>(null)
  const give = async (level: Level | 'server') => {
    if (level !== 'server') setAsked(level)
    await change(() => saveSite(site, sites, { level }), t('xwhmSecurity.protection.levelSaved', { count: 1 }))
    setAsked(null)
  }
  const notes: Readonly<Record<Level, string>> = {
    off: t('xwhmSecurity.protection.siteOffHint'), watch: t('xwhmSecurity.protection.siteWatchHint'), adaptive: t('xwhmSecurity.protection.siteAdaptiveHint'),
    normal: t('xwhmSecurity.protection.siteNormalHint'), strict: t('xwhmSecurity.protection.siteStrictHint'),
  }
  // A site without Cloudflare has a short card there, so the exceptions stand under it.
  const short = front.data ? front.data.state === 'no_account' || front.data.state === 'no_zone' : !hasCloudflare
  const exceptions = <ExceptionsCard site={site} sites={sites} change={change} exceptions={entry?.exceptions ?? []} locked={saving} />
  const sensor = now === 'adaptive' ? data?.sensor ?? null : null

  return (
    <div className="space-y-6">
      <div className="flex flex-wrap items-center gap-x-4 gap-y-2">
        <Button variant="secondary" size="sm" leadingIcon={<ArrowLeft className="size-4 rtl:-scale-x-100" aria-hidden="true" />} onClick={onBack}>
          {t('xwhmSecurity.protection.allWebsites')}
        </Button>
        <h2 className="min-w-0 text-[20px] leading-(--ds-lh-20) font-semibold text-text wrap-anywhere"><Bdi>{site}</Bdi></h2>
        {account && <span className="text-[14px] leading-(--ds-lh-14) text-text-2"><Bdi>{account}</Bdi></span>}
      </div>

      <Card>
        <OptionCards inRow legend={t('xwhmSecurity.protection.howProtected')} value={asked ?? now} disabled={locked}
          onChange={level => { if (level === 'off') setTurningOff(true); else void give(level) }}
          options={LEVELS.map(level => ({ value: level, title: levels[level], note: notes[level] }))} />
        <p className="mt-3 text-[13px] leading-(--ds-lh-13) text-text-2">
          {mode === 'off' ? t('xwhmSecurity.protection.rulesOffEverywhere') : own === null ? t('xwhmSecurity.protection.asEveryWebsite') : (
            <button type="button" className="ds-range__back" disabled={locked} onClick={() => void give('server')}>
              <RotateCcw className="size-3.5" aria-hidden="true" />{t('xwhmSecurity.protection.likeEveryWebsite')}
            </button>
          )}
        </p>
      </Card>

      {now === 'adaptive' && mode !== 'off' && (
        error && !data ? <ErrorState message={describeApiError(error, locale).message} onRetry={() => void readSensor()} />
          : !sensor || !data ? <Skeleton heightClass="h-64" />
          : <SensorPart site={site} sites={sites} sensor={sensor} now={data.observedAt} change={change} locked={saving} />
      )}

      <Columns split="7:5">
        <Column>
          <FrontCard site={site} front={front} change={change} onChanged={() => void reload()} />
          {short && exceptions}
          <CrawlersCard site={site} sites={sites} change={change} own={entry?.blockAiCrawlers} />
        </Column>
        <Column>
          {!short && exceptions}
          <CookiesCard site={site} sites={sites} change={change} own={entry?.cookies} available={data?.cookiesAvailable ?? true} />
        </Column>
      </Columns>

      <ConfirmDialog open={turningOff} onOpenChange={setTurningOff} destructive reversible
        title={t('xwhmSecurity.protection.turnOffRules')} description={t('xwhmSecurity.protection.turnOffRulesHint')}
        targetLabel={site} confirmLabel={t('xwhmSecurity.protection.turnOff')} onConfirm={async () => { await give('off') }} />
    </div>
  )
}

function SensorPart({ site, sites, sensor, now, change, locked }: {
  readonly site: string
  readonly sites: SitesView
  readonly sensor: Sensor
  /** The time by the server's clock. */
  readonly now: number
  readonly change: ReturnType<typeof useChange>['change']
  readonly locked: boolean
}) {
  const { t, formatNum, formatTs } = useSecurityText()
  const names = useNames()
  const badge = usePhaseBadge()
  const [again, setAgain] = useState(false)
  const sent = (path: string, body: object, done: string) => change(() => apiPost(`/api/server/sec/waf-sensor/${path}`, { site, ...body }), done)
  const time = (at: number) => formatTs(new Date(at).toISOString())
  const share = learned(sensor, now)
  const learning = sensor.phase === 'learning'
  const facts: readonly (readonly [string, ReactNode, string?])[] = [
    [t('xwhmSecurity.protection.requestsMeasured'), formatNum(sensor.requests)],
    [t('xwhmSecurity.protection.attacksFound'), formatNum(sensor.attacks)],
    [t('xwhmSecurity.protection.lastTenMinutes'), formatNum(sensor.now), t('xwhmSecurity.protection.usually', { count: formatNum(sensor.usual) })],
    [t('xwhmSecurity.protection.heldNow'), formatNum(sensor.held)],
  ]

  const columns: readonly DataTableColumn<Found>[] = [
    {
      id: 'what', header: t('xwhmSecurity.protection.attack'), sortValue: row => names.kind(row.kind), mobileRole: 'primary',
      cell: row => (
        <div className="min-w-40 space-y-1 max-sm:min-w-0">
          <p className="font-semibold text-text">{names.kind(row.kind)}</p>
          <p className="text-[13px] leading-(--ds-lh-13) text-text-2">{t('xwhmSecurity.protection.ruleNumber')} <Bdi className="font-mono">{String(row.rule)}</Bdi></p>
          {row.field && <Bdi className="block font-mono text-[13px] leading-(--ds-lh-13) text-text-2 wrap-anywhere">{row.field}</Bdi>}
        </div>
      ),
    },
    {
      id: 'where', header: t('xwhmSecurity.protection.page'), mobileRole: 'detail', phone: 'under',
      cell: row => (
        <div className="min-w-32 text-[13px] leading-(--ds-lh-13) text-text wrap-anywhere max-sm:min-w-0">
          {row.paths.slice(0, 2).map(path => <Bdi key={path} className="block font-mono">{path}</Bdi>)}
          {(row.pathCount > 2 || row.morePaths) && (
            <span className="text-text-2">{row.morePaths ? t('xwhmSecurity.protection.manyPages') : t('xwhmSecurity.protection.morePages', { count: row.pathCount - 2 })}</span>
          )}
        </div>
      ),
    },
    {
      id: 'who', header: t('xwhmSecurity.protection.whoMetIt'), sortValue: row => row.visitors, mobileRole: 'detail', phone: 'under',
      cell: row => (
        <span className="text-[14px] leading-(--ds-lh-14) text-text-2">
          {row.trusted ? t('xwhmSecurity.protection.metByTrusted') : <>
            <span className="block">{t('xwhmSecurity.protection.visitorCount', { count: row.visitors })}</span>
            <span className="block text-[13px] leading-(--ds-lh-13)">{t('xwhmSecurity.protection.ordinaryCount', { count: row.ordinary })}</span>
          </>}
        </span>
      ),
    },
    {
      id: 'times', header: t('xwhmSecurity.protection.times'), numeric: true, sortValue: row => row.hits, mobileRole: 'detail', phone: 'under', phoneLabel: true,
      cell: row => formatNum(row.hits),
    },
    {
      id: 'verdict', header: t('xwhmSecurity.protection.verdict'), sortValue: row => row.verdict, mobileRole: 'detail', phone: 'under',
      cell: row => row.verdict === 'harmless' ? <StatusBadge tone="warn" label={t('xwhmSecurity.protection.verdictHarmless')} />
        : row.verdict === 'attack' ? <StatusBadge tone="bad" label={t('xwhmSecurity.protection.verdictAttack')} />
        : <StatusBadge tone="neutral" label={t('xwhmSecurity.protection.verdictUnclear')} />,
    },
  ]
  const held: readonly DataTableColumn<HeldVisitor>[] = [
    {
      id: 'visitor', header: t('xwhmSecurity.protection.visitor'), sortValue: row => row.address, mobileRole: 'primary',
      cell: row => <Bdi className="font-mono font-semibold text-text wrap-anywhere">{row.address}</Bdi>,
    },
    {
      id: 'why', header: t('xwhmSecurity.protection.attack'), mobileRole: 'detail', phone: 'under',
      cell: row => <span className="text-text-2">{row.kinds.map(names.kind).join(' · ')}</span>,
    },
    {
      id: 'times', header: t('xwhmSecurity.protection.timesHeld'), numeric: true, sortValue: row => row.times, mobileRole: 'detail', phone: 'under', phoneLabel: true,
      cell: row => formatNum(row.times),
    },
    {
      id: 'until', header: t('xwhmSecurity.protection.heldUntil'), sortValue: row => row.until, mobileRole: 'detail', phone: 'under', phoneLabel: true,
      cell: row => <DateCell>{time(row.until)}</DateCell>,
    },
  ]

  return <>
    <Columns split="7:5">
      <Card>
        <CardHeader title={t('xwhmSecurity.protection.sensorTitle')} actions={badge(sensor.phase)}
          subtitle={learning ? t('xwhmSecurity.protection.learningHint') : sensor.phase === 'raised' ? t('xwhmSecurity.protection.raisedHint') : t('xwhmSecurity.protection.guardingHint')} />
        <CardBody className="space-y-6">
          {learning && (
            <div className="space-y-2">
              <ProgressBar percent={share * 100} label={t('xwhmSecurity.protection.learningProgress')} valueText={formatNum(share, { style: 'percent' })} />
              <p className="text-[13px] leading-(--ds-lh-13) text-text-2">
                {t('xwhmSecurity.protection.learningNeeds', {
                  day: formatNum(Math.min(Math.floor((now - sensor.started) / DAY_MS) + 1, sensor.learning.daysMax)), requests: formatNum(sensor.requests),
                  days: formatNum(sensor.learning.days), needed: formatNum(sensor.learning.requests), max: formatNum(sensor.learning.daysMax),
                })}
              </p>
            </div>
          )}
          <dl className="grid grid-cols-2 gap-x-4 gap-y-6">
            {facts.map(([name, value, note]) => (
              <div key={name} className="min-w-0 space-y-2">
                <dt className="text-[13px] leading-(--ds-lh-13) text-text-2">{name}</dt>
                <dd className="flex flex-wrap items-baseline gap-x-3 text-[26px] leading-(--ds-lh-26) font-bold tabular-nums text-text">
                  {value}{note && <span className="text-[13px] leading-(--ds-lh-13) font-normal text-text-2">{note}</span>}
                </dd>
              </div>
            ))}
          </dl>
          <div className="flex flex-wrap gap-2 border-t border-line pt-4">
            {learning
              ? <Button variant="secondary" disabled={locked} leadingIcon={<ShieldCheck className="size-4" aria-hidden="true" />}
                  onClick={() => void sent('phase', { phase: 'guarding' }, t('xwhmSecurity.protection.guardsNow'))}>
                  {t('xwhmSecurity.protection.endLearning')}
                </Button>
              : <Button variant="secondary" disabled={locked} leadingIcon={<GraduationCap className="size-4" aria-hidden="true" />} onClick={() => setAgain(true)}>
                  {t('xwhmSecurity.protection.learnAgain')}
                </Button>}
          </div>
        </CardBody>
      </Card>
      <Card held>
        <CardHeader title={t('xwhmSecurity.protection.sensorDid')} />
        <CardBody>
          <ScrollRegion label={t('xwhmSecurity.protection.sensorDid')}>
            <ol className="divide-y divide-line">
              {sensor.log.map(event => <Did key={`${event.at} ${event.what} ${event.address ?? ''}`} event={event} time={time(event.at)} />)}
            </ol>
          </ScrollRegion>
        </CardBody>
      </Card>
    </Columns>

    <section className="space-y-3">
      <div>
        <h2 className="text-[20px] leading-(--ds-lh-20) font-semibold text-text">{t('xwhmSecurity.protection.rulesMet')}</h2>
        <p className="mt-1 text-[13px] leading-(--ds-lh-13) text-text-2">{learning ? t('xwhmSecurity.protection.rulesMetLearning') : t('xwhmSecurity.protection.rulesMetHint')}</p>
      </div>
      <DataTable rows={byNeed(sensor.found)} columns={columns} getRowId={row => row.id} getRowLabel={row => `${names.kind(row.kind)} ${row.rule}`}
        rowActions={[
          {
            id: 'allow',
            action: row => (
              <Button variant={row.verdict === 'harmless' ? 'primary' : 'secondary'} size="sm" disabled={locked || row.exceptions.length === 0}
                onClick={() => void change(() => saveSite(site, sites, allowing(row)), t('xwhmSecurity.protection.exceptionAdded'))}>
                {t('xwhmSecurity.protection.allow')}
              </Button>
            ),
          },
          {
            id: 'attack',
            action: row => (
              <Button variant="ghost" size="sm" disabled={locked}
                onClick={() => void sent('decide', { id: row.id, attack: !row.decided }, row.decided ? t('xwhmSecurity.protection.decisionBack') : t('xwhmSecurity.protection.calledAttack'))}>
                {row.decided ? t('xwhmSecurity.protection.undo') : t('xwhmSecurity.protection.itIsAttack')}
              </Button>
            ),
          },
        ]}
        emptyTitle={t('xwhmSecurity.protection.metNothing')} emptyDescription={t('xwhmSecurity.protection.metNothingHint')} />
    </section>

    {sensor.heldVisitors.length > 0 && (
      <section className="space-y-3">
        <h2 className="text-[20px] leading-(--ds-lh-20) font-semibold text-text">{t('xwhmSecurity.protection.heldVisitors')}</h2>
        <DataTable rows={sensor.heldVisitors} columns={held} getRowId={row => row.address} getRowLabel={row => row.address}
          rowActions={[{
            id: 'release',
            action: row => (
              <Button variant="secondary" size="sm" disabled={locked} leadingIcon={<LogIn className="size-4 rtl:-scale-x-100" aria-hidden="true" />}
                onClick={() => void sent('release', { address: row.address }, t('xwhmSecurity.protection.letInAgain'))}>
                {t('xwhmSecurity.protection.letIn')}
              </Button>
            ),
          }]}
          emptyTitle={t('xwhmSecurity.protection.nobodyHeld')} />
      </section>
    )}

    <ConfirmDialog open={again} onOpenChange={setAgain} reversible title={t('xwhmSecurity.protection.learnAgain')}
      description={t('xwhmSecurity.protection.learnAgainHint')} targetLabel={site} confirmLabel={t('xwhmSecurity.protection.learnAgain')}
      onConfirm={async () => { await sent('phase', { phase: 'learning' }, t('xwhmSecurity.protection.learnsAgain')) }} />
  </>
}

function Did({ event, time }: { readonly event: SensorEvent; readonly time: string }) {
  const { t } = useSecurityText()
  const minutes = event.minutes ?? 0
  const words: Readonly<Record<SensorEvent['what'], readonly [ReactNode, string]>> = {
    learning: [<Eye key="i" className="size-4 text-accent" />, t('xwhmSecurity.protection.didLearning')],
    guarding: [<ShieldCheck key="i" className="size-4 text-ok" />, t('xwhmSecurity.protection.didGuarding', { count: event.count ?? 0 })],
    raised: [<ShieldAlert key="i" className="size-4 text-bad" />, t('xwhmSecurity.protection.didRaised', { count: event.count ?? 0 })],
    calm: [<Check key="i" className="size-4 text-ok" />, t('xwhmSecurity.protection.didCalm')],
    held: [<Ban key="i" className="size-4 text-bad" />, minutes < 60 ? t('xwhmSecurity.protection.didHoldMinutes', { count: minutes })
      : minutes < 1440 ? t('xwhmSecurity.protection.didHoldHours', { count: minutes / 60 }) : t('xwhmSecurity.protection.didHoldDays', { count: minutes / 1440 })],
    released: [<LogIn key="i" className="size-4 text-muted" />, t('xwhmSecurity.protection.didRelease')],
  }
  const [icon, text] = words[event.what]
  return (
    <li className="flex items-start gap-3 py-3 first:pt-0 last:pb-0">
      <span className="mt-0.5 shrink-0" aria-hidden="true">{icon}</span>
      <div className="min-w-0 flex-1 text-[14px] leading-(--ds-lh-14) text-text">
        <p>{text}</p>
        {event.address && <Bdi className="font-mono text-[13px] leading-(--ds-lh-13) text-text-2 wrap-anywhere">{event.address}</Bdi>}
      </div>
      <span className="shrink-0 text-[13px] leading-(--ds-lh-13) text-text-2"><DateCell>{time}</DateCell></span>
    </li>
  )
}
