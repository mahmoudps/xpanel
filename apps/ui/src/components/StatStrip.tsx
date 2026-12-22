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

const COLUMNS = ['@min-[44rem]:grid-cols-1', '@min-[44rem]:grid-cols-2', '@min-[44rem]:grid-cols-3', '@min-[44rem]:grid-cols-4', '@min-[44rem]:grid-cols-5']

/** The columns of a wide strip: up to five cards share one row, and more never leave one card alone in a row. */
function columnsFor(count: number): number {
  if (count <= 5) return count
  return [4, 3, 5].find(columns => count % columns === 0) ?? [4, 3, 5].find(columns => count % columns > 1) ?? 5
}

/** Number cards: two in a row on a narrow strip, where the last of an odd number takes its whole row. */
export function StatStrip({ items, className = '' }: StatStripProps) {
  if (!items.length) return null
  return (
    <div className={`@container min-w-0 ${className}`.trim()}>
      <dl data-ds-kpi-strip="true" className={`grid grid-cols-2 gap-4 @max-[44rem]:[&>:last-child:nth-child(odd)]:col-span-2 ${COLUMNS[columnsFor(items.length) - 1]}`}>
        {items.map(item => (
          <div key={item.id} className="ds-card @container min-w-0 space-y-1">
            <dt className="flex flex-wrap items-center gap-2 text-[13px] leading-(--ds-lh-13) font-medium text-text-2">
              <span>{item.label}</span>
              {item.badge && <StatusBadge tone={item.badge.tone} label={item.badge.label} />}
            </dt>
            <dd className="space-y-2">
              <div className="flex items-center gap-4">
                <div className={`${item.sparkline?.length ? 'shrink-0' : 'min-w-0'} text-[20px] leading-(--ds-lh-20) @min-[9rem]:text-[26px] @min-[9rem]:leading-(--ds-lh-26) @min-[13rem]:text-[32px] @min-[13rem]:leading-(--ds-lh-32) font-bold text-text tabular-nums`} data-ds-metric="true">
                  {item.value}
                </div>
                {item.sparkline && item.sparkline.length > 0 && (
                  <Sparkline values={item.sparkline} label={item.label} className="min-w-0 grow" />
                )}
              </div>
              {item.helper != null && <div className="text-[13px] leading-(--ds-lh-13) text-muted">{item.helper}</div>}
            </dd>
          </div>
        ))}
      </dl>
    </div>
  )
}
