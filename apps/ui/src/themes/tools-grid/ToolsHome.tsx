import { ChevronDown, ChevronsDownUp, ChevronsUpDown, Search, X } from 'lucide-react'
import { useCallback, useEffect, useId, useLayoutEffect, useMemo, useRef, useState, type ReactNode } from 'react'
import { Link, useLocation } from 'react-router'
import { useNarrowLayout } from '../../components/NavigationDrawer.tsx'
import { useAuth } from '../../lib/auth-context.tsx'
import { useI18n } from '../../lib/i18n.tsx'
import { columnCount, filterToolGroups, initialClosedGroups, packColumns, useMotionAfterFirstPaint, useToolGroups, type ResolvedGroup } from './tools.ts'

const COLLAPSED_STORAGE_PREFIX = 'xpanel_tools_grid_collapsed:'

// Keep in step with tools-grid.css: list columns are at least 280px wide, tile columns hold two
// 200px tiles, both with a 16px gap.
const LIST_COLUMN_MIN = 280
const TILE_COLUMN_MIN = 440
// The information panels sit at the top of the last column and are packed around like a group.
const ASIDE_PACK_ID = ':aside'
const GROUP_GAP = 16
// Before a group is measured: heading row plus one 44px row per open tool.
const GROUP_HEAD_ESTIMATE = 56
const TOOL_ROW_ESTIMATE = 44

// Packs the groups into columns by their measured heights, before paint, so no column ends far
// above another. Without a minimum width (tiles with no information panels) there is one column.
function usePackedColumns(groups: readonly ResolvedGroup[], isOpen: (group: ResolvedGroup) => boolean, minWidth: number | null) {
  const enabled = minWidth !== null
  const containerRef = useRef<HTMLDivElement>(null)
  const [width, setWidth] = useState(0)
  const [heights, setHeights] = useState<ReadonlyMap<string, number>>(() => new Map())

  // Runs after every render: moved groups remount and need observing again. The state setters
  // bail out when nothing changed, and a group's height does not depend on its column.
  useLayoutEffect(() => {
    const container = containerRef.current
    if (!enabled || !container) return
    const measure = () => {
      setWidth(container.clientWidth)
      setHeights((prev) => {
        let next: Map<string, number> | null = null
        for (const node of container.querySelectorAll<HTMLElement>('[data-pack-id]')) {
          const id = node.dataset.packId ?? ''
          if (prev.get(id) !== node.offsetHeight) {
            next ??= new Map(prev)
            next.set(id, node.offsetHeight)
          }
        }
        return next ?? prev
      })
    }
    measure()
    const observer = new ResizeObserver(measure)
    observer.observe(container)
    for (const node of container.querySelectorAll('[data-pack-id]')) observer.observe(node)
    return () => observer.disconnect()
  })

  const columns = useMemo(() => {
    if (!enabled) return [groups]
    const estimate = (group: ResolvedGroup) => GROUP_HEAD_ESTIMATE + (isOpen(group) ? TOOL_ROW_ESTIMATE * group.tools.length : 0)
    const sizes = groups.map(group => heights.get(group.id) ?? estimate(group))
    return packColumns(groups, sizes, columnCount(width, minWidth, GROUP_GAP), GROUP_GAP, heights.get(ASIDE_PACK_ID) ?? 0)
  }, [enabled, minWidth, groups, heights, width, isOpen])

  return { containerRef, columns }
}

function readCollapsed(key: string): ReadonlySet<string> | null {
  try {
    const raw = window.localStorage.getItem(key)
    const parsed: unknown = raw ? JSON.parse(raw) : null
    return Array.isArray(parsed) && parsed.every(v => typeof v === 'string') ? new Set<string>(parsed) : null
  } catch {
    return null
  }
}

function writeCollapsed(key: string, ids: ReadonlySet<string>): void {
  try {
    window.localStorage.setItem(key, JSON.stringify([...ids]))
  } catch {
    // Storage can be unavailable; the choice still works for the current page.
  }
}

function isEditableTarget(target: EventTarget | null): boolean {
  return target instanceof HTMLElement
    && (target.isContentEditable || ['INPUT', 'TEXTAREA', 'SELECT'].includes(target.tagName))
}

export interface ToolsHomeProps {
  readonly title: string
  // The information panels: on top of the last column, or under the tools when one column fits.
  readonly aside?: ReactNode
  // What the administrator keeps at hand, above the tools.
  readonly lead?: ReactNode
  // `tiles` shows an icon per tool; `list` is the server panel's dense link list.
  readonly layout?: 'tiles' | 'list'
}

// Search-first tools home: one search field over collapsible tool groups.
export function ToolsHome({ title, aside, lead, layout = 'tiles' }: ToolsHomeProps) {
  const { t, ensureCatalog } = useI18n()
  const { surface } = useAuth()
  const { hash, key } = useLocation()
  const groups = useToolGroups()
  const searchId = useId()
  const searchRef = useRef<HTMLInputElement>(null)
  const mobile = useNarrowLayout()
  const baseKey = `${COLLAPSED_STORAGE_PREFIX}${surface}`
  const storageKey = mobile ? `${baseKey}:mobile` : baseKey
  const [query, setQuery] = useState('')
  const [choices, setChoices] = useState<ReadonlyMap<string, ReadonlySet<string>>>(() => new Map())
  const collapsed = useMemo(() => initialClosedGroups(groups, mobile,
    choices.get(storageKey) ?? readCollapsed(storageKey)), [groups, mobile, choices, storageKey])
  const expand = groups.some(group => collapsed.has(group.id))
  const save = useCallback((next: ReadonlySet<string>) => {
    writeCollapsed(storageKey, next)
    setChoices(prev => new Map(prev).set(storageKey, next))
  }, [storageKey])
  const searching = query.trim().length > 0
  const motion = useMotionAfterFirstPaint()
  // A search also matches the Arabic names, so their catalog loads with the first search.
  useEffect(() => { if (searching) ensureCatalog('ar') }, [searching, ensureCatalog])

  const visible = useMemo(() => filterToolGroups(groups, query), [groups, query])
  const isOpen = useCallback((group: ResolvedGroup) => searching || !collapsed.has(group.id), [searching, collapsed])
  const { containerRef, columns } = usePackedColumns(visible, isOpen,
    layout === 'list' ? LIST_COLUMN_MIN : aside ? TILE_COLUMN_MIN : null)
  const asideInColumns = Boolean(aside) && columns.length > 1 && visible.length > 0
  const asideBlock = aside ? <div className="tg-home__aside" data-pack-id={ASIDE_PACK_ID}>{aside}</div> : null
  // A toggled group can move to another column and remount; its heading button gets focus back.
  const focusedToggle = useRef<{ readonly id: string, readonly node: HTMLElement } | null>(null)
  useLayoutEffect(() => {
    const focused = focusedToggle.current
    if (!focused || focused.node.isConnected) return
    const node = document.getElementById(focused.id)
    focusedToggle.current = node ? { id: focused.id, node } : null
    node?.focus({ preventScroll: true })
  })
  const matchCount = useMemo(() => visible.reduce((sum, group) => sum + group.tools.length, 0), [visible])

  // `/` jumps to the tool search from anywhere on the home that is not a field.
  useEffect(() => {
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key !== '/' || event.ctrlKey || event.metaKey || event.altKey || event.isComposing || isEditableTarget(event.target)
        || document.querySelector('[role="dialog"], [role="alertdialog"]')) return
      event.preventDefault()
      searchRef.current?.focus()
    }
    window.addEventListener('keydown', onKeyDown)
    return () => window.removeEventListener('keydown', onKeyDown)
  }, [])

  // A rail link (`#<group>`) opens its group and moves focus to its heading.
  useEffect(() => {
    const id = hash.slice(1)
    if (!id || !groups.some(group => group.id === id)) return
    setQuery('')
    const current = choices.get(storageKey) ?? readCollapsed(storageKey)
    const closed = initialClosedGroups(groups, mobile, current)
    if (closed.has(id)) {
      const next = new Set(closed)
      next.delete(id)
      save(next)
    }
    const frame = window.requestAnimationFrame(() => {
      const toggle = document.getElementById(`tg-group-${id}-head`)
      toggle?.scrollIntoView({ block: 'start' })
      toggle?.focus({ preventScroll: true })
    })
    return () => window.cancelAnimationFrame(frame)
  }, [hash, key, groups, storageKey, mobile, save])

  const toggleGroup = (id: string) => {
    const next = new Set(collapsed)
    if (next.has(id)) next.delete(id)
    else next.add(id)
    save(next)
  }

  const clear = () => {
    setQuery('')
    searchRef.current?.focus()
  }

  return (
    <div className="tg-home">
      <div className="tg-home__layout">
        <div className="tg-home__tools">
          <div className="tg-home__head">
            <div className="tg-home__heading">
              <h1 className="tg-home__title">{title}</h1>
              <span className="tg-home__count" role="status">
                {searching ? t('toolsGrid.matchCount', { count: matchCount }) : (
                  <>
                    <bdi dir="ltr" className="tg-home__total" aria-hidden="true">{matchCount}</bdi>
                    <span className="tg-visually-hidden">{t('toolsGrid.toolsCount', { count: matchCount })}</span>
                  </>
                )}
              </span>
            </div>
            <div role="search" className="tg-search">
              <label htmlFor={searchId} className="tg-visually-hidden">{t('toolsGrid.searchTools')}</label>
              <Search className="tg-search__icon" aria-hidden="true" />
              <input
                ref={searchRef}
                id={searchId}
                type="search"
                className="tg-search__input"
                placeholder={t('toolsGrid.searchPlaceholder')}
                value={query}
                onChange={event => setQuery(event.target.value)}
                autoComplete="off"
                onKeyDown={event => {
                  if (event.nativeEvent.isComposing) return
                  if (event.key === 'Escape' && query) {
                    event.preventDefault()
                    clear()
                  } else if (event.key === 'ArrowDown' && searching) {
                    const first = containerRef.current?.querySelector<HTMLAnchorElement>('.tg-tool')
                    if (first) {
                      event.preventDefault()
                      first.focus()
                    }
                  }
                }}
                aria-keyshortcuts="/"
              />
              {query && (
                <button type="button" className="tg-search__clear" aria-label={t('toolsGrid.clearSearch')} onClick={clear}>
                  <X aria-hidden="true" />
                </button>
              )}
            </div>
            {!searching && groups.length > 1 && (
              <button
                type="button"
                className="tg-home__sections"
                onClick={() => save(new Set(expand ? [] : groups.map(group => group.id)))}
              >
                {expand ? <ChevronsUpDown aria-hidden="true" /> : <ChevronsDownUp aria-hidden="true" />}
                {t(expand ? 'toolsGrid.expandAll' : 'toolsGrid.collapseAll')}
              </button>
            )}
          </div>

          {lead && !searching ? <div className="tg-home__lead">{lead}</div> : null}

          {visible.length === 0 ? (
            <p className="tg-empty">{t('toolsGrid.noMatches', { query: query.trim() })}</p>
          ) : (
            <div ref={containerRef} className="tg-groups" data-layout={layout} data-motion={motion}>
              {columns.map((column, index) => (
                <div key={index} className="tg-groups__column">
                  {asideInColumns && index === columns.length - 1 ? asideBlock : null}
                  {column.map((group) => {
                    const open = isOpen(group)
                    const panelId = `tg-group-${group.id}`
                    const GroupIcon = group.icon
                    return (
                      <section key={group.id} className="tg-group" data-pack-id={group.id} aria-labelledby={`${panelId}-head`}>
                        <h2 className="tg-group__heading">
                          <button
                            type="button"
                            id={`${panelId}-head`}
                            className="tg-group__toggle"
                            aria-expanded={open}
                            aria-controls={panelId}
                            disabled={searching}
                            onClick={() => toggleGroup(group.id)}
                            onFocus={(event) => {
                              focusedToggle.current = { id: event.currentTarget.id, node: event.currentTarget }
                            }}
                            onBlur={(event) => {
                              // A real blur leaves the button in the page; a remount disconnects it first.
                              const node = event.currentTarget
                              queueMicrotask(() => {
                                if (node.isConnected && focusedToggle.current?.node === node) focusedToggle.current = null
                              })
                            }}
                          >
                            {GroupIcon ? <GroupIcon className="tg-group__icon" aria-hidden="true" /> : null}
                            <span className="tg-group__label">{group.label}</span>
                            <span className="tg-group__count" aria-hidden="true">{group.tools.length}</span>
                            <span className="tg-visually-hidden">{t('toolsGrid.toolsCount', { count: group.tools.length })}</span>
                            {!searching && <ChevronDown className="tg-group__chevron" aria-hidden="true" />}
                          </button>
                        </h2>
                        <ul id={panelId} className="tg-group__tools" hidden={!open}>
                          {group.tools.map((tool) => {
                            const ToolIcon = tool.icon
                            return (
                              <li key={tool.id}>
                                <Link to={tool.route} className="tg-tool">
                                  {layout === 'tiles' ? (
                                    <span className="tg-tool__icon" aria-hidden="true">
                                      {ToolIcon ? <ToolIcon /> : null}
                                    </span>
                                  ) : null}
                                  <span className="tg-tool__label">{tool.label}</span>
                                </Link>
                              </li>
                            )
                          })}
                        </ul>
                      </section>
                    )
                  })}
                </div>
              ))}
            </div>
          )}
        </div>

        {asideInColumns ? null : asideBlock}
      </div>
    </div>
  )
}
