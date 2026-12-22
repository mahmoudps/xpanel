import { renderToStaticMarkup } from 'react-dom/server'
import { describe, expect, it, vi } from 'vitest'
import { I18nProvider } from '../lib/i18n.tsx'
import { CodeBlock } from '../components/CodeBlock.tsx'
import { ToastProvider } from '../components/Toast.tsx'
import { ApiAccessPanel } from './ApiAccess.tsx'

const mock = vi.hoisted(() => ({ role: 'team', tokens: [] as object[] }))
vi.mock('../lib/live-resource.ts', () => ({
  useLiveResource: () => ({
    data: { role: mock.role, resources: ['webmail'], tokens: mock.tokens },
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

  it('offers to revoke only a token that still works', () => {
    mock.tokens = (['active', 'revoked', 'expired'] as const).map(state => ({
      id: state, name: `ci-${state}`, state, scopes: ['accounts:read'], accounts: [], domains: [], allowedIps: [],
      createdAt: '2026-01-01T00:00:00.000Z', expiresAt: null, lastUsedAt: null, lastUsedIp: null,
    }))
    const html = view('root', 'server')
    mock.tokens = []
    expect(html).toContain('ci-revoked')
    expect(html.match(/Revoke<\/button>/g)).toHaveLength(1)
  })

  it('renders copyable English examples in isolated scroll regions on every surface', () => {
    for (const [role, surface] of [['root', 'server'], ['user', 'account'], ['mailbox', 'mailbox']] as const) {
      const html = view(role, surface)
      const count = surface === 'mailbox' ? 3 : 4
      expect(html.match(/<section data-code-block="" dir="ltr"/g)).toHaveLength(count)
      expect(html.match(/<pre [^>]*role="region"[^>]*dir="ltr"[^>]*overflow-auto/g)).toHaveLength(count)
      expect(html.match(/<code lang="en" dir="ltr"/g)).toHaveLength(count)
      expect(html.match(/>Copy<\/button>/g)).toHaveLength(count)
      expect(html).toContain('const token = process.env.XPANEL_TOKEN')
      expect(html).toContain('if (!token) throw new Error')
      expect(html).toContain('Bearer ${XPANEL_TOKEN}')
    }
  })

  it('keeps raw responses inert and leaves copy controls out of restricted previews', () => {
    const html = renderToStaticMarkup(
      <I18nProvider><CodeBlock title="Response" language="JSON" code={'<b>data</b>'} copyable={false} /></I18nProvider>,
    )
    expect(html).toContain('&lt;b&gt;data&lt;/b&gt;')
    expect(html).not.toContain('<b>data</b>')
    expect(html).not.toContain('<button')
    expect(html).not.toContain('role="status"')
  })

  it('keeps local server identity out of delegated examples', () => {
    const reseller = view('reseller', 'server')
    expect(reseller).toContain('/api/server/panel/developer/openapi')
    expect(reseller).toContain('/api/mcp')
    expect(reseller).toContain('Bearer ${XPANEL_TOKEN}')
    for (const html of [reseller, view('user', 'server'), view('root', 'account')]) {
      expect(html).not.toContain('xpanel-mcp ')
    }
  })

  it('keeps shell guidance for the account and server surfaces', () => {
    expect(view('user', 'account')).toContain('xpanel-mcp account')
    expect(view('root', 'server')).toContain('xpanel-mcp server')
  })
})
