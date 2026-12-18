import type { LucideIcon } from 'lucide-react'
import { useEffect, useMemo, useState } from 'react'
import { useAuth } from '../../lib/auth-context.tsx'
import { useI18n } from '../../lib/i18n.tsx'
import type { RoutePageDef, Surface } from '../../lib/types.ts'
import { getSurfaceManifest } from '../../surfaces/manifests.ts'
import { CORE_ROUTE_TOOLS, OVERVIEW_VIEW, SURFACE_GROUPS, TOOLS_HOME_ROUTES } from './catalog.ts'
import { GROUP_ICONS, TOOL_ICONS } from './icons.ts'

export interface ResolvedTool {
  readonly id: string
  readonly label: string
  readonly route: string
  readonly icon: LucideIcon | undefined
  // Lower-cased localized label, English name and id, matched by the tool search.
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
  const { surface, canAccessRoles } = useAuth()
  const { t, tPage } = useI18n()

  return useMemo(() => {
    const groups: ResolvedGroup[] = []
    for (const group of SURFACE_GROUPS[surface]) {
      const tools: ResolvedTool[] = []
      for (const id of group.tools) {
        const core = CORE_ROUTE_TOOLS[id]
        if (core) {
          const label = t(core.labelKey)
          tools.push({ id, label, route: core.route, icon: TOOL_ICONS[`${surface}:${id}`], searchText: `${label} ${id}`.toLowerCase() })
          continue
        }
        const page = findManifestPage(surface, id)
        if (!page || !canAccessRoles(page.roles)) continue
        const label = tPage(surface, page.id, page.name)
        tools.push({
          id,
          label,
          route: toolRoute(surface, page.route),
          icon: TOOL_ICONS[`${surface}:${id}`],
          searchText: `${label} ${page.name} ${id}`.toLowerCase(),
        })
      }
      if (tools.length > 0) {
        groups.push({ id: group.id, label: t(group.labelKey), icon: GROUP_ICONS[group.icon], tools })
      }
    }
    return groups
  }, [surface, canAccessRoles, t, tPage])
}

// Keeps the groups with a tool or a group name matching the query; an empty query keeps all.
export function filterToolGroups(groups: readonly ResolvedGroup[], query: string): readonly ResolvedGroup[] {
  const needle = query.trim().toLowerCase()
  if (!needle) return groups
  const out: ResolvedGroup[] = []
  for (const group of groups) {
    if (group.label.toLowerCase().includes(needle)) {
      out.push(group)
      continue
    }
    const tools = group.tools.filter(tool => tool.searchText.includes(needle))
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

// Ordered shortest-column packing: each item, in priority order, goes into the column that is
// currently shortest (ties go to the inline-start column). The first row holds the first items,
// no column keeps a hole, and no item is stretched.
export function packColumns<T>(items: readonly T[], heights: readonly number[], columns: number, gap: number): T[][] {
  const lanes = Array.from({ length: Math.max(1, Math.floor(columns)) }, () => ({ items: [] as T[], used: 0 }))
  items.forEach((item, index) => {
    // Strict `<` keeps the earliest lane on a tie.
    const lane = lanes.reduce((best, next) => (next.used < best.used ? next : best))
    lane.used += (lane.items.length > 0 ? gap : 0) + (heights[index] ?? 0)
    lane.items.push(item)
  })
  return lanes.map(lane => lane.items)
}

// How many columns of at least `minWidth` fit in `width` with `gap` between them.
export function columnCount(width: number, minWidth: number, gap: number): number {
  return Math.max(1, Math.floor((width + gap) / (minWidth + gap)))
}
