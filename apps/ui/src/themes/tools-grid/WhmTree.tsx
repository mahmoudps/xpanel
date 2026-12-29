import { ChevronRight, LayoutGrid, Search } from 'lucide-react'
import { useEffect, useId, useMemo, useState } from 'react'
import { Link, useLocation } from 'react-router'
import { useI18n } from '../../lib/i18n.tsx'
import { filterToolGroups, useMotionAfterFirstPaint, type ResolvedGroup } from './tools.ts'

export interface WhmTreeProps {
  readonly groups: readonly ResolvedGroup[]
  readonly homeLink: string
}

// A tool route with a query (the overview view) is current only with that query.
function isCurrent(route: string, pathname: string, location: string): boolean {
  return route === location || (!route.includes('?') && route === pathname)
}

// Server panel menu: a searchable tree of sections; the section holding the current tool stays open.
export function WhmTree({ groups, homeLink }: WhmTreeProps) {
  const { t, ensureCatalog } = useI18n()
  const { pathname, search } = useLocation()
  const searchId = useId()
  const [query, setQuery] = useState('')
  const [expanded, setExpanded] = useState<ReadonlySet<string>>(() => new Set())
  const motion = useMotionAfterFirstPaint()
  const visible = useMemo(() => filterToolGroups(groups, query), [groups, query])
  const searching = query.trim().length > 0
  const location = `${pathname}${search}`
  // A search also matches the Arabic names, so their catalog loads with the first search.
  useEffect(() => { if (searching) ensureCatalog('ar') }, [searching, ensureCatalog])

  const toggle = (id: string) => {
    setExpanded((prev) => {
      const next = new Set(prev)
      if (next.has(id)) next.delete(id)
      else next.add(id)
      return next
    })
  }

  return (
    <div className="tg-tree" data-motion={motion}>
      <div role="search" className="tg-search tg-search--compact">
        <label htmlFor={searchId} className="tg-visually-hidden">{t('toolsGrid.searchTools')}</label>
        <Search className="tg-search__icon" aria-hidden="true" />
        <input
          id={searchId}
          type="search"
          className="tg-search__input"
          placeholder={t('toolsGrid.searchTools')}
          value={query}
          onChange={event => setQuery(event.target.value)}
          autoComplete="off"
        />
      </div>

      <ul className="tg-tree__list">
        <li>
          <Link to={homeLink} className="tg-tree__home" aria-current={location === homeLink ? 'page' : undefined}>
            <LayoutGrid aria-hidden="true" />
            <span>{t('toolsGrid.whm.homeTitle')}</span>
          </Link>
        </li>
        {visible.map((group) => {
          const holdsCurrent = group.tools.some(tool => isCurrent(tool.route, pathname, location))
          const open = searching || holdsCurrent || expanded.has(group.id)
          const listId = `tg-tree-${group.id}`
          const GroupIcon = group.icon
          return (
            <li key={group.id} data-nav-section="" className="tg-tree__section">
              <button
                type="button"
                className="tg-tree__toggle"
                aria-expanded={open}
                aria-controls={listId}
                disabled={searching || holdsCurrent}
                onClick={() => toggle(group.id)}
              >
                {GroupIcon ? <GroupIcon className="tg-tree__icon" aria-hidden="true" /> : null}
                <span className="tg-tree__label">{group.label}</span>
                <ChevronRight className="tg-tree__chevron" aria-hidden="true" />
              </button>
              <ul id={listId} className="tg-tree__tools" hidden={!open}>
                {group.tools.map(tool => (
                  <li key={tool.id}>
                    <Link
                      to={tool.route}
                      className="tg-tree__link"
                      aria-current={isCurrent(tool.route, pathname, location) ? 'page' : undefined}
                    >
                      {tool.label}
                    </Link>
                  </li>
                ))}
              </ul>
            </li>
          )
        })}
      </ul>
      {visible.length === 0 ? <p className="tg-empty">{t('toolsGrid.noMatches', { query: query.trim() })}</p> : null}
    </div>
  )
}
