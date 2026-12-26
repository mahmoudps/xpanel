import { AlertCircle, AlertTriangle, CheckCircle2, Info, MinusCircle } from 'lucide-react'
import { useContext, type ReactNode } from 'react'
import { HeaderReadFails } from '../lib/page-reads.ts'

export type StatusTone = 'ok' | 'warn' | 'bad' | 'info' | 'neutral'

export interface StatusBadgeProps {
  readonly tone?: StatusTone
  readonly label: string
  readonly icon?: ReactNode
  readonly className?: string
}

const DEFAULT_ICONS: Record<StatusTone, ReactNode> = {
  ok: <CheckCircle2 className="size-3.5 shrink-0" aria-hidden="true" />,
  warn: <AlertTriangle className="size-3.5 shrink-0" aria-hidden="true" />,
  bad: <AlertCircle className="size-3.5 shrink-0" aria-hidden="true" />,
  info: <Info className="size-3.5 shrink-0" aria-hidden="true" />,
  neutral: <MinusCircle className="size-3.5 shrink-0" aria-hidden="true" />,
}

export function StatusBadge({ tone: given = 'neutral', label: givenLabel, icon: givenIcon, className = '' }: StatusBadgeProps) {
  const readFails = useContext(HeaderReadFails)
  const [tone, label, icon] = given === 'ok' && readFails ? ['neutral' as const, readFails] : [given, givenLabel, givenIcon]
  return (
    <span className={`ds-badge ds-badge--${tone} max-w-full tabular-nums ${className}`.trim()}>
      {icon ? <span className="shrink-0" aria-hidden="true">{icon}</span> : DEFAULT_ICONS[tone]}
      <bdi className="whitespace-normal">{label}</bdi>
    </span>
  )
}
