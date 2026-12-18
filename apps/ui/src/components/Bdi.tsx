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
  if (tokens.length === 0) return <>{text}</>
  const pattern = new RegExp(`(${tokens.map(token => token.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')).join('|')})`)
  // split() with one capture group puts the matched tokens at the odd indexes.
  return <>{text.split(pattern).map((part, index) => (index % 2 === 1 ? <Bdi key={index}>{part}</Bdi> : part))}</>
}
