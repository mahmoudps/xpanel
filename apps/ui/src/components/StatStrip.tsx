import type { ReactNode } from 'react'
import { Sparkline } from './Sparkline.tsx'
import { StatusBadge, type StatusTone } from './StatusBadge.tsx'

export interface StatItem {
  readonly id: string
  readonly label: string
  readonly value: ReactNode
  readonly helper?: ReactNode
  readonly badge?: { readonly tone: StatusTone; readonly label: string }
  readonly sparkline?: readonly number[]
}

export interface StatStripProps {
  readonly items: readonly StatItem[]
  readonly className?: string
}

export function StatStrip({ items, className = '' }: StatStripProps) {
  if (!items.length) return null
  // Up to five KPIs share one row on wide screens: auto-fit would leave a lone card under a full row.
  const row = ['', 'lg:grid-cols-2', 'lg:grid-cols-3', 'lg:grid-cols-4', 'lg:grid-cols-5'][items.length - 1] ?? ''
  return (
    <dl data-ds-kpi-strip="true" className={`grid min-w-0 gap-4 grid-cols-[repeat(auto-fit,minmax(min(100%,8rem),1fr))] sm:grid-cols-[repeat(auto-fit,minmax(min(100%,13rem),1fr))] ${row} ${className}`.trim()}>
      {items.map(item => (
        <div key={item.id} className="ds-card @container min-w-0 space-y-2">
          <dt className="flex flex-wrap items-center gap-2 text-[13px] leading-(--ds-lh-13) font-medium text-text-2">
            <span>{item.label}</span>
            {item.badge && <StatusBadge tone={item.badge.tone} label={item.badge.label} />}
          </dt>
          <dd className="space-y-2">
            <div className="flex flex-wrap items-center gap-x-4 gap-y-2">
              <div className="min-w-0 text-[20px] leading-(--ds-lh-20) @min-[9rem]:text-[26px] @min-[9rem]:leading-(--ds-lh-26) @min-[13rem]:text-[32px] @min-[13rem]:leading-(--ds-lh-32) font-bold text-text tabular-nums" data-ds-metric="true">
                {item.value}
              </div>
              {item.sparkline && item.sparkline.length > 0 && (
                <Sparkline values={item.sparkline} label={item.label} className="grow" />
              )}
            </div>
            {item.helper != null && <div className="text-[13px] leading-(--ds-lh-13) text-muted">{item.helper}</div>}
          </dd>
        </div>
      ))}
    </dl>
  )
}
