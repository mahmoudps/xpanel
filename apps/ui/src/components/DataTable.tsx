import { ArrowDown, ArrowUp, ArrowUpDown, Search, X } from 'lucide-react'
import { useEffect, useMemo, useState, type ReactNode } from 'react'
import { formatNumber } from '../lib/formatters.ts'
import { useI18n } from '../lib/i18n.tsx'
import { Button } from './Button.tsx'
import { EmptyState } from './EmptyState.tsx'
import { Pagination } from './Pagination.tsx'

export type SortDirection = 'asc' | 'desc'

export interface DataTableColumn<T> {
  readonly id: string
  readonly header: string
  readonly cell: (row: T) => ReactNode
  readonly sortValue?: (row: T) => string | number
  readonly align?: 'start' | 'end'
  readonly numeric?: boolean
  readonly mobileRole?: 'primary' | 'secondary' | 'metric' | 'actions'
  readonly className?: string
}

export interface DataTableBulkAction<T> {
  readonly id: string
  readonly label: string
  readonly variant?: 'secondary' | 'danger'
  readonly onAction: (selectedRows: readonly T[]) => void
}

export interface DataTableProps<T> {
  readonly rows: readonly T[]
  readonly columns: readonly DataTableColumn<T>[]
  readonly getRowId: (row: T) => string
  readonly getRowLabel?: (row: T) => string
  readonly selectable?: boolean
  /** Opt into selecting all local matches. A new filter scope or search clears the selection. */
  readonly matchingSelection?: { readonly scope: string; readonly label: string }
  readonly bulkActions?: readonly DataTableBulkAction<T>[]
  /** Controls shown in the bulk bar beside the actions, such as a value to apply to the selection. */
  readonly bulkContent?: (selectedRows: readonly T[], clearSelection: () => void) => ReactNode
  readonly searchable?: boolean
  readonly searchPlaceholder?: string
  readonly searchMatcher?: (row: T, query: string) => boolean
  readonly toolbarExtra?: ReactNode
  readonly pageSize?: number
  readonly scrollRegionLabel?: string
  readonly emptyTitle?: string
  readonly emptyDescription?: string
  readonly emptyAction?: ReactNode
  readonly className?: string
}

export function DataTable<T>({
  rows,
  columns,
  getRowId,
  getRowLabel,
  selectable = false,
  matchingSelection,
  bulkActions = [],
  bulkContent,
  searchable = true,
  searchPlaceholder,
  searchMatcher,
  toolbarExtra,
  pageSize: initialPageSize = 25,
  scrollRegionLabel,
  emptyTitle,
  emptyDescription,
  emptyAction,
  className = '',
}: DataTableProps<T>) {
  const { locale, t } = useI18n()
  const [query, setQuery] = useState('')
  const [sortCol, setSortCol] = useState<string | null>(null)
  const [sortDir, setSortDir] = useState<SortDirection>('asc')
  const [page, setPage] = useState(1)
  const [pageSize, setPageSize] = useState(() => Math.min(25, Math.max(1, initialPageSize)))
  const [selectedIds, setSelectedIds] = useState<ReadonlySet<string>>(() => new Set())

  const filtered = useMemo(() => {
    const q = query.trim().toLowerCase()
    if (!q) return rows
    if (searchMatcher) return rows.filter(row => searchMatcher(row, q))
    return rows.filter(row => getRowId(row).toLowerCase().includes(q) || (getRowLabel?.(row).toLowerCase().includes(q) ?? false))
  }, [rows, query, searchMatcher, getRowId, getRowLabel])

  const sorted = useMemo(() => {
    if (!sortCol) return filtered
    const col = columns.find(c => c.id === sortCol)
    if (!col?.sortValue) return filtered
    const getVal = col.sortValue
    return [...filtered].sort((a, b) => {
      const va = getVal(a)
      const vb = getVal(b)
      if (typeof va === 'number' && typeof vb === 'number') {
        return sortDir === 'asc' ? va - vb : vb - va
      }
      const cmp = String(va).localeCompare(String(vb), locale)
      return sortDir === 'asc' ? cmp : -cmp
    })
  }, [filtered, sortCol, sortDir, columns, locale])

  const totalPages = Math.max(1, Math.ceil(sorted.length / pageSize))
  const currentPage = Math.min(page, totalPages)
  const pagedRows = useMemo(() => {
    const start = (currentPage - 1) * pageSize
    return sorted.slice(start, start + pageSize)
  }, [sorted, currentPage, pageSize])

  const visibleRowIds = useMemo(() => pagedRows.map(getRowId), [pagedRows, getRowId])
  const allVisibleSelected = visibleRowIds.length > 0 && visibleRowIds.every(id => selectedIds.has(id))
  const someVisibleSelected = !allVisibleSelected && visibleRowIds.some(id => selectedIds.has(id))
  const selectionScope = matchingSelection?.scope
  const candidates = matchingSelection ? filtered : rows
  const rowIdSet = useMemo(() => new Set(candidates.map(getRowId)), [candidates, getRowId])
  const selectedRows = useMemo(() => candidates.filter(r => selectedIds.has(getRowId(r))), [candidates, selectedIds, getRowId])
  const canSelectMatches = selectable && selectedRows.length < candidates.length

  useEffect(() => {
    if (selectionScope === undefined) return
    setPage(1)
    setSelectedIds(prev => prev.size ? new Set() : prev)
  }, [selectionScope, query, selectable])

  useEffect(() => {
    setSelectedIds((prev) => {
      if (prev.size === 0) return prev
      let changed = false
      const next = new Set<string>()
      for (const id of prev) {
        if (rowIdSet.has(id)) next.add(id)
        else changed = true
      }
      return changed ? next : prev
    })
  }, [rowIdSet])

  const toggleSort = (colId: string) => {
    if (sortCol === colId) {
      setSortDir(prev => (prev === 'asc' ? 'desc' : 'asc'))
    } else {
      setSortCol(colId)
      setSortDir('asc')
    }
    setPage(1)
  }

  const toggleAllVisible = (checked: boolean) => {
    setSelectedIds((prev) => {
      const next = new Set(prev)
      for (const id of visibleRowIds) {
        if (checked) next.add(id)
        else next.delete(id)
      }
      return next
    })
  }

  const toggleOne = (id: string, checked: boolean) => {
    setSelectedIds((prev) => {
      const next = new Set(prev)
      if (checked) next.add(id)
      else next.delete(id)
      return next
    })
  }

  const hasToolbar = searchable || Boolean(toolbarExtra)

  return (
    <div className={`ds-table-card ${className}`.trim()}>
      {hasToolbar && (
        <div className="ds-table-toolbar">
          {searchable && (
            <div className="relative flex-1 min-w-[200px] max-w-sm">
              <Search
                className="pointer-events-none absolute inset-s-3 top-1/2 -translate-y-1/2 size-4 text-muted"
                aria-hidden="true"
              />
              <input
                type="search"
                value={query}
                onChange={(e) => {
                  setQuery(e.target.value)
                  setPage(1)
                }}
                placeholder={searchPlaceholder ?? t('table.searchPlaceholder')}
                aria-label={searchPlaceholder ?? t('table.searchPlaceholder')}
                className="ds-input ds-input--search"
              />
              {query && (
                <button
                  type="button"
                  onClick={() => {
                    setQuery('')
                    setPage(1)
                  }}
                  aria-label={t('common.clear')}
                  className="absolute inset-e-1 top-1/2 -translate-y-1/2 inline-flex items-center justify-center min-w-[44px] min-h-[44px] sm:min-w-[32px] sm:min-h-[32px] rounded-control text-muted hover:text-text cursor-pointer"
                >
                  <X className="size-3.5" aria-hidden="true" />
                </button>
              )}
            </div>
          )}
          {toolbarExtra && <div className="flex flex-wrap items-center gap-2">{toolbarExtra}</div>}
        </div>
      )}

      {selectedRows.length > 0 && (
        <div className="ds-bulk-bar" data-bulk-bar="true" role="region" aria-label={t('table.selectedCount', { count: formatNumber(selectedRows.length, locale) })}>
          <div className="flex items-center gap-3">
            <span role={matchingSelection ? 'status' : undefined} className="text-[13px] leading-[20px] font-semibold text-accent tabular-nums">
              {t('table.selectedCount', { count: formatNumber(selectedRows.length, locale) })}
            </span>
            <Button
              variant="ghost"
              size="sm"
              onClick={() => setSelectedIds(new Set())}
            >
              {t('table.clearSelection')}
            </Button>
          </div>
          {matchingSelection && filtered.length > 1 && (
            <Button
              size="sm"
              aria-disabled={!canSelectMatches}
              onClick={canSelectMatches ? () => setSelectedIds(rowIdSet) : undefined}
            >
              <span>{matchingSelection.label} (<bdi dir="ltr">{formatNumber(filtered.length, locale)}</bdi>)</span>
            </Button>
          )}
          {(bulkContent || bulkActions.length > 0) && (
            <div className="flex flex-wrap items-center gap-2">
              {bulkContent?.(selectedRows, () => setSelectedIds(new Set()))}
              {bulkActions.map(action => (
                <Button
                  key={action.id}
                  variant={action.variant ?? 'secondary'}
                  size="sm"
                  onClick={() => action.onAction(selectedRows)}
                >
                  {action.label}
                </Button>
              ))}
            </div>
          )}
        </div>
      )}

      <div
        role="region"
        tabIndex={0}
        aria-label={scrollRegionLabel ?? t('table.scrollRegionLabel')}
        className="ds-table-wrap"
      >
        <table className="ds-table">
          <thead>
            <tr>
              {selectable && (
                <th scope="col" className="w-12">
                  <label className="inline-flex items-center justify-center min-w-[44px] min-h-[44px] sm:min-w-[24px] sm:min-h-[24px] cursor-pointer">
                    <input
                      type="checkbox"
                      checked={allVisibleSelected}
                      ref={(el) => {
                        if (el) el.indeterminate = someVisibleSelected
                      }}
                      onChange={(e) => toggleAllVisible(e.target.checked)}
                      aria-label={t('table.selectAll')}
                      className="size-4 accent-accent cursor-pointer"
                    />
                  </label>
                </th>
              )}
              {columns.map((col) => {
                const isSorted = sortCol === col.id
                const ariaSort = isSorted ? (sortDir === 'asc' ? 'ascending' : 'descending') : undefined
                const alignClass = col.align === 'end' || col.numeric ? 'text-end' : 'text-start'
                return (
                  <th
                    key={col.id}
                    scope="col"
                    aria-sort={ariaSort}
                    className={`${alignClass} ${col.className ?? ''}`.trim()}
                  >
                    {col.sortValue ? (
                      <button
                        type="button"
                        onClick={() => toggleSort(col.id)}
                        aria-label={t('table.sortBy', { column: col.header })}
                        className="inline-flex items-center gap-1.5 font-semibold text-text-2 hover:text-text cursor-pointer"
                      >
                        <span>{col.header}</span>
                        {isSorted ? (
                          sortDir === 'asc' ? (
                            <ArrowUp className="size-3.5 text-accent" aria-hidden="true" />
                          ) : (
                            <ArrowDown className="size-3.5 text-accent" aria-hidden="true" />
                          )
                        ) : (
                          <ArrowUpDown className="size-3.5 text-muted" aria-hidden="true" />
                        )}
                      </button>
                    ) : (
                      col.header
                    )}
                  </th>
                )
              })}
            </tr>
          </thead>
          <tbody>
            {pagedRows.length === 0 ? (
              <tr>
                <td colSpan={columns.length + (selectable ? 1 : 0)}>
                  {query.trim() ? (
                    <EmptyState
                      title={t('states.noResultsTitle')}
                      description={t('states.noResultsBody', { query: query.trim() })}
                      action={
                        <Button
                          variant="secondary"
                          size="sm"
                          onClick={() => {
                            setQuery('')
                            setPage(1)
                          }}
                        >
                          {t('common.clearAll')}
                        </Button>
                      }
                    />
                  ) : (
                    <EmptyState
                      title={emptyTitle ?? t('states.emptyDefaultTitle')}
                      description={emptyDescription ?? t('states.emptyDefaultBody')}
                      action={emptyAction}
                    />
                  )}
                </td>
              </tr>
            ) : (
              pagedRows.map((row) => {
                const rowId = getRowId(row)
                const isSelected = selectedIds.has(rowId)
                const rowLabel = getRowLabel?.(row) ?? rowId
                return (
                  <tr key={rowId} data-selected={isSelected ? 'true' : undefined}>
                    {selectable && (
                      <td data-cell="select">
                        <label className="inline-flex items-center justify-center min-w-[44px] min-h-[44px] sm:min-w-[24px] sm:min-h-[24px] cursor-pointer">
                          <input
                            type="checkbox"
                            data-row-select="true"
                            checked={isSelected}
                            onChange={(e) => toggleOne(rowId, e.target.checked)}
                            aria-label={t('table.selectRow', { item: rowLabel })}
                            className="size-4 accent-accent cursor-pointer"
                          />
                        </label>
                      </td>
                    )}
                    {columns.map((col, idx) => {
                      const mobileRole = col.mobileRole ?? (idx === 0 ? 'primary' : idx === 1 ? 'secondary' : col.numeric ? 'metric' : undefined)
                      const alignClass = col.align === 'end' || col.numeric ? 'text-end' : 'text-start'
                      const numClass = col.numeric ? 'tabular-nums' : ''
                      return (
                        <td
                          key={col.id}
                          data-cell={mobileRole}
                          className={`${alignClass} ${numClass} ${col.className ?? ''}`.trim()}
                        >
                          {col.cell(row)}
                        </td>
                      )
                    })}
                  </tr>
                )
              })
            )}
          </tbody>
        </table>
      </div>

      <Pagination
        page={currentPage}
        pageSize={pageSize}
        total={sorted.length}
        onPageChange={setPage}
        onPageSizeChange={(nextSize) => {
          setPageSize(nextSize)
          setPage(1)
        }}
      />
    </div>
  )
}
