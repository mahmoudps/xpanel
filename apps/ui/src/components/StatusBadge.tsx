import { AlertCircle, AlertTriangle, CheckCircle2, Info, MinusCircle } from 'lucide-react'
import type { ReactNode } from 'react'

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

export function StatusBadge({ tone = 'neutral', label, icon, className = '' }: StatusBadgeProps) {
  return (
    <span className={`ds-badge ds-badge--${tone} min-w-0 max-w-full tabular-nums ${className}`.trim()}>
      {icon ? <span className="shrink-0" aria-hidden="true">{icon}</span> : DEFAULT_ICONS[tone]}
      <bdi className="min-w-0 whitespace-normal wrap-break-word">{label}</bdi>
    </span>
  )
}
