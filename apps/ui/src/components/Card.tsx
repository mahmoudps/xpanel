import type { HTMLAttributes, ReactNode } from 'react'
import { FormScope, type FormHandle } from './Form.tsx'

export interface CardProps extends HTMLAttributes<HTMLDivElement> {
  readonly flush?: boolean
  /** A long list beside shorter cards: never taller than its neighbour in `Columns`; its `ScrollRegion` scrolls. */
  readonly held?: boolean
  /** The form the card's fields are; the page calls its `check()` before it sends them. */
  readonly form?: FormHandle
  readonly children: ReactNode
}

export function Card({ flush = false, held = false, form, className = '', children, ...rest }: CardProps) {
  const card = (
    <div className={`ds-card min-w-0 ${flush ? 'ds-card--flush' : ''} ${className}`.trim()} {...rest}>
      {form ? <FormScope form={form}>{children}</FormScope> : children}
    </div>
  )
  return held ? <div className="ds-held">{card}</div> : card
}

export interface CardHeaderProps {
  readonly title: ReactNode
  readonly subtitle?: ReactNode
  readonly actions?: ReactNode
  readonly className?: string
}

export function CardHeader({ title, subtitle, actions, className = '' }: CardHeaderProps) {
  return (
    <div className={`flex min-w-0 flex-wrap items-start gap-x-4 gap-y-3 pb-4 border-b border-line wrap-anywhere ${className}`.trim()}>
      <div className="min-w-0 grow basis-48">
        <h2 className="text-balance text-[20px] leading-(--ds-lh-20) font-semibold text-text">{title}</h2>
        {subtitle && <div className="mt-1 text-pretty text-[13px] leading-(--ds-lh-13) text-text-2">{subtitle}</div>}
      </div>
      {actions && <div className="flex min-w-0 max-w-full flex-wrap items-center gap-2 [&>*]:max-w-full">{actions}</div>}
    </div>
  )
}

export function CardBody({ className = '', children }: { readonly className?: string; readonly children: ReactNode }) {
  return <div className={`ds-card__body min-w-0 pt-4 ${className}`.trim()}>{children}</div>
}

export function CardFooter({ className = '', children }: { readonly className?: string; readonly children: ReactNode }) {
  return (
    <div className={`mt-6 pt-4 border-t border-line flex min-w-0 flex-wrap items-center justify-end gap-3 wrap-anywhere [&>*]:max-w-full ${className}`.trim()}>
      {children}
    </div>
  )
}
