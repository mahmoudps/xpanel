import { RefreshCw, RotateCcw, SlidersHorizontal } from 'lucide-react'
import { useCallback, useEffect, useMemo, useState, type ReactNode } from 'react'
import { Link } from 'react-router'
import {
  Bdi,
  Button,
  Card,
  CardBody,
  CardFooter,
  CardHeader,
  ConfirmDialog,
  ErrorState,
  Field,
  Input,
  LiveReadState,
  PageHeader,
  Select,
  Skeleton,
  StatusBadge,
  Wizard,
  useToast,
  type StatusTone,
  type WizardStep,
} from '../../../components/index.ts'
import { apiGet, apiPost } from '../../../lib/api-client.ts'
import { formatBytes, formatDateTime, formatNumber } from '../../../lib/formatters.ts'
import { useLiveResource } from '../../../lib/live-resource.ts'
import type { LocaleCode } from '../../../lib/types.ts'
import { extractErrorInfo, usePageIdentity, type WorkspacePageProps } from './shared.tsx'
import './messages.ts'

type Workload = 'small-sites' | 'wordpress' | 'app-hosting' | 'mail-heavy'
type RowState = 'change' | 'keep' | 'unknown' | 'advisory'
type Scalar = string | number | boolean | null

interface Goals {
  readonly workload: Workload
  readonly siteCount: number
  readonly safetyMarginPercent: number
}

interface PlanItem {
  readonly id: string
  readonly group: string
  readonly setting: string
  readonly current: Scalar
  readonly recommended: Scalar
  readonly unit: string | null
  readonly state: RowState
  readonly reason: { readonly key: string; readonly params: Record<string, Scalar> }
  readonly managed: boolean
  readonly link?: string
}

interface Plan {
  readonly goals: Goals
  readonly budget: { readonly memoryMib: number; readonly spendableMib: number } | null
  readonly items: readonly PlanItem[]
  readonly revision: string
}

interface RunRow {
  readonly id: string
  readonly setting: string
  readonly group: string
  readonly before: Scalar
  readonly after: Scalar
  readonly unit: string | null
}

interface Run {
  readonly id: string
  readonly appliedAt: string
  readonly actor: string
  readonly items: readonly RunRow[]
  readonly reverted: { readonly at: string; readonly actor: string } | null
  readonly revision: string
}

interface Profile {
  readonly state?: 'unavailable'
  readonly cpu?: { readonly cores: number | null }
  readonly memory?: { readonly totalBytes: number | null; readonly swapTotalBytes: number | null }
  readonly disks?: {
    readonly root: { readonly totalBytes: number; readonly availableBytes: number; readonly type: 'ssd' | 'hdd' | null } | null
  }
  readonly os?: { readonly name: string | null; readonly kernel: string | null; readonly virtualization: string | null }
  readonly services?: Record<string, string>
  readonly versions?: Record<string, string | null>
}

interface TuningView {
  readonly profile: Profile
  readonly siteCount: number
  readonly plan: Plan
  readonly lastRun: Run | null
}

const GROUPS = ['web', 'php', 'database', 'cache', 'kernel', 'swap', 'logs', 'security', 'backups'] as const
const WORKLOADS: readonly Workload[] = ['small-sites', 'wordpress', 'app-hosting', 'mail-heavy']
const MARGINS = [10, 20, 30, 40, 50]
const SERVICES = ['nginx', 'apache', 'mariadb', 'redis', 'postfix', 'dovecot', 'pdns'] as const

/** The largest value the kernel holds. It comes as text: a number this large is rounded in JavaScript. */
const KERNEL_MAXIMUM = '9223372036854775807'

function chosenByDefault(plan: Plan): string[] {
  return plan.items.filter(i => i.managed && i.state === 'change').map(i => i.id)
}

function stateTone(state: RowState): StatusTone {
  return state === 'change' ? 'info' : state === 'keep' ? 'ok' : state === 'advisory' ? 'warn' : 'neutral'
}

export default function ServerTuningPage(props: WorkspacePageProps) {
  const { locale, t, pageTitle, breadcrumbs, capabilityState } = usePageIdentity(props)
  const { pushToast } = useToast()
  const { data, loading, error: loadError, reload } = useLiveResource((signal) =>
    apiGet<TuningView>('/api/server/tuning', { signal }),
  )
  const [goals, setGoals] = useState<Goals | null>(null)
  const [plan, setPlan] = useState<Plan | null>(null)
  const [chosen, setChosen] = useState<string[]>([])
  const [applying, setApplying] = useState(false)
  const [result, setResult] = useState<Run | null>(null)
  const [revertOpen, setRevertOpen] = useState(false)
  const [wizardKey, setWizardKey] = useState(0)

  // The first read sets the goals and the plan; a live refetch never replaces the operator's choice.
  useEffect(() => {
    if (data && goals === null) {
      setGoals(data.plan.goals)
      setPlan(data.plan)
      setChosen(chosenByDefault(data.plan))
    }
  }, [data, goals])

  const value = useCallback((v: Scalar, unit: string | null): ReactNode => {
    if (v === null) return <span className="text-muted">{t('xwhmServer.tuning.unknown')}</span>
    if (typeof v === 'boolean') return t(v ? 'xwhmServer.tuning.on' : 'xwhmServer.tuning.off')
    if (v === KERNEL_MAXIMUM) return t('xwhmServer.tuning.noLimit')
    if (typeof v === 'number' || /^\d+$/.test(v)) {
      const n = formatNumber(BigInt(v), locale)
      return unit ? t('xwhmServer.tuning.valueWithUnit', { value: n, unit: t(`xwhmServer.tuning.unit.${unit}`) }) : n
    }
    return <Bdi>{v}</Bdi>
  }, [locale, t])

  const reasonText = useCallback((item: PlanItem) => {
    const vars = Object.entries(item.reason.params).map(([name, v]) => [name, v === null ? t('xwhmServer.tuning.unknown') : reasonValue(name, v, locale)])
    return t(reasonMessageKey(item.reason.key), Object.fromEntries(vars))
  }, [locale, t])

  const review = useCallback(async () => {
    if (!goals || !Number.isInteger(goals.siteCount) || goals.siteCount < 1 || goals.siteCount > 10000) return false
    try {
      const next = await apiPost<Plan>('/api/server/tuning/plan', { goals })
      setPlan(next)
      if (next.revision !== plan?.revision) setChosen(chosenByDefault(next))
      return true
    } catch (err) {
      pushToast({ tone: 'bad', title: t('xwhmServer.tuning.planFailed'), description: extractErrorInfo(err, locale).message })
      return false
    }
  }, [goals, locale, plan, pushToast, t])

  const apply = async () => {
    if (!plan || !goals || chosen.length === 0) return
    setApplying(true)
    try {
      const run = await apiPost<Run>('/api/server/tuning/apply', { goals, items: chosen, expectedRevision: plan.revision })
      setResult(run)
      pushToast({ tone: 'ok', title: t('xwhmServer.tuning.appliedToast', { count: formatNumber(run.items.length, locale) }) })
      void reload()
    } catch (err) {
      pushToast({ tone: 'bad', title: t('xwhmServer.tuning.applyFailed'), description: extractErrorInfo(err, locale).message })
    } finally {
      setApplying(false)
    }
  }

  const lastRun = result ?? data?.lastRun ?? null
  const revert = async () => {
    if (!lastRun) return
    try {
      const run = await apiPost<Run>('/api/server/tuning/revert', { expectedRevision: lastRun.revision })
      setResult(run)
      pushToast({ tone: 'ok', title: t('xwhmServer.tuning.revertedToast') })
      void reload()
    } catch (err) {
      pushToast({ tone: 'bad', title: t('xwhmServer.tuning.revertFailed'), description: extractErrorInfo(err, locale).message })
    }
  }

  const retune = () => {
    setResult(null)
    setGoals(null)
    setWizardKey(k => k + 1)
    void reload()
  }

  const steps = useMemo<WizardStep[]>(() => {
    if (!data || !goals || !plan) return []
    const changes = plan.items.filter(i => chosen.includes(i.id))
    return [
      {
        id: 'detect',
        title: t('xwhmServer.tuning.step.detect'),
        description: t('xwhmServer.tuning.step.detectHelp'),
        content: <ProfileFacts profile={data.profile} siteCount={data.siteCount} locale={locale} t={t} />,
      },
      {
        id: 'goals',
        title: t('xwhmServer.tuning.step.goals'),
        description: t('xwhmServer.tuning.step.goalsHelp'),
        validate: review,
        content: (
          <div className="grid grid-cols-1 items-start gap-4 @min-[32rem]/wizard:grid-cols-2 @min-[68rem]/wizard:grid-cols-3">
            <Field label={t('xwhmServer.tuning.goal.workload')} required>
              {({ id }) => (
                <Select
                  id={id}
                  value={goals.workload}
                  onValueChange={v => setGoals({ ...goals, workload: v as Workload })}
                  options={WORKLOADS.map(w => ({ value: w, label: t(`xwhmServer.tuning.workload.${w}`) }))}
                />
              )}
            </Field>
            <Field
              label={t('xwhmServer.tuning.goal.sites')}
              required
              hint={t('xwhmServer.tuning.goal.sitesHint', { count: formatNumber(data.siteCount, locale) })}
              error={goals.siteCount >= 1 && goals.siteCount <= 10000 ? null : t('xwhmServer.tuning.goal.sitesInvalid')}
            >
              {({ id, describedBy, invalid }) => (
                <Input
                  id={id}
                  type="number"
                  inputMode="numeric"
                  min={1}
                  max={10000}
                  value={String(goals.siteCount)}
                  aria-describedby={describedBy}
                  aria-invalid={invalid}
                  onChange={e => setGoals({ ...goals, siteCount: Math.trunc(Number(e.target.value)) || 0 })}
                />
              )}
            </Field>
            <Field label={t('xwhmServer.tuning.goal.margin')} required hint={t('xwhmServer.tuning.goal.marginHint')}>
              {({ id }) => (
                <Select
                  id={id}
                  value={String(goals.safetyMarginPercent)}
                  onValueChange={v => setGoals({ ...goals, safetyMarginPercent: Number(v) })}
                  options={MARGINS.map(m => ({ value: String(m), label: t('xwhmServer.tuning.percent', { value: formatNumber(m, locale) }) }))}
                />
              )}
            </Field>
          </div>
        ),
      },
      {
        id: 'review',
        title: t('xwhmServer.tuning.step.review'),
        description: t('xwhmServer.tuning.step.reviewHelp'),
        content: (
          <div className="space-y-6">
            {GROUPS.map(group => {
              const rows = plan.items.filter(i => i.group === group)
              if (rows.length === 0) return null
              return (
                <section key={group} aria-labelledby={`tuning-${group}`} className="space-y-2">
                  <h3 id={`tuning-${group}`} className="text-[14px] leading-[22px] font-semibold text-text">
                    {t(`xwhmServer.tuning.group.${group}`)}
                  </h3>
                  <ul className="list-none p-0 divide-y divide-line rounded-control border border-line">
                    {rows.map(item => (
                      <PlanRow
                        key={item.id}
                        item={item}
                        checked={chosen.includes(item.id)}
                        onToggle={() => setChosen(c => (c.includes(item.id) ? c.filter(x => x !== item.id) : [...c, item.id]))}
                        value={value}
                        reason={reasonText(item)}
                        t={t}
                      />
                    ))}
                  </ul>
                </section>
              )
            })}
          </div>
        ),
      },
      {
        id: 'apply',
        title: t('xwhmServer.tuning.step.apply'),
        description: t('xwhmServer.tuning.step.applyHelp'),
        validate: () => changes.length > 0,
        content: changes.length === 0 ? (
          <p className="text-[14px] leading-[22px] text-text-2">{t('xwhmServer.tuning.nothingChosen')}</p>
        ) : (
          <ChangeList rows={changes.map(i => ({ id: i.id, setting: i.setting, group: i.group, before: i.current, after: i.recommended, unit: i.unit }))} value={value} t={t} />
        ),
      },
    ]
  }, [chosen, data, goals, locale, plan, reasonText, review, t, value])

  const error = loadError ? extractErrorInfo(loadError, locale) : null
  const changeCount = plan?.items.filter(i => chosen.includes(i.id)).length ?? 0

  return (
    <div className="space-y-6">
      <PageHeader
        title={pageTitle}
        breadcrumbs={breadcrumbs}
        statusPill={<LiveReadState state={capabilityState} />}
        secondaryActions={[
          { id: 'refresh', label: t('common.refresh'), icon: <RefreshCw className="size-4" />, onSelect: () => void reload() },
        ]}
      />
      {loading && !data ? (
        <Skeleton heightClass="h-60" />
      ) : error && !data ? (
        <ErrorState message={error.message} unknownOutcome={error.unknownOutcome} onRetry={() => void reload()} />
      ) : result ? (
        <ResultCard run={result} value={value} locale={locale} t={t} onRevert={() => setRevertOpen(true)} onRetune={retune} />
      ) : (
        <>
          {lastRun && !lastRun.reverted && (
            <Card>
              <CardHeader
                title={t('xwhmServer.tuning.lastRunTitle')}
                subtitle={t('xwhmServer.tuning.lastRunSummary', {
                  count: formatNumber(lastRun.items.length, locale),
                  at: formatDateTime(lastRun.appliedAt, locale),
                })}
                actions={
                  <Button variant="secondary" leadingIcon={<RotateCcw className="size-4" />} onClick={() => setRevertOpen(true)}>
                    {t('xwhmServer.tuning.revert')}
                  </Button>
                }
              />
            </Card>
          )}
          <Wizard
            key={wizardKey}
            steps={steps}
            summaryItems={goals && plan ? [
              { label: t('xwhmServer.tuning.goal.workload'), value: t(`xwhmServer.tuning.workload.${goals.workload}`) },
              { label: t('xwhmServer.tuning.goal.sites'), value: formatNumber(goals.siteCount, locale) },
              { label: t('xwhmServer.tuning.goal.margin'), value: t('xwhmServer.tuning.percent', { value: formatNumber(goals.safetyMarginPercent, locale) }) },
              { label: t('xwhmServer.tuning.summary.changes'), value: formatNumber(changeCount, locale) },
            ] : []}
            submitLabel={t('xwhmServer.tuning.applyChanges', { count: formatNumber(changeCount, locale) })}
            onSubmit={apply}
            submitting={applying}
          />
        </>
      )}
      <ConfirmDialog
        targetLabel={lastRun ? formatDateTime(lastRun.appliedAt, locale) : ''}
        reversible
        open={revertOpen}
        onOpenChange={setRevertOpen}
        title={t('xwhmServer.tuning.revertTitle')}
        description={t('xwhmServer.tuning.revertDescription')}
        confirmLabel={t('xwhmServer.tuning.revert')}
        destructive
        onConfirm={revert}
      />
    </div>
  )
}

type Translate = (key: string, vars?: Record<string, string | number>) => string
type ValueView = (v: Scalar, unit: string | null) => ReactNode

function ProfileFacts({ profile, siteCount, locale, t }: { profile: Profile; siteCount: number; locale: LocaleCode; t: Translate }) {
  if (profile.state === 'unavailable') {
    return <StatusBadge tone="warn" label={t('xwhmServer.tuning.profileUnavailable')} />
  }
  const bytes = (b: number | null | undefined) => (typeof b === 'number' ? formatBytes(b, locale) : t('xwhmServer.tuning.unknown'))
  const root = profile.disks?.root ?? null
  const facts: readonly { readonly label: string; readonly value: ReactNode }[] = [
    { label: t('xwhmServer.tuning.fact.cores'), value: profile.cpu?.cores != null ? formatNumber(profile.cpu.cores, locale) : t('xwhmServer.tuning.unknown') },
    { label: t('xwhmServer.tuning.fact.memory'), value: bytes(profile.memory?.totalBytes) },
    { label: t('xwhmServer.tuning.fact.swap'), value: bytes(profile.memory?.swapTotalBytes) },
    {
      label: t('xwhmServer.tuning.fact.disk'),
      value: root
        ? t('xwhmServer.tuning.fact.diskValue', {
            free: formatBytes(root.availableBytes, locale),
            total: formatBytes(root.totalBytes, locale),
            type: root.type ? t(`xwhmServer.tuning.disk.${root.type}`) : t('xwhmServer.tuning.unknown'),
          })
        : t('xwhmServer.tuning.unknown'),
    },
    { label: t('xwhmServer.tuning.fact.os'), value: profile.os?.name ? <Bdi>{profile.os.name}</Bdi> : t('xwhmServer.tuning.unknown') },
    { label: t('xwhmServer.tuning.fact.kernel'), value: profile.os?.kernel ? <Bdi>{profile.os.kernel}</Bdi> : t('xwhmServer.tuning.unknown') },
    { label: t('xwhmServer.tuning.fact.virtualization'), value: profile.os?.virtualization ? <Bdi>{profile.os.virtualization}</Bdi> : t('xwhmServer.tuning.unknown') },
    { label: t('xwhmServer.tuning.fact.sites'), value: formatNumber(siteCount, locale) },
  ]
  return (
    <div className="space-y-6">
      <dl className="grid grid-cols-2 gap-4 @min-[68rem]/wizard:grid-cols-4">
        {facts.map(f => (
          <div key={f.label} className="space-y-2">
            <dt className="text-[12px] leading-[18px] font-medium text-muted">{f.label}</dt>
            <dd className="text-[14px] leading-[22px] font-medium text-text tabular-nums [overflow-wrap:anywhere]">{f.value}</dd>
          </div>
        ))}
      </dl>
      <div className="space-y-2">
        <h3 className="text-[13px] leading-[20px] font-semibold text-text">{t('xwhmServer.tuning.fact.services')}</h3>
        <ul className="list-none p-0 flex flex-wrap gap-2">
          {SERVICES.filter(id => profile.services?.[id] !== undefined).map(id => {
            const state = profile.services?.[id] ?? 'unknown'
            const version = profile.versions?.[id]
            return (
              <li key={id}>
                <StatusBadge
                  tone={state === 'active' ? 'ok' : state === 'not-installed' ? 'neutral' : state === 'failed' ? 'bad' : 'warn'}
                  label={`${id} · ${t(`xwhmServer.tuning.service.${state}`)}${version ? ` · ${version}` : ''}`}
                />
              </li>
            )
          })}
        </ul>
      </div>
    </div>
  )
}

/** A value inside a reason. The planner counts memory and disks in MiB, and ends the name of such a number in `Mib`. */
export function reasonValue(name: string, value: string | number | boolean, locale: LocaleCode): string {
  if (typeof value !== 'number') return String(value)
  return name.endsWith('Mib') ? formatBytes(value * 1024 * 1024, locale) : formatNumber(value, locale)
}

/** The API names a reason by its key in the tuning page's catalog (`tuning.reason.<code>`). */
export function reasonMessageKey(apiKey: string): string {
  return `xwhmServer.${apiKey}`
}

export function PlanRow({ item, checked, onToggle, value, reason, t }: {
  item: PlanItem
  checked: boolean
  onToggle: () => void
  value: ValueView
  reason: string
  t: Translate
}) {
  const selectable = item.managed && item.state === 'change'
  const id = `tuning-row-${item.id}`
  return (
    <li className="grid grid-cols-1 gap-2 p-4 @min-[68rem]/wizard:grid-cols-12 @min-[68rem]/wizard:gap-4">
      <div className="@min-[68rem]/wizard:col-span-4 min-w-0 flex items-start gap-2 [overflow-wrap:anywhere]">
        <input
          id={id}
          type="checkbox"
          className="size-4 mt-1 accent-accent"
          disabled={!selectable}
          checked={selectable && checked}
          onChange={onToggle}
        />
        <label htmlFor={id} className="space-y-2">
          <span className="block font-mono text-[13px] leading-[20px] text-text"><Bdi>{item.setting}</Bdi></span>
          <StatusBadge tone={stateTone(item.state)} label={t(`xwhmServer.tuning.state.${item.state}`)} />
        </label>
      </div>
      <dl className="grid grid-cols-2 gap-4 @min-[68rem]/wizard:col-span-4 @min-[84rem]/wizard:col-span-3">
        <div className="space-y-2">
          <dt className="text-[12px] leading-[18px] text-muted">{t('xwhmServer.tuning.current')}</dt>
          <dd className="text-[14px] leading-[22px] tabular-nums">{value(item.current, item.unit)}</dd>
        </div>
        <div className="space-y-2">
          <dt className="text-[12px] leading-[18px] text-muted">{t('xwhmServer.tuning.recommended')}</dt>
          <dd className="text-[14px] leading-[22px] font-semibold tabular-nums">{value(item.recommended, item.unit)}</dd>
        </div>
      </dl>
      <p className="@min-[68rem]/wizard:col-span-4 @min-[84rem]/wizard:col-span-5 text-[13px] leading-[20px] text-text-2">
        {reason}
        {item.link && !item.managed && (
          <>
            {' '}
            <Link to={item.link} className="text-accent underline underline-offset-2">{t('xwhmServer.tuning.openPage')}</Link>
          </>
        )}
      </p>
    </li>
  )
}

function ChangeList({ rows, value, t }: { rows: readonly RunRow[]; value: ValueView; t: Translate }) {
  return (
    <ul className="list-none p-0 divide-y divide-line rounded-control border border-line">
      {rows.map(r => (
        <li key={r.id} className="grid grid-cols-2 md:grid-cols-12 gap-2 md:gap-4 p-4">
          <span className="col-span-2 md:col-span-6 space-y-1">
            <span className="block font-mono text-[13px] leading-[20px] text-text"><Bdi>{r.setting}</Bdi></span>
            <span className="block text-[12px] leading-[18px] text-muted">{t(`xwhmServer.tuning.group.${r.group}`)}</span>
          </span>
          <span className="md:col-span-3 text-[14px] leading-[22px] tabular-nums">
            <span className="block text-[12px] leading-[18px] text-muted">{t('xwhmServer.tuning.before')}</span>
            {value(r.before, r.unit)}
          </span>
          <span className="md:col-span-3 text-[14px] leading-[22px] font-semibold tabular-nums">
            <span className="block text-[12px] leading-[18px] font-normal text-muted">{t('xwhmServer.tuning.after')}</span>
            {value(r.after, r.unit)}
          </span>
        </li>
      ))}
    </ul>
  )
}

function ResultCard({ run, value, locale, t, onRevert, onRetune }: {
  run: Run
  value: ValueView
  locale: LocaleCode
  t: Translate
  onRevert: () => void
  onRetune: () => void
}) {
  return (
    <Card>
      <CardHeader
        title={run.reverted ? t('xwhmServer.tuning.resultReverted') : t('xwhmServer.tuning.resultApplied')}
        subtitle={run.reverted
          ? t('xwhmServer.tuning.resultRevertedAt', { at: formatDateTime(run.reverted.at, locale) })
          : t('xwhmServer.tuning.resultAppliedAt', { count: formatNumber(run.items.length, locale), at: formatDateTime(run.appliedAt, locale) })}
        actions={<StatusBadge tone={run.reverted ? 'neutral' : 'ok'} label={run.reverted ? t('xwhmServer.tuning.state.reverted') : t('xwhmServer.tuning.state.applied')} />}
      />
      <CardBody className="space-y-4">
        <ChangeList rows={run.items} value={value} t={t} />
        {!run.reverted && <p className="text-[13px] leading-[20px] text-text-2">{t('xwhmServer.tuning.howToRevert')}</p>}
      </CardBody>
      <CardFooter>
        {!run.reverted && (
          <Button variant="secondary" leadingIcon={<RotateCcw className="size-4" />} onClick={onRevert}>
            {t('xwhmServer.tuning.revert')}
          </Button>
        )}
        <Button variant="primary" leadingIcon={<SlidersHorizontal className="size-4" />} onClick={onRetune}>
          {t('xwhmServer.tuning.retune')}
        </Button>
      </CardFooter>
    </Card>
  )
}
