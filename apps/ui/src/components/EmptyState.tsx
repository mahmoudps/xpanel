import { Inbox } from 'lucide-react'
import type { ReactNode } from 'react'

export interface EmptyStateProps {
  readonly title: string
  readonly description?: ReactNode
  readonly icon?: ReactNode
  readonly action?: ReactNode
  readonly className?: string
}

export function EmptyState({ title, description, icon, action, className = '' }: EmptyStateProps) {
  return (
    <div className={`mx-auto flex min-w-0 max-w-xl ${description || action ? 'items-start' : 'items-center'} gap-3 py-3 px-4 text-start wrap-anywhere ${className}`.trim()}>
      <div className="flex size-10 shrink-0 items-center justify-center rounded-control bg-subtle text-muted" aria-hidden="true">
        {icon ?? <Inbox className="size-5" />}
      </div>
      <div className="min-w-0">
        <div role="status" className="space-y-2">
          <p className="text-balance text-[16px] leading-(--ds-lh-16) font-semibold text-text">{title}</p>
          {description && <div className="text-pretty text-[14px] leading-(--ds-lh-14) text-text-2">{description}</div>}
        </div>
        {action && <div className="mt-4 flex flex-wrap items-center gap-2 [&>*]:max-w-full">{action}</div>}
      </div>
    </div>
  )
}
