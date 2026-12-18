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
  return (
    <section data-ds-kpi-strip="true" className={`grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-4 gap-4 ${className}`.trim()}>
      {items.map(item => (
        <div key={item.id} className="ds-card flex flex-col justify-between gap-3">
          <div className="flex items-start justify-between gap-2">
            <span className="text-[13px] leading-[20px] font-medium text-text-2">{item.label}</span>
            {item.badge && <StatusBadge tone={item.badge.tone} label={item.badge.label} />}
          </div>
          <div className="flex items-end justify-between gap-3">
            <div className="min-w-0">
              <div className="text-[26px] leading-[34px] font-bold text-text tabular-nums" data-ds-metric="true">
                {item.value}
              </div>
              {item.helper && (
                <div className="mt-1 text-[12px] leading-[18px] text-muted">{item.helper}</div>
              )}
            </div>
            {item.sparkline && item.sparkline.length > 0 && (
              <Sparkline values={item.sparkline} label={item.label} />
            )}
          </div>
        </div>
      ))}
    </section>
  )
}
