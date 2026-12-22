import { ChevronLeft, ChevronRight } from 'lucide-react'
import { useEffect, useId, useRef, useState, type MouseEvent } from 'react'
import { formatNumber } from '../lib/formatters.ts'
import { useI18n } from '../lib/i18n.tsx'
import { Button } from './Button.tsx'
import { IsolatedText } from './Bdi.tsx'

export interface PaginationProps {
  readonly controls?: string
  readonly page: number
  readonly pageSize: number
  readonly total: number
  readonly onPageChange: (page: number) => void
  readonly onPageSizeChange?: (pageSize: number) => void
  readonly pageSizeOptions?: readonly number[]
}

export function Pagination({
  controls,
  page,
  pageSize,
  total,
  onPageChange,
  onPageSizeChange,
  pageSizeOptions = [10, 25],
}: PaginationProps) {
  const { locale, t } = useI18n()
  const pageSizeId = useId()
  const rangeId = useId()
  const jump = useRef<HTMLInputElement>(null)
  const [draft, setDraft] = useState<string | null>(null)
  const safePageSize = Math.min(25, Math.max(1, pageSize))
  const totalPages = Math.max(1, Math.ceil(total / safePageSize))
  const clampedPage = Math.min(Math.max(1, page), totalPages)
  const from = total === 0 ? 0 : (clampedPage - 1) * safePageSize + 1
  const to = Math.min(total, clampedPage * safePageSize)
  const sizes = [...new Set([...pageSizeOptions, safePageSize])]
    .filter(size => Number.isInteger(size) && size > 0 && size <= 25)
    .sort((a, b) => a - b)
  const range = { from: formatNumber(from, locale), to: formatNumber(to, locale), total: formatNumber(total, locale) }
  const next = Number(draft)
  const valid = draft !== null && /^\d+$/.test(draft) && next >= 1 && next <= totalPages
  useEffect(() => setDraft(null), [clampedPage, totalPages, safePageSize])
  const goToPage = () => {
    setDraft(null)
    if (valid && next !== clampedPage) onPageChange(next)
  }
  const keepDraftFocus = (event: MouseEvent<HTMLButtonElement>) => {
    // A pointer click must not first commit another destination on blur. Tab
    // still commits the field before moving focus to the next control.
    if (document.activeElement === jump.current) event.preventDefault()
  }
  const step = (target: number) => {
    setDraft(null)
    // At either end the pressed button becomes disabled. Keep focus in the pager.
    if (target === 1 || target === totalPages) jump.current?.focus({ preventScroll: true })
    onPageChange(target)
  }

  return (
    <div className={total === 0 ? 'sr-only' : 'ds-table-paging flex flex-wrap items-center gap-x-4 gap-y-2 px-4 py-2 border-t border-line bg-surface'}>
      <div id={rangeId} className="text-[13px] leading-[var(--ds-lh-13)] text-text-2 tabular-nums" role="status" aria-atomic="true">
        <IsolatedText text={t('table.pageSummary', range)} tokens={[`${range.from}-${range.to}`, range.total]} />
      </div>

      {onPageSizeChange && sizes.length > 1 && sizes.some(size => size < total) && (
        <div className="flex items-center gap-2">
          <label htmlFor={pageSizeId} className="text-[13px] leading-[var(--ds-lh-13)] text-text-2">
            {t('table.rowsPerPage')}
          </label>
          <select
            id={pageSizeId}
            aria-controls={controls}
            value={safePageSize}
            onChange={(e) => onPageSizeChange(Math.min(25, Number(e.target.value)))}
            className="min-h-[44px] sm:min-h-[32px] rounded-control border border-line-strong bg-surface px-2 text-[13px] text-text tabular-nums"
          >
            {sizes.map(opt => (
              <option key={opt} value={opt}>
                {formatNumber(opt, locale)}
              </option>
            ))}
          </select>
        </div>
      )}
      {totalPages > 1 && (
        <div className="flex items-center gap-2 ms-auto min-w-0" role="group" aria-label={t('table.pageOf', { page: clampedPage, totalPages })}>
          <Button
            variant="secondary"
            size="sm"
            iconOnly
            disabled={clampedPage <= 1}
            onMouseDown={keepDraftFocus}
            aria-controls={controls}
            onClick={() => step(clampedPage - 1)}
            aria-label={`${t('common.back')} — ${t('table.previousPage')}`}
          >
            <ChevronLeft className="size-4 rtl:-scale-x-100" aria-hidden="true" />
          </Button>
          <div className="flex items-center gap-2 min-w-0 text-[13px] text-text-2 tabular-nums">
            <span aria-hidden="true">{t('table.page')}</span>
            <input
              ref={jump}
              type="number"
              inputMode="numeric"
              dir="ltr"
              min={1}
              max={totalPages}
              value={draft ?? clampedPage}
              aria-label={t('table.jumpToPage')}
              aria-controls={controls}
              aria-describedby={rangeId}
              aria-invalid={draft && !valid ? true : undefined}
              aria-valuetext={t('table.pageOf', { page: draft ?? clampedPage, totalPages })}
              onChange={e => setDraft(e.target.value)}
              onFocus={e => e.currentTarget.select()}
              onBlur={goToPage}
              onKeyDown={e => {
                if (e.key === 'Enter' || e.key === 'Escape') {
                  e.preventDefault()
                  e.stopPropagation()
                  if (e.key === 'Enter') goToPage()
                  else setDraft(null)
                }
              }}
              className="min-h-[44px] sm:min-h-[32px] min-w-11 w-16 rounded-control border border-line-strong aria-invalid:border-bad bg-surface px-2 text-center text-text tabular-nums"
            />
            <span aria-hidden="true" className="whitespace-nowrap">{t('table.ofPages', { totalPages: formatNumber(totalPages, locale) })}</span>
          </div>
          <Button
            variant="secondary"
            size="sm"
            iconOnly
            disabled={clampedPage >= totalPages}
            onMouseDown={keepDraftFocus}
            aria-controls={controls}
            onClick={() => step(clampedPage + 1)}
            aria-label={`${t('common.next')} — ${t('table.nextPage')}`}
          >
            <ChevronRight className="size-4 rtl:-scale-x-100" aria-hidden="true" />
          </Button>
        </div>
      )}
    </div>
  )
}
