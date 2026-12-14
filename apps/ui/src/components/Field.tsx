import { AlertCircle } from 'lucide-react'
import { useId, type ReactNode } from 'react'

export interface FieldProps {
  readonly id?: string
  readonly label: string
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
  const autoId = useId()
  const id = providedId ?? autoId
  const errorId = `${id}-err`
  const hintId = `${id}-hint`
  const hasError = Boolean(error)
  const describedBy = hasError ? errorId : hint ? hintId : undefined

  return (
    <div className={`ds-field ${className}`.trim()}>
      <label htmlFor={id} className="text-[14px] leading-[22px] font-medium text-text flex items-center gap-1">
        <span>{label}</span>
        {required && (
          <span className="text-bad font-semibold" aria-hidden="true">
            *
          </span>
        )}
      </label>

      {children({ id, describedBy, invalid: hasError })}

      {hasError ? (
        <p id={errorId} className="m-0 text-[13px] leading-[20px] text-bad flex items-center gap-1.5" role="alert">
          <AlertCircle className="size-4 shrink-0" aria-hidden="true" />
          <span>{error}</span>
        </p>
      ) : hint ? (
        <p id={hintId} className="m-0 text-[13px] leading-[20px] text-muted">
          {hint}
        </p>
      ) : null}
    </div>
  )
}
