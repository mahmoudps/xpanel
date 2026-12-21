import { describe, expect, it } from 'vitest'
import enMessages from '../../lib/locales/en.json'
import type { Surface } from '../../lib/types.ts'
import { getSurfaceManifest } from '../../surfaces/manifests.ts'
import { CORE_ROUTE_TOOLS, PANEL_INFO_PAGES, SURFACE_GROUPS, TOOLS_HOME_ROUTES } from './catalog.ts'
import { GROUP_ICONS, TOOL_ICONS } from './icons.ts'
import { columnCount, filterToolGroups, initialClosedGroups, packColumns, type ResolvedGroup } from './tools.ts'

const SURFACES: readonly Surface[] = ['xpanel', 'xwhm', 'xmail']

function lookup(key: string): unknown {
  return key.split('.').reduce<unknown>((node, part) => (node && typeof node === 'object' ? (node as Record<string, unknown>)[part] : undefined), enMessages)
}

describe('tools-grid catalog', () => {
  it.each(SURFACES)('places every %s manifest page exactly once', (surface) => {
    const manifestIds = getSurfaceManifest(surface).sections.flatMap(section => section.pages.map(page => page.id))
    const placed = SURFACE_GROUPS[surface].flatMap(group => group.tools).filter(id => !(id in CORE_ROUTE_TOOLS))
    const elsewhere = surface === 'xpanel' ? PANEL_INFO_PAGES : []
    const all = [...placed, ...elsewhere]
    expect(new Set(all).size).toBe(all.length)
    expect([...all].sort()).toEqual([...manifestIds].sort())
  })

  it('names every group heading and core route through the catalog', () => {
    for (const surface of SURFACES) {
      for (const group of SURFACE_GROUPS[surface]) {
        expect(typeof lookup(group.labelKey), group.labelKey).toBe('string')
        expect(GROUP_ICONS[group.icon], group.icon).toBeDefined()
      }
    }
    for (const tool of Object.values(CORE_ROUTE_TOOLS)) {
      expect(typeof lookup(tool.labelKey), tool.labelKey).toBe('string')
    }
  })

  it('draws an icon for every tile of the account panel and webmail homes', () => {
    for (const surface of ['xpanel', 'xmail'] as const) {
      for (const id of SURFACE_GROUPS[surface].flatMap(group => group.tools)) {
        expect(TOOL_ICONS[`${surface}:${id}`], `${surface}:${id}`).toBeDefined()
      }
    }
  })

  it('claims only routes that the surface manifest or the core router owns', () => {
    expect(TOOLS_HOME_ROUTES.xpanel).toEqual(['/home'])
    expect(TOOLS_HOME_ROUTES.xwhm).toEqual(['/whm'])
    const mailRoutes = getSurfaceManifest('xmail').sections.flatMap(section => section.pages.map(page => page.route))
    for (const route of TOOLS_HOME_ROUTES.xmail) expect(mailRoutes).not.toContain(route)
  })
})

describe('filterToolGroups', () => {
  const groups: readonly ResolvedGroup[] = [
    {
      id: 'email',
      label: 'Email',
      icon: undefined,
      tools: [
        { id: 'email-accounts', label: 'Email accounts', route: '/email/accounts', icon: undefined, searchText: 'email accounts email-accounts' },
        { id: 'forwarders', label: 'Forwarders', route: '/email/forwarders', icon: undefined, searchText: 'forwarders forwarders' },
      ],
    },
    {
      id: 'files',
      label: 'Files',
      icon: undefined,
      tools: [{ id: 'ftp', label: 'FTP accounts', route: '/files/ftp', icon: undefined, searchText: 'ftp accounts ftp' }],
    },
  ]

  it('keeps every group for an empty query', () => {
    expect(filterToolGroups(groups, '  ')).toBe(groups)
  })

  it('keeps only matching tools, across groups, ignoring case', () => {
    const result = filterToolGroups(groups, 'ACCOUNTS')
    expect(result.map(group => group.tools.map(tool => tool.id))).toEqual([['email-accounts'], ['ftp']])
  })

  it('matches Arabic spelling and partial paths without broadening the catalog', () => {
    const localized = [{ ...groups[0]!, label: 'البريد الإلكتروني' }]
    expect(filterToolGroups(localized, 'الالكتروني البريد')).toEqual(localized)
    expect(filterToolGroups(localized, 'البريد FORWARDERS')[0]?.tools.map(tool => tool.id)).toEqual(['forwarders'])
    expect(filterToolGroups(localized, 'FTP')).toEqual([])
    expect(filterToolGroups(groups, '/email/accounts')[0]?.tools.map(tool => tool.id)).toEqual(['email-accounts'])
  })

  it('honors explicit section choices at either width, including expand all', () => {
    const catalog = Array.from({ length: 6 }, (_, id) => ({ ...groups[0]!, id: String(id) }))
    expect([...initialClosedGroups(catalog, true, null)]).toEqual(['1', '2', '3', '4', '5'])
    expect(initialClosedGroups(catalog, false, null).size).toBe(0)
    expect(initialClosedGroups(groups, true, null).size).toBe(0)
    expect(initialClosedGroups(catalog, true, new Set()).size).toBe(0)
    expect([...initialClosedGroups(catalog, false, new Set(['3']))]).toEqual(['3'])
  })

  it('keeps a whole group when its name matches', () => {
    expect(filterToolGroups(groups, 'files')[0]?.tools).toHaveLength(1)
    expect(filterToolGroups(groups, 'nothing-here')).toEqual([])
  })
})

describe('packColumns', () => {
  it('puts the first items across the top row, then fills the shortest column in order', () => {
    // Heights: a tall first item, then short ones that settle under the shorter columns.
    expect(packColumns(['a', 'b', 'c', 'd', 'e', 'f'], [300, 60, 100, 60, 60, 60], 3, 16))
      .toEqual([['a'], ['b', 'd', 'f'], ['c', 'e']])
  })

  it('sends ties to the inline-start column and keeps one column on narrow screens', () => {
    expect(packColumns(['a', 'b', 'c'], [50, 50, 50], 2, 16)).toEqual([['a', 'c'], ['b']])
    expect(packColumns(['a', 'b'], [50, 50], 0, 16)).toEqual([['a', 'b']])
  })

  it('fills the last column under the space reserved at its top', () => {
    // 400px of information panels: the first groups go beside them, the last one under them.
    expect(packColumns(['a', 'b', 'c', 'd'], [200, 200, 100, 100], 2, 16, 400))
      .toEqual([['a', 'b', 'c'], ['d']])
  })
})

describe('columnCount', () => {
  it('fits whole columns of the minimum width', () => {
    expect(columnCount(950, 280, 16)).toBe(3)
    expect(columnCount(870, 280, 16)).toBe(2)
    expect(columnCount(200, 280, 16)).toBe(1)
  })
})
