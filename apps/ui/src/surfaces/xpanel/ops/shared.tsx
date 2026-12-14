import { useCallback, useEffect, useMemo, useState, type ReactNode } from 'react'
import { ApiError, apiGet } from '../../../lib/api-client.ts'
import { formatDateTime, toAsciiDigits } from '../../../lib/formatters.ts'
import { useI18n } from '../../../lib/i18n.tsx'
import type { CapabilityState, LocaleCode, RoutePageDef, RouteSectionDef, Surface } from '../../../lib/types.ts'
import { Bdi } from '../../../components/Bdi.tsx'
import { ErrorState } from '../../../components/ErrorState.tsx'
import { LiveReadState } from '../../../components/LiveReadState.tsx'
import { PageHeader } from '../../../components/PageHeader.tsx'
import { Skeleton, TableSkeleton } from '../../../components/Skeleton.tsx'
import type { ActionMenuItem } from '../../../components/ActionMenu.tsx'
import { getDefaultHomeRoute } from '../../manifests.ts'

export interface WorkspacePageProps {
  readonly surface: Surface
  readonly section: RouteSectionDef
  readonly page: RoutePageDef
}

export interface OwnedDomainItem {
  readonly id: string
  readonly name: string
  readonly kind: 'primary' | 'addon' | 'alias' | 'subdomain' | string
  readonly siteType: 'php' | 'static' | string
  readonly docRoot?: string
  readonly suspended?: boolean
  readonly php?: {
    readonly version: string
    readonly handler: string
    readonly fpm?: Record<string, unknown>
    readonly ini?: Record<string, string>
  }
}

export interface DomainsWorkspaceResponse {
  readonly revision?: string
  readonly domains?: readonly OwnedDomainItem[]
}

export function tr(locale: LocaleCode, en: string, ar: string): string {
  return toAsciiDigits(locale === 'ar' ? ar : en)
}

export function useOpsPageMeta(surface: Surface, section: RouteSectionDef, page: RoutePageDef) {
  const { locale, t, tPage, tSection } = useI18n()
  const pageTitle = tPage(surface, page.id, page.name)
  const sectionTitle = tSection(surface, section.id, section.name)
  const homeRoute = getDefaultHomeRoute(surface)

  const breadcrumbs = useMemo(() => {
    if (page.route === homeRoute) {
      return [{ label: pageTitle }]
    }
    return [{ label: sectionTitle }, { label: pageTitle }]
  }, [page.route, homeRoute, sectionTitle, pageTitle])

  return { locale, t, pageTitle, sectionTitle, breadcrumbs }
}

export function formatApiError(err: unknown, fallback: string): { message: string; unknownOutcome: boolean } {
  if (err instanceof ApiError) {
    return {
      message: toAsciiDigits(err.message || fallback),
      unknownOutcome: err.unknownOutcome,
    }
  }
  if (err instanceof Error && err.message) {
    return { message: toAsciiDigits(err.message), unknownOutcome: false }
  }
  return { message: toAsciiDigits(fallback), unknownOutcome: false }
}

export function useOwnedDomains() {
  const [domains, setDomains] = useState<readonly OwnedDomainItem[]>([])
  const [revision, setRevision] = useState<string | null>(null)
  const [loading, setLoading] = useState(true)
  const [error, setError] = useState<string | null>(null)

  const reload = useCallback(async () => {
    setLoading(true)
    setError(null)
    try {
      const res = await apiGet<DomainsWorkspaceResponse>('/api/domains')
      setDomains(Array.isArray(res.domains) ? res.domains : [])
      setRevision(typeof res.revision === 'string' ? res.revision : null)
    } catch (err) {
      setError(formatApiError(err, 'Could not load domains').message)
    } finally {
      setLoading(false)
    }
  }, [])

  useEffect(() => {
    void reload()
  }, [reload])

  return { domains, revision, loading, error, reload }
}

export interface OpsPageShellProps {
  readonly surface: Surface
  readonly section: RouteSectionDef
  readonly page: RoutePageDef
  readonly capability?: CapabilityState
  readonly statusPill?: ReactNode
  readonly primaryAction?: {
    readonly label: string
    readonly icon?: ReactNode
    readonly onClick: () => void
    readonly disabled?: boolean
  }
  readonly secondaryActions?: readonly ActionMenuItem[]
  readonly loading?: boolean
  readonly skeletonMode?: 'table' | 'dashboard'
  readonly error?: { readonly message: string; readonly unknownOutcome?: boolean } | null
  readonly onRetry?: () => void
  readonly children: ReactNode
}

export function OpsPageShell({
  surface,
  section,
  page,
  capability,
  statusPill,
  primaryAction,
  secondaryActions,
  loading = false,
  skeletonMode = 'dashboard',
  error = null,
  onRetry,
  children,
}: OpsPageShellProps) {
  const { pageTitle, breadcrumbs } = useOpsPageMeta(surface, section, page)
  const resolvedState = capability ?? page.disposition ?? 'verified'

  return (
    <div className="space-y-6">
      <PageHeader
        title={pageTitle}
        breadcrumbs={breadcrumbs}
        statusPill={statusPill ?? <LiveReadState state={resolvedState} />}
        primaryAction={primaryAction}
        secondaryActions={secondaryActions}
      />

      {error && (
        <ErrorState
          message={error.message}
          unknownOutcome={error.unknownOutcome}
          onRetry={onRetry}
        />
      )}

      {loading ? (
        skeletonMode === 'table' ? (
          <TableSkeleton rows={6} columns={4} />
        ) : (
          <div className="space-y-4" aria-busy="true">
            <div className="grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-4 gap-4">
              <Skeleton heightClass="h-28" />
              <Skeleton heightClass="h-28" />
              <Skeleton heightClass="h-28" />
              <Skeleton heightClass="h-28" />
            </div>
            <Skeleton heightClass="h-64" />
          </div>
        )
      ) : (
        children
      )}
    </div>
  )
}

export function FormattedTime({
  value,
  locale,
}: {
  readonly value: string | null | undefined
  readonly locale: LocaleCode
}) {
  if (!value) return <span>—</span>
  return (
    <span data-ds-ts="true">
      <Bdi>{formatDateTime(value, locale)}</Bdi>
    </span>
  )
}

export function TechnicalCode({ children, className = '' }: { readonly children: ReactNode; readonly className?: string }) {
  return (
    <code dir="ltr" className={`font-mono text-[13px] leading-[20px] text-text ${className}`.trim()}>
      <Bdi>{children}</Bdi>
    </code>
  )
}
