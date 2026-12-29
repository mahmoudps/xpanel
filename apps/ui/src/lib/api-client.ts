import type { HostWarning } from './host-warnings.ts'
import { translate } from './i18n.tsx'
import type { LocaleCode } from './types.ts'

export interface ApiFieldError {
  readonly field: string
  readonly code?: string
  readonly message?: string
}

export interface SecurityQuestionPrompt {
  readonly position: number
  readonly question: string
}

export interface ApiErrorDetail {
  readonly code?: string
  readonly error?: string
  readonly message?: string
  readonly unknownOutcome?: boolean
  readonly verificationRequired?: boolean
  readonly stateChanged?: boolean
  readonly mfaRequired?: boolean
  readonly securityQuestionsRequired?: boolean
  readonly questions?: readonly SecurityQuestionPrompt[]
  readonly lockedOut?: boolean
  readonly lockedUntil?: string
  readonly reason?: string
  readonly fields?: readonly ApiFieldError[]
}

export class ApiError extends Error {
  readonly status: number
  readonly code: string
  readonly unknownOutcome: boolean
  readonly verificationRequired: boolean
  readonly stateChanged: boolean
  readonly mfaRequired: boolean
  /** The questions a sign-in from an unverified address must answer; null when none were asked. */
  readonly securityQuestions: readonly SecurityQuestionPrompt[] | null
  readonly lockedOut: boolean
  readonly lockedUntil: string | null
  readonly reason: string | null
  readonly fields: readonly ApiFieldError[]
  /** The API declared that this host cannot serve the request (a missing engine, helper or setup), not that it failed. */
  readonly hostGated: boolean

  constructor(status: number, message: string, detail: ApiErrorDetail = {}) {
    super(message)
    this.name = 'ApiError'
    this.status = status
    this.code = detail.code ?? detail.error ?? `HTTP_${status}`
    this.unknownOutcome = detail.unknownOutcome === true
    this.verificationRequired = detail.verificationRequired === true
    this.stateChanged = detail.stateChanged === true
    this.mfaRequired = detail.mfaRequired === true
    this.securityQuestions =
      detail.securityQuestionsRequired === true && Array.isArray(detail.questions) ? detail.questions : null
    this.lockedOut = detail.lockedOut === true
    this.lockedUntil = typeof detail.lockedUntil === 'string' ? detail.lockedUntil : null
    this.reason = typeof detail.reason === 'string' ? detail.reason : null
    this.fields = Array.isArray(detail.fields) ? detail.fields : []
    this.hostGated = this.code === 'ENGINE_UNAVAILABLE' || this.code === 'PRECONDITION_FAILED'
  }
}

let csrfToken: string | null = null
let readerLocale: LocaleCode | null = null
let unauthorizedListener: (() => void) | null = null
let listenerMismatchListener: ((message: string) => void) | null = null
let changeListener: (() => void) | null = null
let hostWarningListener: ((warnings: readonly HostWarning[]) => void) | null = null

export function setCsrfToken(token: string | null): void {
  csrfToken = token
}

/** The interface language, sent as `Accept-Language` so the server answers text in it. */
export function setReaderLocale(locale: LocaleCode | null): void {
  readerLocale = locale
}

/** The interface language outside a component, for the text an error carries. */
export function readerLanguage(): LocaleCode {
  return readerLocale ?? 'en'
}

export function onUnauthorizedSession(listener: () => void): () => void {
  unauthorizedListener = listener
  return () => {
    if (unauthorizedListener === listener) unauthorizedListener = null
  }
}

export function onListenerMismatch(listener: (message: string) => void): () => void {
  listenerMismatchListener = listener
  return () => {
    if (listenerMismatchListener === listener) listenerMismatchListener = null
  }
}

/** Calls `listener` when a change is sent, before its answer arrives. */
export function onChangeSent(listener: () => void): () => void {
  changeListener = listener
  return () => {
    if (changeListener === listener) changeListener = null
  }
}

/** Calls `listener` with what the server left out of a change that it saved. */
export function onHostWarnings(listener: (warnings: readonly HostWarning[]) => void): () => void {
  hostWarningListener = listener
  return () => {
    if (hostWarningListener === listener) hostWarningListener = null
  }
}

export interface ApiRequestOptions {
  readonly method?: 'GET' | 'POST' | 'PUT' | 'PATCH' | 'DELETE'
  readonly body?: unknown
  readonly signal?: AbortSignal
  readonly headers?: Readonly<Record<string, string>>
  /** Set true on passive auth bootstrap probes so 401 does not trigger session-expired redirect. */
  readonly silentAuth?: boolean
}

const MUTATING_METHODS = new Set(['POST', 'PUT', 'PATCH', 'DELETE'])

/** What the reader is told when no words came from the panel itself: a change may have been made. */
function unanswered(isMutation: boolean): string {
  const locale = readerLanguage()
  return isMutation ? translate(locale, 'states.unknownOutcomeBody') : translate(locale, 'states.noAnswer')
}

/** The panel's own account of a failure; null when something on the way answered in its place. */
async function parseErrorBody(response: Response): Promise<ApiErrorDetail | null> {
  const contentType = response.headers.get('content-type') ?? ''
  if (!contentType.includes('application/json') && !contentType.includes('application/problem+json')) {
    return null
  }
  try {
    const data: unknown = await response.json()
    return data && typeof data === 'object' && !Array.isArray(data) ? data : null
  } catch {
    return null
  }
}

export async function apiRequest<T>(path: string, options: ApiRequestOptions = {}): Promise<T> {
  const method = options.method ?? 'GET'
  const isMutation = MUTATING_METHODS.has(method)
  const headers: Record<string, string> = {
    Accept: 'application/json',
    ...(readerLocale ? { 'Accept-Language': readerLocale } : {}),
    ...(options.headers ?? {}),
  }

  let bodyPayload: BodyInit | undefined
  if (options.body !== undefined) {
    if (options.body instanceof FormData || typeof options.body === 'string' || options.body instanceof Blob) {
      bodyPayload = options.body
    } else {
      headers['Content-Type'] = 'application/json'
      bodyPayload = JSON.stringify(options.body)
    }
  }

  if (isMutation && csrfToken) {
    headers['X-XPanel-CSRF'] = csrfToken
  }
  if (isMutation) changeListener?.()

  let response: Response
  try {
    response = await fetch(path, {
      method,
      headers,
      body: bodyPayload,
      credentials: 'same-origin',
      cache: 'no-store',
      signal: options.signal,
    })
  } catch (error) {
    if (error instanceof DOMException && error.name === 'AbortError') {
      throw error
    }
    throw new ApiError(0, unanswered(isMutation), {
      code: 'NETWORK_ERROR',
      unknownOutcome: isMutation,
      verificationRequired: isMutation,
    })
  }

  if (!response.ok) {
    const body = await parseErrorBody(response)
    // The web server answers these itself when the panel is slow or away.
    const cutOff = !body && [502, 503, 504].includes(response.status)
    // The API explains each refusal; the panel's gate in front of it gives an empty one.
    const closed = !body && [403, 404].includes(response.status)
    const detail = body ?? {}
    const locale = readerLanguage()
    const message = detail.message
      || (cutOff ? unanswered(isMutation) : closed ? translate(locale, 'states.closedEntrance')
        : translate(locale, 'states.requestRefused', { status: response.status }))

    if ((response.status === 401 || closed) && !options.silentAuth) {
      unauthorizedListener?.()
    }
    if (response.status === 421) {
      listenerMismatchListener?.(message)
    }

    // A 503, or an answer cut off on its way, leaves a change's outcome unknown unless the server says nothing
    // changed; a read changes nothing.
    const unknownOutcome = detail.unknownOutcome === true
      || (isMutation && (cutOff || response.status === 503) && detail.stateChanged !== false)
    throw new ApiError(response.status, message, { ...detail, unknownOutcome })
  }

  if (response.status === 204) {
    return undefined as T
  }

  const contentType = response.headers.get('content-type') ?? ''
  if (!contentType.includes('application/json')) {
    return (await response.text()) as unknown as T
  }

  const payload = (await response.json()) as T
  if (payload && typeof payload === 'object' && 'csrfToken' in payload) {
    const nextToken = (payload as { csrfToken?: unknown }).csrfToken
    if (typeof nextToken === 'string' && nextToken.length > 0) {
      csrfToken = nextToken
    }
  }
  if (isMutation && payload && typeof payload === 'object' && 'hostWarnings' in payload) {
    hostWarningListener?.((payload as { readonly hostWarnings: readonly HostWarning[] }).hostWarnings)
  }
  return payload
}

export const apiGet = <T>(path: string, opts?: Omit<ApiRequestOptions, 'method' | 'body'>): Promise<T> =>
  apiRequest<T>(path, { ...opts, method: 'GET' })

export const apiPost = <T>(path: string, body?: unknown, opts?: Omit<ApiRequestOptions, 'method' | 'body'>): Promise<T> =>
  apiRequest<T>(path, { ...opts, method: 'POST', body })

export const apiPut = <T>(path: string, body?: unknown, opts?: Omit<ApiRequestOptions, 'method' | 'body'>): Promise<T> =>
  apiRequest<T>(path, { ...opts, method: 'PUT', body })

export const apiPatch = <T>(path: string, body?: unknown, opts?: Omit<ApiRequestOptions, 'method' | 'body'>): Promise<T> =>
  apiRequest<T>(path, { ...opts, method: 'PATCH', body })

export const apiDelete = <T>(path: string, body?: unknown, opts?: Omit<ApiRequestOptions, 'method' | 'body'>): Promise<T> =>
  apiRequest<T>(path, { ...opts, method: 'DELETE', body })

/** Answers `empty` when the signed-in person may not make this read; any other failure stays one. */
export async function readIfAllowed<T>(read: Promise<T>, empty: T): Promise<T> {
  try {
    return await read
  } catch (err) {
    if (err instanceof ApiError && err.status === 403) return empty
    throw err
  }
}
