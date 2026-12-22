import { renderToStaticMarkup } from 'react-dom/server'
import { describe, expect, it, vi } from 'vitest'
import { ToastProvider } from '../components/Toast.tsx'
import { I18nProvider } from '../lib/i18n.tsx'
import { findRouteMatch } from '../surfaces/manifests.ts'
import { IntrusionDetectionPage } from '../surfaces/xwhm/security/IntrusionDetectionPage.tsx'

const observation = vi.hoisted(() => ({ state: 'not_installed', stale: false }))
vi.mock('../lib/live-resource.ts', async (original) => ({
  ...await original<typeof import('../lib/live-resource.ts')>(),
  useLiveResource: () => ({
    data: {
      autoban: { state: 'default', enforcement: 'disabled', policy: { enabled: false }, banned: [] },
      intrusion: { state: observation.state, jails: [], unsupportedJails: 0, jailsTruncated: false },
    },
    stale: observation.stale,
    loading: false,
  }),
}))

function render(state: string, stale = false) {
  Object.assign(observation, { state, stale })
  const { section, page } = findRouteMatch('xwhm', '/whm/security/intrusion')!
  return renderToStaticMarkup(
    <I18nProvider>
      <ToastProvider><IntrusionDetectionPage surface="xwhm" section={section} page={page} /></ToastProvider>
    </I18nProvider>,
  )
}

describe('intrusion detection', () => {
  it('shows a missing Fail2ban installation separately from SSH auto-ban on the initial tab', () => {
    const html = render('not_installed')
    expect(html).toContain('Fail2ban not installed')
    expect(html).toContain('SSH auto-ban disabled')
    expect(html).not.toContain('Fail2ban jails (0)')
  })

  it('only presents a count on a verified read', () => {
    expect(render('read')).toContain('Fail2ban jails (0)')
    for (const html of [render('unavailable'), render('not_installed', true)]) {
      expect(html).toContain('Fail2ban status unavailable')
      expect(html).not.toContain('Fail2ban not installed')
      expect(html).not.toContain('Fail2ban jails (0)')
      expect(html).not.toContain('No addresses currently banned')
    }
  })
})
