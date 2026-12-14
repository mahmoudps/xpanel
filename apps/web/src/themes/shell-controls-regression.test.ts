import { describe, expect, it } from 'vitest'
import { renderWebApp } from '../app.ts'
import { tools as catalogTools } from '@xpanel/catalog'
import { SHELL_CSS } from './v2/shell/shell.ts'

describe('Shell controls and closed-menu touch-target regressions', () => {
  it('includes workspace-runtime script on authenticated status shells that render sidebar and mobile nav controls', () => {
    const html = renderWebApp({
      surface: 'xwhm',
      locale: 'en',
      theme: 'light',
      uiTheme: 'signature',
      activeRoute: '/whm/accounts',
      catalog: catalogTools,
      visibility: {
        principal: {
          id: '00000000-0000-4000-8000-000000000001',
          kind: 'root',
          username: 'root',
        },
      },
      error: {
        status: 403,
        surface: 'xwhm',
        workspaceHref: '/whm',
      },
    })

    expect(html).toContain('data-action="toggle-sidebar-collapse"')
    expect(html).toContain('data-action="toggle-mobile-nav"')
    expect(html).toContain('id="xpanel-workspace-runtime"')
  })

  it('hides closed .v2-account__panel with display:none so closed menu buttons do not expose <44px touch targets on mobile', () => {
    expect(SHELL_CSS).toMatch(/\.v2-account:not\(\[open\]\)>\.v2-account__panel\{[^}]*display:none/)
  })
})
