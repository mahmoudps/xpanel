import { existsSync, readFileSync, statSync } from 'node:fs'
import { createServer } from 'node:http'
import { extname, join, resolve, sep } from 'node:path'
const ROOT = resolve(import.meta.dirname, '../..')
const DEFAULT_DIST_DIR = resolve(ROOT, 'apps/ui/dist')
const CATALOG_MANIFEST_PATH = resolve(ROOT, 'rust/crates/xpanel-core/src/catalog_manifest.json')
const catalogManifest = JSON.parse(readFileSync(CATALOG_MANIFEST_PATH, 'utf8'))
const canonicalParents = new Map((catalogManifest.aliases ?? []).map(row => [row.route, row.parentRoute]))
const canonicalNavigationRoute = route => canonicalParents.get(route) ?? route
const CSP_HEADER =
  "default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; font-src 'self'; img-src 'self' data: blob:; connect-src 'self' ws: wss:; object-src 'none'; base-uri 'none'; frame-ancestors 'self'; form-action 'self' https:;"

const CONTENT_TYPES = {
  '.html': 'text/html; charset=utf-8',
  '.js': 'text/javascript; charset=utf-8',
  '.css': 'text/css; charset=utf-8',
  '.json': 'application/json; charset=utf-8',
  '.woff2': 'font/woff2',
  '.svg': 'image/svg+xml',
  '.png': 'image/png',
  '.ico': 'image/x-icon',
}

const KNOWN_SPA_ROUTES = new Set([
  '/login',
  '/panel',
  '/whm',
  '/mail',
  ...(catalogManifest.navigation ?? []).flatMap(surface =>
    surface.sections.flatMap(section => section.pages.map(page => canonicalNavigationRoute(page.route))),
  ),
])

const at = '2026-10-22T12:00:00Z'

const markVisualDocument = (document, component) => {
  const note = component
    ? 'Synthetic component fixture only (not a product route). No production layout, authentication, data or host work.'
    : 'Synthetic visual fixture only. No authentication, production data or host work.'
  const tagged = document.replace(/<body\b(?![^>]*\bdata-visual-fixture\b)/i, '<body data-visual-fixture="synthetic"' + (component ? ' data-visual-fixture-scope="component"' : ''))
  return tagged.replace(/<body\b[^>]*>/i, tag => tag + '<div data-visual-fixture-watermark style="position:sticky;inset-block-start:0;z-index:2000;padding:5px 12px;text-align:center;background:#f4f6f8;color:#384354;border-block-end:1px solid #d5dce4;font:12px/1.4 sans-serif" dir="ltr">' + note + '</div>')
}

const synchronousFixtureResult = value => {
  if (value && (typeof value === 'object' || typeof value === 'function') && typeof value.then === 'function') {
    Promise.resolve(value).catch(() => undefined)
    throw new Error('The synthetic visual callback must return synchronously.')
  }
  return value
}

/**
 * Loopback-only, read-only visual fixture serving the built SPA (`apps/ui/dist`) or a synthetic component HTML document.
 * No API authentication, cookies, secrets or host commands.
 */
export async function createVisualFixture({ port = 0, host = '127.0.0.1', distDir = DEFAULT_DIST_DIR, componentDocument } = {}) {
  if (!['127.0.0.1', '::1', 'localhost'].includes(host)) throw new Error('The visual fixture must bind to loopback.')
  if (!Number.isInteger(port) || port < 0 || port > 65535) throw new Error('Invalid visual fixture port.')
  if (componentDocument !== undefined && (!componentDocument || typeof componentDocument !== 'object' || Array.isArray(componentDocument) || !/^\/__visual-components\/[a-z][a-z0-9-]*$/.test(componentDocument.path) || typeof componentDocument.render !== 'function')) {
    throw new Error('The synthetic component document requires a fixed component path and render function.')
  }
  const absDistDir = resolve(ROOT, distDir)
  const componentPath = componentDocument?.path
  const renderComponent = componentDocument?.render
  const server = createServer((incoming, outgoing) => {
    try {
      if (incoming.method !== 'GET' && incoming.method !== 'HEAD') {
        outgoing.writeHead(405, { allow: 'GET, HEAD', 'content-type': 'text/plain; charset=utf-8', 'cache-control': 'no-store' })
        incoming.resume()
        outgoing.end('This synthetic visual fixture is read-only.')
        return
      }
      const address = server.address()
      const origin = `http://${host === '::1' ? '[::1]' : host}:${address.port}`
      const url = new URL(incoming.url ?? '/', origin)
      const component = url.pathname === componentPath

      if (url.pathname === '/api/ips') {
        outgoing.writeHead(200, { 'content-type': 'application/json; charset=utf-8', 'cache-control': 'no-store', 'x-visual-fixture': 'synthetic' })
        outgoing.end(incoming.method === 'HEAD' ? undefined : JSON.stringify({ scope: 'desired-state', hostBinding: 'unverified', defaultSharedIpv4: { poolId: 'visual-ip', address: '192.0.2.42' }, dedicated: { entitled: false, unallocated: [], count: 0 } }))
        return
      }
      if (url.pathname === '/api/accounts/preflight') {
        const username = (url.searchParams.get('username') ?? '').trim()
        const primaryDomain = (url.searchParams.get('primaryDomain') ?? '').trim()
        outgoing.writeHead(200, { 'content-type': 'application/json; charset=utf-8', 'cache-control': 'no-store', 'x-visual-fixture': 'synthetic' })
        outgoing.end(incoming.method === 'HEAD' ? undefined : JSON.stringify({
          checkedAt: at,
          username: username ? { status: 'available', value: username, reason: null } : { status: 'empty', value: '', reason: null },
          primaryDomain: primaryDomain ? { status: 'available', value: primaryDomain, reason: null } : { status: 'empty', value: '', reason: null },
          capacity: { status: 'fits', ownerUsername: 'root', accountsAfter: 2, assignedDiskMbAfter: 10240, limitsSummary: 'No reseller allocation cap', reason: null },
          preview: {
            linuxUser: username || null,
            home: username ? '/home/' + username : null,
            apacheVhost: primaryDomain ? primaryDomain + ' (Apache vhost)' : null,
            nginxServer: primaryDomain ? primaryDomain + ' (Nginx server)' : null,
            phpPool: username ? 'xpanel-php-fpm-' + username : null,
            dnsZone: primaryDomain || null,
            mailDomain: primaryDomain || null,
          },
        }))
        return
      }

      if (component) {
        const document = synchronousFixtureResult(renderComponent({ url }))
        if (typeof document !== 'string' || !/<html\b[^>]*>/i.test(document) || !/<body\b[^>]*>/i.test(document)) {
          throw new Error('The synthetic component renderer must return a complete HTML document.')
        }
        const body = markVisualDocument(document, true)
        outgoing.writeHead(200, {
          'content-type': 'text/html; charset=utf-8',
          'x-content-type-options': 'nosniff',
          'x-frame-options': 'SAMEORIGIN',
          'cache-control': 'no-store',
          'x-visual-fixture': 'synthetic',
          'x-visual-fixture-scope': 'component',
        })
        outgoing.end(incoming.method === 'HEAD' ? undefined : body)
        return
      }

      const relPath = decodeURIComponent(url.pathname).replace(/^\/+/, '')
      if (relPath) {
        const candidate = resolve(absDistDir, relPath)
        if (!relPath.split('/').includes('..') && candidate.startsWith(`${absDistDir}${sep}`) && existsSync(candidate) && statSync(candidate).isFile()) {
          const ext = extname(candidate).toLowerCase()
          const body = ext === '.html' ? markVisualDocument(readFileSync(candidate, 'utf8'), false) : readFileSync(candidate)
          outgoing.writeHead(200, {
            'content-type': CONTENT_TYPES[ext] ?? 'application/octet-stream',
            'x-content-type-options': 'nosniff',
            'cache-control': 'no-store',
            'x-visual-fixture': 'synthetic',
            ...(ext === '.html' ? { 'content-security-policy': CSP_HEADER, 'x-frame-options': 'SAMEORIGIN' } : {}),
          })
          outgoing.end(incoming.method === 'HEAD' ? undefined : body)
          return
        }
      }

      const normalized = canonicalNavigationRoute(url.pathname)
      const isKnownRoute = KNOWN_SPA_ROUTES.has(url.pathname) || KNOWN_SPA_ROUTES.has(normalized)
      const indexHtml = join(absDistDir, 'index.html')
      if (!isKnownRoute || !existsSync(indexHtml)) {
        outgoing.writeHead(404, { 'content-type': 'text/plain; charset=utf-8', 'cache-control': 'no-store' })
        outgoing.end(incoming.method === 'HEAD' ? undefined : 'No synthetic visual document exists here.')
        return
      }

      const body = markVisualDocument(readFileSync(indexHtml, 'utf8'), false)
      outgoing.writeHead(200, {
        'content-type': 'text/html; charset=utf-8',
        'x-content-type-options': 'nosniff',
        'x-frame-options': 'SAMEORIGIN',
        'content-security-policy': CSP_HEADER,
        'cache-control': 'no-store',
        'x-visual-fixture': 'synthetic',
      })
      outgoing.end(incoming.method === 'HEAD' ? undefined : body)
    } catch {
      if (!outgoing.headersSent) outgoing.writeHead(500, { 'content-type': 'text/plain; charset=utf-8', 'cache-control': 'no-store' })
      outgoing.end('Synthetic visual fixture could not render this document.')
    }
  })
  await new Promise((resolveListen, rejectListen) => {
    server.once('error', rejectListen)
    server.listen(port, host, () => { server.off('error', rejectListen); resolveListen() })
  })
  const address = server.address()
  return {
    baseUrl: `http://${host === '::1' ? '[::1]' : host}:${address.port}`,
    close: () => new Promise((resolveClose, rejectClose) => {
      server.closeIdleConnections()
      server.close(error => error ? rejectClose(error) : resolveClose())
    }),
  }
}
