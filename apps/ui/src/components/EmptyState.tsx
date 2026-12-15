import { Inbox } from 'lucide-react'
import type { ReactNode } from 'react'

export interface EmptyStateProps {
  readonly title: string
  readonly description?: string
  readonly icon?: ReactNode
  readonly action?: ReactNode
  readonly className?: string
}

export function EmptyState({ title, description, icon, action, className = '' }: EmptyStateProps) {
  return (
    <div className={`flex flex-col items-center justify-center text-center py-8 px-4 gap-3 ${className}`.trim()}>
      <div className="size-12 rounded-pill bg-subtle border border-line flex items-center justify-center text-muted" aria-hidden="true">
        {icon ?? <Inbox className="size-5" />}
      </div>
      <div className="max-w-md space-y-1">
        <p className="m-0 text-[16px] leading-[24px] font-semibold text-text">{title}</p>
        {description && <p className="m-0 text-[14px] leading-[22px] text-muted">{description}</p>}
      </div>
      {action && <div className="mt-2">{action}</div>}
    </div>
  )
}
