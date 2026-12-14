import type { ReactNode } from 'react'
import { AlertTriangle, RefreshCw } from 'lucide-react'
import {
  Bdi,
  Button,
  Card,
  CardBody,
  CardHeader,
  ErrorState,
  Field,
  LiveReadState,
  PageHeader,
  Skeleton,
  StatusBadge,
  type ActionMenuItem,
  type StatusTone,
} from '../../../components/index.ts'
import type { CapabilityState } from '../../../lib/types.ts'
import { getDefaultHomeRoute } from '../../manifests.ts'
import { describeApiError, useSecurityText } from './i18n.ts'
import type { WorkspacePageProps } from './types.ts'

export interface SecurityPageShellProps extends WorkspacePageProps {
  readonly statusPill?: ReactNode
  readonly primaryAction?: {
    readonly label: string
    readonly icon?: ReactNode
    readonly onClick: () => void
    readonly disabled?: boolean
  }
  readonly secondaryActions?: readonly ActionMenuItem[]
  readonly loading?: boolean
  readonly error?: unknown
  readonly onRetry?: () => void
  readonly children: ReactNode
}

export function SecurityPageShell({
  surface,
  section,
  page,
  statusPill,
  primaryAction,
  secondaryActions,
  loading = false,
  error = null,
  onRetry,
  children,
}: SecurityPageShellProps) {
  const { locale, tPage, tSection, text } = useSecurityText()
  const pageTitle = tPage(surface, page.id, page.name)
  const sectionTitle = tSection(surface, section.id, section.name)
  const homeRoute = getDefaultHomeRoute(surface)
  const capabilityState: CapabilityState = page.disposition ?? 'verified'

  const breadcrumbs =
    page.route === homeRoute
      ? [{ label: pageTitle }]
      : [{ label: sectionTitle }, { label: pageTitle }]

  const errorDetail = error ? describeApiError(error, locale) : null

  return (
    <div className="space-y-6">
      <PageHeader
        title={pageTitle}
        breadcrumbs={breadcrumbs}
        statusPill={statusPill ?? <LiveReadState state={capabilityState} />}
        primaryAction={primaryAction}
        secondaryActions={secondaryActions}
      />

      {errorDetail && (
        <Card>
          <ErrorState
            title={
              errorDetail.unknownOutcome
                ? text('Outcome verification required', 'مطلوب التحقق من النتيجة')
                : text('Could not load workspace data', 'تعذر تحميل بيانات المساحة')
            }
            message={errorDetail.message}
            unknownOutcome={Boolean(errorDetail.unknownOutcome)}
            onRetry={onRetry}
          />
        </Card>
      )}

      {loading ? (
        <div className="space-y-4" aria-busy="true">
          <div className="grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-4 gap-4">
            <Skeleton heightClass="h-24" />
            <Skeleton heightClass="h-24" />
            <Skeleton heightClass="h-24" />
            <Skeleton heightClass="h-24" />
          </div>
          <Skeleton heightClass="h-64" />
        </div>
      ) : (
        children
      )}
    </div>
  )
}

export interface FactItem {
  readonly id: string
  readonly label: string
  readonly value: ReactNode
  readonly technical?: boolean
  readonly badge?: { readonly tone: StatusTone; readonly label: string }
}

export function FactGrid({
  items,
  columns = 3,
  className = '',
}: {
  readonly items: readonly FactItem[]
  readonly columns?: 2 | 3 | 4
  readonly className?: string
}) {
  const colClass =
    columns === 4
      ? 'grid-cols-1 sm:grid-cols-2 lg:grid-cols-4'
      : columns === 2
        ? 'grid-cols-1 sm:grid-cols-2'
        : 'grid-cols-1 sm:grid-cols-2 lg:grid-cols-3'

  return (
    <dl className={`m-0 grid ${colClass} gap-4 ${className}`.trim()}>
      {items.map((item) => (
        <div key={item.id} className="flex flex-col gap-2 min-w-0 rounded-control border border-line bg-subtle px-4 py-3">
          <dt className="text-[12px] leading-[18px] font-semibold text-muted">{item.label}</dt>
          <dd className="m-0 flex flex-wrap items-center gap-2 text-[14px] leading-[22px] font-medium text-text min-w-0 break-words">
            {item.technical && typeof item.value === 'string' ? (
              <span className="font-mono">
                <Bdi>{item.value}</Bdi>
              </span>
            ) : (
              item.value
            )}
            {item.badge && <StatusBadge tone={item.badge.tone} label={item.badge.label} />}
          </dd>
        </div>
      ))}
    </dl>
  )
}

export function HostNoticeCard({
  title,
  message,
  tone = 'warn',
  onRefresh,
}: {
  readonly title: string
  readonly message: string
  readonly tone?: StatusTone
  readonly onRefresh?: () => void
}) {
  const { text } = useSecurityText()
  return (
    <Card>
      <CardHeader
        title={title}
        actions={
          <div className="flex items-center gap-2">
            <StatusBadge
              tone={tone}
              label={
                tone === 'warn'
                  ? text('Host-gated', 'مقيد بالمضيف')
                  : tone === 'bad'
                    ? text('Verification required', 'يتطلب التحقق')
                    : text('Unavailable', 'غير متاح')
              }
            />
            {onRefresh && (
              <Button
                variant="secondary"
                size="sm"
                leadingIcon={<RefreshCw className="size-3.5" aria-hidden="true" />}
                onClick={onRefresh}
              >
                {text('Refresh', 'تحديث')}
              </Button>
            )}
          </div>
        }
      />
      <CardBody>
        <div className="flex items-start gap-3 text-[14px] leading-[22px] text-text-2">
          <AlertTriangle className="size-5 text-warn shrink-0 mt-0.5" aria-hidden="true" />
          <p className="m-0">{message}</p>
        </div>
      </CardBody>
    </Card>
  )
}

export function ListTextareaField({
  label,
  value,
  onChange,
  hint,
  placeholder,
  rows = 4,
  disabled = false,
  technicalLtr = true,
  error,
}: {
  readonly label: string
  readonly value: string
  readonly onChange: (next: string) => void
  readonly hint?: string
  readonly placeholder?: string
  readonly rows?: number
  readonly disabled?: boolean
  readonly technicalLtr?: boolean
  readonly error?: string | null
}) {
  return (
    <Field label={label} hint={hint} error={error}>
      {({ id, describedBy, invalid }) => (
        <textarea
          id={id}
          rows={rows}
          value={value}
          onChange={(e) => onChange(e.target.value)}
          placeholder={placeholder}
          disabled={disabled}
          aria-describedby={describedBy}
          aria-invalid={invalid || undefined}
          dir={technicalLtr ? 'ltr' : undefined}
          className={`ds-input font-mono min-h-[88px] py-2 ${technicalLtr ? 'text-start' : ''}`.trim()}
        />
      )}
    </Field>
  )
}

export function parseLineList(raw: string): string[] {
  return raw
    .split(/\r?\n/)
    .map((line) => line.trim())
    .filter((line) => line.length > 0)
}

export function joinLineList(items: readonly string[] | null | undefined): string {
  return (items ?? []).join('\n')
}
