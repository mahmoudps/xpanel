import type { ReactNode } from 'react'
import type { SelectOption } from '../../../components/Select.tsx'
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

export interface ResourceLimitsData {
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

export interface PlanCapsData {
  readonly addonDomains: LimitValue
  readonly aliasDomains: LimitValue
  readonly subdomains: LimitValue
  readonly mailboxes: LimitValue
  readonly forwarders: LimitValue
  readonly mailingLists: LimitValue
  readonly ftpAccounts: LimitValue
  readonly databases: LimitValue
  readonly phpWorkers: LimitValue
}

export interface AccountLimitsOverride {
  readonly resources?: { readonly [K in keyof ResourceLimitsData]?: LimitValue | null }
  readonly caps?: { readonly [K in keyof PlanCapsData]?: LimitValue | null }
}

export interface AccountRecord {
  readonly id: string
  readonly username: string
  readonly uid: number
  readonly gid: number
  readonly home: string
  readonly primaryDomain: string
  readonly planId: string
  readonly ownerId: string | null
  readonly status: 'active' | 'suspended' | 'terminating'
  readonly suspendReason: string | null
  readonly suspendLocked?: boolean
  readonly contactEmail: string
  readonly ipv4: string
  readonly ipv6?: string | null
  readonly extraIps?: readonly string[]
  readonly shell: 'none' | 'jailed'
  readonly createdAt: string
  readonly bandwidthLimitedMonth?: string
  readonly bandwidthReliefDate?: string
  readonly limits?: AccountLimitsOverride
}

export interface MeasuredTotal {
  readonly state: 'read' | 'unavailable'
  readonly bytes: number | null
  readonly observedAt: string | null
  readonly unmeasured: number
}

export interface AccountUsageEntry {
  readonly disk: MeasuredTotal
  readonly traffic: MeasuredTotal
}

export interface ResellerUsageEntry {
  readonly accounts: number
  readonly disk: MeasuredTotal
  readonly traffic: MeasuredTotal & { readonly month: string | null }
}

export interface PlanRecord {
  readonly id: string
  readonly name: string
  readonly ownerId: string | null
  readonly featureListId: string
  readonly resources: ResourceLimitsData
  readonly caps: PlanCapsData
  readonly dedicatedIp: boolean
  readonly shell: 'none' | 'jailed'
  readonly defaultMailboxQuotaMb: LimitValue
  readonly enforceBandwidth?: boolean
  /** The accounts in the Trash that keep the plan from being deleted. */
  readonly trashedAccounts: readonly string[]
  readonly updatedAt?: string
  readonly updatedBy?: string
}

export interface FeatureListRecord {
  readonly id: string
  readonly name: string
  readonly ownerId: string | null
  readonly disabled: readonly string[]
}

export type ResellerAclKey =
  | 'create-account'
  | 'edit-account'
  | 'suspend-account'
  | 'terminate-account'
  | 'change-plan'
  | 'manage-plans'
  | 'manage-feature-lists'
  | 'manage-dns'
  | 'manage-ssl'
  | 'change-password'
  | 'list-accounts'
  | 'allow-unlimited-plans'
  | 'allow-oversell'
  | 'transfer'

export interface ResellerRecord {
  readonly id: string
  readonly username: string
  readonly acl: readonly ResellerAclKey[]
  readonly maxAccounts: LimitValue
  readonly totalDiskMb: LimitValue
  readonly totalBandwidthMb: LimitValue
  readonly oversell: { readonly disk: boolean; readonly bandwidth: boolean }
  readonly nameservers: readonly string[]
  readonly delegatedIps: readonly string[]
  readonly packageLimits?: readonly { readonly planId: string; readonly maxAccounts: LimitValue }[]
  readonly sharedIp?: string | null
  readonly contactEmail?: string
  readonly suspended?: boolean
  readonly createdAt?: string
  readonly lastSignInAt?: string | null
  /** The login that opens xWHM: the hosting account's, the reseller's own, or none. */
  readonly signIn?: 'account' | 'own' | 'none'
}

export interface ResellerAclListRecord {
  readonly name: string
  readonly acl: readonly ResellerAclKey[]
}

export interface ServerIpRecord {
  readonly id: string
  readonly address: string
  readonly version: 4 | 6
  readonly prefixLength: number
  readonly interfaceName: string
  readonly role: 'shared' | 'dedicated' | 'mail'
  readonly ownerKind: 'root' | 'reseller' | 'account'
  readonly ownerId: string | null
  readonly ptrHostname: string | null
  readonly isPrimary: boolean
  readonly notes: string
  readonly reserved?: boolean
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
  if (value === 'unlimited') return translate(locale, 'xwhmAccounts.common.unlimited')
  if (typeof value !== 'number' || !Number.isFinite(value)) return '—'
  const num = formatNumber(value, locale)
  return unit ? `${num} ${unit}` : num
}

export function formatMibLimit(value: LimitValue | undefined, locale: LocaleCode): string {
  if (value === undefined) return '—'
  if (value === 'unlimited') return translate(locale, 'xwhmAccounts.common.unlimited')
  if (typeof value !== 'number' || !Number.isFinite(value) || value < 0) return '—'
  return formatBytes(value * 1024 * 1024, locale)
}

export function effectiveAccountDiskLimit(plan: PlanRecord | undefined, account: AccountRecord): LimitValue | undefined {
  const override = account.limits?.resources?.diskMb
  if (override !== undefined && override !== null) return override
  return plan?.resources.diskMb
}

export function effectiveAccountBandwidthLimit(plan: PlanRecord | undefined, account: AccountRecord): LimitValue | undefined {
  const override = account.limits?.resources?.bandwidthMbMonth
  if (override !== undefined && override !== null) return override
  return plan?.resources.bandwidthMbMonth
}

export function computeQuotaPercent(usedBytes: number | null | undefined, limitMb: LimitValue | undefined): number | null {
  if (typeof usedBytes !== 'number' || !Number.isFinite(usedBytes) || usedBytes < 0) return null
  if (typeof limitMb !== 'number' || !Number.isFinite(limitMb) || limitMb <= 0) return null
  return Math.min(100, Math.max(0, Math.round((usedBytes / (limitMb * 1024 * 1024)) * 100)))
}

export function quotaTone(percent: number | null): 'ok' | 'warn' | 'bad' | 'neutral' {
  if (percent === null) return 'neutral'
  if (percent >= 90) return 'bad'
  if (percent >= 75) return 'warn'
  return 'ok'
}

export interface QuotaBarProps {
  readonly label: string
  readonly usedLabel: ReactNode
  readonly limitLabel: ReactNode
  readonly percent: number | null
  readonly locale: LocaleCode
}

const METER_FILL_CLASS: Record<'ok' | 'warn' | 'bad' | 'neutral', string> = {
  ok: 'fill-accent',
  warn: 'fill-warn',
  bad: 'fill-bad',
  neutral: 'fill-muted',
}

export function QuotaBar({ label, usedLabel, limitLabel, percent, locale }: QuotaBarProps) {
  const tone = quotaTone(percent)
  const fillWidth = percent === null ? 0 : Math.min(100, Math.max(0, percent))

  return (
    <div className="space-y-1.5">
      <div className="flex items-center justify-between gap-2 text-[12px] leading-[18px]">
        <span className="font-medium text-text-2">{label}</span>
        <span className="text-text-2 tabular-nums">
          {usedLabel} / {limitLabel}
          {percent !== null ? ` (${formatPercent(percent, locale)})` : ''}
        </span>
      </div>
      <svg
        viewBox="0 0 100 6"
        preserveAspectRatio="none"
        className="w-full h-1.5 rounded-pill overflow-hidden bg-sunken rtl:-scale-x-100"
        role="progressbar"
        aria-label={label}
        aria-valuemin={0}
        aria-valuemax={100}
        aria-valuenow={percent ?? undefined}
      >
        <rect x="0" y="0" width={fillWidth} height="6" rx="3" className={METER_FILL_CLASS[tone]} />
      </svg>
    </div>
  )
}

export const PLAN_RESOURCE_FIELDS: readonly {
  readonly key: keyof ResourceLimitsData
  readonly label: string
  readonly min: number
  readonly max: number
  readonly scale: number
}[] = [
  { key: 'diskMb', label: 'xwhmAccounts.planFields.resources.diskMb', min: 1, max: 1_000_000_000, scale: 1 },
  { key: 'bandwidthMbMonth', label: 'xwhmAccounts.planFields.resources.bandwidthMbMonth', min: 1, max: 1_000_000_000, scale: 1 },
  { key: 'ioReadBps', label: 'xwhmAccounts.planFields.resources.ioReadBps', min: 1_048_576, max: 1_000_000_000, scale: 1_048_576 },
  { key: 'ioWriteBps', label: 'xwhmAccounts.planFields.resources.ioWriteBps', min: 1_048_576, max: 1_000_000_000, scale: 1_048_576 },
  { key: 'ioReadIops', label: 'xwhmAccounts.planFields.resources.ioReadIops', min: 10, max: 1_000_000_000, scale: 1 },
  { key: 'ioWriteIops', label: 'xwhmAccounts.planFields.resources.ioWriteIops', min: 10, max: 1_000_000_000, scale: 1 },
  { key: 'memoryMb', label: 'xwhmAccounts.planFields.resources.memoryMb', min: 64, max: 1_000_000_000, scale: 1 },
  { key: 'maxProcesses', label: 'xwhmAccounts.planFields.resources.maxProcesses', min: 10, max: 4_194_304, scale: 1 },
  { key: 'cpuPercent', label: 'xwhmAccounts.planFields.resources.cpuPercent', min: 1, max: 409_600, scale: 1 },
]

/** I/O speed has no limit unless someone sets one, so leaving it off is no privilege. */
export const isIoLimit = (key: string): boolean => key.startsWith('io')

/** Whether a plan leaves off a limit that a reseller needs `allow-unlimited-plans` for. */
export const isUnlimitedPlan = (plan: Pick<PlanRecord, 'resources' | 'caps'>): boolean =>
  Object.entries({ ...plan.resources, ...plan.caps }).some(([key, limit]) => limit === 'unlimited' && !isIoLimit(key))

/** The plans of a choice; one the reader's privileges do not cover is shown and cannot be chosen, unless it is `kept`. */
export function planOptions(plans: readonly PlanRecord[], canUnlimited: boolean, locale: LocaleCode, kept?: string): SelectOption[] {
  return plans.map((plan) => {
    const disabled = !canUnlimited && plan.id !== kept && isUnlimitedPlan(plan)
    return {
      value: plan.id,
      label: disabled ? `${plan.name} (${translate(locale, 'xwhmAccounts.common.unlimited')})` : plan.name,
      disabled,
    }
  })
}

/** Why some plans of a choice cannot be chosen; nothing when all can. */
export const planOptionsHint = (options: readonly SelectOption[], locale: LocaleCode): string | undefined =>
  options.some(option => option.disabled) ? translate(locale, 'xwhmAccounts.common.unlimitedPlansNeedPrivilege') : undefined

export const PLAN_CAP_FIELDS: readonly {
  readonly key: keyof PlanCapsData
  readonly label: string
  readonly min: number
  readonly max: number
}[] = [
  { key: 'addonDomains', label: 'xwhmAccounts.planFields.caps.addonDomains', min: 0, max: 1_000_000_000 },
  { key: 'aliasDomains', label: 'xwhmAccounts.planFields.caps.aliasDomains', min: 0, max: 1_000_000_000 },
  { key: 'subdomains', label: 'xwhmAccounts.planFields.caps.subdomains', min: 0, max: 1_000_000_000 },
  { key: 'mailboxes', label: 'xwhmAccounts.planFields.caps.mailboxes', min: 0, max: 1_000_000_000 },
  { key: 'forwarders', label: 'xwhmAccounts.planFields.caps.forwarders', min: 0, max: 1_000_000_000 },
  { key: 'mailingLists', label: 'xwhmAccounts.planFields.caps.mailingLists', min: 0, max: 1_000_000_000 },
  { key: 'ftpAccounts', label: 'xwhmAccounts.planFields.caps.ftpAccounts', min: 0, max: 1_000_000_000 },
  { key: 'databases', label: 'xwhmAccounts.planFields.caps.databases', min: 0, max: 1_000_000_000 },
  { key: 'phpWorkers', label: 'xwhmAccounts.planFields.caps.phpWorkers', min: 1, max: 1024 },
]

export interface HandoffGrant {
  readonly action: string
  readonly token: string
  readonly expiresAt: string
}

export function isValidHandoffGrant(raw: unknown): raw is HandoffGrant {
  if (!raw || typeof raw !== 'object' || Array.isArray(raw)) return false
  const rec = raw as Record<string, unknown>
  if (typeof rec.action !== 'string' || typeof rec.token !== 'string' || typeof rec.expiresAt !== 'string') return false
  if (!/^[A-Za-z0-9_-]{43}$/.test(rec.token)) return false
  try {
    const url = new URL(rec.action)
    if (url.protocol !== 'https:' || url.origin === window.location.origin || url.href !== `${url.origin}/login/handoff`) {
      return false
    }
  } catch {
    return false
  }
  const exp = Date.parse(rec.expiresAt)
  return Number.isFinite(exp) && exp > Date.now()
}

export function submitXpanelHandoff(grant: HandoffGrant): void {
  const form = document.createElement('form')
  form.method = 'post'
  form.action = grant.action
  form.target = '_blank'
  form.rel = 'noopener'
  form.enctype = 'application/x-www-form-urlencoded'
  form.hidden = true
  const input = document.createElement('input')
  input.type = 'hidden'
  input.name = 'token'
  input.value = grant.token
  form.append(input)
  document.body.append(form)
  try {
    form.submit()
  } finally {
    form.remove()
  }
}
