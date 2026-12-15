import type { HTMLAttributes, ReactNode } from 'react'

export interface CardProps extends HTMLAttributes<HTMLDivElement> {
  readonly flush?: boolean
  readonly children: ReactNode
}

export function Card({ flush = false, className = '', children, ...rest }: CardProps) {
  return (
    <div className={`ds-card ${flush ? 'ds-card--flush' : ''} ${className}`.trim()} {...rest}>
      {children}
    </div>
  )
}

export interface CardHeaderProps {
  readonly title: ReactNode
  readonly subtitle?: ReactNode
  readonly actions?: ReactNode
  readonly className?: string
}

export function CardHeader({ title, subtitle, actions, className = '' }: CardHeaderProps) {
  return (
    <div className={`flex flex-wrap items-start justify-between gap-4 pb-4 border-b border-line ${className}`.trim()}>
      <div className="min-w-0 flex-1">
        <h2 className="m-0 text-[20px] leading-[26px] font-semibold text-text">{title}</h2>
        {subtitle && <p className="mt-1 mb-0 text-[13px] leading-[20px] text-muted">{subtitle}</p>}
      </div>
      {actions && <div className="flex shrink-0 items-center gap-2">{actions}</div>}
    </div>
  )
}

export function CardBody({ className = '', children }: { readonly className?: string; readonly children: ReactNode }) {
  return <div className={`pt-4 ${className}`.trim()}>{children}</div>
}

export function CardFooter({ className = '', children }: { readonly className?: string; readonly children: ReactNode }) {
  return (
    <div className={`mt-6 pt-4 border-t border-line flex flex-wrap items-center justify-end gap-3 ${className}`.trim()}>
      {children}
    </div>
  )
}
