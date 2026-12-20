import { renderToStaticMarkup } from 'react-dom/server'
import { describe, expect, it } from 'vitest'
import { ToastProvider } from '../components/Toast.tsx'
import { I18nProvider } from '../lib/i18n.tsx'
import { BundlePackages, PackageControls, PackageProgress, type PackageJob } from '../surfaces/xwhm/software/package-jobs.tsx'

const job: PackageJob = { id: 'a', action: 'install', phase: 'queued', progress: null, cancelRequested: false }
const progress = (changes: Partial<PackageJob>) => renderToStaticMarkup(
  <I18nProvider><PackageProgress job={{ ...job, ...changes }} /></I18nProvider>,
)

describe('software center', () => {
  it('only shows a percentage when the manager has reported one for this phase', () => {
    expect(progress({})).toContain('Pending')
    expect(progress({})).not.toContain('value=')
    expect(progress({ phase: 'verifying' })).not.toContain('%')
    const download = progress({ phase: 'download', progress: 47 })
    expect(download).toContain('Downloading')
    expect(download).toContain('value="47"')
    expect(download).toContain('<bdi dir="ltr" class="tabular-nums">47%</bdi>')
    expect(progress({ phase: 'transaction', action: 'remove' })).toContain('Removing')
    expect(progress({ cancelRequested: true })).toContain('Cancellation requested')
  })

  it('keeps logs accessible and allows cancellation only for a current, cancellable job', () => {
    const controls = (changes: Partial<PackageJob>, disabled = false) => renderToStaticMarkup(
      <I18nProvider>
        <ToastProvider>
          <PackageControls job={{ ...job, ...changes }} disabled={disabled} onLog={() => {}} reload={async () => {}} />
        </ToastProvider>
      </I18nProvider>,
    )
    expect(controls({})).toContain('Logs')
    expect(controls({})).toContain('Cancel')
    expect(controls({})).not.toContain('disabled=""')
    expect(controls({}, true)).toMatch(/<button[^>]+disabled=""[^>]*>Cancel/)
    for (const html of [controls({ phase: 'verifying' }), controls({ cancelRequested: true })]) {
      expect(html).toContain('Logs')
      expect(html).not.toContain('Cancel')
    }
  })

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
