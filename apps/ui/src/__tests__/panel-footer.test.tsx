import { renderToStaticMarkup } from 'react-dom/server'
import { beforeEach, describe, expect, it, vi } from 'vitest'
import { PanelFooter } from '../components/PanelFooter.tsx'
import { I18nProvider } from '../lib/i18n.tsx'

const auth: { me: { release?: string | null } | null; context: { branding: { hidePoweredBy: boolean } } } = {
  me: null,
  context: { branding: { hidePoweredBy: false } },
}
vi.mock('../lib/auth-context.tsx', () => ({ useAuth: () => auth }))

const render = () => renderToStaticMarkup(<I18nProvider><PanelFooter /></I18nProvider>)

describe('panel footer', () => {
  beforeEach(() => {
    auth.me = null
    auth.context.branding.hidePoweredBy = false
  })

  it('names the running release and links to the repository and the maker', () => {
    auth.me = { release: '1.2.3' }
    const html = render()
    expect(html.replace(/<[^>]+>/g, '')).toContain('xPanel v1.2.3')
    expect(html).toContain('href="https://github.com/mahmoudps/xpanel"')
    expect(html).toContain('Technology by')
    expect(html).toContain('href="https://atyaf.co"')
    expect(html.match(/rel="noopener noreferrer"/g)).toHaveLength(2)
  })

  it('tells a reader who is not signed in, or a build outside an installation, no release', () => {
    expect(render()).not.toContain('ds-footer__release')
    auth.me = { release: null }
    expect(render()).not.toContain('ds-footer__release')
  })

  it('leaves with the branding that hides the maker', () => {
    auth.context.branding.hidePoweredBy = true
    expect(render()).toBe('')
  })
})
