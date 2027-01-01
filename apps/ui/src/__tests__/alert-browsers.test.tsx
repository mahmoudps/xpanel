// @vitest-environment jsdom
import { act } from 'react'
import { createRoot, type Root } from 'react-dom/client'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { ToastProvider } from '../components/Toast.tsx'
import { apiDelete, apiGet, apiPost } from '../lib/api-client.ts'
import { I18nProvider } from '../lib/i18n.tsx'
import { browserLabel, pushObstacle } from '../surfaces/alerting/browser-push.ts'
import { ChannelForm } from '../surfaces/alerting/ChannelForm.tsx'
import type { AlertChannel } from '../surfaces/alerting/types.ts'
import worker from '../../public/alert-worker.js?raw'

vi.mock('../lib/api-client.ts', async original => ({
  ...await original<typeof import('../lib/api-client.ts')>(),
  apiGet: vi.fn(), apiPost: vi.fn(), apiDelete: vi.fn(),
}))
vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true)
vi.stubGlobal('ResizeObserver', class { observe() {} unobserve() {} disconnect() {} })
HTMLElement.prototype.scrollIntoView ??= () => {}
window.matchMedia ??= (() => ({ matches: false, addEventListener() {}, removeEventListener() {} })) as never

const AGENTS = {
  firefox: 'Mozilla/5.0 (X11; Linux x86_64; rv:146.0) Gecko/20100101 Firefox/146.0',
  edge: 'Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/143.0.0.0 Safari/537.36 Edg/143.0.0.0',
  android: 'Mozilla/5.0 (Linux; Android 10; K) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/143.0.0.0 Mobile Safari/537.36',
  iphone: 'Mozilla/5.0 (iPhone; CPU iPhone OS 18_7 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/26.0 Mobile/15E148 Safari/604.1',
  mac: 'Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/26.0 Safari/605.1.15',
}

/** The parts of a browser the panel asks about. */
function browser({ secure = true, push = true, permission = 'default', agent = AGENTS.firefox, touch = 0 } = {}) {
  return {
    isSecureContext: secure,
    navigator: { userAgent: agent, maxTouchPoints: touch, ...push ? { serviceWorker: {} } : {} },
    ...push ? { PushManager: class {}, Notification: { permission } } : {},
  } as unknown as Window & typeof globalThis
}

describe('a browser that may receive alerts', () => {
  it('says what stands in the way before it asks', () => {
    expect(pushObstacle(browser())).toBeNull()
    expect(pushObstacle(browser({ secure: false }))).toBe('insecure')
    expect(pushObstacle(browser({ push: false }))).toBe('unsupported')
    expect(pushObstacle(browser({ permission: 'denied' }))).toBe('blocked')
    expect(pushObstacle(browser({ push: false, agent: AGENTS.iphone, touch: 5 }))).toBe('homeScreen')
    expect(pushObstacle(browser({ push: false, agent: AGENTS.mac, touch: 5 }))).toBe('homeScreen')
    expect(pushObstacle(browser({ push: false, agent: AGENTS.mac }))).toBe('unsupported')
  })

  it('is named by its browser and system', () => {
    expect(browserLabel(AGENTS.firefox)).toBe('Firefox · Linux')
    expect(browserLabel(AGENTS.edge)).toBe('Edge · Windows')
    expect(browserLabel(AGENTS.android)).toBe('Chrome · Android')
    expect(browserLabel(AGENTS.iphone, 5)).toBe('Safari · iPhone')
    expect(browserLabel(AGENTS.mac, 5)).toBe('Safari · iPad')
    expect(browserLabel(AGENTS.mac)).toBe('Safari · macOS')
  })
})

const saved: AlertChannel = {
  id: 'ch_5', name: 'Office', type: 'browser', enabled: true, minSeverity: 'warning', categories: ['security'], escalation: false,
  accounts: false, updatedAt: '2026-12-21T10:00:00.000Z', updatedBy: 'root', configured: true, secret: null,
  settings: { browsers: [{ id: 'br_1', label: 'Safari · macOS', addedBy: 'root', addedAt: '2026-12-21T10:00:00.000Z' }] },
}
const button = (text: string) => [...document.querySelectorAll('button')].find(b => b.textContent === text)
const labelled = (text: string) =>
  document.getElementById([...document.querySelectorAll('label')].find(l => l.textContent!.startsWith(text))!.htmlFor)! as HTMLInputElement
const click = (target: HTMLElement) => act(async () => { target.click() })
async function type(text: string, value: string) {
  await act(async () => {
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!.call(labelled(text), value)
    labelled(text).dispatchEvent(new Event('input', { bubbles: true }))
  })
}

const press = (target: HTMLElement) => act(async () => {
  target.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true }))
})
async function choose(kind: string) {
  await press(labelled('Channel type'))
  await press([...document.querySelectorAll<HTMLElement>('[role="option"]')].find(o => o.textContent === kind)!)
}

describe('the channel form', () => {
  let root: Root
  const requestPermission = vi.fn()
  const subscribe = vi.fn()
  const unsubscribe = vi.fn()
  const getSubscription = vi.fn()
  const register = vi.fn()
  const onChanged = vi.fn()
  const subscription = { toJSON: () => ({ endpoint: 'https://push.example.net/send/abc', keys: { p256dh: 'PUBLIC', auth: 'AUTH' } }) }
  const added = { endpoint: 'https://push.example.net/send/abc', p256dh: 'PUBLIC', auth: 'AUTH', label: expect.any(String) }

  const show = (channel: AlertChannel | null) => act(async () => {
    root.render(
      <I18nProvider><ToastProvider>
        <ChannelForm base="/api/alerting" scope="server" channel={channel} open onOpenChange={() => {}} onChanged={onChanged} onSaved={() => {}} />
      </ToastProvider></I18nProvider>,
    )
  })

  beforeEach(() => {
    vi.clearAllMocks()
    requestPermission.mockResolvedValue('granted')
    getSubscription.mockResolvedValue(null)
    subscribe.mockResolvedValue(subscription)
    vi.stubGlobal('isSecureContext', true)
    vi.stubGlobal('PushManager', class {})
    vi.stubGlobal('Notification', { permission: 'default', requestPermission })
    Object.defineProperty(navigator, 'serviceWorker', {
      configurable: true, value: { register, ready: Promise.resolve({ pushManager: { getSubscription, subscribe } }) },
    })
    vi.mocked(apiGet).mockResolvedValue({ publicKey: 'BAECAw' })
    root = createRoot(document.body.appendChild(document.createElement('div')))
  })
  afterEach(async () => {
    await act(async () => root.unmount())
    document.body.replaceChildren()
  })

  it('adds this browser to a saved channel at once and lists it', async () => {
    const both = { ...saved, settings: { browsers: [...(saved.settings as { browsers: [] }).browsers, { id: 'br_2', label: 'Firefox · Linux', addedBy: 'root', addedAt: '2026-12-22T10:00:00.000Z' }] } }
    vi.mocked(apiPost).mockResolvedValue({ channel: both })
    await show(saved)
    expect(document.body.textContent).toContain('Safari · macOS')
    await click(button('Add this browser')!)
    expect(register).toHaveBeenCalledWith('/alert-worker.js')
    expect(subscribe).toHaveBeenCalledWith({ userVisibleOnly: true, applicationServerKey: new Uint8Array([4, 1, 2, 3]) })
    expect(apiPost).toHaveBeenCalledWith('/api/alerting/channels/ch_5/browsers', added)
    expect(document.body.textContent).toContain('Firefox · Linux')
    expect(document.body.textContent).not.toContain('push.example.net')
    expect(onChanged).toHaveBeenCalled()
  })

  it('replaces a subscription made for another server key', async () => {
    getSubscription.mockResolvedValue({ options: { applicationServerKey: new Uint8Array([9]).buffer }, unsubscribe })
    vi.mocked(apiPost).mockResolvedValue({ channel: saved })
    await show(saved)
    await click(button('Add this browser')!)
    expect(unsubscribe).toHaveBeenCalled()
    expect(subscribe).toHaveBeenCalled()
  })

  it('removes a browser and names it for a screen reader', async () => {
    vi.mocked(apiDelete).mockResolvedValue({ channel: { ...saved, settings: { browsers: [] } } })
    await show(saved)
    await click(document.querySelector<HTMLElement>('[aria-label="Remove Safari · macOS"]')!)
    expect(apiDelete).toHaveBeenCalledWith('/api/alerting/browsers/br_1')
    expect(document.body.textContent).toContain('No browser yet')
  })

  it('says how to go on when the person blocks the question, and subscribes nothing', async () => {
    requestPermission.mockResolvedValue('denied')
    await show(saved)
    await click(button('Add this browser')!)
    expect(document.querySelector('[role="status"]')!.textContent).toContain('blocked in this browser')
    expect(button('Add this browser')).toBeUndefined()
    expect(subscribe).not.toHaveBeenCalled()
    expect(apiPost).not.toHaveBeenCalled()
  })

  it('keeps this browser for a new channel until the channel is saved', async () => {
    vi.mocked(apiPost).mockImplementation(async (path: string) => path.endsWith('/channels') ? { channel: { ...saved, id: 'ch_9' } } : { channel: saved })
    await show(null)
    await choose('Browser notification')
    await type('Name', 'Office')
    await click(button('Add this browser')!)
    expect(apiPost).not.toHaveBeenCalled()
    expect(document.body.textContent).toContain('Added when you save the channel')
    await click(button('Save channel')!)
    expect(vi.mocked(apiPost).mock.calls.map(([path]) => path)).toEqual(['/api/alerting/channels', '/api/alerting/channels/ch_9/browsers'])
    expect(vi.mocked(apiPost).mock.calls[0]![1]).toMatchObject({ type: 'browser', settings: {} })
    expect(vi.mocked(apiPost).mock.calls[1]![1]).toEqual(added)
  })

  it('saves an ntfy topic on the shown server without a token', async () => {
    vi.mocked(apiPost).mockResolvedValue({ channel: saved })
    await show(null)
    await choose('ntfy')
    expect(labelled('Server address').value).toBe('https://ntfy.sh')
    await type('Name', 'Phone')
    await type('Topic', 'ops-7f3k')
    await click(button('Save channel')!)
    const body = vi.mocked(apiPost).mock.calls[0]![1]
    expect(body).toMatchObject({ type: 'ntfy', settings: { server: 'https://ntfy.sh', topic: 'ops-7f3k' } })
    expect(body).not.toHaveProperty('secret')
  })
})

describe('the worker that shows an alert', () => {
  const load = () => {
    const handlers: Record<string, (event: unknown) => void> = {}
    const page = { url: 'https://panel.example.com:2087/whm/monitoring/alerts?tab=x', focus: vi.fn() }
    const self = {
      location: { origin: 'https://panel.example.com:2087' },
      addEventListener: (name: string, run: (event: unknown) => void) => { handlers[name] = run },
      registration: { showNotification: vi.fn(async () => {}) },
      clients: { matchAll: vi.fn(async () => [page]), openWindow: vi.fn(async () => {}) },
    }
    new Function('self', worker)(self)
    const fire = async (name: string, event: object) => {
      let work: unknown
      handlers[name]!({ ...event, waitUntil: (p: unknown) => { work = p } })
      await work
    }
    return { handlers, page, self, fire }
  }

  it('answers no request of a page', () => {
    expect(Object.keys(load().handlers).sort()).toEqual(['install', 'notificationclick', 'push'])
  })

  it('shows the alert, also when a push cannot be read', async () => {
    const { self, fire } = load()
    await fire('push', { data: { json: () => ({ title: 'Disk full', body: '/ is at 95%', tag: 'al_1', url: '/whm/monitoring/alerts' }) } })
    expect(self.registration.showNotification).toHaveBeenCalledWith('Disk full', { body: '/ is at 95%', tag: 'al_1', renotify: true, data: '/whm/monitoring/alerts' })
    await fire('push', { data: null })
    expect(self.registration.showNotification).toHaveBeenLastCalledWith('xPanel', { body: undefined, tag: undefined, renotify: false, data: undefined })
  })

  it('opens only a page of the panel, and the open one first', async () => {
    const { self, page, fire } = load()
    const notification = (data: string) => ({ notification: { data, close: vi.fn() } })
    await fire('notificationclick', notification('/whm/monitoring/alerts'))
    expect(page.focus).toHaveBeenCalled()
    await fire('notificationclick', notification('https://elsewhere.example/'))
    expect(self.clients.openWindow).not.toHaveBeenCalled()
    await fire('notificationclick', notification('/alerts'))
    expect(self.clients.openWindow).toHaveBeenCalledWith('https://panel.example.com:2087/alerts')
  })
})
