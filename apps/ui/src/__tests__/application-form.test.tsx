// @vitest-environment jsdom
import { act } from 'react'
import { createRoot } from 'react-dom/client'
import { MemoryRouter } from 'react-router'
import { afterEach, expect, it, vi } from 'vitest'
import { ToastProvider } from '../components/Toast.tsx'
import { ApiError, apiPost } from '../lib/api-client.ts'
import { I18nProvider } from '../lib/i18n.tsx'
import { findRouteMatch } from '../surfaces/manifests.ts'
import { ApplicationsPage, ContainersPage } from '../surfaces/xpanel/ops/SoftwarePages.tsx'

const runtime = {
  revision: 'r1',
  domains: [{ id: 'd1', name: 'shop.example.test' }],
  apps: [],
  containers: [],
  stacks: [],
  plan: { apps: true, maxApps: 5, memoryMb: 512, containers: true, maxContainers: 5 },
  host: { runtimes: [{ kind: 'node', available: true }], containers: { available: true, version: '5.4.2' } },
}

vi.mock('../lib/auth-context.tsx', () => ({ useAuth: () => ({ surface: 'xpanel', context: {} }) }))
vi.mock('../lib/api-client.ts', async original => ({
  ...await original<typeof import('../lib/api-client.ts')>(),
  apiGet: vi.fn(async (path: string) => {
    if (path !== '/api/account/runtime') throw new Error(`read failed: ${path}`)
    return runtime
  }),
  apiPost: vi.fn(async () => ({})),
}))
vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true)
vi.stubGlobal('ResizeObserver', class { observe() {} unobserve() {} disconnect() {} })
// jsdom has no layout: what the page asks of it answers nothing.
HTMLElement.prototype.scrollIntoView ??= () => {}
window.matchMedia ??= (() => ({ matches: false, addEventListener() {}, removeEventListener() {} })) as never

const labelled = (text: string) =>
  document.getElementById([...document.querySelectorAll('label')].find(label => label.textContent!.startsWith(text))!.htmlFor)!
const button = (text: string) => [...document.querySelectorAll('button')].filter(item => item.textContent === text).at(-1)!

async function type(text: string, value: string) {
  const control = labelled(text) as HTMLInputElement | HTMLTextAreaElement
  const prototype = control instanceof HTMLTextAreaElement ? HTMLTextAreaElement.prototype : HTMLInputElement.prototype
  await act(async () => {
    Object.getOwnPropertyDescriptor(prototype, 'value')!.set!.call(control, value)
    control.dispatchEvent(new Event('input', { bubbles: true }))
  })
}

afterEach(() => { vi.mocked(apiPost).mockClear() })

async function open(route: string, Page: typeof ApplicationsPage) {
  const { section, page } = findRouteMatch('xpanel', route)!
  const root = createRoot(document.body.appendChild(document.createElement('div')))
  await act(async () => {
    root.render(
      <MemoryRouter><I18nProvider><ToastProvider>
        <Page surface="xpanel" section={section} page={page} />
      </ToastProvider></I18nProvider></MemoryRouter>,
    )
  })
  return root
}

it('sends the variables of the application, and holds a line that is none back', async () => {
  const root = await open('/software/apps', ApplicationsPage)
  await act(async () => { button('Create application').click() })
  await type('Application name', 'web-api')
  await type('Application directory', 'apps/web-api')
  await type('Startup file', 'server.js')

  await type('Environment variables', 'NODE_ENV production')
  await act(async () => { button('Create').click() })
  expect(apiPost).not.toHaveBeenCalled()
  expect(document.body.textContent).toContain('Write one NAME=value on each line.')

  await type('Environment variables', '# shop\nAPI_URL=https://api.example.test/?a=b\n\nMODE=live \n')
  await act(async () => { button('Create').click() })
  expect(apiPost).toHaveBeenCalledWith('/api/account/runtime', expect.objectContaining({
    op: 'app.save',
    app: expect.objectContaining({ name: 'web-api', env: { API_URL: 'https://api.example.test/?a=b', MODE: 'live' } }),
  }))
  await act(async () => { root.unmount() })
})

it('sends the variables of a container, shows a refused name, and is empty after the start', async () => {
  const root = await open('/software/containers', ContainersPage)
  const variables = () => (labelled('Environment variables') as HTMLTextAreaElement).value
  await act(async () => { button('Run container').click() })
  await type('Container name', 'db')
  await type('Image', 'docker.io/library/mariadb:11')

  await type('Environment variables', 'MARIADB_ROOT_PASSWORD')
  await act(async () => { button('Run').click() })
  expect(apiPost).not.toHaveBeenCalled()
  expect(document.body.textContent).toContain('Write one NAME=value on each line.')

  const refusal = 'a container takes no variable PATH: programs of this server read it'
  vi.mocked(apiPost).mockRejectedValueOnce(new ApiError(400, refusal))
  await type('Environment variables', 'PATH=/opt')
  const scrolled = vi.spyOn(HTMLElement.prototype, 'scrollIntoView')
  await act(async () => { button('Run').click() })
  const message = document.querySelector('[data-toast]')!
  expect(message.textContent).toContain(refusal)
  expect(scrolled.mock.contexts).toEqual([message, button('Run')])
  expect(variables()).toBe('PATH=/opt')

  await type('Environment variables', '# first start\nMARIADB_ROOT_PASSWORD=a=b c\n')
  await act(async () => { button('Run').click() })
  expect(apiPost).toHaveBeenLastCalledWith('/api/account/runtime', expect.objectContaining({
    op: 'container.run',
    container: expect.objectContaining({ name: 'db', env: { MARIADB_ROOT_PASSWORD: 'a=b c' } }),
  }))
  await act(async () => { button('Run container').click() })
  expect(variables()).toBe('')
  await act(async () => { root.unmount() })
})
