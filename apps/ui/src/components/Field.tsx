import { AlertCircle } from 'lucide-react'
import { useContext, useEffect, useId, useLayoutEffect, useRef, useState, type ReactNode } from 'react'
import { formatNumber } from '../lib/formatters.ts'
import { useI18n, type I18nContextValue } from '../lib/i18n.tsx'
import { FormContext, type FormPart } from './Form.tsx'

export interface FieldProps {
  readonly id?: string
  readonly label: ReactNode
  /** The server's name of the field: an error it answers for this name shows here. */
  readonly name?: string
  readonly required?: boolean
  readonly hint?: string
  /** What is wrong with the value, shown once the field was left or the form submitted. An empty value is judged by `required` alone. */
  readonly problem?: string | null
  /** An error to show at once. */
  readonly error?: string | null
  readonly className?: string
  readonly children: (props: {
    readonly id: string
    readonly describedBy: string | undefined
    readonly invalid: boolean
  }) => ReactNode
}

/** The value a control holds as text; null for one without a value to judge, or one nobody can change. */
function valueOf(control: HTMLElement): string | null {
  if (control.matches(':disabled, [readonly]')) return null
  if (control instanceof HTMLInputElement) {
    if (control.type === 'checkbox' || control.type === 'radio') return null
    return control.type === 'password' ? control.value : control.value.trim()
  }
  if (control instanceof HTMLTextAreaElement || control instanceof HTMLSelectElement) return control.value.trim()
  // The list controls are buttons that mark an empty choice.
  return control.matches('[role="combobox"], [aria-haspopup]') && control.hasAttribute('data-placeholder') ? '' : null
}

/** What the control's own type and range refuse. The browser's message follows the browser's language, not the panel's. */
function typeProblem(control: HTMLElement, { t, locale }: Pick<I18nContextValue, 't' | 'locale'>): string | null {
  if (!(control instanceof HTMLInputElement)) return null
  const { validity, min, max } = control
  if (validity.typeMismatch) return t(control.type === 'url' ? 'forms.url' : 'forms.email')
  if (validity.stepMismatch && control.step === '1') return t('forms.whole')
  if (!validity.rangeUnderflow && !validity.rangeOverflow) return null
  const bound = (value: string) => formatNumber(Number(value), locale)
  if (min && max) return t('forms.range', { min: bound(min), max: bound(max) })
  return min ? t('forms.min', { min: bound(min) }) : t('forms.max', { max: bound(max) })
}

/** Sets an attribute the page left to the field; one the page set itself stays its own. */
function useControlAttribute(id: string, name: string, value: string | undefined): void {
  const own = useRef(false)
  useLayoutEffect(() => {
    const control = document.getElementById(id)
    if (!control || (!own.current && control.hasAttribute(name))) return
    own.current = value !== undefined
    if (value === undefined) control.removeAttribute(name)
    else control.setAttribute(name, value)
  })
}

export function Field({
  id: providedId,
  label,
  name,
  required = false,
  hint,
  problem,
  error,
  className = '',
  children,
}: FieldProps) {
  const i18n = useI18n()
  const { t } = i18n
  const form = useContext(FormContext)
  const autoId = useId()
  const id = providedId ?? autoId
  const errorId = `${id}-err`
  const hintId = `${id}-hint`
  // Whether the field was left or submitted: before that a half-typed value is no mistake.
  const judged = useRef(false)
  const refused = useRef<{ readonly value: string | null; readonly message: string } | null>(null)
  const [found, setFound] = useState<string | null>(null)

  const judge = (): string | null => {
    const control = document.getElementById(id)
    if (!control) return null
    const value = valueOf(control)
    if (refused.current && refused.current.value !== value) refused.current = null
    if (refused.current) return refused.current.message
    if (value === null) return control.matches(':disabled, [readonly]') ? null : problem ?? null
    if (control instanceof HTMLInputElement && control.validity.badInput) return t('forms.number')
    if (value === '') return required ? t('forms.required') : null
    return problem ?? typeProblem(control, i18n)
  }
  const show = (): HTMLElement | null => {
    judged.current = true
    const next = judge()
    setFound(next)
    return next === null ? null : document.getElementById(id)
  }
  const latest = useRef<FormPart>(null!)
  latest.current = {
    check: () => {
      // The server may take the same value now, so its last answer does not hold the form back.
      refused.current = null
      return show()
    },
    refuse: (answer) => {
      const named = name && answer.fields.find(item => item.field === name)
      const control = document.getElementById(id)
      if (!named || !control) return null
      refused.current = { value: valueOf(control), message: named.message ?? answer.message }
      return show()
    },
  }

  useEffect(() => {
    if (!form) return
    const part: FormPart = { check: () => latest.current.check(), refuse: answer => latest.current.refuse(answer) }
    form.parts.add(part)
    return () => { form.parts.delete(part) }
  }, [form])
  // The value is the page's: it is judged again after each render that may have changed it. One the page itself
  // emptied, such as after the form was sent, waits for a new entry and is no missing value yet.
  const last = useRef<string | null>(null)
  const typed = useRef(false)
  useLayoutEffect(() => {
    const control = document.getElementById(id)
    // A control disabled while the form is sent keeps its last value here.
    const value = (control && valueOf(control)) ?? last.current
    if (value === '' && last.current && !typed.current) judged.current = false
    last.current = value
    typed.current = false
    setFound(judged.current ? judge() : null)
  })

  // The focus of a list or picker the field opened reaches `onFocus` here too, so choosing there is not leaving.
  const leaving = useRef(0)
  useEffect(() => () => window.clearTimeout(leaving.current), [])
  const leave = () => {
    // A pressed button submits or closes the form: a message that appeared now would move it away before the press ends.
    if (document.querySelector('button:not([role="combobox"]):active, a:active')) return
    leaving.current = window.setTimeout(show)
  }

  const message = error || found
  const hasError = Boolean(message)
  const hasHint = Boolean(hint && hint !== message)
  const describedBy = [hasError && errorId, hasHint && hintId].filter(Boolean).join(' ') || undefined
  useControlAttribute(id, 'aria-invalid', hasError ? 'true' : undefined)
  useControlAttribute(id, 'aria-describedby', describedBy)

  return (
    <div className={`ds-field min-w-0 wrap-anywhere ${className}`.trim()}
      onFocus={() => window.clearTimeout(leaving.current)} onBlur={leave} onInput={() => { typed.current = true }}>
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
          <span>{message}</span>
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
