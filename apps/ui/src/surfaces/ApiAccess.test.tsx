import { renderToStaticMarkup } from 'react-dom/server'
import { describe, expect, it, vi } from 'vitest'
import { I18nProvider } from '../lib/i18n.tsx'
import { ToastProvider } from '../components/Toast.tsx'
import { ApiAccessPanel } from './ApiAccess.tsx'

const mock = vi.hoisted(() => ({ role: 'team' }))
vi.mock('../lib/live-resource.ts', () => ({
  useLiveResource: () => ({
    data: { role: mock.role, resources: ['webmail'], tokens: [] },
    loading: false, error: null, reload: async () => {},
  }),
}))

function view(role: string, surface: 'account' | 'server' | 'mailbox') {
  mock.role = role
  return renderToStaticMarkup(
    <I18nProvider>
      <ToastProvider><ApiAccessPanel surface={surface} /></ToastProvider>
    </I18nProvider>,
  )
}

describe('API integrations for delegated roles', () => {
  it('only offers HTTP clients to mailbox and team logins', () => {
    const mailbox = view('mailbox', 'mailbox')
    const member = view('team', 'account')
    expect(mailbox).toContain('/api/webmail/developer/openapi')
    expect(member).toContain('/api/account/developer/openapi')
    for (const html of [mailbox, member]) {
      expect(html).toContain('access.get')
      expect(html).not.toContain('xpanel-mcp account')
      expect(html).not.toContain('accounts.list')
      expect(html).not.toContain('/api/server/')
    }
  })

  it('keeps shell guidance for the account and server surfaces', () => {
    expect(view('user', 'account')).toContain('xpanel-mcp account')
    expect(view('root', 'server')).toContain('xpanel-mcp server')
  })
})
