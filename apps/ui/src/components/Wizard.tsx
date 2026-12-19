import { CheckCircle2, ChevronLeft, ChevronRight, Loader2 } from 'lucide-react'
import { useEffect, useRef, useState, type ReactNode } from 'react'
import { formatNumber } from '../lib/formatters.ts'
import { useI18n } from '../lib/i18n.tsx'
import { Button } from './Button.tsx'
import { Card, CardFooter } from './Card.tsx'
import { StatusBadge } from './StatusBadge.tsx'

export interface WizardStep {
  readonly id: string
  readonly title: string
  readonly description?: ReactNode
  readonly content: ReactNode
  readonly validate?: () => boolean | Promise<boolean>
}

export interface WizardSummaryEntry {
  readonly label: string
  readonly value: ReactNode
}

export interface WizardProps {
  readonly steps: readonly WizardStep[]
  readonly summaryItems?: readonly WizardSummaryEntry[]
  readonly preflightKey?: string
  readonly onPreflight?: () => Promise<{ readonly ok: boolean; readonly message: string }>
  readonly dryRunPlan?: readonly string[]
  readonly jobProgress?: {
    readonly status: 'running' | 'succeeded' | 'failed'
    readonly message: string
    readonly percent?: number
  } | null
  readonly submitLabel?: string
  readonly onSubmit: () => Promise<void> | void
  readonly submitting?: boolean
}

export function Wizard({
  steps,
  summaryItems = [],
  preflightKey,
  onPreflight,
  dryRunPlan = [],
  jobProgress = null,
  submitLabel,
  onSubmit,
  submitting = false,
}: WizardProps) {
  const { locale, t } = useI18n()
  const [checking, setChecking] = useState(false)
  const [stepIndex, setStepIndex] = useState(0)
  const [preflightState, setPreflightState] = useState<{
    status: 'idle' | 'checking' | 'ok' | 'warn'
    message: string
  }>({ status: 'idle', message: '' })

  // The check reruns when its key changes, never because the page re-rendered (a live refetch
  // or the check's own state updates would otherwise restart it in a loop).
  const onPreflightRef = useRef(onPreflight)
  onPreflightRef.current = onPreflight
  const hasPreflight = onPreflight !== undefined
  useEffect(() => {
    const preflight = onPreflightRef.current
    if (!preflight || preflightKey === undefined) return
    setPreflightState({ status: 'checking', message: t('wizard.preflightChecking') })
    const timer = window.setTimeout(() => {
      void preflight()
        .then((res) => {
          setPreflightState({
            status: res.ok ? 'ok' : 'warn',
            message: res.message,
          })
        })
        .catch(() => {
          setPreflightState({
            status: 'warn',
            message: t('wizard.preflightWarning'),
          })
        })
    }, 300)
    return () => window.clearTimeout(timer)
  }, [hasPreflight, preflightKey, t])

  const activeStep = steps[stepIndex]
  const isFirst = stepIndex === 0
  const isLast = stepIndex === steps.length - 1

  const advance = async () => {
    if (checking || submitting || !activeStep) return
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
    <div data-ds-wizard="true" className="grid grid-cols-1 lg:grid-cols-12 gap-6 items-start">
      <div className="lg:col-span-8 space-y-4">
        <div className="flex items-center justify-between gap-2 text-[13px] leading-[20px] text-muted">
          <span>
            {t('wizard.stepProgress', {
              current: formatNumber(stepIndex + 1, locale),
              total: formatNumber(steps.length, locale),
            })}
          </span>
          {preflightState.status !== 'idle' && (
            <StatusBadge
              tone={preflightState.status === 'ok' ? 'ok' : preflightState.status === 'warn' ? 'warn' : 'info'}
              label={preflightState.message}
            />
          )}
        </div>

        <ol className="flex flex-wrap gap-2 list-none p-0 ">
          {steps.map((step, idx) => {
            const current = idx === stepIndex
            const completed = idx < stepIndex
            return (
              <li key={step.id}>
                <button
                  type="button"
                  disabled={checking || submitting || idx > stepIndex}
                  onClick={() => {
                    if (idx <= stepIndex) setStepIndex(idx)
                  }}
                  aria-current={current ? 'step' : undefined}
                  className={`inline-flex items-center gap-2 rounded-pill min-h-[44px] sm:min-h-0 px-3 py-1.5 text-[13px] leading-[20px] font-medium border cursor-pointer ${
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
                  <span>{step.title}</span>
                </button>
              </li>
            )
          })}
        </ol>

        {activeStep && (
          <Card>
            <h2 className="text-[20px] leading-[26px] font-semibold text-text">{activeStep.title}</h2>
            {activeStep.description && (
              <p className="mt-1 text-[13px] leading-[20px] text-muted">{activeStep.description}</p>
            )}
            <div className="mt-4" inert={checking}>{activeStep.content}</div>

            {isLast && dryRunPlan.length > 0 && (
              <div className="mt-6 rounded-control bg-subtle border border-line p-4 space-y-2">
                <p className="text-[13px] leading-[20px] font-semibold text-text">{t('wizard.dryRunTitle')}</p>
                <ul className="ps-5 space-y-1 text-[13px] leading-[20px] text-text-2">
                  {dryRunPlan.map((line, i) => (
                    <li key={i}>{line}</li>
                  ))}
                </ul>
              </div>
            )}

            {jobProgress && (
              <div className="mt-4 rounded-control border border-line bg-subtle p-4 space-y-2" role="status">
                <div className="flex items-center justify-between gap-2">
                  <span className="text-[13px] leading-[20px] font-semibold text-text flex items-center gap-2">
                    {jobProgress.status === 'running' && <Loader2 className="size-4 animate-spin text-accent" aria-hidden="true" />}
                    {t('wizard.liveProgressTitle')}
                  </span>
                  <StatusBadge
                    tone={jobProgress.status === 'succeeded' ? 'ok' : jobProgress.status === 'failed' ? 'bad' : 'info'}
                    label={jobProgress.message}
                  />
                </div>
                {typeof jobProgress.percent === 'number' && (
                  <progress
                    max={100}
                    value={Math.max(0, Math.min(100, jobProgress.percent))}
                    className="w-full h-2 rounded-pill overflow-hidden"
                  />
                )}
              </div>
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
                  disabled={submitting || checking}
                >
                  {t('common.next')}
                </Button>
              ) : (
                <Button
                  variant="primary"
                  loading={submitting || checking}
                  disabled={submitting || checking}
                  onClick={advance}
                >
                  {submitLabel ?? t('common.finish')}
                </Button>
              )}
            </CardFooter>
          </Card>
        )}
      </div>

      <aside className="lg:col-span-4">
        <Card>
          <h2 className="text-[16px] leading-[24px] font-semibold text-text">{t('wizard.summaryTitle')}</h2>
          <dl className="mt-4 space-y-3">
            {summaryItems.map((item, idx) => (
              <div key={idx} className="space-y-1">
                <dt className="text-[12px] leading-[18px] font-medium text-muted">{item.label}</dt>
                <dd className="text-[14px] leading-[22px] font-medium text-text">{item.value}</dd>
              </div>
            ))}
          </dl>
        </Card>
      </aside>
    </div>
  )
}
