// @vitest-environment jsdom
import { act, type ReactNode } from 'react'
import { createRoot } from 'react-dom/client'
import { MemoryRouter } from 'react-router'
import { afterEach, expect, it, vi } from 'vitest'
import { ToastProvider } from '../components/Toast.tsx'
import { apiPost } from '../lib/api-client.ts'
import { I18nProvider } from '../lib/i18n.tsx'
import { Composer } from '../surfaces/xpanel/ops/Composer.tsx'
import { SlowPhpPages } from '../surfaces/xpanel/ops/SlowPhpPages.tsx'

const projects = [{ selector: 'd1', domain: 'shop.example.test', phpVersion: '8.4' }]
const composer = {
  binary: { version: '2.10.0' },
  projects,
  selected: {
    selector: 'd1', state: 'read', directory: '/home/alice/shop', lock: true, vendor: true, lockMatch: false,
    packages: [{ name: 'monolog/monolog', requirement: '^3.0', locked: '3.9.0', installed: '3.8.1', development: false }],
  },
  actions: { install: true },
}
const slowLog = {
  seconds: 5,
  pages: [{ at: '2026-12-31T16:51:47.000Z', script: 'checkout.php', method: 'POST', path: '/checkout', seconds: 300.2, stopped: true }],
}

vi.mock('../lib/auth-context.tsx', () => ({ useAuth: () => ({ surface: 'xpanel', context: {} }) }))
vi.mock('../lib/api-client.ts', async original => ({
  ...await original<typeof import('../lib/api-client.ts')>(),
  apiGet: vi.fn(async (path: string) => {
    if (path === '/api/account/composer') return { ...composer, selected: null }
    if (path === '/api/account/composer?domainId=d1') return composer
    if (path === '/api/account/php/slow-log?domainId=d1') return slowLog
    throw new Error(`read failed: ${path}`)
  }),
  apiPost: vi.fn(async () => ({})),
}))
vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true)
vi.stubGlobal('ResizeObserver', class { observe() {} unobserve() {} disconnect() {} })
window.matchMedia ??= (() => ({ matches: false, addEventListener() {}, removeEventListener() {} })) as never

let unmount = () => {}
afterEach(() => { unmount(); vi.mocked(apiPost).mockClear() })

async function show(view: ReactNode) {
  const root = createRoot(document.body.appendChild(document.createElement('div')))
  unmount = () => { act(() => root.unmount()); document.body.replaceChildren() }
  await act(async () => root.render(<MemoryRouter><I18nProvider><ToastProvider>{view}</ToastProvider></I18nProvider></MemoryRouter>))
}

it('shows the packages of the first site and installs them without the scripts of the project', async () => {
  await show(<Composer />)
  const text = document.body.textContent!
  for (const part of ['/home/alice/shop', 'monolog/monolog', '3.9.0', '3.8.1', 'Differs from the lock file']) expect(text).toContain(part)
  const install = [...document.querySelectorAll('button')].find(b => b.textContent === 'Install')!
  await act(async () => install.click())
  expect(apiPost).toHaveBeenCalledWith('/api/account/composer', { action: 'install', domainId: 'd1', phpVersion: null, mirror: null, scripts: false })
})

it('shows the saved limit and the slow pages of the site, and says which PHP stopped', async () => {
  await show(<SlowPhpPages domainId="d1" />)
  const text = document.body.textContent!
  for (const part of ['5 seconds', 'checkout.php', 'POST /checkout', '300.2', 'Stopped']) expect(text).toContain(part)
})
