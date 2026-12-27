import { CheckCircle2, Circle, Loader2, MinusCircle, XCircle } from 'lucide-react'
import { useEffect, useRef, useState, type ReactNode } from 'react'
import { useAuth } from '../lib/auth-context.tsx'
import { formatBytes, formatDateTime, formatDeadline, formatDuration, formatPercent, formatRate } from '../lib/formatters.ts'
import { useI18n } from '../lib/i18n.tsx'
import { isFinished, isUnverified, stopJob, useJobLog, useRunningJobs, type JobStatus, type JobView, type Meter, type MeterStep } from '../lib/jobs.ts'
import { isLimitedMember } from '../lib/member-role.ts'
import { stateLabel } from '../lib/state-labels.ts'
import { Bdi } from './Bdi.tsx'
import { Button } from './Button.tsx'
import { StatusBadge, type StatusTone } from './StatusBadge.tsx'
import { useToast } from './Toast.tsx'

const TONES: Record<JobStatus, StatusTone> = {
  queued: 'neutral',
  running: 'info',
  succeeded: 'ok',
  failed: 'bad',
  cancelled: 'warn',
}

const STEP_ICONS: Record<MeterStep['state'], ReactNode> = {
  pending: <Circle className="size-4 shrink-0 text-text-2" aria-hidden="true" />,
  running: <Loader2 className="size-4 shrink-0 text-accent motion-safe:animate-spin" aria-hidden="true" />,
  done: <CheckCircle2 className="size-4 shrink-0 text-ok" aria-hidden="true" />,
  failed: <XCircle className="size-4 shrink-0 text-bad" aria-hidden="true" />,
  skipped: <MinusCircle className="size-4 shrink-0 text-text-2" aria-hidden="true" />,
}

export interface ProgressBarProps {
  /** 0 to 100 when the share is measured; absent shows work going on without a share. */
  readonly percent?: number
  readonly label: string
  readonly valueText: string
}

/**
 * A bar for measured work, or the platform's moving bar with no share when the total is not
 * known. The native element carries the progressbar role and fills from the inline start.
 */
export function ProgressBar({ percent, label, valueText }: ProgressBarProps) {
  const measured = typeof percent === 'number' && Number.isFinite(percent)
  return (
    <progress
      aria-label={label}
      aria-valuetext={valueText}
      max={100}
      value={measured ? Math.min(100, Math.max(0, percent)) : undefined}
      className="block h-2 w-full overflow-hidden rounded-pill accent-accent"
    />
  )
}

export interface ProgressMeterProps {
  readonly title: string
  readonly status: JobStatus
  readonly meter: Meter | null
  /** The reason a failed or stopped run gives. */
  readonly error?: string | null
  /** The run was cut off and nobody saw how it ended: said instead of failed. */
  readonly unverified?: boolean
  /** A share the work reports without a meter (host jobs). */
  readonly percent?: number
  readonly onCancel?: () => void
  readonly cancelRequested?: boolean
  /** Names of steps the catalog does not hold, such as a host job's own step titles. */
  readonly stepTitles?: Readonly<Record<string, string>>
  /** In a record of past runs: says when the run started and when each of its steps ended. */
  readonly dated?: boolean
  /** More about the run under its facts, such as its log. */
  readonly children?: ReactNode
}

/** Names a phase or a step: by the catalog, then by the job's own title, then by the code's words. */
function usePhaseLabel(stepTitles?: Readonly<Record<string, string>>): (id: string) => string {
  const { t, locale } = useI18n()
  return id => {
    const key = `progress.phase.${id}`
    const label = t(key)
    return label !== key ? label : stepTitles?.[id] ?? stateLabel(locale, id)
  }
}

function useNow(active: boolean): number {
  const [now, setNow] = useState(() => Date.now())
  useEffect(() => {
    if (!active) return
    const timer = window.setInterval(() => setNow(Date.now()), 1000)
    return () => window.clearInterval(timer)
  }, [active])
  return now
}

/**
 * The live progress of one backup, restore or transfer: its bar, steps, current item, counts,
 * bytes, speed, elapsed time and, only when the server measured it, the time left.
 */
export function ProgressMeter({ title, status, meter, error, unverified = false, percent, onCancel, cancelRequested = false, stepTitles, dated = false, children }: ProgressMeterProps) {
  const { t, locale } = useI18n()
  const running = status === 'running' || status === 'queued'
  const now = useNow(running)
  const phaseLabel = usePhaseLabel(stepTitles)
  const statusLabel = unverified ? t('states.unknownOutcomeTitle') : t(`progress.status.${status}`)
  const phase = meter?.phase ? phaseLabel(meter.phase) : statusLabel
  const share = meter?.percent ?? (running && percent && percent > 0 ? percent : undefined)
  const finishedShare = status === 'succeeded' ? 100 : share
  const valueText = finishedShare !== undefined
    ? t('progress.valueText', { percent: formatPercent(finishedShare, locale), phase })
    : running ? t('progress.unmeasured', { phase }) : statusLabel

  const started = meter ? Date.parse(meter.startedAt) : NaN
  const ended = running ? now : meter ? Date.parse(meter.updatedAt) : NaN
  const elapsed = Number.isFinite(started) && Number.isFinite(ended) ? Math.max(0, (ended - started) / 1000) : undefined

  // Announce a new step or the end, never each byte count.
  const announcement = !running
    ? status === 'failed' && error && !unverified ? t('progress.announceFailed', { reason: error }) : statusLabel
    : phase
  const [spoken, setSpoken] = useState('')
  const first = useRef(true)
  useEffect(() => {
    if (first.current) {
      first.current = false
      return
    }
    setSpoken(announcement)
  }, [announcement])

  const facts: { key: string; label: string; value: ReactNode; wide?: boolean }[] = []
  if (dated && meter) facts.push({ key: 'started', label: t('progress.started'), value: <Bdi>{formatDateTime(meter.startedAt, locale)}</Bdi> })
  if (meter?.unit && meter.done !== undefined) {
    facts.push({
      key: 'count',
      label: t(`progress.unit.${meter.unit}`),
      value: meter.total !== undefined ? t('progress.of', { done: meter.done, total: meter.total }) : meter.done,
    })
  }
  const countFacts = facts.length
  if (meter?.bytes !== undefined) {
    const done = formatBytes(meter.bytes, locale)
    facts.push({
      key: 'bytes',
      label: t('progress.bytes'),
      value: meter.bytesTotal !== undefined ? t('progress.of', { done, total: formatBytes(meter.bytesTotal, locale) }) : done,
    })
  }
  if (running && meter?.rate !== undefined) facts.push({ key: 'rate', label: t('progress.rate'), value: <Bdi>{formatRate(meter.rate, locale)}</Bdi> })
  if (elapsed !== undefined) facts.push({ key: 'elapsed', label: t('progress.elapsed'), value: formatDuration(elapsed, locale) })
  if (running && meter?.etaSeconds !== undefined) {
    facts.push({ key: 'eta', label: t('progress.eta'), value: formatDuration(meter.etaSeconds, locale) })
  }
  if (meter?.item && status !== 'succeeded') {
    // A path changes with every file: a row of its own keeps the figures in their places.
    const wide = meter.item.includes('/')
    facts.splice(wide ? facts.length : countFacts, 0, { key: 'item', label: t('progress.item'), value: <Bdi className="wrap-anywhere">{meter.item}</Bdi>, wide })
  }
  const steps = meter?.steps ?? []

  return (
    <section aria-label={title} className="grid gap-4 rounded-control border border-line bg-subtle p-4">
      <div className="flex flex-wrap items-center gap-2">
        <h3 className="min-w-0 grow basis-32 text-[13px] leading-(--ds-lh-13) font-semibold text-text wrap-anywhere">{title}</h3>
        <StatusBadge tone={unverified ? 'warn' : TONES[status]} label={running ? phase : statusLabel} />
        {onCancel && running && (
          <Button size="sm" variant="secondary" onClick={onCancel} disabled={cancelRequested} loading={cancelRequested}>
            {cancelRequested ? t('progress.stopping') : t('progress.stop')}
          </Button>
        )}
      </div>
      <div className="flex items-center gap-3">
        <div className="min-w-0 flex-1">
          <ProgressBar percent={finishedShare} label={title} valueText={valueText} />
        </div>
        {finishedShare !== undefined && (
          <Bdi className="text-[13px] font-medium tabular-nums text-text">{formatPercent(finishedShare, locale)}</Bdi>
        )}
      </div>
      {facts.length > 0 && (
        // As many facts beside each other as the place has room for: a drawer is narrow on a wide screen too.
        <div className="@container">
          <dl className="grid grid-cols-2 gap-4 @min-[32rem]:grid-cols-3 @min-[50rem]:grid-cols-6">
            {facts.map(fact => (
              <div key={fact.key} className={`grid min-w-0 content-start gap-2${fact.wide ? ' col-span-full' : ''}`}>
                <dt className="text-[12px] leading-(--ds-lh-12) text-text-2">{fact.label}</dt>
                <dd className="text-[13px] leading-(--ds-lh-13) font-medium tabular-nums text-text min-w-0">{fact.value}</dd>
              </div>
            ))}
          </dl>
        </div>
      )}
      {steps.length > 1 && (
        <ol aria-label={t('progress.steps')} className={dated ? 'grid grid-cols-[auto_1fr] gap-x-4 gap-y-2' : 'flex flex-wrap gap-x-4 gap-y-2'}>
          {steps.map(step => (
            <li key={step.id} className={`text-[13px] leading-(--ds-lh-13) text-text-2${dated ? ' col-span-full grid grid-cols-subgrid items-center' : ''}`}>
              <span className="flex items-center gap-2">
                {STEP_ICONS[step.state]}
                <span>{phaseLabel(step.id)}</span>
                <span className="sr-only">{t(`progress.step.${step.state}`)}</span>
              </span>
              {dated && step.finishedAt && <Bdi className="text-[12px] tabular-nums">{formatDeadline(step.finishedAt, locale)}</Bdi>}
            </li>
          ))}
        </ol>
      )}
      {status === 'failed' && error && (
        <p className={`text-[13px] leading-(--ds-lh-13) wrap-anywhere ${unverified ? 'text-warn' : 'text-bad'}`}>{error}</p>
      )}
      {children}
      <p className="sr-only" aria-live="polite">{spoken}</p>
    </section>
  )
}

/** A job's log, read only while the disclosure is open, kept at its end while it grows. */
function JobLogDisclosure({ job }: { readonly job: JobView }) {
  const { t } = useI18n()
  const [open, setOpen] = useState(false)
  const log = useJobLog(job.id, open, job.logBytes, !isFinished(job.status))
  const tail = useRef<HTMLPreElement>(null)
  const following = useRef(true)
  const text = log.data?.text ?? ''
  useEffect(() => {
    if (tail.current && following.current) tail.current.scrollTop = tail.current.scrollHeight
  }, [text])
  return (
    <details onToggle={event => setOpen(event.currentTarget.open)} className="min-w-0">
      <summary className="cursor-pointer rounded-control py-2 text-[13px] leading-(--ds-lh-13) font-semibold text-accent">
        {t('progress.log')}
      </summary>
      {open && (
        log.error && !log.data ? (
          <p role="alert" className="text-[13px] leading-(--ds-lh-13) text-bad">{t('progress.logFailed')}</p>
        ) : !log.data ? (
          <p role="status" className="text-[13px] leading-(--ds-lh-13) text-text-2">{t('common.loading')}</p>
        ) : text ? (
          <pre
            ref={tail}
            dir="ltr"
            tabIndex={0}
            aria-label={t('progress.log')}
            onScroll={event => {
              const el = event.currentTarget
              following.current = el.scrollHeight - el.scrollTop - el.clientHeight < 16
            }}
            className="mt-2 max-h-80 overflow-auto rounded-control bg-code p-4 font-mono text-[13px] leading-(--ds-lh-13) text-code-text whitespace-pre-wrap wrap-anywhere"
          >{text}</pre>
        ) : (
          <p className="text-[13px] leading-(--ds-lh-13) text-text-2">{t('progress.logEmpty')}</p>
        )
      )}
    </details>
  )
}

export interface JobProgressProps {
  readonly job: JobView
  readonly title?: string
  readonly dated?: boolean
}

/**
 * A job's live progress: the one view of every long job. A job that can stop safely offers
 * Stop, which the job honours at its next safe point; a job with a log offers its log.
 */
export function JobProgress({ job, title, dated }: JobProgressProps) {
  const { t } = useI18n()
  const { surface, principal } = useAuth()
  // Only root stops a job on the server's panel, and only the owner or an administrator one of an account.
  const mayStop = surface === 'xwhm' ? principal?.kind === 'root' : !isLimitedMember(principal)
  const { pushToast } = useToast()
  const [asked, setAsked] = useState(false)
  const jobTitle = (view: JobView) => {
    const key = `progress.kind.${view.kind.replaceAll('.', '_')}`
    const label = t(key)
    return label === key ? view.summary : label
  }
  const stop = async () => {
    setAsked(true)
    try {
      await stopJob(surface, job.id)
    } catch (err) {
      setAsked(false)
      pushToast({ title: t('progress.stopFailed'), description: err instanceof Error ? err.message : undefined, tone: 'bad' })
    }
  }
  return (
    <ProgressMeter
      title={title ?? jobTitle(job)}
      status={job.status}
      meter={job.meter}
      error={job.error}
      unverified={isUnverified(job)}
      percent={job.progress}
      onCancel={job.cancellable && mayStop ? () => void stop() : undefined}
      cancelRequested={job.cancelRequested || (asked && !isFinished(job.status))}
      stepTitles={Object.fromEntries(job.steps.map(step => [step.id, step.title]))}
      dated={dated}
    >
      {(job.logBytes > 0 || job.steps.length > 0) && <JobLogDisclosure job={job} />}
    </ProgressMeter>
  )
}

export interface JobLineProps {
  readonly job: JobView
  /** What the job works on, the name of its bar. */
  readonly label: string
}

/** A running job inside a row of a table: its bar over its step, its share and, when measured, the time left. */
export function JobLine({ job, label }: JobLineProps) {
  const { t, locale } = useI18n()
  const phaseLabel = usePhaseLabel(Object.fromEntries(job.steps.map(step => [step.id, step.title])))
  const phase = job.meter?.phase ? phaseLabel(job.meter.phase) : t(`progress.status.${job.status}`)
  const share = job.meter?.percent ?? (job.progress > 0 ? job.progress : undefined)
  const percent = share === undefined ? undefined : formatPercent(share, locale)
  const eta = job.meter?.etaSeconds
  return (
    <div className="grid min-w-0 gap-2">
      <ProgressBar percent={share} label={label} valueText={percent ? t('progress.valueText', { percent, phase }) : t('progress.unmeasured', { phase })} />
      <p className="flex flex-wrap gap-x-2 text-[12px] leading-(--ds-lh-12) tabular-nums text-text-2">
        <span>{phase}</span>
        {percent && <Bdi>{percent}</Bdi>}
        {eta !== undefined && <span>{t('progress.eta')} {formatDuration(eta, locale)}</span>}
      </p>
    </div>
  )
}

export interface RunningJobsProps {
  /** `backup.`, `restore.`: the kinds this page starts. */
  readonly kindPrefix: string
  /** The job the page follows itself, shown by its own `JobProgress`. */
  readonly except?: string | null
}

/** The progress of every job of a kind that runs now, the ones started before a reload too. */
export function RunningJobs({ kindPrefix, except }: RunningJobsProps) {
  const jobs = useRunningJobs(kindPrefix).filter(job => job.id !== except)
  return jobs.map(job => <JobProgress key={job.id} job={job} />)
}
