import { useId, type ReactNode } from 'react'

export interface OptionCard<V extends string> {
  readonly value: V
  readonly title: ReactNode
  readonly note?: ReactNode
  readonly disabled?: boolean
}

export interface OptionCardsProps<V extends string> {
  readonly legend: ReactNode
  readonly value: V | null
  readonly options: readonly OptionCard<V>[]
  readonly onChange: (value: V) => void
  readonly disabled?: boolean
  /** Side by side where the page is wide, for a few choices the reader compares. */
  readonly inRow?: boolean
}

/** One choice of a few that each need a sentence. */
export function OptionCards<V extends string>({ legend, value, options, onChange, disabled = false, inRow = false }: OptionCardsProps<V>) {
  const name = useId()
  return (
    <fieldset className={`ds-options ${inRow ? 'ds-options--row' : ''}`.trim()} disabled={disabled}>
      <legend>{legend}</legend>
      <div>
        {options.map(option => (
          <label key={option.value}>
            <input type="radio" name={name} value={option.value} checked={option.value === value} disabled={option.disabled}
              onChange={() => onChange(option.value)} />
            <span>{option.title}</span>
            {option.note && <small>{option.note}</small>}
          </label>
        ))}
      </div>
    </fieldset>
  )
}
