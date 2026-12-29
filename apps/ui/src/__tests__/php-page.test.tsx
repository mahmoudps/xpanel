import { renderToStaticMarkup } from 'react-dom/server'
import { beforeEach, describe, expect, it, vi } from 'vitest'
import { ToastProvider } from '../components/Toast.tsx'
import { apiGet } from '../lib/api-client.ts'
import { I18nProvider } from '../lib/i18n.tsx'
import { findRouteMatch } from '../surfaces/manifests.ts'
import { freeableFunctions, grantEffect, PhpPage } from '../surfaces/xwhm/software/php-page.tsx'
import { renderLoaded } from './live-loaders.ts'

vi.mock('../lib/live-resource.ts', async original =>
  (await import('./live-loaders.ts')).withRecordedLoaders(await original()))
vi.mock('../lib/api-client.ts', async original => ({
  ...await original<typeof import('../lib/api-client.ts')>(),
  apiGet: vi.fn(),
}))

const payloads: Record<string, unknown> = {
  '/api/server/php/inventory': { state: 'read', source: 'dpkg', observedAt: '2026-12-22T00:00:00Z', versions: [] },
  '/api/server/php/manage': {
    state: 'read', revision: 'r1', defaultVersion: '8.3', versions: [], installable: [], domains: [],
    exceptions: [], exceptionsRevision: 'e1',
  },
  '/api/server/php/ini': { version: '8.3', ini: {}, clientMaxBodyMb: 128, previewText: '', revision: 'i1', updatedAt: null },
}

function serve(failing: readonly string[]) {
  vi.mocked(apiGet).mockImplementation(async (path: string) => {
    if (failing.includes(path)) throw new Error(`read failed: ${path}`)
    return payloads[path]
  })
}

function render() {
  const { section, page } = findRouteMatch('xwhm', '/whm/software/php')!
  return renderToStaticMarkup(
    <I18nProvider>
      <ToastProvider><PhpPage surface="xwhm" section={section} page={page} /></ToastProvider>
    </I18nProvider>,
  )
}

describe('PHP page reads', () => {
  beforeEach(() => {
    vi.mocked(apiGet).mockReset()
  })

  it('is verified only when every read succeeds', async () => {
    serve([])
    const html = await renderLoaded(render)
    expect(html).toContain('data-capability-state="verified"')
    expect(html).not.toContain('Some data is missing')
  })

  it('reports the failure and an unavailable state when every read fails', async () => {
    serve(Object.keys(payloads))
    const html = await renderLoaded(render)
    expect(html).toContain('data-capability-state="unavailable"')
    expect(html).toContain('read failed: /api/server/php/manage')
  })

  it('keeps a single failed read visible beside the reads that succeeded', async () => {
    serve(['/api/server/php/manage'])
    const html = await renderLoaded(render)
    expect(html).toContain('data-capability-state="unavailable"')
    expect(html).toContain('Some data is missing')
    expect(html).toContain('read failed: /api/server/php/manage')

    serve(['/api/server/php/ini'])
    const iniOnly = await renderLoaded(render)
    expect(iniOnly).toContain('data-capability-state="verified"')
    expect(iniOnly).toContain('read failed: /api/server/php/ini')
  })

  it('offers what the old server kept from the account beside the six functions', () => {
    const row = (name: string, account: string, disabledFunctions: string[]) =>
      ({ name, account, version: '8.3', handler: 'fpm', inherited: true, disabledFunctions })
    const domains = [
      row('a.example', 'alice', ['show_source']), row('b.example', 'alice', ['ini_set', 'show_source']),
      row('c.example', 'bob', ['mail']),
    ]
    expect(freeableFunctions(domains, 'alice').slice(9)).toEqual(['ini_set', 'show_source'])
    expect(freeableFunctions(domains, '')).toHaveLength(9)
    expect(grantEffect(['show_source'])).toMatch(/CallAgain$/)
    expect(grantEffect(['show_source', 'link'])).toMatch(/CreateLinks$/)
    expect(grantEffect(['link', 'putenv'])).toMatch(/RunCommandsServer$/)
  })

  it('says what a version the server builds itself means before it is installed, and for no other', async () => {
    const manage = payloads['/api/server/php/manage'] as object
    const page = async (installable: readonly string[]) => {
      serve([])
      const read = vi.mocked(apiGet).getMockImplementation()!
      vi.mocked(apiGet).mockImplementation(async (path: string) => path === '/api/server/php/manage'
        ? { ...manage, installable, buildable: [
            { version: '8.4', lifecycle: null, fromSource: false }, { version: '5.4', lifecycle: null, fromSource: true }] }
        : read(path))
      return renderLoaded(render)
    }
    expect(await page(['5.4'])).toContain('PHP 5.4 comes from no package source')
    expect(await page(['8.4', '5.4'])).not.toContain('comes from no package source')
  })
})
