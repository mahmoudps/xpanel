import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { hostWarningToast } from '../lib/host-warnings.ts'
import {
  ApiError,
  apiDelete,
  apiGet,
  apiPatch,
  apiPost,
  apiPut,
  apiRequest,
  onHostWarnings,
  onListenerMismatch,
  onUnauthorizedSession,
  setCsrfToken,
  setReaderLocale,
} from '../lib/api-client.ts'

function jsonResponse(body: unknown, status = 200, statusText = 'OK'): Response {
  return new Response(JSON.stringify(body), {
    status,
    statusText,
    headers: { 'content-type': 'application/json' },
  })
}

describe('api-client', () => {
  let cleanups: Array<() => void>

  beforeEach(() => {
    cleanups = []
    setCsrfToken(null)
  })

  afterEach(() => {
    for (const cleanup of cleanups) cleanup()
    setCsrfToken(null)
    vi.restoreAllMocks()
  })

  it('sends the interface language as Accept-Language once it is set', async () => {
    const fetchSpy = vi.spyOn(globalThis, 'fetch').mockImplementation(async () => jsonResponse({ ok: true }))
    cleanups.push(() => setReaderLocale(null))

    await apiGet('/api/jobs')
    expect((fetchSpy.mock.calls[0]?.[1]?.headers as Record<string, string>)['Accept-Language']).toBeUndefined()

    setReaderLocale('ar')
    await apiGet('/api/jobs')
    expect((fetchSpy.mock.calls[1]?.[1]?.headers as Record<string, string>)['Accept-Language']).toBe('ar')
  })

  it('hands on what the server left out of a change', async () => {
    const hostWarnings = [{ code: 'account_part_failed', unit: 'xpanel-app-alice-shop.service', message: 'exit code 1' }] as const
    vi.spyOn(globalThis, 'fetch').mockImplementation(async () => jsonResponse({ ok: true, hostWarnings }))
    const heard = vi.fn()
    cleanups.push(onHostWarnings(heard))
    await apiGet('/api/domains')
    expect(heard).not.toHaveBeenCalled()
    await apiPost('/api/domains', {})
    expect(heard).toHaveBeenCalledWith(hostWarnings)
    expect(hostWarningToast(hostWarnings, 'en')).toMatchObject({
      tone: 'warn', title: 'Saved, but a part of the account does not work', description: 'xpanel-app-alice-shop.service: exit code 1',
    })
  })

  it('injects X-XPanel-CSRF only on mutating requests when token is present and updates from response', async () => {
    const fetchSpy = vi.spyOn(globalThis, 'fetch').mockImplementation(async () =>
      jsonResponse({ ok: true, csrfToken: 'rotated-csrf-token' }),
    )

    setCsrfToken('initial-csrf-token')

    await apiGet('/api/account/home')
    const getInit = fetchSpy.mock.calls[0]?.[1]
    const getHeaders = (getInit?.headers ?? {}) as Record<string, string>
    expect(getInit?.method).toBe('GET')
    expect(getInit?.credentials).toBe('same-origin')
    expect(getInit?.cache).toBe('no-store')
    expect(getHeaders['X-XPanel-CSRF']).toBeUndefined()

    await apiPost('/api/domains', { domain: 'example.com' })
    await apiPut('/api/domains/1/site-settings', { phpVersion: '8.4' })
    await apiPatch('/api/domains/1', { forceHttps: true })
    await apiDelete('/api/domains/1')

    expect(fetchSpy).toHaveBeenCalledTimes(5)
    for (const [idx, expectedMethod] of [
      [1, 'POST'],
      [2, 'PUT'],
      [3, 'PATCH'],
      [4, 'DELETE'],
    ] as const) {
      const init = fetchSpy.mock.calls[idx]?.[1]
      const headers = (init?.headers ?? {}) as Record<string, string>
      expect(init?.method).toBe(expectedMethod)
      expect(headers['X-XPanel-CSRF']).toBe('rotated-csrf-token')
    }

    const postHeaders = (fetchSpy.mock.calls[1]?.[1]?.headers ?? {}) as Record<string, string>
    expect(postHeaders['Content-Type']).toBe('application/json')
    expect(fetchSpy.mock.calls[1]?.[1]?.body).toBe(JSON.stringify({ domain: 'example.com' }))

    setCsrfToken(null)
    await apiPost('/api/auth/logout', {})
    const noTokenHeaders = (fetchSpy.mock.calls[5]?.[1]?.headers ?? {}) as Record<string, string>
    expect(noTokenHeaders['X-XPanel-CSRF']).toBeUndefined()
  })

  it('preserves raw string, Blob, and FormData bodies without forcing application/json Content-Type', async () => {
    const fetchSpy = vi.spyOn(globalThis, 'fetch').mockImplementation(async () =>
      new Response(null, { status: 204 }),
    )

    const form = new FormData()
    form.append('file', 'content')
    await apiPost('/api/files/upload', form)
    const formHeaders = (fetchSpy.mock.calls[0]?.[1]?.headers ?? {}) as Record<string, string>
    expect(formHeaders['Content-Type']).toBeUndefined()
    expect(fetchSpy.mock.calls[0]?.[1]?.body).toBe(form)

    const res = await apiRequest<undefined>('/api/ping', { method: 'POST', body: 'raw-text' })
    expect(res).toBeUndefined()
    const strHeaders = (fetchSpy.mock.calls[1]?.[1]?.headers ?? {}) as Record<string, string>
    expect(strHeaders['Content-Type']).toBeUndefined()
  })

  it('invokes 401 session handler unless silentAuth is true and supports clean unsubscribe', async () => {
    const unauthorized = vi.fn()
    const unsub = onUnauthorizedSession(unauthorized)
    cleanups.push(unsub)

    vi.spyOn(globalThis, 'fetch').mockImplementation(async () =>
      jsonResponse({ code: 'UNAUTHORIZED', message: 'Session expired.' }, 401, 'Unauthorized'),
    )

    await expect(apiGet('/api/auth/me', { silentAuth: true })).rejects.toMatchObject({
      name: 'ApiError',
      status: 401,
      code: 'UNAUTHORIZED',
      unknownOutcome: false,
    })
    expect(unauthorized).not.toHaveBeenCalled()

    await expect(apiGet('/api/account/home')).rejects.toMatchObject({
      name: 'ApiError',
      status: 401,
      message: 'Session expired.',
    })
    expect(unauthorized).toHaveBeenCalledTimes(1)

    unsub()
    await expect(apiGet('/api/account/home')).rejects.toBeInstanceOf(ApiError)
    expect(unauthorized).toHaveBeenCalledTimes(1)
  })

  it('takes a refusal without words as the closed panel and leaves the session', async () => {
    const unauthorized = vi.fn()
    cleanups.push(onUnauthorizedSession(unauthorized))
    const fetchSpy = vi.spyOn(globalThis, 'fetch').mockImplementation(async () => new Response(null, { status: 404 }))
    await expect(apiGet('/api/account/home')).rejects.toMatchObject({
      status: 404, message: expect.stringContaining('private address'),
    })
    expect(unauthorized).toHaveBeenCalledTimes(1)
    await expect(apiGet('/api/auth/me', { silentAuth: true })).rejects.toMatchObject({ status: 404 })
    fetchSpy.mockImplementation(async () => jsonResponse({ code: 'NOT_FOUND', message: 'domain not found' }, 404, 'Not Found'))
    await expect(apiGet('/api/domains/x')).rejects.toMatchObject({ message: 'domain not found' })
    expect(unauthorized).toHaveBeenCalledTimes(1)
  })

  it('marks only declared engine or setup gaps as host-gated', () => {
    expect(new ApiError(503, 'Engine missing', { code: 'ENGINE_UNAVAILABLE' }).hostGated).toBe(true)
    expect(new ApiError(412, 'Helper missing', { code: 'PRECONDITION_FAILED' }).hostGated).toBe(true)
    expect(new ApiError(503, 'Upstream down', { code: 'SERVICE_UNAVAILABLE' }).hostGated).toBe(false)
    expect(new ApiError(500, 'Boom').hostGated).toBe(false)
  })

  it('invokes 421 listener mismatch handler with server message', async () => {
    const mismatch = vi.fn()
    const unsub = onListenerMismatch(mismatch)
    cleanups.push(unsub)

    vi.spyOn(globalThis, 'fetch').mockImplementation(async () =>
      jsonResponse({ code: 'LISTENER_MISMATCH', message: 'Wrong panel listener port.' }, 421, 'Misdirected Request'),
    )

    await expect(apiGet('/api/server/overview')).rejects.toMatchObject({
      name: 'ApiError',
      status: 421,
      code: 'LISTENER_MISMATCH',
      message: 'Wrong panel listener port.',
      unknownOutcome: false,
    })
    expect(mismatch).toHaveBeenCalledTimes(1)
    expect(mismatch).toHaveBeenCalledWith('Wrong panel listener port.')

    unsub()
    await expect(apiGet('/api/server/overview')).rejects.toBeInstanceOf(ApiError)
    expect(mismatch).toHaveBeenCalledTimes(1)
  })

  it('reports a read that answers 503 as a failure, never as an unknown outcome', async () => {
    vi.spyOn(globalThis, 'fetch').mockResolvedValueOnce(
      jsonResponse({ code: 'SERVICE_UNAVAILABLE', message: 'The store is down.' }, 503, 'Service Unavailable'),
    )
    await expect(apiGet('/api/webmail/calendars')).rejects.toMatchObject({ status: 503, unknownOutcome: false })
  })

  it.each([502, 504])('reports a change the web server gave up on (%i) as an unknown outcome, in the reader\'s language', async (status) => {
    const page = new Response('<html><body>Gateway</body></html>', { status, statusText: 'Gateway', headers: { 'content-type': 'text/html' } })
    vi.spyOn(globalThis, 'fetch').mockImplementation(async () => page.clone())
    cleanups.push(() => setReaderLocale(null))
    setReaderLocale('ar')
    await expect(apiPost('/api/domains', {})).rejects.toMatchObject({
      status, unknownOutcome: true, message: 'لم تُعد العملية تأكيدًا نهائيًا. راجع حالة الخادم الحالية قبل إعادة المحاولة.',
    })
    await expect(apiGet('/api/domains')).rejects.toMatchObject({
      status, unknownOutcome: false, message: 'لم يصل رد من الخادم. تحقق من اتصالك ثم أعد المحاولة.',
    })
  })

  it('takes a 502 the API itself answered as the failure it states', async () => {
    vi.spyOn(globalThis, 'fetch').mockResolvedValueOnce(jsonResponse({ code: 'UPSTREAM_ERROR', message: 'The provider refused.' }, 502, 'Bad Gateway'))
    await expect(apiPost('/api/domains', {})).rejects.toMatchObject({ status: 502, unknownOutcome: false, message: 'The provider refused.' })
  })

  it('says in the reader\'s language that a connection was lost, and what a refusal without words means', async () => {
    cleanups.push(() => setReaderLocale(null))
    const fetchSpy = vi.spyOn(globalThis, 'fetch').mockRejectedValue(new TypeError('Failed to fetch'))
    await expect(apiPost('/api/domains', {})).rejects.toMatchObject({ message: 'The operation did not return a final confirmation. Review the current server state before retrying.' })
    await expect(apiGet('/api/domains')).rejects.toMatchObject({ message: 'The server did not answer. Check your connection, then try again.' })
    fetchSpy.mockResolvedValue(new Response('', { status: 413, statusText: 'Request Entity Too Large' }))
    setReaderLocale('ar')
    await expect(apiPost('/api/files/upload', 'x')).rejects.toMatchObject({ unknownOutcome: false, message: 'تعذّر إكمال الطلب (HTTP 413).' })
  })

  it('enforces unknownOutcome truthfulness on 503 responses, explicit unknownOutcome payloads, and network errors', async () => {
    vi.spyOn(globalThis, 'fetch')
      .mockResolvedValueOnce(new Response('Service Unavailable', { status: 503, statusText: 'Service Unavailable' }))
      .mockResolvedValueOnce(
        jsonResponse(
          {
            code: 'RECONCILE_UNVERIFIED',
            message: 'Reconcile outcome unverified.',
            unknownOutcome: true,
            verificationRequired: true,
            stateChanged: false,
          },
          500,
          'Internal Server Error',
        ),
      )
      .mockResolvedValueOnce(
        jsonResponse(
          {
            code: 'VALIDATION_ERROR',
            message: 'Invalid domain name.',
            fields: [{ field: 'domain', code: 'INVALID_DOMAIN', message: 'Invalid domain' }],
          },
          400,
          'Bad Request',
        ),
      )
      .mockRejectedValueOnce(new TypeError('Failed to fetch'))
      .mockRejectedValueOnce(new TypeError('Failed to fetch'))
      .mockResolvedValueOnce(new Response('Service Unavailable', { status: 503, statusText: 'Service Unavailable' }))
      .mockResolvedValueOnce(
        jsonResponse({ code: 'SERVICE_UNAVAILABLE', message: 'Store unavailable.', stateChanged: false }, 503, 'Service Unavailable'),
      )
      .mockRejectedValueOnce(new DOMException('Aborted', 'AbortError'))

    // 503 on a change sets unknownOutcome = true, even without JSON body
    await expect(apiPost('/api/domains', { domain: 'example.com' })).rejects.toMatchObject({
      status: 503,
      code: 'HTTP_503',
      unknownOutcome: true,
    })

    // Explicit unknownOutcome + verificationRequired on 500
    await expect(apiPost('/api/server/reconcile', {})).rejects.toMatchObject({
      status: 500,
      code: 'RECONCILE_UNVERIFIED',
      unknownOutcome: true,
      verificationRequired: true,
      stateChanged: false,
    })

    // Deterministic 400 validation error keeps unknownOutcome = false
    await expect(apiPost('/api/domains', { domain: 'bad' })).rejects.toMatchObject({
      status: 400,
      code: 'VALIDATION_ERROR',
      unknownOutcome: false,
      verificationRequired: false,
      fields: [{ field: 'domain', code: 'INVALID_DOMAIN', message: 'Invalid domain' }],
    })

    // Network failure on mutation must report unknownOutcome: true & verificationRequired: true
    await expect(apiPost('/api/domains', { domain: 'example.com' })).rejects.toMatchObject({
      status: 0,
      code: 'NETWORK_ERROR',
      unknownOutcome: true,
      verificationRequired: true,
    })

    // Network failure on read keeps unknownOutcome: false
    await expect(apiGet('/api/account/home')).rejects.toMatchObject({
      status: 0,
      code: 'NETWORK_ERROR',
      unknownOutcome: false,
      verificationRequired: false,
    })

    // 503 on a read, or on a change the server reports unchanged, is a plain failure
    await expect(apiGet('/api/webmail/calendars')).rejects.toMatchObject({ status: 503, unknownOutcome: false })
    await expect(apiPost('/api/domains', { domain: 'example.com' })).rejects.toMatchObject({
      status: 503,
      unknownOutcome: false,
      stateChanged: false,
    })

    // AbortError propagates directly without wrapping
    await expect(apiGet('/api/account/home')).rejects.toMatchObject({
      name: 'AbortError',
    })
  })
})
