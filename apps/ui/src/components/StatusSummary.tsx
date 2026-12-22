import { AlertTriangle, CheckCircle2, MinusCircle } from 'lucide-react'
import type { ReactNode } from 'react'
import { formatNumber } from '../lib/formatters.ts'
import { useI18n } from '../lib/i18n.tsx'
import { Bdi } from './Bdi.tsx'
import { StatusBadge, type StatusTone } from './StatusBadge.tsx'

export interface StatusItem {
  readonly id: string
  readonly label: string
  readonly tone: StatusTone
  /** The state in words. */
  readonly state: string
  /** Why it is so, or what to do. */
  readonly reason?: ReactNode
  /** A technical name beside the label, such as a service unit. */
  readonly detail?: ReactNode
  /** A link or a button this item has. */
  readonly action?: ReactNode
}

export interface StatusSummaryProps {
  readonly items: readonly StatusItem[]
  /** The word for the items without a finding, when “Healthy” is not it: running services, valid certificates. */
  readonly healthyLabel?: string
}

interface Row {
  readonly id: string
  readonly label: string
  readonly icon: ReactNode
  readonly items: readonly StatusItem[]
}

/**
 * Many small states in a few lines. What needs attention comes first, each with its state and reason; then every other
 * state that is not healthy, by its name; the healthy ones last, as names in one line that wraps. A state nobody
 * checked is never counted as healthy.
 */
export function StatusSummary({ items, healthyLabel }: StatusSummaryProps) {
  const { locale, t } = useI18n()
  const attention = [...items.filter(item => item.tone === 'bad'), ...items.filter(item => item.tone === 'warn')]
  const others = items.filter(item => item.tone === 'neutral' || item.tone === 'info')
  const healthy = items.filter(item => item.tone === 'ok')
  const rows: readonly Row[] = [
    { id: 'attention', label: t('statusSummary.attention'), icon: <AlertTriangle className="size-4 shrink-0 text-warn" aria-hidden="true" />, items: attention },
    ...[...new Set(others.map(item => item.state))].map(state => ({
      id: `state-${state}`, label: state, icon: <MinusCircle className="size-4 shrink-0 text-muted" aria-hidden="true" />, items: others.filter(item => item.state === state),
    })),
    { id: 'healthy', label: healthyLabel ?? t('statusSummary.healthy'), icon: <CheckCircle2 className="size-4 shrink-0 text-ok" aria-hidden="true" />, items: healthy },
  ].filter(row => row.items.length > 0)

  return (
    <div className="@container">
      <dl className="grid gap-x-6 gap-y-2 @min-[40rem]:grid-cols-[minmax(0,11rem)_minmax(0,1fr)] @min-[40rem]:gap-y-4">
        {rows.map(row => (
          <div key={row.id} data-status-row={row.id} className="contents">
            <dt className="flex min-h-7 items-center gap-2 self-start text-[13px] leading-(--ds-lh-13) font-medium text-text-2">
              {row.icon}
              <span className="wrap-break-word">{row.label}</span>
              <Bdi className="rounded-pill bg-subtle px-2 text-[12px] leading-(--ds-lh-12) tabular-nums">{formatNumber(row.items.length, locale)}</Bdi>
            </dt>
            <dd className="min-w-0 pb-2 last:pb-0 @min-[40rem]:pb-0">
              <ul className="flex list-none flex-wrap gap-x-6 gap-y-2 p-0">
                {row.items.map(item => (
                  <li key={item.id} className="flex min-h-7 min-w-0 flex-wrap items-center gap-x-2 text-[14px] leading-(--ds-lh-14) text-text wrap-anywhere">
                    <span className={row.id === 'attention' ? 'font-medium' : undefined}>{item.label}</span>
                    {row.id === 'attention' && <StatusBadge tone={item.tone} label={item.state} />}
                    {item.reason && <span className="text-[13px] leading-(--ds-lh-13) text-text-2">{item.reason}</span>}
                    {item.detail && <Bdi className="font-mono text-[12px] leading-(--ds-lh-12) text-muted">{item.detail}</Bdi>}
                    {item.action}
                  </li>
                ))}
              </ul>
            </dd>
          </div>
        ))}
      </dl>
    </div>
  )
}
