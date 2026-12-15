import assert from 'node:assert/strict'
import { request } from 'node:http'
import { afterEach, beforeEach, describe, it, mock } from 'node:test'
import { createVisualFixture } from '../tests/browser/visual-fixture.mjs'

const fixtures = []
const openFixture = async (options = {}) => {
  const fixture = await createVisualFixture(options)
  fixtures.push(fixture)
  return fixture
}

const read = (fixture, path, method = 'GET') => new Promise((resolve, reject) => {
  const incoming = request(new URL(path, fixture.baseUrl), { method }, response => {
    const chunks = []
    response.on('data', chunk => chunks.push(Buffer.from(chunk)))
    response.on('error', reject)
    response.on('end', () => resolve({ status: response.statusCode, headers: response.headers, body: Buffer.concat(chunks).toString('utf8') }))
  })
  incoming.on('error', reject)
  incoming.setTimeout(5000, () => incoming.destroy(new Error('Synthetic fixture request timed out.')))
  incoming.end()
})

const componentHtml = '<!doctype html><html lang="en"><head><title>Synthetic component</title></head><body class="component-sample"><main>Complete synthetic component</main></body></html>'

let fetchSpy
beforeEach(() => {
  fetchSpy = mock.method(globalThis, 'fetch', async () => {
    throw new Error('Unexpected outbound transport.')
  })
})
afterEach(async () => {
  for (const fixture of fixtures.splice(0).reverse()) await fixture.close()
  assert.equal(fetchSpy.mock.callCount(), 0)
  mock.restoreAll()
})

describe('built SPA synthetic visual fixture', () => {
  it('serves the built SPA deterministically for known catalog routes with synthetic headers and CSP', async () => {
    const first = await openFixture()
    const second = await openFixture()
    for (const path of ['/panel?lang=en', '/files/web-disk?lang=ar&theme=dark']) {
      const a = await read(first, path), b = await read(second, path)
      assert.equal(a.status, 200)
      assert.equal(b.status, a.status)
      assert.equal(b.body, a.body)
      assert.ok(a.body.includes('data-visual-fixture="synthetic"'))
      assert.ok(a.body.includes('<div id="root"></div>'))
      assert.ok(a.headers['content-type'].includes('text/html'))
      assert.ok(a.headers['content-security-policy'].includes("script-src 'self'"))
      assert.equal(a.headers['x-visual-fixture'], 'synthetic')
      assert.equal(a.headers['x-visual-fixture-scope'], undefined)
      assert.equal(a.headers['set-cookie'], undefined)
    }
  })

  it('keeps GET/HEAD, built assets, the existing read-only API, unknown paths and POST boundaries intact', async () => {
    const fixture = await openFixture()
    const page = await read(fixture, '/files/web-disk')
    assert.equal(page.status, 200)
    const head = await read(fixture, '/files/web-disk', 'HEAD')
    assert.equal(head.status, 200); assert.equal(head.body, '')
    const assetMatch = /src="(\/assets\/[^"]+\.js)"/.exec(page.body)
    assert.notEqual(assetMatch, null)
    const asset = await read(fixture, assetMatch[1])
    assert.equal(asset.status, 200)
    assert.ok(asset.headers['content-type'].includes('javascript'))
    assert.equal(asset.headers['x-content-type-options'], 'nosniff')
    const ips = await read(fixture, '/api/ips')
    assert.equal(ips.status, 200); assert.equal(JSON.parse(ips.body).hostBinding, 'unverified')
    const preflight = await read(fixture, '/api/accounts/preflight?username=demo&primaryDomain=demo.test')
    assert.equal(preflight.status, 200); assert.equal(JSON.parse(preflight.body).preview.linuxUser, 'demo')
    assert.equal((await read(fixture, '/api/other')).status, 404)
    assert.equal((await read(fixture, '/unknown/not-a-route')).status, 404)
    assert.equal((await read(fixture, '/__visual-components/sample')).status, 404)
    const traversal = await read(fixture, '/..%2fpackage.json')
    assert.equal(traversal.status, 404)
    const refused = await read(fixture, '/files/web-disk', 'POST')
    assert.equal(refused.status, 405); assert.equal(refused.headers.allow, 'GET, HEAD')
  })

  for (const options of [
    { host: '0.0.0.0' },
    { port: 70000 },
    { distDir: 'apps/ui/nonexistent-dist' },
  ]) {
    it(`rejects unsafe fixture configuration or handles missing dist cleanly: ${JSON.stringify(options)}`, async () => {
      if ('distDir' in options) {
        const fixture = await openFixture(options)
        assert.equal((await read(fixture, '/panel')).status, 404)
      } else {
        await assert.rejects(() => createVisualFixture(options))
      }
    })
  }
})

describe('explicit synthetic component documents', () => {
  it('serves only the configured component path with an explicit scope and visible watermark', async () => {
    const urls = []
    const fixture = await openFixture({
      componentDocument: { path: '/__visual-components/sample', render: ({ url }) => { urls.push(url); return componentHtml } },
    })
    const response = await read(fixture, '/__visual-components/sample?lang=ar&theme=dark')
    assert.equal(response.status, 200)
    assert.equal(response.headers['x-visual-fixture'], 'synthetic')
    assert.equal(response.headers['x-visual-fixture-scope'], 'component')
    assert.equal(response.headers['set-cookie'], undefined)
    assert.ok(response.body.includes('data-visual-fixture-scope="component"'))
    assert.ok(response.body.includes('Synthetic component fixture'))
    assert.ok(response.body.includes('not a product route'))
    assert.ok(response.body.includes('Complete synthetic component'))
    assert.ok(response.body.includes('class="component-sample"'))
    assert.equal(urls.length, 1); assert.equal(urls[0].searchParams.get('lang'), 'ar')
    const head = await read(fixture, '/__visual-components/sample', 'HEAD')
    assert.equal(head.status, 200); assert.equal(head.body, ''); assert.equal(head.headers['x-visual-fixture-scope'], 'component')
    assert.equal((await read(fixture, '/__visual-components/other')).status, 404)
    assert.equal((await read(fixture, '/__visual-components/sample', 'POST')).status, 405)
    assert.equal(urls.length, 2)
  })

  it('preserves product-route SPA serving when a component document is configured', async () => {
    const plain = await openFixture()
    const component = await openFixture({ componentDocument: { path: '/__visual-components/htaccess', render: () => componentHtml } })
    for (const path of ['/software/htaccess', '/domains/site-settings']) {
      const original = await read(plain, path), scoped = await read(component, path)
      assert.equal(original.status, 200)
      assert.equal(scoped.status, original.status)
      assert.equal(scoped.body, original.body)
      assert.equal(scoped.headers['x-visual-fixture-scope'], undefined)
    }
  })

  for (const [index, componentDocument] of [
    null,
    {},
    { path: '/software/htaccess', render: () => componentHtml },
    { path: '/__visual-components/../sample', render: () => componentHtml },
    { path: '/__visual-components/sample?mode=loaded', render: () => componentHtml },
    { path: '/__visual-components/sample', render: 'document' },
  ].entries()) {
    it(`rejects invalid component configuration (${index + 1})`, async () => {
      await assert.rejects(() => createVisualFixture({ componentDocument }), /component/i)
    })
  }

  for (const [index, result] of [undefined, null, 42, {}, '', '<main>fragment</main>'].entries()) {
    it(`rejects incomplete component document results (${index + 1})`, async () => {
      const fixture = await openFixture({ componentDocument: { path: '/__visual-components/sample', render: () => result } })
      const response = await read(fixture, '/__visual-components/sample')
      assert.equal(response.status, 500)
      assert.equal(response.body, 'Synthetic visual fixture could not render this document.')
    })
  }

  it('rejects a rejected asynchronous component document without leaking its error', async () => {
    const fixture = await openFixture({ componentDocument: { path: '/__visual-components/sample', render: () => Promise.reject(new Error('Synthetic component refusal.')) } })
    const response = await read(fixture, '/__visual-components/sample')
    assert.equal(response.status, 500); assert.equal(response.body.includes('refusal'), false)
  })
})
