import { useCallback, useEffect, useMemo, useRef, useState } from 'react'
import { ApiError } from '../../../lib/api-client.ts'
import { useI18n } from '../../../lib/i18n.tsx'
import { liveWsClient, type LiveEventMessage } from '../../../lib/ws-client.ts'
import { getDefaultHomeRoute } from '../../manifests.ts'
import type { WorkspacePageProps } from './types.ts'

export function useWhmPageMeta({ surface, section, page }: WorkspacePageProps) {
  const { tPage, tSection } = useI18n()
  const title = tPage(surface, page.id, page.name)
  const sectionTitle = tSection(surface, section.id, section.name)
  const homeRoute = getDefaultHomeRoute(surface)
  const capabilityState = page.disposition ?? 'verified'

  const breadcrumbs = useMemo(() => {
    if (page.route === homeRoute) {
      return [{ label: title }]
    }
    return [{ label: sectionTitle }, { label: title }]
  }, [page.route, homeRoute, sectionTitle, title])

  return { title, sectionTitle, breadcrumbs, capabilityState }
}

export interface ApiResourceState<T> {
  readonly data: T | null
  readonly loading: boolean
  readonly error: ApiError | Error | null
  readonly reload: () => void
}

export function useApiResource<T>(
  loader: (signal: AbortSignal) => Promise<T>,
  deps: readonly unknown[],
): ApiResourceState<T> {
  const [data, setData] = useState<T | null>(null)
  const [loading, setLoading] = useState(true)
  const [error, setError] = useState<ApiError | Error | null>(null)
  const [nonce, setNonce] = useState(0)
  const loaderRef = useRef(loader)
  loaderRef.current = loader

  const reload = useCallback(() => {
    setNonce(n => n + 1)
  }, [])

  useEffect(() => {
    const controller = new AbortController()
    setLoading(true)
    setError(null)
    loaderRef
      .current(controller.signal)
      .then((result) => {
        if (!controller.signal.aborted) {
          setData(result)
          setLoading(false)
        }
      })
      .catch((err: unknown) => {
        if (controller.signal.aborted) return
        if (err instanceof DOMException && err.name === 'AbortError') return
        setError(err instanceof Error ? err : new Error(String(err)))
        setLoading(false)
      })
    return () => {
      controller.abort()
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [...deps, nonce])

  return { data, loading, error, reload }
}

export function useLiveEvents(
  matcher: (event: LiveEventMessage) => boolean,
  onEvent: (event: LiveEventMessage) => void,
): void {
  const matcherRef = useRef(matcher)
  const handlerRef = useRef(onEvent)
  matcherRef.current = matcher
  handlerRef.current = onEvent

  useEffect(() => {
    liveWsClient.connect()
    return liveWsClient.subscribe((event) => {
      if (matcherRef.current(event)) {
        handlerRef.current(event)
      }
    })
  }, [])
}
