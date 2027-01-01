import { useMemo, type ReactNode } from 'react'
import { ApiError, apiGet } from '../../../lib/api-client.ts'
import { formatDateTime, toAsciiDigits } from '../../../lib/formatters.ts'
import { useI18n } from '../../../lib/i18n.tsx'
import { useLiveResource } from '../../../lib/live-resource.ts'
import type { PhpVersionChoice } from '../../../lib/php-versions.ts'
import type { CapabilityState, LocaleCode, RoutePageDef, RouteSectionDef, Surface } from '../../../lib/types.ts'
import { Bdi, DateCell } from '../../../components/Bdi.tsx'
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
  readonly phpVersions?: readonly PhpVersionChoice[]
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

export function formatApiError(err: unknown, fallback: string): { message: string; unknownOutcome: boolean; hostGated?: boolean } {
  if (err instanceof ApiError) {
    return {
      message: toAsciiDigits(err.message || fallback),
      unknownOutcome: err.unknownOutcome,
      hostGated: err.hostGated,
    }
  }
  if (err instanceof Error && err.message) {
    return { message: toAsciiDigits(err.message), unknownOutcome: false }
  }
  return { message: toAsciiDigits(fallback), unknownOutcome: false }
}

const NO_DOMAINS: readonly OwnedDomainItem[] = []
const NO_PHP_VERSIONS: readonly PhpVersionChoice[] = []

export function useOwnedDomains() {
  const { data, loading, error, reload } = useLiveResource(async (signal) => {
    const res = await apiGet<DomainsWorkspaceResponse>('/api/domains', { signal })
    return {
      domains: Array.isArray(res.domains) ? res.domains : NO_DOMAINS,
      revision: typeof res.revision === 'string' ? res.revision : null,
      phpVersions: Array.isArray(res.phpVersions) ? res.phpVersions : NO_PHP_VERSIONS,
    }
  })

  return {
    domains: data?.domains ?? NO_DOMAINS,
    phpVersions: data?.phpVersions ?? NO_PHP_VERSIONS,
    revision: data?.revision ?? null,
    loading,
    error: error ? formatApiError(error, 'Could not load domains').message : null,
    reload,
  }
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
  /** `action` names the change that failed; without it the page's read failed. */
  readonly error?: { readonly message: string; readonly unknownOutcome?: boolean; readonly hostGated?: boolean; readonly action?: string } | null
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
  // A host-gated read is a state, not a failure: it names what is missing beside the status pill
  // instead of a banner above the data (docs/STANDARDS.md, no static notice walls).
  const hostGated = error?.hostGated ? error : null
  const resolvedState = hostGated ? 'host-gated' : error ? 'unavailable' : (capability ?? page.disposition ?? 'verified')

  return (
    <div className="space-y-6">
      <PageHeader
        title={pageTitle}
        breadcrumbs={breadcrumbs}
        statusPill={!loading && (statusPill ?? <LiveReadState state={resolvedState} detail={hostGated?.message} />)}
        primaryAction={primaryAction}
        secondaryActions={secondaryActions}
      />

      {error && !hostGated && (
        <ErrorState
          failedAction={error.action}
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
  return <DateCell>{formatDateTime(value, locale)}</DateCell>
}

export function TechnicalCode({ children, className = '' }: { readonly children: ReactNode; readonly className?: string }) {
  return (
    <code dir="ltr" className={`min-w-0 wrap-anywhere font-mono text-[13px] leading-(--ds-lh-13) text-text ${className}`.trim()}>
      <Bdi>{children}</Bdi>
    </code>
  )
}

export function unitTone(state: string): 'ok' | 'info' | 'warn' | 'bad' | 'neutral' {
  if (state === 'running' || state === 'succeeded') return 'ok'
  if (state === 'starting') return 'info'
  if (state === 'failed') return 'bad'
  if (state === 'stopped') return 'neutral'
  return 'warn'
}
