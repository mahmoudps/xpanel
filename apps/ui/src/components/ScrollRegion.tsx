import { useId, useRef, type ReactNode } from 'react'
import { formatNumber } from '../lib/formatters.ts'
import { useI18n } from '../lib/i18n.tsx'
import { SearchField } from './SearchField.tsx'

/** From this many items on a list gets a search field. */
const SEARCH_FROM = 10

export interface ScrollRegionProps {
  /** Names the region for screen readers: the title of its card. */
  readonly label: string
  /** The search: the page keeps the words, filters its items by them and says how many it shows now. */
  readonly count?: number
  readonly query?: string
  readonly onQuery?: (query: string) => void
  readonly children: ReactNode
}

/**
 * The records of a log, an activity list or another long list, straight in a `CardBody`. It is as long as its records
 * and scrolls from 640 pixels on, beside a neighbour in `Columns` from 280 on, and in a `held` card from the height of
 * that neighbour on. On a phone nothing scrolls inside a card: give a log its newest records and a link to the rest.
 */
export function ScrollRegion({ label, count = 0, query = '', onQuery, children }: ScrollRegionProps) {
  const { locale, t } = useI18n()
  const id = useId()
  const search = useRef<HTMLInputElement>(null)
  const region = <div id={id} className="ds-scroll" role="region" aria-label={label} tabIndex={0}>{children}</div>
  // A search in use stays removable when it leaves fewer items than the field needs.
  if (!onQuery || (count < SEARCH_FROM && !query)) return region

  const searching = query.trim() !== ''
  const shown = formatNumber(count, locale)
  return (
    <div className="ds-scroll-list">
      <div>
        <SearchField
          ref={search}
          value={query}
          onChange={onQuery}
          onClear={() => {
            onQuery('')
            search.current?.focus()
          }}
          placeholder={t('common.search')}
          label={`${t('common.search')} — ${label}`}
          controls={id}
        />
      </div>
      <p role="status" className={searching && count === 0 ? 'text-[14px] leading-(--ds-lh-14) text-text-2' : 'sr-only'}>
        {!searching ? '' : count === 0 ? t('states.noResultsTitle') : t('table.pageSummary', { from: formatNumber(1, locale), to: shown, total: shown })}
      </p>
      {(!searching || count > 0) && region}
    </div>
  )
}
