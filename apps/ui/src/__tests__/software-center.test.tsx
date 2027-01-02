import { renderToStaticMarkup } from 'react-dom/server'
import { describe, expect, it } from 'vitest'
import { I18nProvider } from '../lib/i18n.tsx'
import { BundlePackages, neededByPanel } from '../surfaces/xwhm/software/package-jobs.tsx'
import { ComponentTable } from '../surfaces/xwhm/software/software-center-pages.tsx'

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

  it('names the packages the panel needs in a refused change, also one that would go with the chosen ones', () => {
    expect(neededByPanel({
      blockers: ["nginx is part of the panel's own stack", "libnginx-mod-stream is part of the panel's own stack"],
      packageNames: ['nginx', 'nginx-common'],
      packages: { remove: [{ name: 'nginx' }, { name: 'libnginx-mod-stream' }] },
    })).toEqual(['nginx', 'libnginx-mod-stream'])
  })

  it('names none when the change is refused for something else', () => {
    expect(neededByPanel({
      blockers: ['nginx uses ModSecurity now; turn it off on the firewall page, then remove it'],
      packageNames: ['libnginx-mod-http-modsecurity'], packages: { remove: [] },
    })).toEqual([])
  })

  it('says that the system does not offer a component, and gives it no button', () => {
    const row = {
      id: 'rspamd', page: 'catalog', category: 'security', name: 'Rspamd', description: '', phpVersion: null,
      packages: [], state: 'unavailable', permanent: false, activeJob: null, installed: [], candidates: null, services: [],
      requires: [], conflicts: [], requiredBy: [], estimate: { memoryMb: 180, diskMb: 160 },
    } as const
    const table = (packages: readonly string[], state: 'unavailable' | 'absent') => renderToStaticMarkup(
      <I18nProvider>
        <ComponentTable rows={[{ ...row, packages, state }]} locale="en" busy={false} canManage pendingId={null} onAction={() => {}} />
      </I18nProvider>,
    )
    const missing = table([], 'unavailable')
    expect(missing).toContain('The package sources of this system do not offer it')
    expect(missing).not.toContain('>Install<')
    const offered = table(['rspamd'], 'absent')
    expect(offered).not.toContain('do not offer it')
    expect(offered).toMatch(/Install\s*</)
  })
})
