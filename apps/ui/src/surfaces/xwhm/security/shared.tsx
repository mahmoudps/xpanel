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
import './messages.ts'

export interface SecurityPageShellProps extends WorkspacePageProps {
  readonly statusPill?: ReactNode
  readonly primaryAction?: {
    readonly label: string
    readonly icon?: ReactNode
    readonly onClick: () => void
    readonly disabled?: boolean
  }
  readonly secondaryActions?: readonly ActionMenuItem[]
  readonly tools?: ReactNode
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
  tools,
  loading = false,
  error = null,
  onRetry,
  children,
}: SecurityPageShellProps) {
  const { locale, tPage, tSection, t } = useSecurityText()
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
        tools={tools}
      />

      {errorDetail && (
        <Card>
          <ErrorState
            title={
              errorDetail.unknownOutcome
                ? t('xwhmSecurity.shared.outcomeVerificationRequired')
                : t('xwhmSecurity.shared.couldNotLoadWorkspaceData')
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

/** A form and the short status that belongs to it: beside the form and in sight while it scrolls, under it where the page is narrow. */
export function WithStatus({ status, children }: { readonly status: ReactNode; readonly children: ReactNode }) {
  return (
    <div className={status ? 'grid items-start gap-6 @min-[56rem]/page:grid-cols-[minmax(0,1fr)_20rem]' : undefined}>
      {children}
      {status && <div className="min-w-0 @min-[56rem]/page:sticky @min-[56rem]/page:top-20">{status}</div>}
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

export function FactGrid({ items }: { readonly items: readonly FactItem[] }) {
  return (
    <dl className="grid grid-cols-1 gap-4 sm:grid-cols-2 @min-[800px]/page:grid-cols-4">
      {items.map((item) => (
        <div key={item.id} className="flex flex-col gap-2 min-w-0 rounded-control border border-line bg-subtle px-4 py-3">
          <dt className="text-[12px] leading-[18px] font-semibold text-muted">{item.label}</dt>
          <dd className="flex min-h-7 flex-wrap items-center gap-2 text-[14px] leading-[22px] font-medium text-text min-w-0 break-words">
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
  const { t } = useSecurityText()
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
                  ? t('xwhmSecurity.common.hostgated')
                  : tone === 'bad'
                    ? t('xwhmSecurity.shared.verificationRequired')
                    : t('common.unavailable')
              }
            />
            {onRefresh && (
              <Button
                variant="secondary"
                size="sm"
                leadingIcon={<RefreshCw className="size-3.5" aria-hidden="true" />}
                onClick={onRefresh}
              >
                {t('common.refresh')}
              </Button>
            )}
          </div>
        }
      />
      <CardBody>
        <div className="flex items-start gap-3 text-[14px] leading-[22px] text-text-2">
          <AlertTriangle className="size-5 text-warn shrink-0 mt-0.5" aria-hidden="true" />
          <p>{message}</p>
        </div>
      </CardBody>
    </Card>
  )
}

/** An amber band for a change that comes back by itself unless it is confirmed in time. */
export function ConfirmationBand({ title, action, children }: {
  readonly title: string
  readonly action?: ReactNode
  readonly children: ReactNode
}) {
  return (
    <div className="flex flex-wrap items-center gap-4 rounded-card border border-warn-line bg-warn-soft p-4">
      <div className="min-w-0 grow basis-64 space-y-2 text-[14px]" role="status">
        <p className="font-semibold text-text">{title}</p>
        {children}
      </div>
      {action}
    </div>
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
          // One entry per line: a long one scrolls instead of breaking inside a path.
          wrap="off"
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
