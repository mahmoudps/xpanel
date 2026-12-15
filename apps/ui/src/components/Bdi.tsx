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
