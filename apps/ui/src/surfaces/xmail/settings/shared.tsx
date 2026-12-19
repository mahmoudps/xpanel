import type { ReactNode } from 'react'
import { useMemo, useState } from 'react'
import { Bdi } from '../../../components/Bdi.tsx'
import { Card } from '../../../components/Card.tsx'
import { ErrorState } from '../../../components/ErrorState.tsx'
import { Skeleton, TableSkeleton } from '../../../components/Skeleton.tsx'
import { StatusBadge, type StatusTone } from '../../../components/StatusBadge.tsx'
import { ApiError } from '../../../lib/api-client.ts'
import { formatNumber, toAsciiDigits } from '../../../lib/formatters.ts'
import { useI18n } from '../../../lib/i18n.tsx'
import type { LocaleCode, RoutePageDef, RouteSectionDef, Surface } from '../../../lib/types.ts'
import { getDefaultHomeRoute } from '../../manifests.ts'

export interface WorkspacePageProps {
  readonly surface: Surface
  readonly section: RouteSectionDef
  readonly page: RoutePageDef
}

export type MailRoutingState = 'applied' | 'pending' | 'failed'

export interface MailRoutingRecordState {
  readonly state: MailRoutingState
  readonly reason: string | null
}

/** Bilingual text helper ensuring strict ASCII 0-9 digits across EN and AR. */
export function bi(locale: LocaleCode, en: string, ar: string): string {
  return toAsciiDigits(locale === 'ar' ? ar : en)
}

export function useXmailPageMeta({ surface, section, page }: WorkspacePageProps) {
  const { locale, t, tPage, tSection } = useI18n()
  const pageTitle = tPage(surface, page.id, page.name)
  const sectionTitle = tSection(surface, section.id, section.name)
  const homeRoute = getDefaultHomeRoute(surface)

  const breadcrumbs = useMemo(() => {
    if (page.route === homeRoute) {
      return [{ label: pageTitle }]
    }
    return [
      { label: sectionTitle },
      { label: pageTitle },
    ]
  }, [page.route, homeRoute, sectionTitle, pageTitle])

  return { locale, t, pageTitle, sectionTitle, breadcrumbs }
}

export function formatApiError(err: unknown, locale: LocaleCode): { message: string; unknownOutcome: boolean; hostGated: boolean } {
  if (err instanceof ApiError) {
    return {
      message: toAsciiDigits(err.message),
      unknownOutcome: err.unknownOutcome || err.verificationRequired,
      hostGated: err.hostGated,
    }
  }
  if (err instanceof Error && err.message) {
    return { message: toAsciiDigits(err.message), unknownOutcome: false, hostGated: false }
  }
  return {
    message: bi(locale, 'An unexpected error prevented completing the request.', 'حدث خطأ غير متوقع حال دون إتمام الطلب.'),
    unknownOutcome: false,
    hostGated: false,
  }
}

function routingTone(state: MailRoutingState | undefined): StatusTone {
  if (state === 'applied') return 'ok'
  if (state === 'pending') return 'warn'
  if (state === 'failed') return 'bad'
  return 'neutral'
}

function routingLabel(state: MailRoutingState | undefined, locale: LocaleCode): string {
  if (state === 'applied') return bi(locale, 'Applied on host', 'مطبّق على الخادم')
  if (state === 'pending') return bi(locale, 'Pending sync', 'بانتظار المزامنة')
  if (state === 'failed') return bi(locale, 'Sync failed', 'فشلت المزامنة')
  return bi(locale, 'Unverified', 'غير مؤكد')
}

export function RoutingBadge({ state, locale }: { readonly state: MailRoutingState | undefined; readonly locale: LocaleCode }) {
  return <StatusBadge tone={routingTone(state)} label={routingLabel(state, locale)} />
}

export function SettingsLoadingCard({ rows = 4 }: { readonly rows?: number }) {
  const { t } = useI18n()
  return (
    <Card>
      <span className="sr-only" role="status">{t('common.loading')}</span>
      <div className="space-y-4" aria-busy="true">
        <Skeleton heightClass="h-6" widthClass="w-48" />
        <div className="space-y-3">
          {Array.from({ length: rows }, (_, idx) => (
            <Skeleton key={idx} heightClass="h-10" />
          ))}
        </div>
      </div>
    </Card>
  )
}

export function SettingsTableLoading({ rows = 5, columns = 4 }: { readonly rows?: number; readonly columns?: number }) {
  return <TableSkeleton rows={rows} columns={columns} />
}

export function SettingsLoadError({
  error,
  onRetry,
}: {
  readonly error: { readonly message: string; readonly unknownOutcome: boolean; readonly hostGated: boolean }
  readonly onRetry: () => void
}) {
  return (
    <ErrorState
      message={error.message}
      unknownOutcome={error.unknownOutcome}
      hostGated={error.hostGated}
      onRetry={onRetry}
    />
  )
}

export function TechnicalValue({ value }: { readonly value: string | null | undefined }) {
  if (!value) return <span className="text-muted">—</span>
  return (
    <Bdi className="font-mono text-[13px] leading-[20px] text-text break-all">
      {toAsciiDigits(value)}
    </Bdi>
  )
}

export function formatMegabytesLabel(mb: number | 'unlimited' | null | undefined, locale: LocaleCode): string {
  if (mb === null || mb === undefined) return '—'
  if (mb === 'unlimited') return bi(locale, 'Unlimited', 'غير محدود')
  return `${formatNumber(mb, locale, { maximumFractionDigits: 1 })} MB`
}

export function CopyButton({
  value,
  label,
  onCopied,
}: {
  readonly value: string
  readonly label: string
  readonly onCopied: () => void
}) {
  const { locale } = useI18n()
  const [failed, setFailed] = useState(false)
  const handleCopy = async () => {
    setFailed(false)
    try {
      await navigator.clipboard.writeText(value)
      onCopied()
    } catch {
      setFailed(true)
    }
  }
  return (
    <div className="space-y-2">
      <button
        type="button"
        onClick={() => void handleCopy()}
        className="ds-btn ds-btn--secondary ds-btn--sm"
        aria-label={label}
      >
        {bi(locale, 'Copy', 'نسخ')}
      </button>
      {failed && (
        <p role="status" className="text-[13px] leading-(--ds-lh-13) text-bad">
          {bi(locale, 'Select the value and copy it manually.', 'حدّد القيمة وانسخها يدويًا.')}
        </p>
      )}
    </div>
  )
}

export function KeyValueRow({
  label,
  value,
  actions,
}: {
  readonly label: string
  readonly value: ReactNode
  readonly actions?: ReactNode
}) {
  return (
    <div className="flex flex-wrap items-center gap-3 py-3 border-b border-line last:border-b-0">
      <div className="min-w-0 grow basis-40 space-y-2">
        <div className="text-[13px] leading-[20px] font-medium text-text-2">{label}</div>
        <div className="text-[14px] leading-[22px] text-text break-all">{value}</div>
      </div>
      {actions && <div className="min-w-0 max-w-full">{actions}</div>}
    </div>
  )
}
