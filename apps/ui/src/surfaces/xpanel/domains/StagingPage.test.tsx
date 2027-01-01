import { renderToStaticMarkup } from 'react-dom/server'
import { MemoryRouter } from 'react-router'
import { afterEach, describe, expect, it, vi } from 'vitest'
import { ToastProvider } from '../../../components/Toast.tsx'
import { I18nProvider } from '../../../lib/i18n.tsx'
import type { JobStatus } from '../../../lib/jobs.ts'
import { StagingPage } from './StagingPage.tsx'
import type { SiteCopy, WorkspacePageProps } from './types.ts'

const live = vi.hoisted(() => ({ view: null as unknown }))
vi.mock('../../../lib/live-resource.ts', async original => ({
  ...await original<typeof import('../../../lib/live-resource.ts')>(),
  useLiveResource: () => ({ data: live.view, stale: false, loading: false, error: null, reload: vi.fn() }),
}))
vi.mock('../../../lib/jobs.ts', async original => ({
  ...await original<typeof import('../../../lib/jobs.ts')>(),
  useJobRun: () => ({ job: null, follow: vi.fn(), clear: vi.fn() }),
  useRunningJobs: () => [],
}))

const copy = (jobStatus: JobStatus | null, more: Partial<SiteCopy> = {}): SiteCopy => ({
  targetId: 'd2', sourceId: 'd1', databases: [], createdAt: '2026-12-31T09:00:00Z', createdBy: 'alice', jobId: 'j1', jobStatus, pushedAt: null, ...more,
})
const render = (copies: readonly SiteCopy[], locale = 'en') => {
  live.view = { sites: [{ id: 'd1', name: 'shop.example', kind: 'primary' }, { id: 'd2', name: 'staging.shop.example', kind: 'subdomain' }], copies }
  vi.stubGlobal('window', { location: { search: `?lang=${locale}` } })
  const props = { surface: 'xpanel', section: { id: 'domains', name: 'Domains' }, page: { id: 'staging', name: 'Staging sites' } } as unknown as WorkspacePageProps
  return renderToStaticMarkup(
    <MemoryRouter><I18nProvider><ToastProvider><StagingPage {...props} /></ToastProvider></I18nProvider></MemoryRouter>,
  )
}

afterEach(() => { vi.unstubAllGlobals() })

describe('staging copies', () => {
  it.each([
    ['en', 'Copy of', 'Ready', 'Push to live'],
    ['ar', 'نسخة من', 'جاهزة', 'انقل إلى الموقع الحي'],
  ])('names the copy, its live site and what to do next in %s', (locale, ...texts) => {
    const html = render([copy('succeeded')], locale)
    for (const text of ['staging.shop.example', 'shop.example', '2026-12-31', ...texts]) expect(html).toContain(text)
  })

  it('says so when the last copy failed', () => {
    expect(render([copy('failed')])).toContain('Last copy failed')
  })

  it('pushes nothing while the copy is being written', () => {
    const push = (html: string) => html.slice(0, html.indexOf('Push to live</')).match(/<button[^>]*>(?!.*<button)/s)?.[0]
    expect(push(render([copy('running')]))).toContain('disabled=""')
    expect(push(render([copy('succeeded')]))).not.toContain('disabled=""')
  })

  it('offers a first copy when there is none', () => {
    const html = render([])
    expect(html).toContain('No staging copies yet')
    expect(html).toContain('New copy')
  })
})
