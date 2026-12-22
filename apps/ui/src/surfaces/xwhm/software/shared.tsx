import type { ReactNode } from 'react'
import { Link } from 'react-router'
import { Bdi, DateCell } from '../../../components/Bdi.tsx'
import { ErrorState } from '../../../components/ErrorState.tsx'
import { StatusBadge, type StatusTone } from '../../../components/StatusBadge.tsx'
import { ApiError } from '../../../lib/api-client.ts'
import { useJob } from '../../../lib/jobs.ts'
import { JobProgress } from '../../../components/ProgressMeter.tsx'
import { formatDateTime, toAsciiDigits } from '../../../lib/formatters.ts'
import { translate, useI18n } from '../../../lib/i18n.tsx'
import type { CapabilityState, LocaleCode, RoutePageDef, RouteSectionDef, Surface } from '../../../lib/types.ts'
import { stateLabel } from '../../../lib/state-labels.ts'
import './messages.ts'

export interface WorkspacePageProps {
  readonly surface: Surface
  readonly section: RouteSectionDef
  readonly page: RoutePageDef
}

export function useWhmPageMeta({ surface, section, page }: WorkspacePageProps) {
  const { locale, t, tPage, tSection } = useI18n()
  const pageTitle = tPage(surface, page.id, page.name)
  const sectionTitle = tSection(surface, section.id, section.name)
  const breadcrumbs = [{ label: sectionTitle }, { label: pageTitle }]
  const baseCapability: CapabilityState = page.disposition ?? 'verified'
  return { locale, t, pageTitle, sectionTitle, breadcrumbs, baseCapability }
}

export interface ParsedApiFailure {
  readonly message: string
  readonly unknownOutcome: boolean
  readonly code: string
  readonly reason: string | null
  readonly stateChanged: boolean
  /** The label of the change that failed, empty for one without a label; absent for a read. */
  readonly action?: string
}

/** What a page keeps when a change failed, so its banner names the change and not the read. */
export function parseActionFailure(err: unknown, locale: LocaleCode, action = ''): ParsedApiFailure {
  return { ...parseApiFailure(err, locale), action }
}

export function parseApiFailure(err: unknown, locale: LocaleCode): ParsedApiFailure {
  if (err instanceof ApiError) {
    return {
      message: toAsciiDigits(err.message),
      unknownOutcome: err.unknownOutcome || err.verificationRequired,
      code: err.code,
      reason: err.reason,
      stateChanged: err.stateChanged,
    }
  }
  if (err instanceof Error) {
    return {
      message: toAsciiDigits(err.message),
      unknownOutcome: false,
      code: 'ERROR',
      reason: null,
      stateChanged: false,
    }
  }
  return {
    message: translate(locale, 'xwhmSoftware.shared.requestCouldNotVerified'),
    unknownOutcome: false,
    code: 'UNKNOWN',
    reason: null,
    stateChanged: false,
  }
}

export interface FactEntry {
  readonly id: string
  readonly label: string
  readonly value: ReactNode
  readonly technical?: boolean
}

export function FactGrid({
  items,
  columns = 3,
}: {
  readonly items: readonly FactEntry[]
  readonly columns?: 2 | 3 | 4
}) {
  const gridClass =
    columns === 4
      ? 'grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-4 gap-4'
      : columns === 2
        ? 'grid grid-cols-1 sm:grid-cols-2 gap-4'
        : 'grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-3 gap-4'

  return (
    <dl className={`${gridClass}`}>
      {items.map(item => (
        <div key={item.id} className="min-w-0 space-y-2">
          <dt className="text-[12px] leading-[18px] font-medium text-muted">{item.label}</dt>
          <dd className="text-[14px] leading-[22px] font-medium text-text tabular-nums break-words">
            {item.technical && (typeof item.value === 'string' || typeof item.value === 'number') ? (
              <Bdi className="font-mono">{item.value}</Bdi>
            ) : (
              item.value
            )}
          </dd>
        </div>
      ))}
    </dl>
  )
}

export function Tech({ children }: { readonly children: ReactNode }) {
  return <Bdi className="font-mono">{children}</Bdi>
}

export function TimestampCell({
  value,
  locale,
}: {
  readonly value: string | null | undefined
  readonly locale: LocaleCode
}) {
  if (!value) return <span className="text-muted">—</span>
  return <span className="text-text-2"><DateCell>{formatDateTime(value, locale)}</DateCell></span>
}

export function stateTone(state: string | null | undefined): StatusTone {
  // The API spells some codes with `_` (`saved_only`), others with `-`.
  switch (state?.replace(/_/g, '-')) {
    case 'active':
    case 'running':
    case 'installed':
    case 'ready':
    case 'in-sync':
    case 'read':
    case 'passed':
    case 'ok':
    case 'repaired':
    case 'clean':
    case 'matches':
    case 'succeeded':
    case 'applied':
    case 'connected':
    case 'written':
    case 'managed':
      return 'ok'
    case 'partial':
    case 'security':
    case 'security-only':
    case 'grants-differ':
    case 'saved-only':
    case 'server-only':
    case 'unverified':
    case 'queued':
    case 'starting':
    case 'restarting':
    case 'stopping':
    case 'paused':
    case 'interrupted':
    case 'differs':
    case 'not-configured':
    case 'host-gated':
      return 'warn'
    case 'failed':
    case 'bad':
    case 'corrupt':
    case 'damaged':
    case 'end-of-life':
    case 'dead':
    case 'exited':
    case 'unmanaged':
      return 'bad'
    case 'system':
    case 'configured':
      return 'info'
    default:
      return 'neutral'
  }
}

/** A submitted host job: its live progress, with stop while it runs and a link to its log. */
export function JobReceiptBanner({
  jobId,
  referenceCode,
  message,
  locale,
}: {
  readonly jobId: string
  readonly referenceCode?: string | null
  readonly message?: string
  readonly locale: LocaleCode
}) {
  const live = useJob(jobId).data
  return (
    <div className="grid gap-2">
      {live
        ? <JobProgress job={live} title={message} />
        : <p role="status">{message ?? translate(locale, 'xwhmSoftware.shared.hostJobSubmitted')}</p>}
      <p className="flex flex-wrap items-center gap-4 text-[13px] leading-[20px] text-text-2">
        <span>
          {translate(locale, 'xwhmSoftware.shared.reference')}{' '}
          <Bdi className="font-mono">{referenceCode || jobId}</Bdi>
        </span>
        <Link to={`/whm/jobs?job=${encodeURIComponent(jobId)}`} className="ds-btn ds-btn--secondary ds-btn--sm">
          {translate(locale, 'xwhmSoftware.shared.openJobs')}
        </Link>
      </p>
    </div>
  )
}

export function ApiErrorBanner({
  error,
  onRetry,
  locale,
}: {
  readonly error: ParsedApiFailure | null
  readonly onRetry?: () => void
  readonly locale: LocaleCode
}) {
  if (!error) return null
  return (
    <ErrorState
      failedAction={error.action}
      message={error.message}
      unknownOutcome={error.unknownOutcome}
      onRetry={onRetry}
      retryLabel={error.action === undefined ? undefined : translate(locale, 'common.refresh')}
    />
  )
}

export function ServiceStateBadge({
  state,
  locale,
}: {
  readonly state: string | null | undefined
  readonly locale: LocaleCode
}) {
  const label = (() => {
    switch (state) {
      case 'active':
      case 'running':
        return translate(locale, 'xwhmSoftware.shared.running')
      case 'inactive':
      case 'stopped':
        return translate(locale, 'xwhmSoftware.shared.stopped')
      case 'failed':
        return translate(locale, 'common.failed')
      case 'installed':
        return translate(locale, 'xwhmSoftware.common.installedState')
      case 'partial':
        return translate(locale, 'xwhmSoftware.shared.partial')
      case 'absent':
      case 'not-installed':
        return translate(locale, 'xwhmSoftware.common.notInstalled')
      case 'ready':
        return translate(locale, 'xwhmSoftware.common.ready')
      case 'read':
        return translate(locale, 'xwhmSoftware.shared.read')
      case 'unavailable':
        return translate(locale, 'common.unavailable')
      default:
        return state ? stateLabel(locale, state) : translate(locale, 'common.unknown')
    }
  })()

  return <StatusBadge tone={stateTone(state)} label={label} />
}

export function DriftBadge({
  drift,
  locale,
}: {
  readonly drift: string
  readonly locale: LocaleCode
}) {
  const label = (() => {
    switch (drift.replace(/_/g, '-')) {
      case 'in-sync':
        return translate(locale, 'xwhmSoftware.common.sync')
      case 'grants-differ':
        return translate(locale, 'xwhmSoftware.common.grantsDiffer')
      case 'saved-only':
        return translate(locale, 'xwhmSoftware.common.savedOnly')
      case 'server-only':
        return translate(locale, 'xwhmSoftware.common.serverOnly')
      case 'system':
        return translate(locale, 'xwhmSoftware.common.system')
      case 'unverified':
        return translate(locale, 'xwhmSoftware.common.unverified')
      default:
        return stateLabel(locale, drift)
    }
  })()

  return <StatusBadge tone={stateTone(drift)} label={label} />
}
