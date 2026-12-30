import { useId, type ReactNode } from 'react'

export interface SegmentedOption<V extends string> {
  readonly value: V
  readonly label: ReactNode
  /** The choice that switches something off: chosen, it is grey and not the accent. */
  readonly off?: boolean
  readonly disabled?: boolean
}

export interface SegmentedProps<V extends string> {
  /** Names the group for screen readers. */
  readonly label: string
  readonly value: V | null
  readonly options: readonly SegmentedOption<V>[]
  readonly onChange: (value: V) => void
  readonly disabled?: boolean
  readonly className?: string
}

/** One choice of a few short ones, all in sight. Arrow keys move, as in any group of radio buttons. */
export function Segmented<V extends string>({ label, value, options, onChange, disabled = false, className = '' }: SegmentedProps<V>) {
  const name = useId()
  return (
    <fieldset className={`ds-seg ${className}`.trim()} disabled={disabled}>
      <legend className="sr-only">{label}</legend>
      {options.map(option => (
        <label key={option.value} data-off={option.off || undefined}>
          <input type="radio" name={name} value={option.value} checked={option.value === value} disabled={option.disabled}
            onChange={() => onChange(option.value)} />
          <span>{option.label}</span>
        </label>
      ))}
    </fieldset>
  )
}
