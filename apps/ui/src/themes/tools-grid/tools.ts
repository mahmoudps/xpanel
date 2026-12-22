import type { LucideIcon } from 'lucide-react'
import { useEffect, useMemo, useState, useSyncExternalStore } from 'react'
import { matchesToolSearch } from '../../lib/tool-search.ts'
import { useAuth } from '../../lib/auth-context.tsx'
import { passwordSettingsRoute } from '../../lib/password-settings.ts'
import { pageLabel, useI18n } from '../../lib/i18n.tsx'
import type { RoutePageDef, Surface } from '../../lib/types.ts'
import { getSurfaceManifest } from '../../surfaces/manifests.ts'
import { CORE_ROUTE_TOOLS, OVERVIEW_VIEW, SURFACE_GROUPS, TOOLS_HOME_ROUTES } from './catalog.ts'
import { GROUP_ICONS, TOOL_ICONS } from './icons.ts'

export interface ResolvedTool {
  readonly id: string
  readonly label: string
  readonly route: string
  readonly icon: LucideIcon | undefined
  // Searchable metadata from the authorized catalog only.
  readonly searchText: string
}

export interface ResolvedGroup {
  readonly id: string
  readonly label: string
  readonly icon: LucideIcon | undefined
  readonly tools: readonly ResolvedTool[]
}

export function findManifestPage(surface: Surface, pageId: string): RoutePageDef | undefined {
  for (const section of getSurfaceManifest(surface).sections) {
    const page = section.pages.find(item => item.id === pageId)
    if (page) return page
  }
  return undefined
}

// A page whose route is the tools home is reached through its overview view.
export function toolRoute(surface: Surface, route: string): string {
  return TOOLS_HOME_ROUTES[surface].includes(route) ? `${route}?view=${OVERVIEW_VIEW}` : route
}

export function useToolGroups(): readonly ResolvedGroup[] {
  const { surface, me, canAccessPage } = useAuth()
  const passwordRoute = passwordSettingsRoute(surface, me)
  const { t, tPage } = useI18n()

  return useMemo(() => {
    const groups: ResolvedGroup[] = []
    for (const group of SURFACE_GROUPS[surface]) {
      const tools: ResolvedTool[] = []
      for (const id of group.tools) {
        const core = CORE_ROUTE_TOOLS[id]
        if (core) {
          if (id === 'account-password' && !passwordRoute) continue
          const label = t(core.labelKey)
          tools.push({ id, label, route: core.route, icon: TOOL_ICONS[`${surface}:${id}`], searchText: `${label} ${id}` })
          continue
        }
        const page = findManifestPage(surface, id)
        if (!page || !canAccessPage(page)) continue
        const label = tPage(surface, page.id, page.name)
        tools.push({
          id,
          label,
          route: toolRoute(surface, page.route),
          icon: TOOL_ICONS[`${surface}:${id}`],
          searchText: `${label} ${page.name} ${id} ${pageLabel('ar', surface, page.id) ?? ''}`,
        })
      }
      if (tools.length > 0) {
        groups.push({ id: group.id, label: t(group.labelKey), icon: GROUP_ICONS[group.icon], tools })
      }
    }
    return groups
  }, [surface, canAccessPage, passwordRoute, t, tPage])
}

// Keeps the groups with a tool or a group name matching the query; an empty query keeps all.
export function filterToolGroups(groups: readonly ResolvedGroup[], query: string): readonly ResolvedGroup[] {
  const needle = query.trim()
  if (!needle) return groups
  const out: ResolvedGroup[] = []
  for (const group of groups) {
    if (matchesToolSearch(group.label, needle)) {
      out.push(group)
      continue
    }
    const tools = group.tools.filter(tool => matchesToolSearch(`${group.label} ${tool.searchText} ${tool.route}`, needle))
    if (tools.length > 0) out.push({ ...group, tools })
  }
  return out
}

// `on` from the frame after the first paint: what is open on arrival shows at once, and only later
// opening animates. Used as the `data-motion` value that tools-grid.css keys its motion on.
export function useMotionAfterFirstPaint(): 'on' | undefined {
  const [on, setOn] = useState(false)
  useEffect(() => {
    const frame = window.requestAnimationFrame(() => setOn(true))
    return () => window.cancelAnimationFrame(frame)
  }, [])
  return on ? 'on' : undefined
}

export type HomeLayout = 'tiles' | 'list'

// A section's height follows from how many tools it has: its heading (50px), then two tiles in each row of 48px and
// 21px around them, or in the list one line of 44px for each tool and 17px. tools-grid.css draws exactly this.
const TILES_IN_ROW = 2
export const SECTION_GAP = 16
export function sectionHeight(tools: number, open: boolean, layout: HomeLayout = 'tiles'): number {
  if (!open) return 50
  return layout === 'list' ? 67 + 44 * tools : 71 + 48 * Math.ceil(tools / TILES_IN_ROW)
}

// Splits whose ends differ by less than this look equally level: the one closer to the catalog order is used.
const LEVEL = 24
// So many splits are compared at most, at once: ten sections in three columns.
const SPLITS = 20_000
// The information panels keep their column to themselves while it ends at most this far from the tools beside it.
const PANELS_APART = 120

/**
 * Shares the sections out among the columns so that the columns end as close together as they can. Ten sections are
 * compared in every split; of a longer catalog each section goes to the first of the shortest columns, and only the last ones are
 * compared to level the ends. `heights` are in catalog order, `top` is the height of the panels at the head of the
 * last column: no section stands under them unless the page would end too unevenly. The first section stays first, and
 * each column keeps the catalog order. Answers the indexes of each column's sections.
 */
export function shareColumns(heights: readonly number[], columns: number, top: number): number[][] {
  if (columns > 1 && top > 0) {
    const tools = splitEvenly(heights, columns - 1, 0)
    const ends = tools.map(indexes => indexes.reduce((end, index) => end + SECTION_GAP + (heights[index] ?? 0), -SECTION_GAP))
    if (Math.max(...ends, top) - Math.min(...ends, top) <= PANELS_APART) return [...tools, []]
  }
  return splitEvenly(heights, columns, top)
}

function splitEvenly(heights: readonly number[], columns: number, top: number): number[][] {
  const compared = Math.floor(Math.log(SPLITS) / Math.log(columns))
  let level = Infinity
  const splits: { readonly at: readonly number[]; readonly apart: number }[] = []
  const at: number[] = []
  const ends = Array.from({ length: columns }, (_, column) => (column === columns - 1 && top > 0 ? top : -SECTION_GAP))
  const place = (index: number) => {
    const height = heights[index]
    if (height === undefined) {
      const apart = Math.max(...ends) - Math.min(...ends)
      if (apart > level + LEVEL) return
      level = Math.min(level, apart)
      splits.push({ at: [...at], apart })
      return
    }
    const choices = index === 0 ? [0] : index < heights.length - compared ? [ends.findIndex(end => end < Math.min(...ends) + LEVEL)] : [...ends.keys()]
    for (const column of choices) {
      at[index] = column
      ends[column] = (ends[column] ?? 0) + SECTION_GAP + height
      place(index + 1)
      ends[column] = (ends[column] ?? 0) - SECTION_GAP - height
    }
    at.length = index
  }
  place(0)
  // How often a reader who goes down the columns meets a section before one that precedes it in the catalog.
  const moved = (split: readonly number[]) => split.reduce((sum, column, i) => sum + split.slice(i + 1).filter(later => later < column).length, 0)
  const best = splits.filter(split => split.apart <= level + LEVEL)
    .map(split => ({ ...split, moved: moved(split.at) }))
    .sort((a, b) => a.moved - b.moved || a.apart - b.apart)[0]
  return Array.from({ length: columns }, (_, column) => heights.flatMap((_height, index) => (best?.at[index] === column ? [index] : [])))
}

/** One column more from each of these window widths on. */
function columnsFrom(widths: readonly number[]) {
  const queries = () => widths.map(width => window.matchMedia(`(min-width: ${width}px)`))
  return {
    subscribe: (listener: () => void) => {
      const watched = queries()
      for (const query of watched) query.addEventListener('change', listener)
      return () => { for (const query of watched) query.removeEventListener('change', listener) }
    },
    count: () => 1 + queries().filter(query => query.matches).length,
  }
}

const COLUMNS = {
  // Two from the width where the navigation leaves its drawer. Three from 1360px on: narrower than that, some English
  // tool names take three lines.
  tiles: columnsFrom([960, 1360]),
  // As many columns of 280px as fit beside the navigation.
  list: columnsFrom([608, 1200, 1496, 1792]),
}

export function useColumnCount(layout: HomeLayout = 'tiles'): number {
  return useSyncExternalStore(COLUMNS[layout].subscribe, COLUMNS[layout].count, () => 1)
}

// A first visit on a phone opens the first section of a long directory. Explicit choices,
// including a saved empty set ("expand all"), always take precedence.
export function initialClosedGroups(groups: readonly ResolvedGroup[], mobile: boolean, saved: ReadonlySet<string> | null) {
  if (saved !== null) return saved
  return new Set(mobile && groups.length > 4 ? groups.slice(1).map(group => group.id) : [])
}
