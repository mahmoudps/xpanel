import { ChevronDown, ChevronsDownUp, ChevronsUpDown, Search, X } from 'lucide-react'
import { useCallback, useEffect, useId, useLayoutEffect, useMemo, useRef, useState, type ReactNode } from 'react'
import { Link, useLocation } from 'react-router'
import { useNarrowLayout } from '../../components/NavigationDrawer.tsx'
import { Skeleton } from '../../components/Skeleton.tsx'
import { useAuth } from '../../lib/auth-context.tsx'
import { useI18n } from '../../lib/i18n.tsx'
import { filterToolGroups, initialClosedGroups, sectionHeight, shareColumns, useColumnCount, useMotionAfterFirstPaint, useToolGroups, type ResolvedGroup } from './tools.ts'

const COLLAPSED_STORAGE_PREFIX = 'xpanel_tools_grid_collapsed:'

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
  // The information panels: at the head of the last column, or under the tools when one column fits.
  readonly aside?: ReactNode
  // Their height, from what they hold.
  readonly asideHeight?: number
  // What comes before the tools: what an administrator keeps at hand, or the account's notices.
  readonly lead?: ReactNode
  // Whether there is a `lead` is not known yet: placeholders stand for the tools, so it never pushes them down.
  readonly waiting?: boolean
  // `tiles` shows an icon per tool; `list` is the server panel's dense link list.
  readonly layout?: 'tiles' | 'list'
}

// Search-first tools home: one search field over collapsible tool groups.
export function ToolsHome({ title, aside, asideHeight = 0, lead, waiting = false, layout = 'tiles' }: ToolsHomeProps) {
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
  const columns = useColumnCount(layout)
  const shared = useMemo(() => shareColumns(visible.map(group => sectionHeight(group.tools.length, isOpen(group), layout)), columns, asideHeight),
    [layout, visible, isOpen, columns, asideHeight])
  const groupsRef = useRef<HTMLDivElement>(null)
  // A toggled section can move to another column and remount; its heading button gets focus back.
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
    if (waiting || !id || !groups.some(group => group.id === id)) return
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
  }, [hash, key, groups, storageKey, mobile, save, waiting])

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

  const section = (group: ResolvedGroup) => {
    const open = isOpen(group)
    const panelId = `tg-group-${group.id}`
    const GroupIcon = group.icon
    return (
      <section key={group.id} className="tg-group" aria-labelledby={`${panelId}-head`}>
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
  }

  const noMatches = visible.length === 0 ? <p className="tg-empty">{t('toolsGrid.noMatches', { query: query.trim() })}</p> : null
  // As tall as the window, so the footer is not on screen when the tools push it down.
  const placeholder = <div className="tg-groups__column min-h-dvh">{visible.map(group => <Skeleton key={group.id} heightClass="h-[50px]" />)}</div>
  const asidePanels = aside ? <div className="tg-home__aside">{aside}</div> : null

  return (
    <div className="tg-home">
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
                  const first = groupsRef.current?.querySelector<HTMLAnchorElement>('.tg-tool')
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
        <div ref={groupsRef} className="tg-groups" data-layout={layout} data-motion={motion}>
          {waiting && !searching ? placeholder : shared.map((indexes, column) => (
            <div key={column} className="tg-groups__column">
              {columns > 1 && column === columns - 1 ? asidePanels : null}
              {column === 0 ? noMatches : null}
              {indexes.map(index => visible[index]).filter(group => group !== undefined).map(section)}
              {columns === 1 ? asidePanels : null}
            </div>
          ))}
        </div>
      </div>
    </div>
  )
}
