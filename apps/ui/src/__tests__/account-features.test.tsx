import { renderToStaticMarkup } from 'react-dom/server'
import { describe, expect, it, vi } from 'vitest'
import { I18nProvider } from '../lib/i18n.tsx'
import type { RoutePageDef } from '../lib/types.ts'
import { FEATURE_GROUPS, XPANEL_FEATURE_CATALOG } from '../surfaces/xwhm/accounts/feature-catalog.ts'
import { useToolGroups } from '../themes/tools-grid/tools.ts'

vi.mock('../lib/auth-context.tsx', () => ({
  useAuth: () => ({
    surface: 'xpanel',
    canAccessPage: (page: RoutePageDef) => !['git', 'ftp', 'mariadb'].includes(page.id),
  }),
}))

function VisibleTools() {
  const groups = useToolGroups()
  return <>{groups.flatMap(group => group.tools).map(tool => <span key={tool.id}>{tool.id}</span>)}</>
}

describe('account plan features', () => {
  it('uses the enforced ids for both languages and has a filter for every group', () => {
    const ids = XPANEL_FEATURE_CATALOG.map(f => f.key)
    expect(ids).toEqual(expect.arrayContaining(['file-manager', 'email-accounts', 'mysql-databases', 'ssh-access', 'terminal']))
    expect(ids).not.toContain('filemanager')
    expect(new Set(ids).size).toBe(ids.length)
    expect(new Set(XPANEL_FEATURE_CATALOG.map(f => f.groupId))).toEqual(new Set(FEATURE_GROUPS.map(g => g.id)))
  })

  it('removes unavailable tools from the grid and search without hiding other tools in their groups', () => {
    const html = renderToStaticMarkup(<I18nProvider><VisibleTools /></I18nProvider>)
    for (const id of ['git', 'ftp', 'mariadb']) expect(html).not.toContain('>' + id + '<')
    for (const id of ['file-manager', 'postgresql']) expect(html).toContain('>' + id + '<')
  })
})
