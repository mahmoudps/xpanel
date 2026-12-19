import { AlertTriangle, Info, RotateCw } from 'lucide-react'
import { useId, useState, type ReactNode } from 'react'
import { useI18n } from '../lib/i18n.tsx'
import { Button } from './Button.tsx'

export interface ErrorStateProps {
  readonly title?: string
  readonly message: string
  readonly unknownOutcome?: boolean
  /** The host cannot serve this read: a truthful state, not a failure, so no alert and no retry. */
  readonly hostGated?: boolean
  /** A warning rather than a failure; implied by unknownOutcome, which also adds its notice. */
  readonly tone?: 'bad' | 'warn'
  readonly onRetry?: () => void
  readonly retryLabel?: string
  readonly action?: ReactNode
  readonly className?: string
}

export function ErrorState({
  title,
  message,
  unknownOutcome = false,
  hostGated = false,
  tone = unknownOutcome ? 'warn' : 'bad',
  onRetry,
  retryLabel,
  action,
  className = '',
}: ErrorStateProps) {
  const { t } = useI18n()

  const detail = useId()
  const [retrying, setRetrying] = useState(false)
  const [retryFailed, setRetryFailed] = useState(false)
  const retry = hostGated ? undefined : onRetry
  const heading = title ?? (hostGated ? t('states.hostGated')
    : unknownOutcome ? t('states.unknownOutcomeTitle') : t('states.errorDefaultTitle'))
  const warning = tone === 'warn' || unknownOutcome
  const Icon = hostGated ? Info : AlertTriangle
  const panel = hostGated ? 'border-line bg-surface'
    : warning ? 'border-warn-line bg-warn-soft' : 'border-bad-line bg-bad-soft'

  const retryRead = async () => {
    if (!retry || retrying) return
    setRetryFailed(false)
    setRetrying(true)
    try {
      await retry()
    } catch {
      // A caller may reject instead of replacing its failed read. Never print the exception.
      setRetryFailed(true)
    } finally {
      setRetrying(false)
    }
  }

  return (
    <div className={`rounded-card border p-4 flex min-w-0 flex-wrap items-start gap-4 text-text wrap-anywhere ${panel} ${className}`.trim()}>
      <div className="flex items-start gap-3 min-w-0 grow basis-64">
        <Icon className={`size-5 shrink-0 ${hostGated || warning ? 'text-warn' : 'text-bad'}`} aria-hidden="true" />
        <div id={detail} className="min-w-0 space-y-1" role={hostGated ? 'status' : 'alert'}>
          <p className="text-[14px] leading-(--ds-lh-14) font-semibold">{heading}</p>
          {message && message !== heading && (
            <p className="text-[13px] leading-(--ds-lh-13) text-text-2">{message}</p>
          )}
          {!hostGated && unknownOutcome && message !== t('states.unknownOutcomeBody') && (
            <p className="text-[13px] leading-(--ds-lh-13) font-medium">{t('states.unknownOutcomeBody')}</p>
          )}
          {retryFailed && <p className="text-[13px] leading-(--ds-lh-13) font-medium">{t('common.retry')} · {t('common.failed')}</p>}
        </div>
      </div>
      {(retry || action) && (
        <div className="flex min-w-0 max-w-full flex-wrap items-center gap-2">
          {action}
          {retry && (
            <Button
              variant="secondary"
              size="sm"
              loading={retrying}
              leadingIcon={<RotateCw className="size-4" />}
              aria-describedby={detail}
              onClick={() => void retryRead()}
            >
              {retryLabel ?? t('common.retry')}
            </Button>
          )}
        </div>
      )}
    </div>
  )
}
