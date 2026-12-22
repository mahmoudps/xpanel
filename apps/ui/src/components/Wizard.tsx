import { CheckCircle2, ChevronLeft, ChevronRight } from 'lucide-react'
import { useCallback, useEffect, useId, useRef, useState, type ReactNode } from 'react'
import { formatNumber } from '../lib/formatters.ts'
import { useI18n } from '../lib/i18n.tsx'
import { Button } from './Button.tsx'
import { Card, CardFooter } from './Card.tsx'
import { FormScope, useForm } from './Form.tsx'
import { StatusBadge } from './StatusBadge.tsx'

export interface WizardStep {
  readonly id: string
  readonly title: string
  readonly description?: ReactNode
  readonly content: ReactNode
  readonly blockedReason?: string
  readonly validate?: () => boolean | Promise<boolean>
  /** This step shows no summary: it is far longer, and nothing is chosen yet. */
  readonly summary?: false
}

export interface WizardSummaryEntry {
  readonly label: string
  readonly value: ReactNode
}

export interface WizardProps {
  readonly steps: readonly WizardStep[]
  readonly summaryItems?: readonly WizardSummaryEntry[]
  readonly preflightKey?: string
  readonly onPreflight?: (signal: AbortSignal) => Promise<{ readonly ok: boolean; readonly message: string }>
  readonly dryRunPlan?: readonly string[]
  readonly submitLabel?: string
  readonly submitDisabled?: boolean
  readonly onSubmit: () => Promise<void> | void
  readonly submitting?: boolean
}

type PreflightCheck = NonNullable<WizardProps['onPreflight']>
type PreflightResult = Awaited<ReturnType<PreflightCheck>>

// Keep the details a page displays and submits bound to the exact inputs the server reviewed.
// JSON preserves array boundaries, even for file names with commas or colons.
export function useWizardReview<T>(...inputs: readonly unknown[]) {
  const { locale } = useI18n()
  const [attempt, setAttempt] = useState(0)
  const key = JSON.stringify([locale, attempt, ...inputs])
  const [entry, setEntry] = useState<{ key: string; value: T } | null>(null)
  useEffect(() => { setEntry(null) }, [key])
  const publish = useCallback((signal: AbortSignal, value: T) => {
    signal.throwIfAborted()
    setEntry({ key, value })
  }, [key])
  const refresh = useCallback(() => setAttempt(previous => previous + 1), [])
  return { preflightKey: key, review: entry?.key === key ? entry.value : null, publish, refresh }
}

// Cancel queued checks and ignore late answers from checks already in flight.
export function schedulePreflight(check: PreflightCheck, publish: (result: PreflightResult) => void, warning: string) {
  const controller = new AbortController()
  const { signal } = controller
  const timer = globalThis.setTimeout(async () => {
    try {
      const result = await check(signal)
      if (!signal.aborted) publish(result)
    } catch {
      if (!signal.aborted) publish({ ok: false, message: warning })
    }
  }, 300)
  return () => {
    controller.abort()
    globalThis.clearTimeout(timer)
  }
}

function Preflight({ check }: { readonly check: PreflightCheck }) {
  const { t } = useI18n()
  const [result, setResult] = useState<PreflightResult | null>(null)
  // Only a new key restarts the check. Parent pages can recreate callbacks on every render.
  const latest = useRef(check)
  latest.current = check
  const warning = t('wizard.preflightWarning')
  useEffect(() => schedulePreflight(signal => latest.current(signal), setResult, warning), [warning])

  return (
    <div role="status" className="min-w-0 max-w-full">
      <StatusBadge
        tone={!result ? 'info' : result.ok ? 'ok' : 'warn'}
        label={result?.message ?? t('wizard.preflightChecking')}
      />
    </div>
  )
}

export function Wizard({
  steps,
  summaryItems = [],
  preflightKey,
  onPreflight,
  dryRunPlan = [],
  submitLabel,
  submitDisabled = false,
  onSubmit,
  submitting = false,
}: WizardProps) {
  const { locale, t } = useI18n()
  const form = useForm()
  const [checking, setChecking] = useState(false)
  const [stepIndex, setStepIndex] = useState(0)
  const heading = useRef<HTMLHeadingElement>(null)
  const summaryId = useId()
  const previousStep = useRef(stepIndex)
  useEffect(() => {
    if (previousStep.current !== stepIndex) heading.current?.focus()
    previousStep.current = stepIndex
  }, [stepIndex])

  const activeStep = steps[stepIndex]
  const summary = activeStep?.summary === false ? [] : summaryItems
  const isFirst = stepIndex === 0
  const isLast = stepIndex === steps.length - 1

  const advance = async () => {
    if (checking || submitting || !activeStep || activeStep.blockedReason || (isLast && submitDisabled)) return
    if (!form.check()) return
    setChecking(true)
    try {
      if (activeStep.validate && !(await activeStep.validate())) return
      if (isLast) await onSubmit()
      else setStepIndex(prev => Math.min(steps.length - 1, prev + 1))
    } finally {
      setChecking(false)
    }
  }

  return (
    <div data-ds-wizard="true" className="@container/wizard min-w-0 space-y-4 wrap-anywhere">
      <div className="flex flex-wrap items-center gap-x-4 gap-y-2 text-[13px] leading-(--ds-lh-13) text-muted">
        <span>
          {t('wizard.stepProgress', {
            current: formatNumber(stepIndex + 1, locale),
            total: formatNumber(steps.length, locale),
          })}
        </span>
        {onPreflight && preflightKey !== undefined && (
          <Preflight key={`${locale}:${preflightKey}`} check={onPreflight} />
        )}
      </div>

      <ol className="flex flex-wrap gap-2 list-none p-0">
        {steps.map((step, idx) => {
          const current = idx === stepIndex
          const completed = idx < stepIndex
          return (
            <li key={step.id} className="min-w-0 max-w-full">
              <button
                type="button"
                disabled={checking || submitting || idx > stepIndex}
                onClick={() => {
                  if (idx <= stepIndex) setStepIndex(idx)
                }}
                aria-current={current ? 'step' : undefined}
                className={`inline-flex max-w-full min-h-11 items-center gap-2 rounded-pill px-3 py-1.5 text-[13px] leading-(--ds-lh-13) font-medium border cursor-pointer disabled:cursor-not-allowed enabled:hover:border-accent ${
                  current
                    ? 'bg-accent-soft border-accent-line text-accent font-semibold'
                    : completed
                      ? 'bg-ok-soft border-ok-line text-ok'
                      : 'bg-surface border-line text-muted'
                }`}
              >
                {completed ? (
                  <CheckCircle2 className="size-3.5 shrink-0" aria-hidden="true" />
                ) : (
                  <span className="tabular-nums">{formatNumber(idx + 1, locale)}</span>
                )}
                <span className="min-w-0 text-start wrap-anywhere">{step.title}</span>
              </button>
            </li>
          )
        })}
      </ol>

      {activeStep && (
        <div className={summary.length > 0 ? 'grid items-start gap-6 @min-[56rem]/wizard:grid-cols-[minmax(0,1fr)_20rem]' : undefined}>
          <Card>
            <h2 ref={heading} tabIndex={-1} className="text-[20px] leading-(--ds-lh-20) font-semibold text-text text-balance">
              {activeStep.title}
            </h2>
            {activeStep.description && (
              <div className="mt-2 text-[13px] leading-(--ds-lh-13) text-text-2">{activeStep.description}</div>
            )}
            <div className="mt-4" aria-busy={checking || submitting || undefined} inert={checking}>
              <FormScope form={form}>{activeStep.content}</FormScope>
            </div>

            {isLast && dryRunPlan.length > 0 && (
              <div className="mt-6 rounded-control bg-subtle border border-line p-4 space-y-2">
                <p className="text-[13px] leading-(--ds-lh-13) font-semibold text-text">{t('wizard.dryRunTitle')}</p>
                <ul className="ps-5 space-y-1 text-[13px] leading-(--ds-lh-13) text-text-2">
                  {dryRunPlan.map((line, i) => (
                    <li key={i}>{line}</li>
                  ))}
                </ul>
              </div>
            )}

            {activeStep.blockedReason && (
              <p role="status" className="mt-4 text-[13px] leading-(--ds-lh-13) text-text-2">{activeStep.blockedReason}</p>
            )}
            <CardFooter>
              {!isFirst && (
                <Button
                  variant="secondary"
                  leadingIcon={<ChevronLeft className="size-4 rtl:-scale-x-100" />}
                  onClick={() => setStepIndex(prev => Math.max(0, prev - 1))}
                  disabled={submitting || checking}
                >
                  {t('common.back')}
                </Button>
              )}
              {!isLast ? (
                <Button
                  variant="primary"
                  trailingIcon={<ChevronRight className="size-4 rtl:-scale-x-100" />}
                  onClick={advance}
                  loading={checking}
                  disabled={submitting || checking || Boolean(activeStep.blockedReason)}
                >
                  {t('common.next')}
                </Button>
              ) : (
                <Button
                  variant="primary"
                  loading={submitting || checking}
                  disabled={submitting || checking || submitDisabled || Boolean(activeStep.blockedReason)}
                  onClick={advance}
                >
                  {submitLabel ?? t('common.finish')}
                </Button>
              )}
            </CardFooter>
          </Card>

          {/* Beside the step and in sight while a long one scrolls; under it where the wizard is narrow. */}
          {summary.length > 0 && (
            <Card role="region" aria-labelledby={summaryId} className="@min-[56rem]/wizard:sticky @min-[56rem]/wizard:top-20">
              <h2 id={summaryId} className="text-[16px] leading-(--ds-lh-16) font-semibold text-text">{t('wizard.summaryTitle')}</h2>
              <dl className="mt-4 grid gap-4 border-t border-line pt-4 @min-[28rem]/wizard:grid-cols-2 @min-[56rem]/wizard:grid-cols-1">
                {summary.map((item, idx) => (
                  <div key={idx} className="min-w-0 space-y-2">
                    <dt className="text-[12px] leading-(--ds-lh-12) font-medium text-muted">{item.label}</dt>
                    <dd className="text-[14px] leading-(--ds-lh-14) font-medium text-text">{item.value}</dd>
                  </div>
                ))}
              </dl>
            </Card>
          )}
        </div>
      )}
    </div>
  )
}
