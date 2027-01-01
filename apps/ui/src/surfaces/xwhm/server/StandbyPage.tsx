import { ArrowLeftRight, RefreshCw, Settings2, Square, Undo2 } from 'lucide-react'
import { useState } from 'react'
import { Link } from 'react-router'
import {
  Bdi,
  Button,
  Card,
  CardBody,
  CardHeader,
  ConfirmDialog,
  DataTable,
  Dialog,
  EmptyState,
  ErrorState,
  Field,
  Input,
  LiveReadState,
  OptionCards,
  PageHeader,
  Select,
  Skeleton,
  StatStrip,
  StatusBadge,
  Switch,
  useToast,
  type DataTableColumn,
} from '../../../components/index.ts'
import { JobProgress, RunningJobs } from '../../../components/ProgressMeter.tsx'
import { apiDelete, apiGet, apiPost, apiPut } from '../../../lib/api-client.ts'
import { formatDuration } from '../../../lib/formatters.ts'
import { translate } from '../../../lib/i18n.tsx'
import { isFinished, useJobRun, type JobStarted } from '../../../lib/jobs.ts'
import { useLiveResource } from '../../../lib/live-resource.ts'
import type { LocaleCode } from '../../../lib/types.ts'
import {
  Fact,
  extractErrorInfo,
  formatCount,
  formatTimestamp,
  parseCommaOrLineList,
  usePageIdentity,
  type WorkspacePageProps,
} from './shared.tsx'
import { settingKinds } from './setting-kinds.ts'
import './messages.ts'

interface StandbySetup {
  readonly node: string
  readonly hostname: string | null
  readonly enabled: boolean
  readonly everyHours: number
  readonly accounts: readonly string[] | null
  readonly lastRunAt: string | null
  readonly lastError: string | null
  readonly switchedAt: string | null
  readonly nextRunAt: string | null
  readonly running: boolean
}

interface StandbyCopy {
  readonly username: string
  readonly stage: 'following' | 'switched' | 'returned'
  readonly whole: boolean
  readonly suspended: boolean
  readonly syncedAt: string | null
  /** What did not answer in the copy as on the primary; null until it was asked. */
  readonly differs: readonly string[] | null
  readonly error: string | null
  readonly primaryOpen: boolean
  readonly gone: boolean
}

interface StandbyView {
  readonly setup: StandbySetup | null
  readonly copies: readonly StandbyCopy[]
  readonly nodes: readonly { readonly id: string; readonly hostname: string; readonly grantExpiresAt: string | null }[]
}

interface SwitchPlan {
  readonly primary: string
  readonly primaryAnswers: boolean
  readonly ready: number
  readonly slowestTtl: number | null
  readonly members: number
  readonly digest: string
  readonly accounts: readonly {
    readonly username: string
    readonly ready: boolean
    /** The second sign-in step stays on the primary. */
    readonly twoFactorLeft: boolean
    /** Kinds of settings no copy carries. */
    readonly leftBehind: readonly string[]
    readonly syncedAt: string | null
    readonly secondsBehind: number | null
    readonly zones: readonly { readonly name: string; readonly nameServers: 'here' | 'elsewhere' | 'unknown' }[]
  }[]
}

interface ReturnPlan {
  readonly primary: string
  readonly primaryAnswers: boolean
  readonly digest: string
  readonly accounts: readonly { readonly username: string }[]
}

const PATH = '/api/server/standby'

const text = (locale: LocaleCode, key: string, values?: Record<string, string | number>) =>
  translate(locale, `xwhmServer.standby.${key}`, values)

function copyState(copy: StandbyCopy): readonly ['ok' | 'warn' | 'bad' | 'info' | 'neutral', string] {
  if (copy.stage === 'switched') return copy.primaryOpen ? ['warn', 'stateServedPrimaryOpen'] : ['info', 'stateServed']
  if (copy.stage === 'returned') return ['neutral', 'stateReturned']
  if (copy.error) return ['bad', copy.whole ? 'stateLate' : 'stateNoCopy']
  if (copy.gone) return ['warn', 'stateGone']
  if (!copy.whole) return ['neutral', 'stateWaiting']
  return copy.differs?.length ? ['warn', 'stateDiffers'] : ['ok', 'stateReady']
}

/** The closed copy this server keeps of a linked one, and the switch that serves it from here. */
export default function StandbyPage(props: WorkspacePageProps) {
  const { locale, t, pageTitle, breadcrumbs, capabilityState } = usePageIdentity(props)
  const { pushToast } = useToast()
  const { data, loading, error: loadError, reload } = useLiveResource(signal => apiGet<StandbyView>(PATH, { signal }))
  const error = loadError ? extractErrorInfo(loadError, locale) : null
  const run = useJobRun()
  const running = run.job !== null && !isFinished(run.job.status)

  const [busy, setBusy] = useState(false)
  const [editing, setEditing] = useState(false)
  const [node, setNode] = useState('')
  const [enabled, setEnabled] = useState(true)
  const [hours, setHours] = useState('6')
  const [scope, setScope] = useState<'all' | 'chosen'>('all')
  const [names, setNames] = useState('')
  const [switching, setSwitching] = useState<SwitchPlan | null>(null)
  const [returning, setReturning] = useState<ReturnPlan | null>(null)
  const [stopping, setStopping] = useState(false)

  const setup = data?.setup ?? null
  const copies = data?.copies ?? []
  const allowed = data?.nodes.filter(n => n.grantExpiresAt !== null || n.id === setup?.node) ?? []
  const everyHours = Number(hours)
  const hoursProblem = Number.isInteger(everyHours) && everyHours >= 1 && everyHours <= 168 ? null : text(locale, 'hoursRange')

  const act = async (title: string, work: () => Promise<void>) => {
    setBusy(true)
    try {
      await work()
    } catch (err) {
      const info = extractErrorInfo(err, locale)
      pushToast({ title, description: info.message, tone: info.unknownOutcome ? 'warn' : 'bad' })
    } finally {
      setBusy(false)
      await reload()
    }
  }

  const openForm = () => {
    setNode(setup?.node ?? allowed[0]?.id ?? '')
    setEnabled(setup?.enabled ?? true)
    setHours(String(setup?.everyHours ?? 6))
    setScope(setup?.accounts ? 'chosen' : 'all')
    setNames(setup?.accounts?.join('\n') ?? '')
    setEditing(true)
  }

  const save = () => act(text(locale, 'notSaved'), async () => {
    const accounts = scope === 'all' ? null : parseCommaOrLineList(names)
    await apiPut(PATH, { node, enabled, everyHours, accounts })
    setEditing(false)
    pushToast({ title: text(locale, 'saved'), tone: 'ok' })
  })

  const follow = (title: string, done: string, request: () => Promise<JobStarted>) =>
    act(title, async () => {
      await run.follow(request())
      pushToast({ title: done, tone: 'ok' })
    })

  const checkSwitch = () => act(text(locale, 'planNotRead'), async () => setSwitching(await apiGet<SwitchPlan>(`${PATH}/switch`)))
  const checkReturn = () => act(text(locale, 'planNotRead'), async () => {
    const plan = await apiGet<ReturnPlan>(`${PATH}/return`)
    if (plan.primaryAnswers) setReturning(plan)
    else pushToast({ title: text(locale, 'returnUnreachable', { server: plan.primary }), tone: 'warn' })
  })

  const switchOver = async (plan: string) => {
    setSwitching(null)
    await follow(text(locale, 'switchFailed'), text(locale, 'switched'), () => apiPost<JobStarted>(`${PATH}/switch`, { plan }))
  }
  const goBack = async (plan: string) => {
    setReturning(null)
    await follow(text(locale, 'returnFailed'), text(locale, 'returned'), () => apiPost<JobStarted>(`${PATH}/return`, { plan }))
  }
  const stop = async () => {
    setStopping(false)
    await follow(text(locale, 'stopFailed'), text(locale, 'stopped'), () => apiDelete<JobStarted>(PATH))
  }

  const columns: DataTableColumn<StandbyCopy>[] = [
    {
      id: 'account',
      header: translate(locale, 'xwhmServer.common.account'),
      mobileRole: 'primary',
      sortValue: c => c.username,
      cell: c => <span className="font-medium"><Bdi>{c.username}</Bdi></span>,
    },
    {
      id: 'synced',
      header: text(locale, 'freshAt'),
      mobileRole: 'metric',
      sortValue: c => c.syncedAt ?? '',
      cell: c => c.syncedAt ? <Bdi>{formatTimestamp(c.syncedAt, locale)}</Bdi> : text(locale, 'never'),
    },
    {
      id: 'state',
      header: translate(locale, 'xwhmServer.common.state'),
      mobileRole: 'secondary',
      cell: c => {
        const [tone, label] = copyState(c)
        return (
          <div className="space-y-1">
            <StatusBadge tone={tone} label={text(locale, label)} />
            {c.error && <p className="text-[12px] text-text-2">{c.error}</p>}
            {label === 'stateDiffers' && c.differs?.map(line => <p key={line} className="text-[12px] text-text-2">{line}</p>)}
          </div>
        )
      },
    },
  ]

  const ready = copies.filter(c => c.whole).length
  const served = copies.filter(c => c.stage === 'switched').length
  const oldest = switching?.accounts.reduce((most, a) => Math.max(most, a.ready ? a.secondsBehind ?? 0 : 0), 0) ?? 0
  const elsewhere = switching?.accounts.flatMap(a => a.zones).filter(z => z.nameServers !== 'here') ?? []
  const secondStep = switching?.accounts.filter(a => a.ready && a.twoFactorLeft) ?? []
  const settingsLeft = switching?.accounts.filter(a => a.ready && a.leftBehind.length > 0) ?? []
  const left = switching?.accounts.filter(a => !a.ready) ?? []

  return (
    <div className="space-y-6">
      <PageHeader
        title={pageTitle}
        breadcrumbs={breadcrumbs}
        statusPill={<LiveReadState state={capabilityState} />}
        primaryAction={setup && !setup.switchedAt ? {
          label: text(locale, 'switchOver'),
          icon: <ArrowLeftRight className="size-4" />,
          onClick: () => void checkSwitch(),
          disabled: busy || setup.running || ready === 0,
        } : setup ? {
          label: text(locale, 'returnTo'),
          icon: <Undo2 className="size-4" />,
          onClick: () => void checkReturn(),
          disabled: busy || setup.running,
        } : undefined}
        secondaryActions={setup ? [
          { id: 'sync', label: text(locale, 'syncNow'), icon: <RefreshCw className="size-4" />, disabled: busy || setup.running || setup.switchedAt !== null, onSelect: () => void follow(text(locale, 'syncFailed'), text(locale, 'synced'), () => apiPost<JobStarted>(`${PATH}/sync`, {})) },
          { id: 'edit', label: text(locale, 'editSetup'), icon: <Settings2 className="size-4" />, disabled: busy, onSelect: openForm },
          { id: 'stop', label: text(locale, 'stopFollowing'), icon: <Square className="size-4" />, disabled: busy || setup.running, onSelect: () => setStopping(true) },
        ] : []}
      />

      {error ? (
        <ErrorState message={error.message} unknownOutcome={error.unknownOutcome} onRetry={() => void reload()} />
      ) : loading || !data ? (
        <Skeleton heightClass="h-56" />
      ) : !setup ? (
        <EmptyState
          title={text(locale, 'emptyTitle')}
          description={text(locale, allowed.length > 0 ? 'emptyText' : 'emptyNoServer')}
          action={allowed.length > 0
            ? <Button variant="primary" onClick={openForm}>{text(locale, 'startFollowing')}</Button>
            : <Link className="ds-btn ds-btn--primary" to="/whm/transfers/server">{text(locale, 'openMigration')}</Link>}
        />
      ) : (
        <>
          <StatStrip
            items={[
              {
                id: 'primary',
                label: text(locale, 'primary'),
                value: <Bdi>{setup.hostname ?? setup.node}</Bdi>,
                badge: setup.switchedAt
                  ? { tone: 'warn', label: text(locale, 'servedHere') }
                  : { tone: setup.enabled ? 'ok' : 'neutral', label: text(locale, setup.enabled ? 'following' : 'paused') },
              },
              { id: 'ready', label: text(locale, setup.switchedAt ? 'accountsServed' : 'accountsReady'), value: <Bdi>{`${formatCount(setup.switchedAt ? served : ready, locale)} / ${formatCount(copies.length, locale)}`}</Bdi> },
              { id: 'last', label: text(locale, 'lastRound'), value: setup.lastRunAt ? <Bdi>{formatTimestamp(setup.lastRunAt, locale)}</Bdi> : text(locale, 'never') },
              { id: 'next', label: text(locale, 'nextRound'), value: setup.nextRunAt ? <Bdi>{formatTimestamp(setup.nextRunAt, locale)}</Bdi> : text(locale, 'none') },
            ]}
          />

          {run.job && running && <JobProgress job={run.job} />}
          <RunningJobs kindPrefix="standby." except={run.job?.id} />
          {setup.lastError && !setup.running && (
            <Card>
              <CardHeader title={text(locale, 'lastProblem')} />
              <CardBody><p>{setup.lastError}</p></CardBody>
            </Card>
          )}

          <DataTable
            rows={copies}
            columns={columns}
            getRowId={c => c.username}
            getRowLabel={c => c.username}
            searchable={copies.length > 10}
            emptyTitle={text(locale, 'noCopies')}
          />
        </>
      )}

      <Dialog
        open={editing}
        onOpenChange={setEditing}
        title={text(locale, setup ? 'editSetup' : 'startFollowing')}
        description={text(locale, 'formText')}
        busy={busy}
        footer={(
          <>
            <Button variant="secondary" onClick={() => setEditing(false)}>{t('common.cancel')}</Button>
            <Button
              variant="primary"
              loading={busy}
              disabled={!node || hoursProblem !== null || (scope === 'chosen' && names.trim() === '')}
              onClick={() => void save()}
            >
              {text(locale, setup ? 'save' : 'startFollowing')}
            </Button>
          </>
        )}
      >
        <div className="grid gap-4">
          <Field label={text(locale, 'primary')} hint={text(locale, 'primaryHint')}>
            {({ id, describedBy }) => (
              <Select id={id} aria-describedby={describedBy} value={node} onValueChange={setNode} disabled={setup !== null} options={allowed.map(n => ({ value: n.id, label: n.hostname }))} />
            )}
          </Field>
          <Field label={text(locale, 'everyHours')} hint={text(locale, 'everyHoursHint')} problem={hoursProblem}>
            {({ id, describedBy, invalid }) => (
              <Input id={id} aria-describedby={describedBy} aria-invalid={invalid} type="number" min={1} max={168} dir="ltr" value={hours} onChange={e => setHours(e.target.value)} />
            )}
          </Field>
          <OptionCards
            legend={translate(locale, 'xwhmServer.common.accounts')}
            value={scope}
            onChange={setScope}
            inRow
            options={[
              { value: 'all', title: text(locale, 'allAccounts'), note: text(locale, 'allAccountsNote') },
              { value: 'chosen', title: text(locale, 'chosenAccounts'), note: text(locale, 'chosenAccountsNote') },
            ]}
          />
          {scope === 'chosen' && (
            <Field label={text(locale, 'usernames')} hint={text(locale, 'usernamesHint')} required>
              {({ id, describedBy }) => (
                <textarea id={id} aria-describedby={describedBy} dir="ltr" rows={4} spellCheck={false} className="ds-input font-mono" value={names} onChange={e => setNames(e.target.value)} />
              )}
            </Field>
          )}
          <Switch checked={enabled} onCheckedChange={setEnabled} label={text(locale, 'enabled')} description={text(locale, 'enabledText')} />
        </div>
      </Dialog>

      {switching && (
        <Dialog
          open
          onOpenChange={open => { if (!open) setSwitching(null) }}
          title={text(locale, 'switchTitle')}
          description={text(locale, switching.primaryAnswers ? 'switchAlive' : 'switchDead', { server: switching.primary })}
          footer={(
            <>
              <Button variant="secondary" onClick={() => setSwitching(null)}>{t('common.cancel')}</Button>
              <Button variant="danger" disabled={switching.ready === 0} onClick={() => void switchOver(switching.digest)}>
                {text(locale, 'switchAccounts', { count: switching.ready })}
              </Button>
            </>
          )}
        >
          <div className="grid gap-4">
            <dl className="grid gap-4 sm:grid-cols-3">
              <Fact
                label={text(locale, 'possibleLoss')}
                value={switching.primaryAnswers ? text(locale, 'nothingLost') : text(locale, 'lossUpTo', { time: formatDuration(oldest, locale) })}
              />
              <Fact label={text(locale, 'visitorsArrive')} value={switching.slowestTtl === null ? text(locale, 'none') : text(locale, 'within', { time: formatDuration(switching.slowestTtl, locale) })} />
              <Fact label={text(locale, 'dnsMembers')} value={<Bdi>{formatCount(switching.members, locale)}</Bdi>} />
            </dl>
            {!switching.primaryAnswers && <p>{text(locale, 'splitWarning', { server: switching.primary })}</p>}
            {secondStep.length > 0 && <Names title={text(locale, 'secondStepLeft')} names={secondStep.map(a => a.username)} />}
            {settingsLeft.length > 0 && <Names title={text(locale, 'settingsLeft')} names={settingsLeft.map(a => a.username)} details={settingsLeft.map(a => settingKinds(a.leftBehind, locale))} />}
            {left.length > 0 && <Names title={text(locale, 'leftOut')} names={left.map(a => a.username)} />}
            {elsewhere.length > 0 && <Names title={text(locale, 'zonesElsewhere')} names={elsewhere.map(z => z.name)} />}
          </div>
        </Dialog>
      )}

      {returning && (
        <ConfirmDialog
          open
          onOpenChange={open => { if (!open) setReturning(null) }}
          title={text(locale, 'returnTitle')}
          description={text(locale, 'returnEffect')}
          targetLabel={returning.primary}
          reversible={false}
          destructive
          confirmLabel={text(locale, 'returnTo')}
          onConfirm={() => goBack(returning.digest)}
        />
      )}

      <ConfirmDialog
        open={stopping}
        onOpenChange={setStopping}
        title={text(locale, 'stopFollowing')}
        description={text(locale, 'stopEffect')}
        targetLabel={setup?.hostname ?? ''}
        reversible={false}
        destructive
        confirmLabel={text(locale, 'stopFollowing')}
        onConfirm={stop}
      />
    </div>
  )
}

function Names({ title, names, details = [] }: { readonly title: string; readonly names: readonly string[]; readonly details?: readonly string[] }) {
  return (
    <div className="grid gap-2">
      <p className="font-medium">{title}</p>
      <ul className="grid max-h-40 list-disc gap-1 overflow-auto ps-5">
        {names.map((name, at) => <li key={name}><Bdi>{name}</Bdi>{details[at] && <>: {details[at]}</>}</li>)}
      </ul>
    </div>
  )
}
