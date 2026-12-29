import type { ReactNode } from 'react'
import { Bdi } from '../../../components/Bdi.tsx'
import { ApiError } from '../../../lib/api-client.ts'
import { formatBytes, formatNumber, formatPercent } from '../../../lib/formatters.ts'
import type { LocaleCode, RoutePageDef, RouteSectionDef, Surface } from '../../../lib/types.ts'
import { getDefaultHomeRoute } from '../../manifests.ts'
import { translate } from '../../../lib/i18n.tsx'
import './messages.ts'

export interface WorkspacePageProps {
  readonly surface: Surface
  readonly section: RouteSectionDef
  readonly page: RoutePageDef
}

export type LimitValue = number | 'unlimited'

export interface PlanResources {
  readonly diskMb: LimitValue
  readonly bandwidthMbMonth: LimitValue
  readonly ioReadBps: LimitValue
  readonly ioWriteBps: LimitValue
  readonly ioReadIops: LimitValue
  readonly ioWriteIops: LimitValue
  readonly memoryMb: LimitValue
  readonly maxProcesses: LimitValue
  readonly cpuPercent: LimitValue
}

export interface PlanCaps {
  readonly addonDomains: LimitValue
  readonly subdomains?: LimitValue
  readonly aliases?: LimitValue
  readonly mailboxes: LimitValue
  readonly databases: LimitValue
  readonly ftpAccounts?: LimitValue
}

export interface AccountInfo {
  readonly id: string
  readonly username: string
  readonly uid: number
  readonly gid: number
  readonly home: string
  readonly primaryDomain: string
  readonly planId: string
  readonly ownerId: string | null
  readonly status: 'active' | 'suspended' | 'terminating' | string
  readonly suspendReason: string | null
  readonly contactEmail: string
  readonly ipv4: string
  readonly ipv6?: string | null
  readonly extraIps?: readonly string[]
  readonly shell: string
  readonly createdAt: string
  readonly bandwidthLimitedMonth?: string
}

export interface PlanInfo {
  readonly id: string
  readonly name: string
  readonly ownerId: string | null
  readonly featureListId: string
  readonly resources: PlanResources
  readonly caps: PlanCaps
  readonly dedicatedIp: boolean
  readonly shell: string
  readonly defaultMailboxQuotaMb: LimitValue
  readonly enforceBandwidth?: boolean
}

export interface DomainInfo {
  readonly id: string
  readonly accountId: string
  readonly name: string
  readonly kind: 'primary' | 'addon' | 'alias' | 'subdomain'
  readonly parentId: string | null
  readonly docRoot: string
  readonly siteType: 'php' | 'static' | 'proxy' | 'node' | 'python' | string
  readonly php: {
    readonly version: string
    readonly handler: string
  }
  readonly wildcard: boolean
  readonly certificateId: string | null
  readonly suspended: boolean
  readonly forceHttps?: boolean
}

export interface CertificateInfo {
  readonly id: string
  readonly accountId: string | null
  readonly names: readonly string[]
  readonly source: 'acme' | 'upload' | 'self-signed'
  readonly challenge: 'http-01' | 'dns-01' | null
  readonly notAfter: string
  readonly autoRenew: boolean
}

export interface DatabaseInfo {
  readonly id: string
  readonly accountId: string
  readonly engine: 'mariadb' | 'postgresql'
  readonly name: string
  readonly trashedAt: string | null
}

export interface ServiceUserInfo {
  readonly id: string
  readonly accountId: string
  readonly login: string
  readonly services: {
    readonly email: boolean
    readonly ftp: boolean
    readonly webdisk: boolean
  }
  readonly mailboxQuotaMb: LimitValue
  readonly ftpDir: string
  readonly ftpLogin?: string
  readonly webdiskReadOnly?: boolean
}

export interface AccountUsageObservation {
  readonly phpVersion: string | null
  readonly diskBytes: number | null
  readonly memoryBytes: number | null
  readonly processCount: number | null
  readonly bandwidth: 'unmeasured'
  readonly bandwidthMonth?: {
    readonly month: string
    readonly totalBytes: number | null
    readonly limitBytes: number | null
    readonly usedPercent: number | null
    readonly enforced: boolean
    readonly limited: boolean
  }
}

export interface AutoSslStatus {
  readonly state: 'active' | 'disabled' | 'unavailable'
  readonly nextRunAt: string | null
  readonly lastRunAt: string | null
  readonly reason: string | null
  readonly renewDays: number | null
}

export interface AccountHomeAuditEntry {
  /** What was done, in the reader's language; `action` is its stable id. */
  readonly label: string
  readonly action: string
  readonly actor: string
  readonly target: string
  readonly detail: Record<string, unknown>
  readonly at: string
  readonly outcome: 'ok' | 'denied' | 'failed'
}

export interface AccountAnnouncement {
  readonly id: string
  readonly severity: 'info' | 'warning' | 'maintenance'
  readonly title: { readonly en: string; readonly ar: string }
  readonly body: { readonly en: string; readonly ar: string }
  readonly startsAt: string | null
  readonly endsAt: string | null
}

export interface AccountHomePayload {
  readonly account: AccountInfo
  readonly plan: PlanInfo
  readonly domains: readonly DomainInfo[]
  readonly certificates: readonly CertificateInfo[]
  readonly generationId: number | null
  readonly generationActivatedAt: string | null
  readonly autoSsl: AutoSslStatus | null
  readonly usage: AccountUsageObservation | null
  /** Null for a team member whose roles do not work on them, as `serviceUsers`. */
  readonly databases: readonly DatabaseInfo[] | null
  readonly serviceUsers: readonly ServiceUserInfo[] | null
  readonly lastSignInAt: string | null
  readonly recentAudit: readonly AccountHomeAuditEntry[]
  readonly announcements: readonly AccountAnnouncement[]
}

export function buildBreadcrumbs(
  surface: Surface,
  sectionTitle: string,
  pageTitle: string,
  route: string,
): { readonly label: string; readonly to?: string }[] {
  const homeRoute = getDefaultHomeRoute(surface)
  if (route === homeRoute) {
    return [{ label: pageTitle }]
  }
  return [
    { label: sectionTitle },
    { label: pageTitle },
  ]
}

export function extractErrorMessage(err: unknown, locale: LocaleCode): {
  readonly message: string
  readonly unknownOutcome: boolean
} {
  if (err instanceof ApiError) {
    return {
      message: err.message,
      unknownOutcome: err.unknownOutcome || err.verificationRequired,
    }
  }
  if (err instanceof Error && err.message) {
    return { message: err.message, unknownOutcome: false }
  }
  return {
    message: translate(locale, 'common.requestNotCompleted'),
    unknownOutcome: false,
  }
}

export function formatLimitValue(value: LimitValue | undefined, locale: LocaleCode, unit = ''): string {
  if (value === undefined) return '—'
  if (value === 'unlimited') return translate(locale, 'xpanelGeneral.shared.unlimited')
  if (typeof value !== 'number' || !Number.isFinite(value)) return '—'
  const num = formatNumber(value, locale)
  return unit ? `${num} ${unit}` : num
}

export function formatMibLimit(value: LimitValue | undefined, locale: LocaleCode): string {
  if (value === undefined) return '—'
  if (value === 'unlimited') return translate(locale, 'xpanelGeneral.shared.unlimited')
  if (typeof value !== 'number' || !Number.isFinite(value) || value < 0) return '—'
  return formatBytes(value * 1024 * 1024, locale)
}

export function computeQuotaPercent(used: number | null | undefined, limit: LimitValue | undefined): number | null {
  if (typeof used !== 'number' || !Number.isFinite(used) || used < 0) return null
  if (typeof limit !== 'number' || !Number.isFinite(limit) || limit <= 0) return null
  return Math.min(100, Math.max(0, Math.round((used / limit) * 100)))
}

export function quotaTone(percent: number | null): 'ok' | 'warn' | 'bad' | 'neutral' {
  if (percent === null) return 'neutral'
  if (percent >= 90) return 'bad'
  if (percent >= 75) return 'warn'
  return 'ok'
}

export interface QuotaMeterProps {
  readonly label: string
  readonly usedLabel: ReactNode
  readonly limitLabel: ReactNode
  readonly percent: number | null
  readonly locale: LocaleCode
  readonly badge?: ReactNode
}

const METER_FILL_CLASS: Record<'ok' | 'warn' | 'bad' | 'neutral', string> = {
  ok: 'fill-accent',
  warn: 'fill-warn',
  bad: 'fill-bad',
  neutral: 'fill-muted',
}

/** An unmeasured resource has no percentage. A measured zero still has a meter. */
export function QuotaTrack({ label, percent }: Pick<QuotaMeterProps, 'label' | 'percent'>) {
  if (percent === null || !Number.isFinite(percent)) return null
  const fill = Math.min(100, Math.max(0, percent))
  return (
    <div
      role="meter"
      aria-label={label}
      aria-valuemin={0}
      aria-valuemax={100}
      aria-valuenow={fill}
    >
      <svg aria-hidden="true" viewBox="0 0 100 6" preserveAspectRatio="none"
        className="block w-full h-1.5 rounded-pill overflow-hidden bg-sunken rtl:-scale-x-100">
        <rect x="0" y="0" width={fill} height="6" rx="3" className={METER_FILL_CLASS[quotaTone(fill)]} />
      </svg>
    </div>
  )
}

export function QuotaMeter({ label, usedLabel, limitLabel, percent, locale, badge }: QuotaMeterProps) {
  return (
    <div className="min-w-0 space-y-2 wrap-anywhere">
      <div className="flex flex-wrap items-center gap-2">
        <span className="text-[14px] leading-(--ds-lh-14) font-medium text-text">{label}</span>
        {badge}
      </div>
      <div className="flex flex-wrap items-baseline gap-x-2 gap-y-1 text-[13px] leading-(--ds-lh-13) text-text-2 tabular-nums">
        <span><bdi className="font-semibold text-text">{usedLabel}</bdi> / <bdi>{limitLabel}</bdi></span>
        {percent !== null && <Bdi className="font-medium">{formatPercent(percent, locale)}</Bdi>}
      </div>
      <QuotaTrack label={label} percent={percent} />
    </div>
  )
}
