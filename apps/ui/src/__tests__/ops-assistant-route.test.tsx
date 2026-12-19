import type { ReactNode } from 'react'
import { renderToReadableStream } from 'react-dom/server'
import { MemoryRouter } from 'react-router'
import { describe, expect, it, vi } from 'vitest'
import { I18nProvider } from '../lib/i18n.tsx'
import { AppRouter } from '../router.tsx'
import { findRouteMatch } from '../surfaces/manifests.ts'

const useAuth = vi.hoisted(() => vi.fn())
vi.mock('../lib/auth-context.tsx', () => ({ useAuth }))
vi.mock('../themes/UiThemeShell.tsx', () => ({ UiThemeShell: ({ children }: { children: ReactNode }) => children }))
vi.mock('../surfaces/xwhm/monitoring/OpsAssistantPage.tsx', () => ({ default: () => <div>Assistant workspace</div> }))

const health = '/whm/monitoring/health'
const assistant = `${health}/ops-assistant`

async function render(path: string, opsAssistant: unknown, kind = 'root', surface = 'xwhm') {
  useAuth.mockReturnValue({
    authenticated: true,
    surface,
    me: { principal: { kind }, opsAssistant },
    canAccessPage: (page: { roles: readonly string[] }) => page.roles.includes(kind),
  })
  const stream = await renderToReadableStream(
    <MemoryRouter initialEntries={[path]}><I18nProvider><AppRouter /></I18nProvider></MemoryRouter>,
  )
  await stream.allReady
  return new Response(stream).text()
}

describe('Ops Assistant navigation', () => {
  it('links from Server health only for an enabled root session without adding a public page', async () => {
    expect(findRouteMatch('xwhm', assistant)).toBeNull()
    expect(await render(health, false)).not.toContain(assistant)
    expect(await render(health, true)).toContain(`href="${assistant}"`)
  })

  it('opens the nested page for an enabled root session', async () => {
    expect(await render(assistant, true)).toContain('Assistant workspace')
  })

  it.each([
    ['xwhm', 'root', undefined],
    ['xwhm', 'root', false],
    ['xwhm', 'root', 'true'],
    ['xwhm', 'reseller', true],
    ['xpanel', 'root', true],
    ['xmail', 'root', true],
  ] as const)('hides the direct route on %s for %s with flag %s', async (surface, kind, flag) => {
    expect(await render(`${assistant}?opsAssistant=true`, flag, kind, surface)).toContain('Page not found')
  })
})
