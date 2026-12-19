import type { ReactNode } from 'react'

export interface BdiProps {
  readonly children: ReactNode
  readonly className?: string
}

/** Isolates technical values (domains, emails, IPs, paths, timestamps) in LTR inside RTL contexts. */
export function Bdi({ children, className }: BdiProps) {
  return (
    <bdi dir="ltr" className={className}>
      {children}
    </bdi>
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
