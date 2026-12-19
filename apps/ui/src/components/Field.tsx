import { AlertCircle } from 'lucide-react'
import { useId, type ReactNode } from 'react'
import { useI18n } from '../lib/i18n.tsx'

export interface FieldProps {
  readonly id?: string
  readonly label: ReactNode
  readonly required?: boolean
  readonly hint?: string
  readonly error?: string | null
  readonly className?: string
  readonly children: (props: {
    readonly id: string
    readonly describedBy: string | undefined
    readonly invalid: boolean
  }) => ReactNode
}

export function Field({
  id: providedId,
  label,
  required = false,
  hint,
  error,
  className = '',
  children,
}: FieldProps) {
  const { t } = useI18n()
  const autoId = useId()
  const id = providedId ?? autoId
  const errorId = `${id}-err`
  const hintId = `${id}-hint`
  const hasError = Boolean(error)
  const hasHint = Boolean(hint && hint !== error)
  const describedBy = [hasError && errorId, hasHint && hintId].filter(Boolean).join(' ') || undefined

  return (
    <div className={`ds-field min-w-0 wrap-anywhere ${className}`.trim()}>
      <label htmlFor={id} className="text-[14px] leading-(--ds-lh-14) font-medium text-text flex items-baseline gap-1">
        <span>{label}</span>
        {required && (
          <>
            <span className="text-bad font-semibold" aria-hidden="true">*</span>
            <span className="sr-only">{t('common.required')}</span>
          </>
        )}
      </label>

      {children({ id, describedBy, invalid: hasError })}

      {hasError && (
        <p id={errorId} className="text-[13px] leading-(--ds-lh-13) text-bad flex items-start gap-2" role="alert">
          <AlertCircle className="size-4 mt-0.5 shrink-0" aria-hidden="true" />
          <span>{error}</span>
        </p>
      )}
      {hasHint && (
        <p id={hintId} className="text-[13px] leading-(--ds-lh-13) text-muted">
          {hint}
        </p>
      )}
    </div>
  )
}
