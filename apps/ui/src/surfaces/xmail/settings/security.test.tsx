import { renderToStaticMarkup } from 'react-dom/server'
import { MemoryRouter } from 'react-router'
import { expect, it, vi } from 'vitest'
import { ToastProvider } from '../../../components/Toast.tsx'
import { I18nProvider } from '../../../lib/i18n.tsx'
import { findRouteMatch } from '../../manifests.ts'
import { SecurityPage } from './SecurityPage.tsx'

const session = vi.hoisted(() => ({ handoff: false }))
vi.mock('../../../lib/auth-context.tsx', () => ({
  useAuth: () => ({ me: { impersonation: session.handoff } }),
}))
vi.mock('../../../lib/live-resource.ts', async original => ({
  ...await original<typeof import('../../../lib/live-resource.ts')>(),
  useLiveResource: () => ({
    loading: false,
    stale: false,
    data: {
      mailbox: 'inbox@example.invalid', mfaMode: 'optional', totpEnabled: false,
      role: 'mailbox', tokens: [], resources: [],
    },
  }),
}))

function renderSecurity(handoff: boolean) {
  session.handoff = handoff
  const path = '/mail/settings/security'
  const { section, page } = findRouteMatch('xmail', path)!
  return renderToStaticMarkup(
    <MemoryRouter initialEntries={[path]}>
      <I18nProvider>
        <ToastProvider><SecurityPage surface="xmail" section={section} page={page} /></ToastProvider>
      </I18nProvider>
    </MemoryRouter>,
  )
}

it('opens on the password and keeps two-factor and tokens in their own tabs', () => {
  const html = renderSecurity(false)
  expect(html).toMatch(/<bdi dir="ltr"[^>]*>inbox@example\.invalid<\/bdi>/)
  expect(html).toContain('Direct sign-in')
  expect(html).toMatch(/role="tab"[^>]*aria-selected="true"[^>]*>Password</)
  expect(html).toMatch(/role="tab"[^>]*aria-selected="false"[^>]*>Two-factor authentication</)
  expect(html).toMatch(/role="tab"[^>]*aria-selected="false"[^>]*>API &amp; integrations</)
  expect(html).not.toContain('Set up authenticator')
  expect(html).not.toContain('Create API token')
  for (const protocol of ['IMAP', 'SMTP']) expect(html).toContain(`<bdi dir="ltr">${protocol}</bdi>`)
})

it('keeps all password inputs disabled and omits token management during a handoff', () => {
  const html = renderSecurity(true)
  expect(html).toContain('Handoff session')
  expect(html).toContain('Set up authenticator')
  expect(html).not.toContain('role="tab"')
  expect(html).toContain('<bdi dir="ltr">TOTP</bdi>')
  const inputs = html.match(/<input[^>]*type="password"[^>]*>/g) ?? []
  expect(inputs).toHaveLength(3)
  for (const input of inputs) expect(input).toContain('disabled=')
  expect(html).not.toContain('Create API token')
  expect(html).not.toContain('<table')
})
