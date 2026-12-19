import { useEffect, useRef, useState, type FocusEvent } from 'react'
import { ErrorState } from '../../components/ErrorState.tsx'
import { Field } from '../../components/Field.tsx'
import { Input, type InputProps } from '../../components/Input.tsx'

/** Keep the first pass quiet. Check a field on blur, then update its feedback as the value changes. */
export function useAuthFields<Name extends string>(errors: Record<Name, string | null>) {
  const [checked, setChecked] = useState<readonly Name[]>([])
  return {
    field: (name: Name) => ({
      name,
      error: checked.includes(name) ? errors[name] ?? null : null,
      onBlur: (event: FocusEvent<HTMLInputElement>) => {
        if (event.currentTarget.value && errors[name] && !checked.includes(name)) {
          setChecked(previous => [...previous, name])
        }
      },
    }),
    validate: (form: HTMLFormElement) => {
      const invalid = (Object.keys(errors) as Name[]).filter(name => errors[name])
      setChecked(invalid)
      const first = invalid[0]
      if (!first) return true
      const input = form.elements.namedItem(first)
      if (input instanceof HTMLInputElement) input.focus()
      return false
    },
    reset: () => setChecked([]),
  }
}

interface AuthFieldProps extends InputProps {
  readonly label: string
  readonly hint?: string
  readonly error: string | null
}

export function AuthField({ id, label, hint, error, ...input }: AuthFieldProps) {
  return (
    <Field id={id} label={label} hint={hint} error={error} required>
      {({ id, describedBy, invalid }) => (
        <Input
          {...input}
          id={id}
          autoCapitalize="none"
          autoCorrect="off"
          spellCheck={false}
          aria-describedby={describedBy}
          aria-invalid={invalid || undefined}
          allowPasswordToggle={input.type === 'password'}
          authSize
          required
        />
      )}
    </Field>
  )
}

interface AuthFailureProps {
  readonly title: string
  readonly error: { message: string; unknownOutcome: boolean } | null
}

export function AuthFailure({ title, error }: AuthFailureProps) {
  const panel = useRef<HTMLDivElement>(null)
  useEffect(() => {
    if (error) panel.current?.focus()
  }, [error])
  if (!error) return null
  return (
    <div ref={panel} tabIndex={-1} className="rounded-card">
      <ErrorState title={error.unknownOutcome ? undefined : title} message={error.message} unknownOutcome={error.unknownOutcome} />
    </div>
  )
}
