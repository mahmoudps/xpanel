/**
 * Canonical HTTP security header enforcement for API, document, and asset responses.
 * Preserves intentional CSP policies, cross-origin form referrer rules, and static asset caching.
 */
export function applyApiSecurityHeaders(response: Response, req?: Request): Response {
  const pathname = req ? new URL(req.url, 'http://localhost').pathname : ''
  const contentType = response.headers.get('content-type')?.toLowerCase() ?? ''
  const disposition = response.headers.get('content-disposition')?.toLowerCase() ?? ''
  const isAttachment = disposition.startsWith('attachment')
  const isPrivateTokenRoute = pathname.startsWith('/api/handoff/')
    || pathname.startsWith('/login/handoff')
    || pathname.startsWith('/login/temporary/')
    || pathname.startsWith('/share/')
  const existingCache = response.headers.get('cache-control')
  const hasAssetCaching = existingCache !== null
    && /(?:^|,)\s*(?:public|max-age=|s-maxage=|immutable)\b/i.test(existingCache)
  const isPublicHealth = pathname === '/api/health'
  const isSensitivePayload = !hasAssetCaching && !isPublicHealth && (
    pathname.startsWith('/api/')
    || isAttachment
    || isPrivateTokenRoute
    || response.headers.has('set-cookie')
    || Boolean(req?.headers.get('authorization') || req?.headers.get('cookie'))
    || contentType.includes('application/json')
    || contentType.includes('application/problem+json')
  )

  const apply = (headers: Headers): void => {
    if (headers.get('x-content-type-options') !== 'nosniff') {
      headers.set('x-content-type-options', 'nosniff')
    }
    if (!headers.has('referrer-policy')) {
      headers.set('referrer-policy', isAttachment || isPrivateTokenRoute ? 'no-referrer' : 'same-origin')
    }
    if (!hasAssetCaching) {
      if (!existingCache) {
        headers.set('cache-control', isSensitivePayload ? 'private, no-store' : 'no-store')
      } else if (isSensitivePayload && existingCache.trim().toLowerCase() === 'no-store') {
        headers.set('cache-control', 'private, no-store')
      }
    }
  }

  try {
    apply(response.headers)
    return response
  } catch {
    const headers = new Headers(response.headers)
    apply(headers)
    return new Response(response.body, {
      status: response.status,
      statusText: response.statusText,
      headers,
    })
  }
}
