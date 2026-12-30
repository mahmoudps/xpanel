// @vitest-environment jsdom
// @vitest-environment-options { "url": "https://panel.example.com:2083/" }
import { act } from 'react'
import { createRoot } from 'react-dom/client'
import { MemoryRouter } from 'react-router'
import { afterEach, expect, it, vi } from 'vitest'
import { I18nProvider } from '../lib/i18n.tsx'
import { HandoffLanding } from '../surfaces/login/HandoffLanding.tsx'

vi.mock('../lib/auth-context.tsx', () => ({ useAuth: () => ({ surface: 'xpanel', theme: 'light', context: { branding: {}, supportEmail: null } }) }))
vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true)

const token = 'a'.repeat(43)

async function open(address: string) {
  window.history.replaceState(null, '', address)
  const posted: { action: string; token: string }[] = []
  vi.spyOn(HTMLFormElement.prototype, 'submit').mockImplementation(function (this: HTMLFormElement) {
    posted.push({ action: this.action, token: String(new FormData(this).get('token')) })
  })
  const place = document.createElement('div')
  const root = createRoot(place)
  await act(async () => { root.render(<I18nProvider><MemoryRouter><HandoffLanding /></MemoryRouter></I18nProvider>) })
  const text = place.textContent
  await act(async () => { root.unmount() })
  return { posted, text }
}

afterEach(() => { vi.restoreAllMocks() })

it('posts the token of the link once and takes it out of the address', async () => {
  const { posted } = await open(`/login/open#${token}`)
  expect(posted).toEqual([{ action: `${window.location.origin}/login/handoff`, token }])
  expect(window.location.href).toBe(`${window.location.origin}/login/open`)
})

it('sends nothing for a link that was cut', async () => {
  for (const address of ['/login/open', `/login/open#${token.slice(1)}`]) {
    const { posted, text } = await open(address)
    expect(posted).toEqual([])
    expect(text).toContain('sign-in link has expired')
  }
})
