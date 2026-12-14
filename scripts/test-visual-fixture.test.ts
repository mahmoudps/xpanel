import { request } from 'node:http'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { createVisualFixture } from '../tests/browser/visual-fixture.mjs'

type Fixture = Awaited<ReturnType<typeof createVisualFixture>>
const fixtures: Fixture[] = []
const openFixture = async (options: Record<string, unknown> = {}) => {
  const fixture = await createVisualFixture(options)
  fixtures.push(fixture)
  return fixture
}
const read = (fixture: Fixture, path: string, method = 'GET') => new Promise<{ status: number; headers: import('node:http').IncomingHttpHeaders; body: string }>((resolve, reject) => {
  const incoming = request(new URL(path, fixture.baseUrl), { method }, response => {
    const chunks: Buffer[] = []
    response.on('data', chunk => chunks.push(Buffer.from(chunk)))
    response.on('error', reject)
    response.on('end', () => resolve({ status: response.statusCode!, headers: response.headers, body: Buffer.concat(chunks).toString('utf8') }))
  })
  incoming.on('error', reject)
  incoming.setTimeout(5000, () => incoming.destroy(new Error('Synthetic fixture request timed out.')))
  incoming.end()
})
const componentHtml = '<!doctype html><html lang="en"><head><title>Synthetic component</title></head><body class="component-sample"><main>Complete synthetic component</main></body></html>'

beforeEach(() => { vi.spyOn(globalThis, 'fetch').mockRejectedValue(new Error('Unexpected outbound transport.')) })
afterEach(async () => {
  for (const fixture of fixtures.splice(0).reverse()) await fixture.close()
  expect(globalThis.fetch).not.toHaveBeenCalled()
  vi.restoreAllMocks()
})

describe('built SPA synthetic visual fixture', () => {
  it('serves the built SPA deterministically for known catalog routes with synthetic headers and CSP', async () => {
    const first = await openFixture()
    const second = await openFixture()
    for (const path of ['/panel?lang=en', '/files/web-disk?lang=ar&theme=dark']) {
      const a = await read(first, path), b = await read(second, path)
      expect(a.status).toBe(200)
      expect(b.status).toBe(a.status)
      expect(b.body).toBe(a.body)
      expect(a.body).toContain('data-visual-fixture="synthetic"')
      expect(a.body).toContain('<div id="root"></div>')
      expect(a.headers['content-type']).toContain('text/html')
      expect(a.headers['content-security-policy']).toContain("script-src 'self'")
      expect(a.headers['x-visual-fixture']).toBe('synthetic')
      expect(a.headers['x-visual-fixture-scope']).toBeUndefined()
      expect(a.headers['set-cookie']).toBeUndefined()
    }
  })

  it('keeps GET/HEAD, built assets, the existing read-only API, unknown paths and POST boundaries intact', async () => {
    const fixture = await openFixture()
    const page = await read(fixture, '/files/web-disk')
    expect(page.status).toBe(200)
    const head = await read(fixture, '/files/web-disk', 'HEAD')
    expect(head.status).toBe(200); expect(head.body).toBe('')
    const assetMatch = /src="(\/assets\/[^"]+\.js)"/.exec(page.body)
    expect(assetMatch).not.toBeNull()
    const asset = await read(fixture, assetMatch![1]!)
    expect(asset.status).toBe(200)
    expect(asset.headers['content-type']).toContain('javascript')
    expect(asset.headers['x-content-type-options']).toBe('nosniff')
    const ips = await read(fixture, '/api/ips')
    expect(ips.status).toBe(200); expect(JSON.parse(ips.body).hostBinding).toBe('unverified')
    const preflight = await read(fixture, '/api/accounts/preflight?username=demo&primaryDomain=demo.test')
    expect(preflight.status).toBe(200); expect(JSON.parse(preflight.body).preview.linuxUser).toBe('demo')
    expect((await read(fixture, '/api/other')).status).toBe(404)
    expect((await read(fixture, '/unknown/not-a-route')).status).toBe(404)
    expect((await read(fixture, '/__visual-components/sample')).status).toBe(404)
    const traversal = await read(fixture, '/..%2fpackage.json')
    expect(traversal.status).toBe(404)
    const refused = await read(fixture, '/files/web-disk', 'POST')
    expect(refused.status).toBe(405); expect(refused.headers.allow).toBe('GET, HEAD')
  })

  it.each([
    { host: '0.0.0.0' },
    { port: 70000 },
    { distDir: 'apps/ui/nonexistent-dist' },
  ])('rejects unsafe fixture configuration or handles missing dist cleanly: %j', async options => {
    if ('distDir' in options) {
      const fixture = await openFixture(options)
      expect((await read(fixture, '/panel')).status).toBe(404)
    } else {
      await expect(createVisualFixture(options)).rejects.toThrow()
    }
  })
})

describe('explicit synthetic component documents', () => {
  it('serves only the configured component path with an explicit scope and visible watermark', async () => {
    const urls: URL[] = []
    const fixture = await openFixture({
      componentDocument: { path: '/__visual-components/sample', render: ({ url }: { url: URL }) => { urls.push(url); return componentHtml } },
    })
    const response = await read(fixture, '/__visual-components/sample?lang=ar&theme=dark')
    expect(response.status).toBe(200)
    expect(response.headers['x-visual-fixture']).toBe('synthetic')
    expect(response.headers['x-visual-fixture-scope']).toBe('component')
    expect(response.headers['set-cookie']).toBeUndefined()
    expect(response.body).toContain('data-visual-fixture-scope="component"')
    expect(response.body).toContain('Synthetic component fixture')
    expect(response.body).toContain('not a product route')
    expect(response.body).toContain('Complete synthetic component')
    expect(response.body).toContain('class="component-sample"')
    expect(urls).toHaveLength(1); expect(urls[0]!.searchParams.get('lang')).toBe('ar')
    const head = await read(fixture, '/__visual-components/sample', 'HEAD')
    expect(head.status).toBe(200); expect(head.body).toBe(''); expect(head.headers['x-visual-fixture-scope']).toBe('component')
    expect((await read(fixture, '/__visual-components/other')).status).toBe(404)
    expect((await read(fixture, '/__visual-components/sample', 'POST')).status).toBe(405)
    expect(urls).toHaveLength(2)
  })

  it('preserves product-route SPA serving when a component document is configured', async () => {
    const plain = await openFixture()
    const component = await openFixture({ componentDocument: { path: '/__visual-components/htaccess', render: () => componentHtml } })
    for (const path of ['/software/htaccess', '/domains/site-settings']) {
      const original = await read(plain, path), scoped = await read(component, path)
      expect(original.status).toBe(200)
      expect(scoped.status).toBe(original.status)
      expect(scoped.body).toBe(original.body)
      expect(scoped.headers['x-visual-fixture-scope']).toBeUndefined()
    }
  })

  it.each([
    null, {}, { path: '/software/htaccess', render: () => componentHtml },
    { path: '/__visual-components/../sample', render: () => componentHtml },
    { path: '/__visual-components/sample?mode=loaded', render: () => componentHtml },
    { path: '/__visual-components/sample', render: 'document' },
  ].map(componentDocument => ({ componentDocument })))('rejects invalid component configuration: ', async ({ componentDocument }) => {
    await expect(createVisualFixture({ componentDocument })).rejects.toThrow(/component/i)
  })

  it.each([undefined, null, 42, {}, '', '<main>fragment</main>'].map(result => ({ result })))('rejects incomplete component document results: ', async ({ result }) => {
    const fixture = await openFixture({ componentDocument: { path: '/__visual-components/sample', render: () => result } })
    const response = await read(fixture, '/__visual-components/sample')
    expect(response.status).toBe(500)
    expect(response.body).toBe('Synthetic visual fixture could not render this document.')
  })

  it('rejects a rejected asynchronous component document without leaking its error', async () => {
    const fixture = await openFixture({ componentDocument: { path: '/__visual-components/sample', render: () => Promise.reject(new Error('Synthetic component refusal.')) } })
    const response = await read(fixture, '/__visual-components/sample')
    expect(response.status).toBe(500); expect(response.body).not.toContain('refusal')
  })
})
