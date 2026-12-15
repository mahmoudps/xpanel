import type { ReactNode } from 'react'
import { ApiError } from '../../../lib/api-client.ts'
import { formatBytes, formatNumber, formatPercent, toAsciiDigits } from '../../../lib/formatters.ts'
import type { LocaleCode, RoutePageDef, RouteSectionDef, Surface } from '../../../lib/types.ts'
import { getDefaultHomeRoute } from '../../manifests.ts'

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

export function bi(locale: LocaleCode, en: string, ar: string): string {
  return toAsciiDigits(locale === 'ar' ? ar : en)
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
    message: bi(locale, 'The request could not be completed.', 'تعذر إكمال الطلب.'),
    unknownOutcome: false,
  }
}

export function formatLimitValue(value: LimitValue | undefined, locale: LocaleCode, unit = ''): string {
  if (value === undefined) return '—'
  if (value === 'unlimited') return bi(locale, 'Unlimited', 'غير محدود')
  if (typeof value !== 'number' || !Number.isFinite(value)) return '—'
  const num = formatNumber(value, locale)
  return unit ? `${num} ${unit}` : num
}

export function formatMibLimit(value: LimitValue | undefined, locale: LocaleCode): string {
  if (value === undefined) return '—'
  if (value === 'unlimited') return bi(locale, 'Unlimited', 'غير محدود')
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

export const RESELLER_ACL_GROUPS: readonly {
  readonly id: string
  readonly en: string
  readonly ar: string
  readonly items: readonly { readonly key: ResellerAclKey; readonly en: string; readonly ar: string }[]
}[] = [
  {
    id: 'accounts',
    en: 'Accounts',
    ar: 'الحسابات',
    items: [
      { key: 'list-accounts', en: 'List accounts', ar: 'عرض الحسابات' },
      { key: 'create-account', en: 'Create accounts', ar: 'إنشاء الحسابات' },
      { key: 'edit-account', en: 'Modify accounts', ar: 'تعديل الحسابات' },
      { key: 'suspend-account', en: 'Suspend accounts', ar: 'تعليق الحسابات' },
      { key: 'terminate-account', en: 'Terminate accounts', ar: 'إنهاء الحسابات' },
      { key: 'change-plan', en: 'Change plan', ar: 'تغيير الخطة' },
      { key: 'change-password', en: 'Change passwords', ar: 'تغيير كلمات المرور' },
    ],
  },
  {
    id: 'plans',
    en: 'Plans & limits',
    ar: 'الخطط والحدود',
    items: [
      { key: 'manage-plans', en: 'Manage plans', ar: 'إدارة الخطط' },
      { key: 'manage-feature-lists', en: 'Feature lists', ar: 'قوائم المزايا' },
      { key: 'allow-unlimited-plans', en: 'Allow unlimited plans', ar: 'السماح بخطط غير محدودة' },
      { key: 'allow-oversell', en: 'Allow overselling', ar: 'السماح بتجاوز التخصيص' },
    ],
  },
  {
    id: 'domains',
    en: 'Domains & transfers',
    ar: 'النطاقات والنقل',
    items: [
      { key: 'manage-dns', en: 'Manage DNS', ar: 'إدارة DNS' },
      { key: 'manage-ssl', en: 'Manage SSL/TLS', ar: 'إدارة SSL/TLS' },
      { key: 'transfer', en: 'Transfer accounts', ar: 'نقل الحسابات' },
    ],
  },
]

export const ALL_RESELLER_ACLS: readonly { readonly key: ResellerAclKey; readonly en: string; readonly ar: string }[] =
  RESELLER_ACL_GROUPS.flatMap(g => g.items)

export const PLAN_RESOURCE_FIELDS: readonly {
  readonly key: keyof ResourceLimitsData
  readonly en: string
  readonly ar: string
  readonly min: number
  readonly max: number
  readonly scale: number
}[] = [
  { key: 'diskMb', en: 'Disk (MiB)', ar: 'القرص (MiB)', min: 1, max: 1_000_000_000, scale: 1 },
  { key: 'bandwidthMbMonth', en: 'Monthly bandwidth (MiB)', ar: 'النطاق الترددي الشهري (MiB)', min: 1, max: 1_000_000_000, scale: 1 },
  { key: 'ioReadBps', en: 'Disk read (MiB/s)', ar: 'سرعة القراءة (MiB/s)', min: 1_048_576, max: 1_000_000_000, scale: 1_048_576 },
  { key: 'ioWriteBps', en: 'Disk write (MiB/s)', ar: 'سرعة الكتابة (MiB/s)', min: 1_048_576, max: 1_000_000_000, scale: 1_048_576 },
  { key: 'ioReadIops', en: 'Read IOPS', ar: 'عمليات القراءة/ث', min: 10, max: 1_000_000_000, scale: 1 },
  { key: 'ioWriteIops', en: 'Write IOPS', ar: 'عمليات الكتابة/ث', min: 10, max: 1_000_000_000, scale: 1 },
  { key: 'memoryMb', en: 'Memory (MiB)', ar: 'الذاكرة (MiB)', min: 64, max: 1_000_000_000, scale: 1 },
  { key: 'maxProcesses', en: 'Processes', ar: 'العمليات', min: 10, max: 4_194_304, scale: 1 },
  { key: 'cpuPercent', en: 'CPU (% of 1 core)', ar: 'المعالج (% من نواة)', min: 1, max: 409_600, scale: 1 },
]

export const PLAN_CAP_FIELDS: readonly {
  readonly key: keyof PlanCapsData
  readonly en: string
  readonly ar: string
  readonly min: number
  readonly max: number
}[] = [
  { key: 'addonDomains', en: 'Addon domains', ar: 'النطاقات الإضافية', min: 0, max: 1_000_000_000 },
  { key: 'aliasDomains', en: 'Alias domains', ar: 'النطاقات المستعارة', min: 0, max: 1_000_000_000 },
  { key: 'subdomains', en: 'Subdomains', ar: 'النطاقات الفرعية', min: 0, max: 1_000_000_000 },
  { key: 'mailboxes', en: 'Mailboxes', ar: 'صناديق البريد', min: 0, max: 1_000_000_000 },
  { key: 'forwarders', en: 'Forwarders', ar: 'إعادة التوجيه', min: 0, max: 1_000_000_000 },
  { key: 'mailingLists', en: 'Mailing lists', ar: 'القوائم البريدية', min: 0, max: 1_000_000_000 },
  { key: 'ftpAccounts', en: 'FTP accounts', ar: 'حسابات FTP', min: 0, max: 1_000_000_000 },
  { key: 'databases', en: 'Databases', ar: 'قواعد البيانات', min: 0, max: 1_000_000_000 },
  { key: 'phpWorkers', en: 'PHP workers', ar: 'عمال PHP', min: 1, max: 1024 },
]

export function generateStrongPassword(length = 16): string {
  const lower = 'abcdefghijkmnpqrstuvwxyz'
  const upper = 'ABCDEFGHJKLMNPQRSTUVWXYZ'
  const digits = '23456789'
  const symbols = '!@#$%^&*-_=+'
  const all = lower + upper + digits + symbols
  const buf = new Uint32Array(length)
  crypto.getRandomValues(buf)
  const chars = [
    lower[buf[0]! % lower.length]!,
    upper[buf[1]! % upper.length]!,
    digits[buf[2]! % digits.length]!,
    symbols[buf[3]! % symbols.length]!,
  ]
  for (let i = 4; i < length; i++) {
    chars.push(all[buf[i]! % all.length]!)
  }
  return chars.join('')
}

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
