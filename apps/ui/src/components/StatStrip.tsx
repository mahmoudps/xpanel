import { isValidElement, type ReactNode } from 'react'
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

/** Two in a row, and from here on the columns of a wide strip; five of them need more room for their labels than four. */
const UP_TO_FOUR = '@max-[44rem]:[&>:last-child:nth-child(odd)]:col-span-2'
const COLUMNS = [
  `${UP_TO_FOUR} @min-[44rem]:grid-cols-1`, `${UP_TO_FOUR} @min-[44rem]:grid-cols-2`, `${UP_TO_FOUR} @min-[44rem]:grid-cols-3`, `${UP_TO_FOUR} @min-[44rem]:grid-cols-4`,
  '@max-[60rem]:[&>:last-child:nth-child(odd)]:col-span-2 @min-[60rem]:grid-cols-5',
]

/** The words of a value, through the elements around them. */
function textOf(node: ReactNode): string {
  if (typeof node === 'string' || typeof node === 'number') return String(node)
  if (Array.isArray(node)) return node.map(textOf).join('')
  return isValidElement<{ readonly children?: ReactNode }>(node) ? textOf(node.props.children) : ''
}

/** A name, a state or a date, not a quantity. A short version such as "PHP 8.4" reads as a figure. */
function isWords(value: ReactNode): boolean {
  const text = textOf(value)
  return /^\P{N}*\d{4}-\d{2}-\d{2}/u.test(text) || (/^\P{N}*\p{L}/u.test(text) && !/^(?=.*\p{N}).{1,10}$/u.test(text))
}
const NUMBER_SIZE = '@min-[9rem]:text-[26px] @min-[9rem]:leading-(--ds-lh-26) @min-[13rem]:text-[32px] @min-[13rem]:leading-(--ds-lh-32)'

/** The columns of a wide strip: up to five cards share one row, and more never leave one card alone in a row. */
function columnsFor(count: number): number {
  if (count <= 5) return count
  return [4, 3, 5].find(columns => count % columns === 0) ?? [4, 3, 5].find(columns => count % columns > 1) ?? 5
}

/**
 * Number cards. The labels of a row share one line, so its numbers stand level; words are set smaller. A badge stands
 * beside its label, which wraps when both are too long for one line; in narrow cards it stands under the number. Two in
 * a row on a narrow strip, where the last of an odd number takes its whole row.
 */
export function StatStrip({ items, className = '' }: StatStripProps) {
  if (!items.length) return null
  return (
    <div className={`ds-stats min-w-0 ${className}`.trim()}>
      <dl data-ds-kpi-strip="true" className={`grid grid-cols-2 gap-4 ${COLUMNS[columnsFor(items.length) - 1]}`}>
        {items.map(item => (
          <div key={item.id} className="ds-card ds-stat">
            <dt className="flex min-h-7 items-center text-[13px] leading-(--ds-lh-13) font-medium text-text-2">{item.label}</dt>
            {item.badge && <dd className="ds-stat__badge"><StatusBadge tone={item.badge.tone} label={item.badge.label} /></dd>}
            <dd className="ds-stat__value @container">
              <div className="flex min-h-8 items-center gap-4 @min-[9rem]:min-h-(--ds-lh-26) @min-[13rem]:min-h-(--ds-lh-32)">
                <div className={`${item.sparkline?.length ? 'shrink-0' : 'min-w-0'} text-[20px] leading-(--ds-lh-20) font-bold text-text tabular-nums ${isWords(item.value) ? 'wrap-break-word' : NUMBER_SIZE}`} data-ds-metric="true">
                  {typeof item.value === 'string' ? <bdi>{item.value}</bdi> : item.value}
                </div>
                {item.sparkline && item.sparkline.length > 0 && (
                  <Sparkline values={item.sparkline} label={item.label} className="min-w-0 grow" />
                )}
              </div>
            </dd>
            {item.helper != null && <dd className="ds-stat__note text-[13px] leading-(--ds-lh-13) text-muted">{item.helper}</dd>}
          </div>
        ))}
      </dl>
    </div>
  )
}
