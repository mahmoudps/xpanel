import { readFileSync } from 'node:fs'
import { resolve } from 'node:path'
import { describe, expect, it } from 'vitest'
import { applyApiSecurityHeaders } from './security-headers.ts'

const REPO_ROOT = resolve(import.meta.dirname, '../../..')

describe('API HTTP security headers and NGINX entrypoint example', { tags: ['unit'] }, () => {
interface HeaderCase {
  readonly name: string
  readonly url: string
  readonly requestHeaders: Record<string, string>
  readonly responseHeaders: Record<string, string>
  readonly expectedReferrer: string
  readonly expectedCache: string
}

const HEADER_CASES: readonly HeaderCase[] = [
    {
      name: 'authenticated JSON API response',
      url: 'http://localhost/api/accounts',
      requestHeaders: { cookie: 'xpanel_session=abc' },
      responseHeaders: { 'content-type': 'application/json; charset=utf-8' },
      expectedReferrer: 'same-origin',
      expectedCache: 'private, no-store',
    },
    {
      name: 'public health endpoint',
      url: 'http://localhost/api/health',
      requestHeaders: {},
      responseHeaders: { 'content-type': 'application/json' },
      expectedReferrer: 'same-origin',
      expectedCache: 'no-store',
    },
    {
      name: 'attachment download',
      url: 'http://localhost/api/files/download',
      requestHeaders: {},
      responseHeaders: { 'content-disposition': 'attachment; filename="archive.tar.zst"' },
      expectedReferrer: 'no-referrer',
      expectedCache: 'private, no-store',
    },
    {
      name: 'handoff token route',
      url: 'http://localhost/api/handoff/redeem',
      requestHeaders: {},
      responseHeaders: { 'content-type': 'text/html; charset=utf-8' },
      expectedReferrer: 'no-referrer',
      expectedCache: 'private, no-store',
    },
    {
      name: 'temporary login route',
      url: 'http://localhost/login/temporary/token',
      requestHeaders: {},
      responseHeaders: { 'content-type': 'text/html; charset=utf-8' },
      expectedReferrer: 'no-referrer',
      expectedCache: 'private, no-store',
    },
    {
      name: 'share route',
      url: 'http://localhost/share/item',
      requestHeaders: {},
      responseHeaders: { 'content-type': 'text/html; charset=utf-8' },
      expectedReferrer: 'no-referrer',
      expectedCache: 'private, no-store',
    },
    {
      name: 'static versioned asset retains immutable public cache-control',
      url: 'http://localhost/assets/themes/v2/styles.css?v=1234',
      requestHeaders: {},
      responseHeaders: { 'content-type': 'text/css; charset=utf-8', 'cache-control': 'public, max-age=31536000, immutable' },
      expectedReferrer: 'same-origin',
      expectedCache: 'public, max-age=31536000, immutable',
    },
]
  it.each(HEADER_CASES)('applies canonical headers for $name without loosening existing CSP', testCase => {
    const headers = new Headers({
      'content-security-policy': "default-src 'none'; sandbox",
      ...testCase.responseHeaders,
    })
    const res = applyApiSecurityHeaders(
      new Response('ok', { status: 200, headers }),
      new Request(testCase.url, { headers: testCase.requestHeaders }),
    )
    expect(res.headers.get('x-content-type-options')).toBe('nosniff')
    expect(res.headers.get('referrer-policy')).toBe(testCase.expectedReferrer)
    expect(res.headers.get('cache-control')).toBe(testCase.expectedCache)
    expect(res.headers.get('content-security-policy')).toBe("default-src 'none'; sandbox")
  })

  it('wraps immutable Response headers cleanly', () => {
    const frozen = Response.json({ ok: true })
    const res = applyApiSecurityHeaders(frozen, new Request('http://localhost/api/ping'))
    expect(res.headers.get('x-content-type-options')).toBe('nosniff')
    expect(res.headers.get('referrer-policy')).toBe('same-origin')
    expect(res.headers.get('cache-control')).toBe('private, no-store')
  })

  it('sets proxy_hide_header X-Content-Type-Options, nosniff, and HSTS on all three NGINX server blocks', () => {
    const nginxConf = readFileSync(resolve(REPO_ROOT, 'deploy/nginx/entrypoints.conf.example'), 'utf8')
    const blocks = [...nginxConf.matchAll(/server\s*\{[\s\S]*?\n\}/g)].map(m => m[0])
    expect(blocks).toHaveLength(3)
    for (const [index, port] of ['2083', '2087', '2096'].entries()) {
      const block = blocks[index]!
      expect(block, `port ${port}`).toContain(`listen 192.0.2.10:${port} ssl;`)
      const hideIdx = block.indexOf('proxy_hide_header X-Content-Type-Options;')
      const addIdx = block.indexOf('add_header X-Content-Type-Options nosniff always;')
      expect(hideIdx, `port ${port} hide`).toBeGreaterThan(-1)
      expect(addIdx, `port ${port} add`).toBeGreaterThan(hideIdx)
      expect(block, `port ${port} HSTS`).toContain('add_header Strict-Transport-Security "max-age=31536000" always;')
    }
  })
})
