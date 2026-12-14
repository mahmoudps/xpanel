import { ChevronLeft, ChevronRight } from 'lucide-react'
import { useId } from 'react'
import { formatNumber } from '../lib/formatters.ts'
import { useI18n } from '../lib/i18n.tsx'
import { Button } from './Button.tsx'

export interface PaginationProps {
  readonly page: number
  readonly pageSize: number
  readonly total: number
  readonly onPageChange: (page: number) => void
  readonly onPageSizeChange?: (pageSize: number) => void
  readonly pageSizeOptions?: readonly number[]
}

export function Pagination({
  page,
  pageSize,
  total,
  onPageChange,
  onPageSizeChange,
  pageSizeOptions = [10, 25],
}: PaginationProps) {
  const { locale, t } = useI18n()
  const pageSizeId = useId()
  const safePageSize = Math.min(25, Math.max(1, pageSize))
  const totalPages = Math.max(1, Math.ceil(total / safePageSize))
  const clampedPage = Math.min(Math.max(1, page), totalPages)
  const from = total === 0 ? 0 : (clampedPage - 1) * safePageSize + 1
  const to = Math.min(total, clampedPage * safePageSize)

  return (
    <div className="flex flex-wrap items-center justify-between gap-4 px-4 py-3 border-t border-line bg-surface">
      <div className="text-[13px] leading-[20px] text-muted tabular-nums" role="status">
        {t('table.pageSummary', {
          from: formatNumber(from, locale),
          to: formatNumber(to, locale),
          total: formatNumber(total, locale),
        })}
      </div>

      <div className="flex flex-wrap items-center gap-3">
        {onPageSizeChange && (
          <div className="flex items-center gap-2">
            <label htmlFor={pageSizeId} className="text-[13px] leading-[20px] text-muted">
              {t('table.rowsPerPage')}
            </label>
            <select
              id={pageSizeId}
              value={safePageSize}
              onChange={(e) => onPageSizeChange(Math.min(25, Number(e.target.value)))}
              aria-label={t('table.rowsPerPage')}
              className="min-h-[44px] sm:min-h-[32px] rounded-control border border-line-strong bg-surface px-2 text-[13px] text-text tabular-nums"
            >
              {pageSizeOptions
                .filter(opt => opt <= 25)
                .map(opt => (
                  <option key={opt} value={opt}>
                    {formatNumber(opt, locale)}
                  </option>
                ))}
            </select>
          </div>
        )}

        <div className="flex items-center gap-2">
          <Button
            variant="secondary"
            size="sm"
            disabled={clampedPage <= 1}
            onClick={() => onPageChange(clampedPage - 1)}
            aria-label={`${t('common.back')} — ${t('table.previousPage')}`}
            leadingIcon={<ChevronLeft className="size-4 rtl:-scale-x-100" />}
          >
            {t('common.back')}
          </Button>
          <span className="text-[13px] leading-[20px] text-text-2 tabular-nums px-1">
            {t('table.pageOf', {
              page: formatNumber(clampedPage, locale),
              totalPages: formatNumber(totalPages, locale),
            })}
          </span>
          <Button
            variant="secondary"
            size="sm"
            disabled={clampedPage >= totalPages}
            onClick={() => onPageChange(clampedPage + 1)}
            aria-label={`${t('common.next')} — ${t('table.nextPage')}`}
            trailingIcon={<ChevronRight className="size-4 rtl:-scale-x-100" />}
          >
            {t('common.next')}
          </Button>
        </div>
      </div>
    </div>
  )
}
