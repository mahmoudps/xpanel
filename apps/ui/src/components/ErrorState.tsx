import { AlertTriangle, Info, RotateCw } from 'lucide-react'
import type { ReactNode } from 'react'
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

  if (hostGated) {
    return (
      <div
        role="status"
        className={`rounded-card border border-line bg-surface p-4 flex flex-wrap items-start justify-between gap-4 text-text ${className}`.trim()}
      >
        <div className="flex items-start gap-3 min-w-0 flex-1">
          <Info className="size-5 shrink-0 mt-0.5 text-warn" aria-hidden="true" />
          <div className="min-w-0 space-y-1">
            <p className="text-[14px] leading-[22px] font-semibold text-text">{title ?? t('states.hostGated')}</p>
            <p className="text-[13px] leading-[20px] text-text-2">{message}</p>
          </div>
        </div>
        {action && <div className="flex shrink-0 items-center gap-2">{action}</div>}
      </div>
    )
  }

  const resolvedTitle = title ?? (unknownOutcome ? t('states.unknownOutcomeTitle') : t('states.errorDefaultTitle'))

  return (
    <div
      role="alert"
      className={`rounded-card border p-4 flex flex-wrap items-start justify-between gap-4 ${
        tone === 'warn'
          ? 'bg-warn-soft border-warn-line text-text'
          : 'bg-bad-soft border-bad-line text-text'
      } ${className}`.trim()}
    >
      <div className="flex items-start gap-3 min-w-0 flex-1">
        <AlertTriangle
          className={`size-5 shrink-0 mt-0.5 ${tone === 'warn' ? 'text-warn' : 'text-bad'}`}
          aria-hidden="true"
        />
        <div className="min-w-0 space-y-1">
          <p className="text-[14px] leading-[22px] font-semibold text-text">{resolvedTitle}</p>
          <p className="text-[13px] leading-[20px] text-text-2">
            {unknownOutcome ? `${message} ${t('states.unknownOutcomeBody')}` : message}
          </p>
        </div>
      </div>
      {(onRetry || action) && (
        <div className="flex shrink-0 items-center gap-2">
          {action}
          {onRetry && (
            <Button
              variant="secondary"
              size="sm"
              leadingIcon={<RotateCw className="size-4" />}
              onClick={onRetry}
            >
              {retryLabel ?? t('common.retry')}
            </Button>
          )}
        </div>
      )}
    </div>
  )
}
