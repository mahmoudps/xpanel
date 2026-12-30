import { ChevronRight } from 'lucide-react'
import { useContext, type ReactNode } from 'react'
import { Link } from 'react-router'
import { useI18n } from '../lib/i18n.tsx'
import { HeaderReadFails, PageReadsContext } from '../lib/page-reads.ts'
import { ActionMenu, type ActionMenuItem } from './ActionMenu.tsx'
import { Button } from './Button.tsx'

export interface BreadcrumbItem {
  readonly label: string
  readonly to?: string
}

export interface PageHeaderProps {
  readonly title: string
  readonly subtitle?: ReactNode
  readonly breadcrumbs: readonly BreadcrumbItem[]
  readonly statusPill?: ReactNode
  readonly primaryAction?: {
    readonly label: string
    readonly icon?: ReactNode
    readonly onClick: () => void
    readonly disabled?: boolean
  }
  readonly secondaryActions?: readonly ActionMenuItem[]
  /** What steers the whole page, such as its time range, before the actions. */
  readonly tools?: ReactNode
  readonly className?: string
}

export function PageHeader({
  title,
  subtitle,
  breadcrumbs,
  statusPill,
  primaryAction,
  secondaryActions = [],
  tools,
  className = '',
}: PageHeaderProps) {
  const { t } = useI18n()
  const readFails = useContext(PageReadsContext)?.fails ?? false
  const soleCrumb = breadcrumbs.length === 1 ? breadcrumbs[0] : undefined
  const repeatsTitle = soleCrumb?.label === title && !soleCrumb?.to

  return (
    <div className={`ds-page-head min-w-0 wrap-anywhere ${className}`.trim()}>
      {/* A 20rem basis wraps the actions onto their own row on narrow screens. */}
      <div className="min-w-0 grow basis-80">
        {breadcrumbs.length > 0 && !repeatsTitle && (
          <nav aria-label={t('shell.breadcrumb')}>
            <ol className="ds-page-head__breadcrumbs">
              {breadcrumbs.map((crumb, idx) => {
                const isLast = idx === breadcrumbs.length - 1
                return (
                  <li key={`${crumb.label}-${idx}`} className="inline-flex min-w-0 max-w-full items-center gap-1">
                    {idx > 0 && <ChevronRight className="size-3.5 shrink-0 text-muted rtl:-scale-x-100" aria-hidden="true" />}
                    {!crumb.to || (isLast && !soleCrumb) ? (
                      <span className="min-w-0" aria-current={isLast ? 'page' : undefined}>{crumb.label}</span>
                    ) : (
                      <Link to={crumb.to} className="inline-flex min-w-0 items-center rounded-control text-text-2 underline-offset-4 hover:text-accent hover:underline focus-visible:underline max-sm:min-h-11 max-sm:min-w-11">
                        {crumb.label}
                      </Link>
                    )}
                  </li>
                )
              })}
            </ol>
          </nav>
        )}

        <div className="flex flex-wrap items-center gap-2 sm:gap-x-3">
          <h1 className="ds-page-head__title min-w-0">{title}</h1>
          <HeaderReadFails value={readFails ? t('states.unavailable') : null}>{statusPill}</HeaderReadFails>
        </div>
        {subtitle && <div className="mt-1 text-pretty text-[13px] leading-(--ds-lh-13) text-text-2">{subtitle}</div>}
      </div>

      {(primaryAction || tools || secondaryActions.length > 0) && (
        <div className="flex flex-wrap min-w-0 max-w-full items-center gap-2">
          {tools}
          {secondaryActions.length > 0 && <ActionMenu items={secondaryActions} />}
          {primaryAction && (
            <Button
              variant="primary"
              size="md"
              leadingIcon={primaryAction.icon}
              onClick={primaryAction.onClick}
              disabled={primaryAction.disabled}
            >
              {primaryAction.label}
            </Button>
          )}
        </div>
      )}
    </div>
  )
}
