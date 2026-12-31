import { ArrowDown, ArrowUp, ArrowUpDown } from 'lucide-react'
import { useEffect, useId, useMemo, useRef, useState, type ReactNode } from 'react'
import { formatNumber } from '../lib/formatters.ts'
import { useI18n } from '../lib/i18n.tsx'
import { Bdi, IsolatedText } from './Bdi.tsx'
import { Button } from './Button.tsx'
import { EmptyState } from './EmptyState.tsx'
import { Pagination } from './Pagination.tsx'
import { SearchField } from './SearchField.tsx'

export type SortDirection = 'asc' | 'desc'

export type RowOffer = 'all' | 'alone' | 'never'

export interface DataTableColumn<T> {
  readonly id: string
  readonly header: string
  /** `query` is what the reader searches for, in lower case: a cell that folds a long list shows the match. */
  readonly cell: (row: T, query: string) => ReactNode
  readonly sortValue?: (row: T) => string | number
  readonly align?: 'start' | 'end'
  /** A number or a size: digits of one width, and the value with its unit on one line of the table. */
  readonly numeric?: boolean
  readonly mobileRole?: 'primary' | 'secondary' | 'metric' | 'detail' | 'actions'
  /**
   * Where the value stands on a phone, without its label: under the name, one line for all of them, or opposite the
   * name. One such column turns every row into these two lines; a column without a place follows with its label. A row
   * whose `cell` is null shows a dash, and nothing on a phone.
   */
  readonly phone?: 'under' | 'opposite'
  /** A bare count does not say what it counts: its label stands before it in the phone row. */
  readonly phoneLabel?: boolean
  readonly className?: string
}

/** The place of one action in the last column of a table: it stands at the same edge in every row. */
export interface RowAction<T> {
  readonly id: string
  /** The button of this row, or nothing. Actions that take turns, such as Start and Stop, share one place. */
  readonly action: (row: T) => ReactNode
  /** Not in the two lines of a phone row, where the name or the menu does the same. */
  readonly phone?: 'none'
}

export interface DataTableBulkAction<T> {
  readonly id: string
  readonly label: string
  readonly variant?: 'secondary' | 'danger'
  readonly onAction: (selectedRows: readonly T[]) => void
}

/** A list the server pages and searches: `rows` is the page it answered. */
export interface DataTableServerPage {
  readonly page: number
  readonly pageSize: number
  readonly total: number
  readonly query: string
  readonly onChange: (next: { readonly page: number; readonly pageSize: number; readonly query: string }) => void
}

export interface DataTableProps<T> {
  readonly rows: readonly T[]
  /** Present when the server pages the list. The columns then do not sort: only the server sees every row. */
  readonly serverPage?: DataTableServerPage
  readonly columns: readonly DataTableColumn<T>[]
  /** The main action first, then the others with a text, then the icons, and what removes the row last. */
  readonly rowActions?: readonly RowAction<T>[]
  readonly getRowId: (row: T) => string
  readonly getRowLabel?: (row: T) => string
  readonly selectable?: boolean
  /** Opt into selecting all local matches. A new filter scope or search clears the selection. */
  readonly matchingSelection?: { readonly scope: string; readonly label: string }
  /** For a form beside the table: the page keeps what was picked, and a search or a filter that hides a row leaves it picked. */
  readonly selection?: {
    readonly ids: ReadonlySet<string>
    readonly onChange: (ids: ReadonlySet<string>) => void
    /** How a row can be picked: with all the others, only by its own checkbox, or not at all. */
    readonly offer?: (row: T) => RowOffer
  }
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
  /** The button that makes the first record. Only a list that has one invites the reader to create it. */
  readonly emptyAction?: ReactNode
  readonly className?: string
  /** Beside shorter cards in `Columns`: it ends with them and scrolls inside, as a `Card held` does. */
  readonly held?: boolean
}

/** About eleven rows fit into the table's limit of 640px; up to three more are left to grow. */
const GROWS_TO = 14
/** How long typing pauses before the server is asked. */
const SEARCH_DELAY_MS = 300

export function DataTable<T>({
  rows,
  serverPage,
  columns,
  rowActions = [],
  getRowId,
  getRowLabel,
  selectable = false,
  matchingSelection,
  selection,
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
  held = false,
}: DataTableProps<T>) {
  const { locale, dir, t } = useI18n()
  const tableId = useId()
  const tableLabel = scrollRegionLabel || columns[0]?.header || t('table.scrollRegionLabel')
  const [query, setQuery] = useState(serverPage?.query ?? '')
  const [sortCol, setSortCol] = useState<string | null>(null)
  const [sortDir, setSortDir] = useState<SortDirection>('asc')
  const [page, setPage] = useState(1)
  const [pageSize, setPageSize] = useState(() => Math.min(25, Math.max(1, initialPageSize)))
  const [ownIds, setOwnIds] = useState<ReadonlySet<string>>(() => new Set())
  const kept = selection !== undefined
  const selectedIds = selection?.ids ?? ownIds
  const setSelectedIds = (change: (ids: ReadonlySet<string>) => ReadonlySet<string>) =>
    selection ? selection.onChange(change(selection.ids)) : setOwnIds(change)
  const search = useRef<HTMLInputElement>(null)
  const scroller = useRef<HTMLDivElement>(null)
  const anchor = useRef<string | null>(null)
  const sortable = serverPage ? [] : columns.filter(col => col.sortValue)
  const server = useRef(serverPage)
  server.current = serverPage
  const paged = serverPage !== undefined
  useEffect(() => {
    if (!paged) return
    const timer = window.setTimeout(() => {
      const asked = server.current
      if (asked && query.trim() !== asked.query) {
        asked.onChange({ page: 1, pageSize: asked.pageSize, query: query.trim() })
      }
    }, SEARCH_DELAY_MS)
    return () => window.clearTimeout(timer)
  }, [query, paged])
  const askedQuery = serverPage?.query
  useEffect(() => {
    // The page cleared or changed the search itself.
    if (askedQuery !== undefined) setQuery(prev => (prev.trim() === askedQuery ? prev : askedQuery))
  }, [askedQuery])
  // Quantities share the physical right edge in both languages. Text follows the reader.
  const alignment = (column: DataTableColumn<T>) =>
    (column.numeric ? dir === 'ltr' : column.align === 'end') ? 'text-end' : 'text-start'

  const filtered = useMemo(() => {
    const q = query.trim().toLowerCase()
    if (!q || paged) return rows
    if (searchMatcher) return rows.filter(row => searchMatcher(row, q))
    return rows.filter(row => getRowId(row).toLowerCase().includes(q) || (getRowLabel?.(row).toLowerCase().includes(q) ?? false))
  }, [rows, query, paged, searchMatcher, getRowId, getRowLabel])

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
    if (paged) return sorted
    const start = (currentPage - 1) * pageSize
    return sorted.slice(start, start + pageSize)
  }, [sorted, currentPage, pageSize, paged])

  const visibleRowIds = useMemo(() => pagedRows.map(getRowId), [pagedRows, getRowId])
  const selectionScope = matchingSelection?.scope
  const rowIdSet = useMemo(() => new Set(selectable ? filtered.map(getRowId) : []), [filtered, getRowId, selectable])
  const selectedRows = useMemo(() => selectable ? filtered.filter(r => selectedIds.has(getRowId(r))) : [], [filtered, selectedIds, getRowId, selectable])

  const offer = selection?.offer
  const matchIds = useMemo(() => offer ? new Set(filtered.filter(row => offer(row) === 'all').map(getRowId)) : rowIdSet, [filtered, getRowId, offer, rowIdSet])
  const visibleMatchIds = visibleRowIds.filter(id => matchIds.has(id))
  const allVisibleSelected = visibleMatchIds.length > 0 && visibleMatchIds.every(id => selectedIds.has(id))
  const someVisibleSelected = !allVisibleSelected && visibleRowIds.some(id => selectedIds.has(id))
  const canSelectMatches = [...matchIds].some(id => !selectedIds.has(id))
  const selectedCount = kept ? selectedIds.size : selectedRows.length
  const count = formatNumber(selectedCount, locale)
  const selectionLabel = t('table.selectedCount', { count })

  // If a refresh removes the last page, do not jump back when new rows arrive.
  useEffect(() => {
    if (page !== currentPage) setPage(currentPage)
  }, [page, currentPage])

  useEffect(() => {
    if (selectionScope === undefined) return
    setPage(1)
    if (!kept) setOwnIds(prev => prev.size ? new Set() : prev)
  }, [selectionScope, query, selectable, kept])

  useEffect(() => {
    anchor.current = null
    if (scroller.current) scroller.current.scrollTop = 0
  }, [currentPage, serverPage?.page, pageSize, sortCol, sortDir, query, selectionScope, selectable])

  // A table wider than its card keeps the actions of its rows in sight: each place stands before the ones after it.
  useEffect(() => {
    const wrap = scroller.current
    if (!wrap || typeof ResizeObserver === 'undefined') return
    const place = () => {
      let after = 0
      for (const [at, cell] of [...(wrap.querySelector('tbody .ds-row-actions')?.children ?? [])].reverse().entries()) {
        wrap.style.setProperty(`--ds-after-${at}`, `${after}px`)
        after += cell.getBoundingClientRect().width
      }
      wrap.style.setProperty('--ds-actions', `${after}px`)
      wrap.toggleAttribute('data-wide', wrap.scrollWidth > wrap.clientWidth + 1)
    }
    const observer = new ResizeObserver(place)
    for (const box of [wrap, ...wrap.children]) observer.observe(box)
    return () => observer.disconnect()
  }, [pagedRows, rowActions.length])

  useEffect(() => {
    setOwnIds((prev) => {
      if (prev.size === 0) return prev
      if (!selectable) return new Set()
      let changed = false
      const next = new Set<string>()
      for (const id of prev) {
        if (rowIdSet.has(id)) next.add(id)
        else changed = true
      }
      return changed ? next : prev
    })
  }, [rowIdSet, selectable])

  const clearSelection = () => {
    anchor.current = null
    setSelectedIds(() => new Set())
  }

  const changeQuery = (value: string) => {
    setQuery(value)
    setPage(1)
    if (!kept) clearSelection()
  }

  const clearSearch = () => {
    changeQuery('')
    if (searchable) search.current?.focus()
    else scroller.current?.focus()
  }

  const toggleSort = (colId: string) => {
    if (sortCol === colId) {
      setSortDir(prev => (prev === 'asc' ? 'desc' : 'asc'))
    } else {
      setSortCol(colId)
      setSortDir('asc')
    }
    setPage(1)
  }

  const toggleRows = (ids: readonly string[], checked: boolean) => {
    setSelectedIds((prev) => {
      const next = new Set(prev)
      for (const id of ids) {
        if (checked) next.add(id)
        else next.delete(id)
      }
      return next
    })
  }

  const toggleOne = (id: string, checked: boolean, range: boolean) => {
    const start = range && anchor.current !== null ? visibleRowIds.indexOf(anchor.current) : -1
    const end = visibleRowIds.indexOf(id)
    anchor.current = id
    const between = start < 0 ? [id] : visibleRowIds.slice(Math.min(start, end), Math.max(start, end) + 1)
    toggleRows(checked ? between.filter(other => other === id || matchIds.has(other)) : between, checked)
  }

  const pageCheckbox = (
    <label className="ds-table-check">
      <input
        type="checkbox"
        checked={allVisibleSelected}
        disabled={!visibleMatchIds.length}
        ref={el => { if (el) el.indeterminate = someVisibleSelected }}
        onChange={e => {
          anchor.current = null
          toggleRows(e.target.checked ? visibleMatchIds : visibleRowIds, e.target.checked)
        }}
        aria-label={t('table.selectAll')}
        aria-controls={tableId}
        className="size-4 accent-accent cursor-pointer disabled:cursor-not-allowed"
      />
    </label>
  )

  // Some pages hide search below a row threshold. A live refresh must leave any active filter removable.
  const showSearch = searchable || query.length > 0
  const inLines = columns.some(col => col.phone)
  const hasToolbar = showSearch || Boolean(toolbarExtra)

  const card = (
    <div className={`ds-table-card ${className}`.trim()}>
      {hasToolbar && (
        <div className="ds-table-toolbar ds-table-filters">
          {showSearch && (
            <SearchField
              ref={search}
              value={query}
              onChange={changeQuery}
              onClear={clearSearch}
              placeholder={searchPlaceholder ?? t('table.searchPlaceholder')}
              controls={tableId}
            />
          )}
          {toolbarExtra && <div className="flex flex-wrap items-center gap-2 min-w-0 max-w-full">{toolbarExtra}</div>}
        </div>
      )}

      {(selectable || sortable.length > 0) && (
        <div className="ds-table-phone">
          {selectable && pageCheckbox}
          {sortable.length > 0 ? (
            <>
              <select
                className="ds-input min-w-0"
                aria-label={t('table.sortColumn')}
                aria-controls={tableId}
                value={sortCol ?? ''}
                onChange={e => {
                  setSortCol(e.target.value || null)
                  setSortDir('asc')
                  setPage(1)
                }}
              >
                <option value="">{t('table.sortColumn')}</option>
                {sortable.map(col => <option key={col.id} value={col.id}>{col.header}</option>)}
              </select>
              <Button
                iconOnly
                disabled={!sortCol}
                aria-controls={tableId}
                aria-label={sortDir === 'asc' ? t('table.descending') : t('table.ascending')}
                onClick={() => sortCol && toggleSort(sortCol)}
              >
                {sortDir === 'asc' ? <ArrowUp className="size-4" aria-hidden="true" /> : <ArrowDown className="size-4" aria-hidden="true" />}
              </Button>
            </>
          ) : <span>{t('table.selectAll')}</span>}
        </div>
      )}

      {selectedCount > 0 && (
        <div className="ds-bulk-bar" data-bulk-bar="true" role="region" aria-label={selectionLabel}>
          <div className="flex flex-wrap items-center gap-2">
            <span className="text-[13px] leading-[var(--ds-lh-13)] font-semibold text-accent tabular-nums">
              <IsolatedText text={selectionLabel} tokens={[count]} />
            </span>
            <Button
              variant="ghost"
              size="sm"
              onClick={() => {
                clearSelection()
                scroller.current?.focus()
              }}
            >
              {t('table.clearSelection')}
            </Button>
          </div>
          {matchingSelection && filtered.length > 1 && (
            <Button
              size="sm"
              aria-disabled={!canSelectMatches}
              onClick={canSelectMatches ? () => {
                anchor.current = null
                setSelectedIds(prev => new Set([...prev, ...matchIds]))
              } : undefined}
            >
              <span>{matchingSelection.label} (<Bdi>{formatNumber(matchIds.size, locale)}</Bdi>)</span>
            </Button>
          )}
          {(bulkContent || bulkActions.length > 0) && (
            <div className="flex flex-wrap items-center gap-2">
              {bulkContent?.(selectedRows, clearSelection)}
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

      {selectable && (
        <span role="status" aria-atomic="true" className="sr-only">
          {selectedCount ? selectionLabel : ''}
        </span>
      )}
      <div
        ref={scroller}
        role="region"
        tabIndex={0}
        aria-label={scrollRegionLabel ?? `${t('table.scrollRegionLabel')} — ${tableLabel}`}
        className="ds-table-wrap"
        data-grows={pagedRows.length <= GROWS_TO || undefined}
      >
        <table id={tableId} aria-label={tableLabel} className="ds-table ds-table-records" data-phone={inLines ? 'lines' : undefined}>
          <thead>
            <tr>
              {selectable && (
                <th scope="col" className="w-12">
                  {pageCheckbox}
                </th>
              )}
              {columns.map((col) => {
                const isSorted = sortCol === col.id
                const ariaSort = isSorted ? (sortDir === 'asc' ? 'ascending' : 'descending') : undefined
                const alignClass = alignment(col)
                return (
                  <th
                    key={col.id}
                    scope="col"
                    aria-sort={ariaSort}
                    className={`${alignClass} ${col.className ?? ''}`.trim()}
                  >
                    {sortable.includes(col) ? (
                      <button
                        type="button"
                        onClick={() => toggleSort(col.id)}
                        aria-label={t('table.sortBy', { column: col.header })}
                        className={`inline-flex items-center min-h-6 gap-2 font-semibold cursor-pointer ${isSorted ? 'text-accent' : 'text-text-2 hover:text-text'}`}
                      >
                        <span className={alignClass === 'text-end' ? 'order-last' : undefined}>{col.header}</span>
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
              {rowActions.length > 0 && <th scope="col" data-cell="actions" colSpan={rowActions.length}>{t('common.actions')}</th>}
            </tr>
          </thead>
          <tbody>
            {pagedRows.length === 0 ? (
              <tr>
                <td colSpan={columns.length + rowActions.length + (selectable ? 1 : 0)}>
                  {query.trim() ? (
                    <EmptyState
                      title={t('states.noResultsTitle')}
                      description={t('states.noResultsBody', { query: query.trim() })}
                      action={
                        <Button
                          variant="secondary"
                          size="sm"
                          onClick={clearSearch}
                        >
                          {t('common.clearAll')}
                        </Button>
                      }
                    />
                  ) : (
                    <EmptyState
                      title={emptyTitle ?? t('states.emptyDefaultTitle')}
                      description={emptyDescription ?? (emptyAction ? t('states.emptyDefaultBody') : undefined)}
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
                        <label className="ds-table-check">
                          <input
                            type="checkbox"
                            data-row-select="true"
                            checked={isSelected}
                            disabled={!isSelected && offer?.(row) === 'never'}
                            onChange={e => toggleOne(rowId, e.target.checked, e.nativeEvent instanceof MouseEvent && e.nativeEvent.shiftKey)}
                            aria-label={t('table.selectRow', { item: rowLabel })}
                            className="size-4 accent-accent cursor-pointer disabled:cursor-not-allowed"
                          />
                        </label>
                      </td>
                    )}
                    {columns.map((col, idx) => {
                      const mobileRole = col.mobileRole ?? (idx === 0 ? 'primary' : col.numeric ? 'metric' : idx === 1 ? 'secondary' : 'detail')
                      const alignClass = alignment(col)
                      const numClass = col.numeric ? 'tabular-nums sm:whitespace-nowrap' : ''
                      const value = col.cell(row, query.trim().toLowerCase())
                      const none = col.phone !== undefined && !value && value !== 0
                      const content = none ? <span className="text-muted">—</span> : value
                      return (
                        <td
                          key={col.id}
                          data-cell={mobileRole}
                          data-phone={none ? 'none' : col.phone}
                          data-phone-label={col.phoneLabel}
                          className={`${alignClass} ${numClass} ${col.className ?? ''}`.trim()}
                        >
                          {mobileRole !== 'primary' && mobileRole !== 'actions' && (
                            <span className="ds-table-field">{col.header}</span>
                          )}
                          {col.numeric && (typeof content === 'string' || typeof content === 'number')
                            ? <Bdi>{content}</Bdi> : content}
                        </td>
                      )
                    })}
                    {rowActions.length > 0 && (
                      <td data-cell="actions" data-phone={inLines && rowActions.filter(place => !place.phone).length <= 2 ? 'opposite' : undefined} colSpan={rowActions.length} className="ds-row-actions">
                        {rowActions.map(place => <div key={place.id} data-action={place.id} data-phone={place.phone}>{place.action(row)}</div>)}
                      </td>
                    )}
                  </tr>
                )
              })
            )}
          </tbody>
        </table>
      </div>

      <Pagination
        controls={tableId}
        page={serverPage?.page ?? currentPage}
        pageSize={serverPage?.pageSize ?? pageSize}
        total={serverPage?.total ?? sorted.length}
        pageSizeOptions={[initialPageSize, 10, 25]}
        onPageChange={next => (serverPage ? serverPage.onChange({ ...serverPage, page: next }) : setPage(next))}
        onPageSizeChange={(nextSize) => {
          if (serverPage) {
            serverPage.onChange({ ...serverPage, page: 1, pageSize: nextSize })
            return
          }
          setPageSize(nextSize)
          setPage(1)
        }}
      />
    </div>
  )
  return held ? <div className="ds-held">{card}</div> : card
}
