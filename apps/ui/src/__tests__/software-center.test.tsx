import { renderToStaticMarkup } from 'react-dom/server'
import { describe, expect, it } from 'vitest'
import { I18nProvider } from '../lib/i18n.tsx'
import { BundlePackages } from '../surfaces/xwhm/software/package-jobs.tsx'

describe('software center', () => {
  it('shows installed versions and preselects only missing packages for a partial component', () => {
    const row = {
      id: 'zip-tools', name: 'Archive tools', packages: ['zip', 'unzip'],
      installed: [{ name: 'zip', versions: ['3.0'] }],
    }
    const html = renderToStaticMarkup(
      <I18nProvider>
        <BundlePackages row={row} disabled={false} review={() => {}} />
      </I18nProvider>,
    )
    expect(html).toContain('Complete install')
    expect(html).toContain('Installed <bdi dir="ltr">3.0</bdi>')
    const labels = html.split('<label')
    expect(labels[1]).not.toContain('checked=')
    expect(labels[2]).toContain('checked=')
    expect(labels[2]).toContain('Missing')
    expect(html).toMatch(/<button[^>]+disabled=""[^>]*>Remove selected/)
  })
})
