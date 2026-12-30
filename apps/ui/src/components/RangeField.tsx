import { Plus, RotateCcw } from 'lucide-react'
import { useEffect, useId, useState, type ReactNode } from 'react'
import { formatNumber } from '../lib/formatters.ts'
import { useI18n } from '../lib/i18n.tsx'
import { ShareBar } from './ShareBar.tsx'

export interface RangeFieldProps {
  readonly label: string
  readonly hint?: string
  /** What the number counts, after it: `per second`. */
  readonly unit: string
  /** The own number; null follows `base`. */
  readonly value: number | null
  /** The number that holds without an own one; null when nothing is limited then. */
  readonly base: number | null
  /** The number a limit begins with where `base` is null. */
  readonly start?: number
  readonly min: number
  readonly max: number
  /** The slider ends here; the field beside it takes more, up to `max`. */
  readonly reach: number
  /** Null returns to `base`, or takes the limit away. */
  readonly onChange: (value: number | null) => void
  readonly disabled?: boolean
}

const STEPS = 200

/** Two digits are enough for a number picked by hand: 118 and 122 are both 120. */
function rounded(value: number): number {
  const unit = 10 ** Math.max(0, Math.floor(Math.log10(Math.max(value, 1))) - 1)
  return Math.round(value / unit) * unit
}

/** The slider is finer among small numbers, where one more or less counts. */
export function atStep(step: number, min: number, reach: number): number {
  const shift = min === 0 ? 1 : 0
  if (step <= 0) return min
  if (step >= STEPS) return reach
  return Math.min(reach, Math.max(min, rounded((min + shift) * ((reach + shift) / (min + shift)) ** (step / STEPS) - shift)))
}

export function stepOf(value: number, min: number, reach: number): number {
  const shift = min === 0 ? 1 : 0
  const held = Math.min(reach, Math.max(min, value))
  return Math.round(Math.log((held + shift) / (min + shift)) / Math.log((reach + shift) / (min + shift)) * STEPS)
}

/** A limit: a slider to feel it, a field to type it, and one press back to the number of the chosen level. */
export function RangeField({ label, hint, unit, value, base, start = 1, min, max, reach, onChange, disabled = false }: RangeFieldProps) {
  const { t, locale } = useI18n()
  const id = useId()
  const shown = value ?? base ?? start
  const [typed, setTyped] = useState(String(shown))
  useEffect(() => setTyped(String(shown)), [shown])
  const number = /^[0-9]+$/.test(typed.trim()) ? Number(typed) : null
  const wrong = number === null || number < min || number > max
  const own = value !== null && value !== base
  const step = stepOf(shown, min, reach)

  const take = (text: string) => {
    setTyped(text)
    const next = /^[0-9]+$/.test(text.trim()) ? Number(text) : null
    if (next !== null && next >= min && next <= max) onChange(next === base ? null : next)
  }

  const none = value === null && base === null
  const name = (
    <div className="ds-range__name">
      {none ? <span id={id}>{label}</span> : <label htmlFor={id}>{label}</label>}
      <span id={`${id}-unit`}>{none ? t('forms.noLimit') : unit}</span>
    </div>
  )
  const press = (text: string, icon: ReactNode, next: number | null) => !disabled && (
    <button type="button" className="ds-range__back" aria-describedby={none ? id : undefined} onClick={() => onChange(next)}>{icon}{text}</button>
  )
  if (none) {
    return (
      <div className="ds-range">
        {name}
        <div className="ds-range__foot"><p>{hint}</p>{press(t('forms.setLimit'), <Plus className="size-3.5" aria-hidden="true" />, start)}</div>
      </div>
    )
  }
  return (
    <div className="ds-range" data-own={own || undefined}>
      {name}
      <input id={id} className="ds-input" dir="ltr" inputMode="numeric" autoComplete="off" value={typed} disabled={disabled}
        aria-invalid={wrong || undefined} aria-describedby={`${id}-unit ${id}-hint`}
        onChange={event => take(event.target.value)} onBlur={() => { if (number === null) setTyped(String(shown)) }} />
      <ShareBar percent={step / STEPS * 100} className="ds-range__track" />
      <input type="range" min={0} max={STEPS} value={step} disabled={disabled} aria-label={label}
        aria-valuetext={`${formatNumber(shown, locale)} ${unit}`}
        onChange={event => {
          const next = atStep(Number(event.target.value), min, reach)
          onChange(next === base ? null : next)
        }} />
      <div className="ds-range__foot">
        <p id={`${id}-hint`} className={wrong ? 'text-bad' : undefined} role={wrong ? 'alert' : undefined}>
          {wrong ? t('forms.range', { min: formatNumber(min, locale), max: formatNumber(max, locale) }) : hint}
        </p>
        {own && press(base === null ? t('forms.removeLimit') : t('forms.backTo', { value: formatNumber(base, locale) }),
          <RotateCcw className="size-3.5" aria-hidden="true" />, null)}
      </div>
    </div>
  )
}
