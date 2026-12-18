import { Copy, Check } from 'lucide-react'
import { useMemo, useState, type ReactNode } from 'react'
import { Bdi } from '../../../components/Bdi.tsx'
import { Button } from '../../../components/Button.tsx'
import { LiveReadState } from '../../../components/LiveReadState.tsx'
import { PageHeader, type BreadcrumbItem } from '../../../components/PageHeader.tsx'
import { StatusBadge, type StatusTone } from '../../../components/StatusBadge.tsx'
import { useToast } from '../../../components/Toast.tsx'
import { ApiError, apiPost } from '../../../lib/api-client.ts'
import { formatNumber, toAsciiDigits } from '../../../lib/formatters.ts'
import { useI18n } from '../../../lib/i18n.tsx'
import type { ActionMenuItem } from '../../../components/ActionMenu.tsx'
import type { CapabilityState } from '../../../lib/types.ts'
import type { DomainItem, WorkspacePageProps } from './types.ts'

export interface EmailTx {
  readonly locale: 'en' | 'ar'
  readonly isAr: boolean
  readonly tx: (en: string, ar: string) => string
}

/** Stable per locale: pages list `tx` in effect and callback dependencies. */
export function useEmailTx(): EmailTx {
  const { locale } = useI18n()
  return useMemo(() => {
    const isAr = locale === 'ar'
    return { locale, isAr, tx: (en: string, ar: string) => toAsciiDigits(isAr ? ar : en) }
  }, [locale])
}

export interface EmailPageShellProps extends WorkspacePageProps {
  readonly primaryAction?: {
    readonly label: string
    readonly icon?: ReactNode
    readonly onClick: () => void
    readonly disabled?: boolean
  }
  readonly secondaryActions?: readonly ActionMenuItem[]
  readonly statusPill?: ReactNode
  readonly children: ReactNode
}

export function EmailPageShell({
  surface,
  section,
  page,
  primaryAction,
  secondaryActions,
  statusPill,
  children,
}: EmailPageShellProps) {
  const { tPage, tSection } = useI18n()
  const pageTitle = tPage(surface, page.id, page.name)
  const sectionTitle = tSection(surface, section.id, section.name)
  const capabilityState: CapabilityState = page.disposition ?? 'verified'

  const breadcrumbs: BreadcrumbItem[] = [
    { label: sectionTitle },
    { label: pageTitle },
  ]

  return (
    <div className="space-y-6">
      <PageHeader
        title={pageTitle}
        breadcrumbs={breadcrumbs}
        statusPill={statusPill ?? <LiveReadState state={capabilityState} />}
        primaryAction={primaryAction}
        secondaryActions={secondaryActions}
      />
      {children}
    </div>
  )
}

export function getErrorDetail(error: unknown, fallback: string): {
  readonly message: string
  readonly unknownOutcome: boolean
} {
  if (error instanceof ApiError) {
    return {
      message: error.message || fallback,
      unknownOutcome: error.unknownOutcome || error.verificationRequired,
    }
  }
  if (error instanceof Error && error.message) {
    return { message: error.message, unknownOutcome: false }
  }
  return { message: fallback, unknownOutcome: false }
}

export function extractDomainList(payload: unknown): DomainItem[] {
  if (!payload || typeof payload !== 'object') return []
  const record = payload as Record<string, unknown>
  const list = Array.isArray(record.domains) ? record.domains : []
  const result: DomainItem[] = []
  for (const item of list) {
    if (!item || typeof item !== 'object') continue
    const d = item as Record<string, unknown>
    if (typeof d.id === 'string' && typeof d.name === 'string') {
      result.push({
        id: d.id,
        name: d.name,
        kind: typeof d.kind === 'string' ? d.kind : undefined,
        suspended: typeof d.suspended === 'boolean' ? d.suspended : undefined,
      })
    }
  }
  return result.sort((a, b) => a.name.localeCompare(b.name))
}

export interface QuotaBarProps {
  readonly usedMb: number | null
  readonly quotaMb: number | 'unlimited'
  readonly label: string
}

export function QuotaBar({ usedMb, quotaMb, label }: QuotaBarProps) {
  const { locale, tx } = useEmailTx()
  const isUnlimited = quotaMb === 'unlimited'
  const quotaValue = typeof quotaMb === 'number' ? quotaMb : 0
  const usedValue = usedMb ?? 0
  const percent = !isUnlimited && quotaValue > 0 && usedMb !== null
    ? Math.min(100, Math.max(0, Math.round((usedValue / quotaValue) * 100)))
    : 0
  const fillClass = percent >= 90 ? 'fill-bad' : percent >= 75 ? 'fill-warn' : 'fill-accent'

  return (
    <div className="min-w-[140px] space-y-1.5">
      <div className="flex items-center justify-between gap-2 text-[12px] leading-[18px] tabular-nums">
        <span className="text-text-2">
          {usedMb !== null ? (
            <Bdi>
              {formatNumber(usedValue, locale, { maximumFractionDigits: 1 })} MiB
            </Bdi>
          ) : (
            <span className="text-muted">{tx('Allocated', 'المخصّص')}</span>
          )}
        </span>
        <span className="font-medium text-text">
          {isUnlimited ? (
            tx('Unlimited', 'غير محدود')
          ) : (
            <Bdi>{formatNumber(quotaValue, locale)} MiB</Bdi>
          )}
        </span>
      </div>
      {!isUnlimited && (
        <svg
          viewBox="0 0 100 6"
          className="ds-chart block w-full h-1.5 rounded-pill overflow-hidden"
          role="progressbar"
          aria-label={label}
          aria-valuenow={usedMb !== null ? percent : 0}
          aria-valuemin={0}
          aria-valuemax={100}
        >
          <rect x="0" y="0" width="100" height="6" rx="3" className="fill-sunken" />
          {percent > 0 && (
            <rect x="0" y="0" width={percent} height="6" rx="3" className={fillClass} />
          )}
        </svg>
      )}
    </div>
  )
}

export function CopyButton({
  value,
  label,
  size = 'sm',
}: {
  readonly value: string
  readonly label?: string
  readonly size?: 'sm' | 'md'
}) {
  const { tx } = useEmailTx()
  const { pushToast } = useToast()
  const [copied, setCopied] = useState(false)

  const handleCopy = async () => {
    try {
      await navigator.clipboard.writeText(value)
      setCopied(true)
      pushToast({ title: tx('Copied to clipboard', 'تم النسخ إلى الحافظة'), tone: 'ok' })
      window.setTimeout(() => setCopied(false), 1800)
    } catch {
      pushToast({ title: tx('Clipboard access was denied', 'تعذر الوصول إلى الحافظة'), tone: 'bad' })
    }
  }

  return (
    <Button
      variant="ghost"
      size={size}
      iconOnly={!label}
      leadingIcon={copied ? <Check className="size-3.5 text-ok" /> : <Copy className="size-3.5" />}
      aria-label={label ?? tx('Copy', 'نسخ')}
      onClick={() => {
        void handleCopy()
      }}
    >
      {label}
    </Button>
  )
}

interface HandoffGrant {
  readonly action: string
  readonly token: string
  readonly expiresAt: string
}

function isValidHandoffGrant(raw: unknown): raw is HandoffGrant {
  if (!raw || typeof raw !== 'object' || Array.isArray(raw)) return false
  const rec = raw as Record<string, unknown>
  if (typeof rec.action !== 'string' || typeof rec.token !== 'string' || typeof rec.expiresAt !== 'string') {
    return false
  }
  try {
    const parsed = new URL(rec.action, window.location.origin)
    if (parsed.pathname !== '/login/handoff') return false
  } catch {
    return false
  }
  const expiresMs = Date.parse(rec.expiresAt)
  return Number.isFinite(expiresMs) && expiresMs > Date.now()
}

export async function launchXmailHandoff(
  mailbox: string,
  landing?: 'calendar' | 'contacts',
): Promise<{ ok: true } | { ok: false; reason: 'expired' | 'refused' | 'failed'; message?: string }> {
  try {
    const body = landing ? { mailbox, landing } : { mailbox }
    const grant = await apiPost<unknown>('/api/handoff/xmail', body)
    if (!isValidHandoffGrant(grant)) {
      return { ok: false, reason: 'failed' }
    }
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
    return { ok: true }
  } catch (error) {
    if (error instanceof ApiError) {
      if ([403, 404, 409, 412].includes(error.status)) {
        return { ok: false, reason: 'refused', message: error.message }
      }
      return { ok: false, reason: 'failed', message: error.message }
    }
    return { ok: false, reason: 'failed' }
  }
}

export function ApplicationBadge({
  state,
}: {
  readonly state: string | null | undefined
}) {
  const { tx } = useEmailTx()
  const tone: StatusTone =
    state === 'applied' || state === 'delivering' || state === 'eligible'
      ? 'ok'
      : state === 'pending' || state === 'not-saved' || state === 'restricted' || state === 'empty'
        ? 'warn'
        : state === 'failed' || state === 'conflict' || state === 'rolled-back'
          ? 'bad'
          : 'neutral'

  const label =
    state === 'applied'
      ? tx('Applied', 'مُطبّق')
      : state === 'pending'
        ? tx('Pending', 'قيد الانتظار')
        : state === 'not-saved'
          ? tx('Not configured', 'غير مُعد')
          : state === 'failed'
            ? tx('Failed', 'فشل')
            : state === 'rolled-back'
              ? tx('Rolled back', 'تم التراجع')
              : state === 'delivering'
                ? tx('Delivering', 'قيد التسليم')
                : state === 'eligible'
                  ? tx('Eligible', 'مؤهل')
                  : tx('Unverified', 'غير متحقق')

  return <StatusBadge tone={tone} label={label} />
}

export function generateStrongPassword(length = 16): string {
  const upper = 'ABCDEFGHJKLMNPQRSTUVWXYZ'
  const lower = 'abcdefghijkmnopqrstuvwxyz'
  const digits = '23456789'
  const symbols = '!@#$%^&*-_=+'
  const all = upper + lower + digits + symbols
  const pick = (pool: string) => {
    const arr = new Uint32Array(1)
    crypto.getRandomValues(arr)
    return pool[arr[0]! % pool.length]!
  }
  const required = [pick(upper), pick(lower), pick(digits), pick(symbols)]
  const rest = Array.from({ length: Math.max(0, length - required.length) }, () => pick(all))
  const combined = [...required, ...rest]
  for (let i = combined.length - 1; i > 0; i--) {
    const arr = new Uint32Array(1)
    crypto.getRandomValues(arr)
    const j = arr[0]! % (i + 1)
    const tmp = combined[i]!
    combined[i] = combined[j]!
    combined[j] = tmp
  }
  return combined.join('')
}

export function LtrCode({ children, className = '' }: { readonly children: ReactNode; readonly className?: string }) {
  return (
    <Bdi className={`font-mono ${className}`.trim()}>
      {children}
    </Bdi>
  )
}
