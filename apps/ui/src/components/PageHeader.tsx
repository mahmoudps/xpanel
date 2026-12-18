import { ChevronRight } from 'lucide-react'
import type { ReactNode } from 'react'
import { Link } from 'react-router'
import { useI18n } from '../lib/i18n.tsx'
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
  readonly className?: string
}

export function PageHeader({
  title,
  subtitle,
  breadcrumbs,
  statusPill,
  primaryAction,
  secondaryActions = [],
  className = '',
}: PageHeaderProps) {
  const { t } = useI18n()

  return (
    <div className={`ds-page-head ${className}`.trim()}>
      {/* A 20rem basis wraps the actions onto their own row on narrow screens. */}
      <div className="min-w-0 grow basis-80">
        {breadcrumbs.length > 0 && (
          <nav aria-label={t('shell.breadcrumb')}>
            <ol className="ds-page-head__breadcrumbs">
              {breadcrumbs.map((crumb, idx) => {
                const isLast = idx === breadcrumbs.length - 1
                return (
                  <li key={`${crumb.label}-${idx}`} className="inline-flex items-center gap-1">
                    {idx > 0 && <ChevronRight className="size-3.5 text-muted rtl:-scale-x-100" aria-hidden="true" />}
                    {isLast || !crumb.to ? (
                      <span aria-current={isLast ? 'page' : undefined}>{crumb.label}</span>
                    ) : (
                      <Link to={crumb.to} className="text-muted hover:text-text no-underline">
                        {crumb.label}
                      </Link>
                    )}
                  </li>
                )
              })}
            </ol>
          </nav>
        )}

        <div className="flex flex-col items-start gap-2 sm:flex-row sm:flex-wrap sm:items-center sm:gap-3">
          <h1 className="ds-page-head__title">{title}</h1>
          {statusPill}
        </div>
        {subtitle && <p className="mt-1 text-[13px] leading-[20px] text-muted">{subtitle}</p>}
      </div>

      {(primaryAction || secondaryActions.length > 0) && (
        <div className="flex flex-wrap min-w-0 max-w-full items-center gap-2">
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
