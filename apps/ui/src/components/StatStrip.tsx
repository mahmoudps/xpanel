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

// The number of columns divides the number of cards at each width of the strip, so every row is full.
const COLUMNS: Readonly<Record<number, string>> = {
  2: 'grid-cols-2',
  3: '@min-[30rem]:grid-cols-3',
  4: 'grid-cols-2 @min-[44rem]:grid-cols-4',
  5: '@min-[44rem]:grid-cols-5',
  6: 'grid-cols-2 @min-[30rem]:grid-cols-3 @min-[72rem]:grid-cols-6',
  7: '@min-[72rem]:grid-cols-7',
  10: 'grid-cols-2 @min-[44rem]:grid-cols-5',
}
const columnsFor = (count: number) => COLUMNS[count] ?? COLUMNS[[4, 6, 3, 5, 2].find(columns => count % columns === 0) ?? 0] ?? ''

/**
 * Number cards of one structure, in full rows: the label with its badge, then the value with its note beside it and its
 * curve at the end. The cards of a row share the two lines, so none is blank below.
 */
export function StatStrip({ items, className = '' }: StatStripProps) {
  if (!items.length) return null
  return (
    <div className={`@container min-w-0 ${className}`.trim()}>
      <dl data-ds-kpi-strip="true" className={`-mb-2 grid gap-x-4 gap-y-2 ${columnsFor(items.length)}`.trim()}>
        {items.map(item => (
          <div key={item.id} className="ds-stat ds-card row-span-2 mb-2 grid min-w-0 grid-rows-subgrid content-start gap-y-2">
            <dt className="flex min-h-6 min-w-0 flex-wrap items-center gap-2 text-[13px] leading-(--ds-lh-13) font-medium text-text-2">
              <span>{item.label}</span>
              {item.badge && <StatusBadge tone={item.badge.tone} label={item.badge.label} />}
            </dt>
            <dd className="@container min-w-0">
              <div className="flex min-w-0 flex-col gap-1 @min-[10rem]:flex-row @min-[10rem]:items-baseline @min-[10rem]:gap-2">
                <div className={`text-[20px] leading-(--ds-lh-20) font-bold text-text tabular-nums ${item.helper == null ? 'min-w-0' : 'shrink-0 max-w-full'}`} data-ds-metric="true">
                  {item.value}
                </div>
                {item.helper != null && <div className="min-w-0 text-[13px] leading-(--ds-lh-13) text-muted">{item.helper}</div>}
                {item.sparkline && item.sparkline.length > 0 && (
                  <Sparkline values={item.sparkline} label={item.label} height={26} className="w-full max-w-28 @min-[10rem]:ms-auto @min-[10rem]:w-0 @min-[10rem]:grow @min-[10rem]:self-center" />
                )}
              </div>
            </dd>
          </div>
        ))}
      </dl>
    </div>
  )
}
