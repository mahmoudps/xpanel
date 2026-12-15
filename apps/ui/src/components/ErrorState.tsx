import { AlertTriangle, RotateCw } from 'lucide-react'
import type { ReactNode } from 'react'
import { useI18n } from '../lib/i18n.tsx'
import { Button } from './Button.tsx'

export interface ErrorStateProps {
  readonly title?: string
  readonly message: string
  readonly unknownOutcome?: boolean
  readonly onRetry?: () => void
  readonly retryLabel?: string
  readonly action?: ReactNode
  readonly className?: string
}

export function ErrorState({
  title,
  message,
  unknownOutcome = false,
  onRetry,
  retryLabel,
  action,
  className = '',
}: ErrorStateProps) {
  const { t } = useI18n()
  const resolvedTitle = title ?? (unknownOutcome ? t('states.unknownOutcomeTitle') : t('states.errorDefaultTitle'))

  return (
    <div
      role="alert"
      className={`rounded-card border p-4 flex flex-wrap items-start justify-between gap-4 ${
        unknownOutcome
          ? 'bg-warn-soft border-warn-line text-text'
          : 'bg-bad-soft border-bad-line text-text'
      } ${className}`.trim()}
    >
      <div className="flex items-start gap-3 min-w-0 flex-1">
        <AlertTriangle
          className={`size-5 shrink-0 mt-0.5 ${unknownOutcome ? 'text-warn' : 'text-bad'}`}
          aria-hidden="true"
        />
        <div className="min-w-0 space-y-1">
          <p className="m-0 text-[14px] leading-[22px] font-semibold text-text">{resolvedTitle}</p>
          <p className="m-0 text-[13px] leading-[20px] text-text-2">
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
