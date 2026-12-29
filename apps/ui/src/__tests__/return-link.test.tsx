import { renderToStaticMarkup } from 'react-dom/server'
import { describe, expect, it, vi } from 'vitest'
import { ReturnLink } from '../components/ReturnLink.tsx'
import { I18nProvider } from '../lib/i18n.tsx'

const auth: { me: { impersonation: { returnUrl?: string | null } | null } } = { me: { impersonation: null } }
vi.mock('../lib/auth-context.tsx', () => ({ useAuth: () => auth }))

const render = (surface: 'xpanel' | 'xmail') => renderToStaticMarkup(<I18nProvider><ReturnLink surface={surface} /></I18nProvider>)

describe('the way back from an opened session', () => {
  it('names the panel the session was opened from', () => {
    auth.me.impersonation = { returnUrl: 'https://panel.example.test:2087/whm/accounts' }
    expect(render('xpanel')).toContain('href="https://panel.example.test:2087/whm/accounts"')
    expect(render('xpanel')).toContain('Return to xWHM')
    expect(render('xmail')).toContain('Return to xPanel')
  })

  it('is absent for a support link and for a session of its own', () => {
    auth.me.impersonation = { returnUrl: null }
    expect(render('xpanel')).toBe('')
    auth.me.impersonation = null
    expect(render('xpanel')).toBe('')
  })
})
