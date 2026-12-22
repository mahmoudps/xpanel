import { createContext, useContext, useEffect, useMemo, type FormHTMLAttributes, type ReactNode } from 'react'
import { ApiError } from '../lib/api-client.ts'

/** What a `Field`, or a form inside a dialog, answers to the form around it. */
export interface FormPart {
  /** Shows what is wrong and returns the first control to correct; null when nothing is. */
  readonly check: () => HTMLElement | null
  /** Shows the server's message on the field it names until the value changes or is sent again; that control, or null when the field is not here. */
  readonly refuse: (error: ApiError) => HTMLElement | null
}

export interface FormHandle {
  readonly parts: Set<FormPart>
  /** Shows the problem of every field and moves to the first; true when there is none. */
  readonly check: () => boolean
  /** Puts the server's field errors on their fields and moves to the first; false when it named no field shown here. */
  readonly refuse: (error: unknown) => boolean
}

export const FormContext = createContext<FormHandle | null>(null)

/** Asks every part, so each shows its own problem, and picks the first control in reading order. */
function firstControl(parts: Iterable<FormPart>, ask: (part: FormPart) => HTMLElement | null): HTMLElement | null {
  return [...parts].map(ask).reduce((first, control) => {
    if (!first || !control) return first ?? control
    return first.compareDocumentPosition(control) & Node.DOCUMENT_POSITION_FOLLOWING ? first : control
  }, null)
}

/** The fields inside one `Form`, `FormScope`, `Dialog`, `Drawer` or wizard step, which check themselves on submit. */
export function useForm(): FormHandle {
  return useMemo(() => {
    const parts = new Set<FormPart>()
    const focus = (control: HTMLElement | null) => {
      control?.focus()
      return control !== null
    }
    return {
      parts,
      check: () => !focus(firstControl(parts, part => part.check())),
      refuse: error => error instanceof ApiError && focus(firstControl(parts, part => part.refuse(error))),
    }
  }, [])
}

/** Groups fields that no `<form>` or dialog surrounds; the page calls `form.check()` before it sends them. */
export function FormScope({ form, children }: { readonly form: FormHandle; readonly children: ReactNode }) {
  return <FormContext value={form}>{children}</FormContext>
}

export interface FormProps extends FormHTMLAttributes<HTMLFormElement> {
  /** For a page that puts the server's field errors on the fields. */
  readonly form?: FormHandle
}

/** A form that sends nothing while a field is wrong: each field shows its message and the first takes focus. */
export function Form({ form: given, onSubmit, children, ...rest }: FormProps) {
  const own = useForm()
  const form = given ?? own
  // The primary button of a dialog submits the form in its body, so the dialog asks it too.
  const outer = useContext(FormContext)
  useEffect(() => {
    if (!outer) return
    const part: FormPart = {
      check: () => firstControl(form.parts, inner => inner.check()),
      refuse: error => firstControl(form.parts, inner => inner.refuse(error)),
    }
    outer.parts.add(part)
    return () => { outer.parts.delete(part) }
  }, [form, outer])
  return (
    <form
      {...rest}
      // The browser's own messages follow its language and stop at the first field.
      noValidate
      onSubmit={event => {
        event.preventDefault()
        if (form.check()) onSubmit?.(event)
      }}
    >
      <FormContext value={form}>{children}</FormContext>
    </form>
  )
}
