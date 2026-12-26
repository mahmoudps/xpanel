import { renderToStaticMarkup } from 'react-dom/server'
import { MemoryRouter } from 'react-router'
import type { ComponentType } from 'react'
import { beforeEach, expect, it, vi } from 'vitest'
import { ToastProvider } from '../components/Toast.tsx'
import { ApiError, apiGet } from '../lib/api-client.ts'
import { I18nProvider } from '../lib/i18n.tsx'
import { isLimitedMember } from '../lib/member-role.ts'
import type { AuthPrincipal } from '../lib/types.ts'
import { findRouteMatch } from '../surfaces/manifests.ts'
import { usePluginLinks } from '../surfaces/PluginLinks.tsx'
import { GitDeploymentsPage } from '../surfaces/xpanel/files/GitDeploymentsPage.tsx'
import type { WorkspacePageProps } from '../surfaces/xpanel/files/shared.tsx'
import { WebDiskPage } from '../surfaces/xpanel/files/WebDiskPage.tsx'
import { renderLoaded } from './live-loaders.ts'

const reader = vi.hoisted(() => ({ principal: {} as AuthPrincipal }))
vi.mock('../lib/auth-context.tsx', () => ({
  useAuth: () => ({ surface: 'xpanel', me: { disabledFeatures: [] }, principal: reader.principal }),
}))
vi.mock('../lib/live-resource.ts', async original =>
  (await import('./live-loaders.ts')).withRecordedLoaders(await original()))
vi.mock('../lib/api-client.ts', async original => ({
  ...await original<typeof import('../lib/api-client.ts')>(),
  apiGet: vi.fn(),
}))

const member = (...roles: string[]) => ({ kind: 'team', username: 'acct', roles }) as unknown as AuthPrincipal
const owner = { kind: 'account', username: 'acct' } as unknown as AuthPrincipal
// Reads the server gives to the owner and to an administrator of the team.
const CLOSED = ['/api/account/ssh/keys', '/api/account/plugins', '/api/account/jobs']

async function reads(Page: ComponentType<WorkspacePageProps>, route: string, principal: AuthPrincipal) {
  reader.principal = principal
  const { section, page } = findRouteMatch('xpanel', route)!
  await renderLoaded(() => renderToStaticMarkup(
    <MemoryRouter>
      <I18nProvider>
        <ToastProvider><Page surface="xpanel" section={section} page={page} /></ToastProvider>
      </I18nProvider>
    </MemoryRouter>,
  ))
  return vi.mocked(apiGet).mock.calls.map(([path]) => path.split('?')[0]!)
}

beforeEach(() => {
  vi.mocked(apiGet).mockReset().mockRejectedValue(new ApiError(403, 'refused'))
})

it('counts a member without the administrator role as limited, and nobody else', () => {
  expect(isLimitedMember(member('developer'))).toBe(true)
  expect(isLimitedMember(member('administrator', 'developer'))).toBe(false)
  expect(isLimitedMember(owner)).toBe(false)
  expect(isLimitedMember(null)).toBe(false)
})

it('asks the server for nothing it refuses to a limited member', async () => {
  const Links = () => <>{usePluginLinks()?.length}</>
  for (const [Page, route] of [[GitDeploymentsPage, '/files/git'], [WebDiskPage, '/files/web-disk'], [Links, '/files/git']] as const) {
    const asked = await reads(Page, route, member('developer'))
    expect(asked.filter(path => CLOSED.includes(path) || path === '/api/account/calendars-contacts/connection')).toEqual([])
    vi.mocked(apiGet).mockClear()
  }
  expect(await reads(GitDeploymentsPage, '/files/git', member('administrator'))).toContain('/api/account/ssh/keys')
  vi.mocked(apiGet).mockClear()
  expect(await reads(WebDiskPage, '/files/web-disk', owner)).toContain('/api/account/calendars-contacts/connection')
})
