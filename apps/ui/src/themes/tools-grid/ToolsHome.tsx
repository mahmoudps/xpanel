import { ChevronDown, Search } from 'lucide-react'
import { useCallback, useEffect, useId, useLayoutEffect, useMemo, useRef, useState, type ReactNode } from 'react'
import { Link, useLocation } from 'react-router'
import { useAuth } from '../../lib/auth-context.tsx'
import { useI18n } from '../../lib/i18n.tsx'
import { columnCount, filterToolGroups, packColumns, useMotionAfterFirstPaint, useToolGroups, type ResolvedGroup } from './tools.ts'

const COLLAPSED_STORAGE_PREFIX = 'xpanel_tools_grid_collapsed:'

// Keep in step with tools-grid.css: list columns are at least 280px wide with a 16px gap.
const LIST_COLUMN_MIN = 280
const GROUP_GAP = 16
// Before a group is measured: heading row plus one 44px row per open tool.
const GROUP_HEAD_ESTIMATE = 56
const TOOL_ROW_ESTIMATE = 44

// Packs the list layout's groups into columns by their measured heights, before paint.
function usePackedColumns(groups: readonly ResolvedGroup[], isOpen: (group: ResolvedGroup) => boolean, enabled: boolean) {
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
    return packColumns(groups, sizes, columnCount(width, LIST_COLUMN_MIN, GROUP_GAP), GROUP_GAP)
  }, [enabled, groups, heights, width, isOpen])

  return { containerRef, columns }
}

function readCollapsed(key: string): ReadonlySet<string> {
  try {
    const raw = window.localStorage.getItem(key)
    const parsed: unknown = raw ? JSON.parse(raw) : []
    return new Set(Array.isArray(parsed) ? parsed.filter((v): v is string => typeof v === 'string') : [])
  } catch {
    return new Set()
  }
}

function writeCollapsed(key: string, ids: ReadonlySet<string>): void {
  try {
    window.localStorage.setItem(key, JSON.stringify([...ids]))
  } catch {
    // Storage can be unavailable; the groups then open fully on the next visit.
  }
}

function isEditableTarget(target: EventTarget | null): boolean {
  return target instanceof HTMLElement
    && (target.isContentEditable || ['INPUT', 'TEXTAREA', 'SELECT'].includes(target.tagName))
}

export interface ToolsHomeProps {
  readonly title: string
  // The right-hand information column; it stacks under the tools on narrow screens.
  readonly aside?: ReactNode
  // `tiles` shows an icon per tool; `list` is the server panel's dense link list.
  readonly layout?: 'tiles' | 'list'
}

// Search-first tools home: one search field over collapsible tool groups.
export function ToolsHome({ title, aside, layout = 'tiles' }: ToolsHomeProps) {
  const { t } = useI18n()
  const { surface } = useAuth()
  const { hash } = useLocation()
  const groups = useToolGroups()
  const searchId = useId()
  const searchRef = useRef<HTMLInputElement>(null)
  const storageKey = `${COLLAPSED_STORAGE_PREFIX}${surface}`
  const [query, setQuery] = useState('')
  const [collapsed, setCollapsed] = useState<ReadonlySet<string>>(() => readCollapsed(storageKey))
  const searching = query.trim().length > 0
  const motion = useMotionAfterFirstPaint()

  const visible = useMemo(() => filterToolGroups(groups, query), [groups, query])
  const isOpen = useCallback((group: ResolvedGroup) => searching || !collapsed.has(group.id), [searching, collapsed])
  const { containerRef, columns } = usePackedColumns(visible, isOpen, layout === 'list')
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
      if (event.key !== '/' || event.ctrlKey || event.metaKey || event.altKey || isEditableTarget(event.target)) return
      event.preventDefault()
      searchRef.current?.focus()
    }
    window.addEventListener('keydown', onKeyDown)
    return () => window.removeEventListener('keydown', onKeyDown)
  }, [])

  // A rail link (`#<group>`) opens its group and moves focus to its heading.
  useEffect(() => {
    const id = decodeURIComponent(hash.slice(1))
    if (!id || !groups.some(group => group.id === id)) return
    setQuery('')
    setCollapsed((prev) => {
      if (!prev.has(id)) return prev
      const next = new Set(prev)
      next.delete(id)
      writeCollapsed(storageKey, next)
      return next
    })
    const frame = window.requestAnimationFrame(() => {
      const toggle = document.getElementById(`tg-group-${id}-head`)
      toggle?.scrollIntoView({ block: 'start' })
      toggle?.focus({ preventScroll: true })
    })
    return () => window.cancelAnimationFrame(frame)
  }, [hash, groups, storageKey])

  const toggleGroup = useCallback((id: string) => {
    setCollapsed((prev) => {
      const next = new Set(prev)
      if (next.has(id)) next.delete(id)
      else next.add(id)
      writeCollapsed(storageKey, next)
      return next
    })
  }, [storageKey])

  return (
    <div className="tg-home">
      <div className={aside ? 'tg-home__layout tg-home__layout--aside' : 'tg-home__layout'}>
        <div className="tg-home__tools">
          <div className="tg-home__head">
            <h1 className="tg-home__title">{title}</h1>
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
                aria-keyshortcuts="/"
              />
            </div>
          </div>

          <p className="tg-visually-hidden" role="status">
            {searching ? t('toolsGrid.matchCount', { count: matchCount }) : ''}
          </p>

          {visible.length === 0 ? (
            <p className="tg-empty">{t('toolsGrid.noMatches', { query: query.trim() })}</p>
          ) : (
            <div ref={containerRef} className="tg-groups" data-layout={layout} data-motion={motion}>
              {columns.map((column, index) => (
                <div key={index} className="tg-groups__column">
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
                            <ChevronDown className="tg-group__chevron" aria-hidden="true" />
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

        {aside ? <div className="tg-home__aside">{aside}</div> : null}
      </div>
    </div>
  )
}
