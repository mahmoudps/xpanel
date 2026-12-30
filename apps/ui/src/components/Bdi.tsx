import { Children, Fragment, type ReactNode } from 'react'

export interface BdiProps {
  readonly children: ReactNode
  readonly className?: string
  /** Marks a date for the design gates. */
  readonly 'data-ds-ts'?: 'true'
}

/**
 * A host name or a path has no place to break, so a narrow column cut it inside a word. It may break
 * after a dot or a slash between two names; a number (`43.9`, `10.0.0.1`) and the start of `.htaccess` stay whole.
 * An address breaks after its `@` first, so the name before it stays whole.
 */
function breakable(text: string): ReactNode {
  const parts = text.split(/(?<=[^@\s]@)(?=[\p{L}\p{N}])|(?<=[^./\s][./])(?=\p{L})(?![^@\s]*@)/u)
  return parts.length < 2 ? text : parts.map((part, index) => <Fragment key={index}>{index > 0 && <wbr />}{part}</Fragment>)
}

/** Isolates technical values (domains, emails, IPs, paths, timestamps) in LTR inside RTL contexts. */
export function Bdi({ children, className, 'data-ds-ts': timestamp }: BdiProps) {
  return (
    <bdi dir="ltr" className={className} data-ds-ts={timestamp}>
      {Children.map(children, child => (typeof child === 'string' ? breakable(child) : child))}
    </bdi>
  )
}

/** A formatted date in a table: on one line beside its neighbours. */
export function DateCell({ children }: { readonly children: string }) {
  // On a phone the line may break between the day and the time, never inside one of them.
  return (
    <Bdi data-ds-ts="true" className="tabular-nums sm:whitespace-nowrap">
      {children.split(' ').map((part, at) => <Fragment key={at}>{at > 0 && ' '}<span className="whitespace-nowrap">{part}</span></Fragment>)}
    </Bdi>
  )
}

export interface IsolatedTextProps {
  readonly text: string
  readonly tokens: readonly string[]
}

/** Renders a translated sentence with each listed technical token (a file name, a pattern) isolated in LTR. */
export function IsolatedText({ text, tokens }: IsolatedTextProps) {
  // An empty value must not match between every character. Prefer a full path or
  // identifier when its prefix is also listed in the same sentence.
  const values = [...new Set(tokens.filter(Boolean))].sort((a, b) => b.length - a.length)
  if (!values.length) return <>{text}</>
  const pattern = new RegExp(`(${values.map(token => token.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')).join('|')})`)
  // split() with one capture group puts the matched tokens at the odd indexes.
  return <>{text.split(pattern).map((part, index) => (index % 2 === 1 ? <Bdi key={index}>{part}</Bdi> : part))}</>
}
