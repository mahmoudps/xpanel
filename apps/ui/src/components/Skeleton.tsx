import { useI18n } from '../lib/i18n.tsx'
import { Card } from './Card.tsx'

export interface SkeletonProps {
  readonly className?: string
  readonly heightClass?: string
  readonly widthClass?: string
}

export function Skeleton({ className = '', heightClass = 'h-4', widthClass = 'w-full' }: SkeletonProps) {
  return <div className={`ds-skeleton min-w-0 max-w-full ${heightClass} ${widthClass} ${className}`.trim()} aria-hidden="true" />
}

export function TableSkeleton({ rows = 5, columns = 4 }: { readonly rows?: number; readonly columns?: number }) {
  const { t } = useI18n()
  return (
    <Card flush>
      <span className="sr-only" role="status">{t('common.loading')}</span>
      <div aria-busy="true">
        <div className="p-4">
          <Skeleton heightClass="h-10" widthClass="w-64" />
        </div>
        <div className="hidden border-y border-line bg-subtle px-4 py-2 sm:block">
          <Skeleton widthClass="w-2/3" />
        </div>
        {Array.from({ length: rows }, (_, row) => (
          <div key={row} className="flex items-center gap-4 border-b border-line px-4 py-3 last:border-b-0">
            {Array.from({ length: columns }, (_, column) => (
              <div key={column} className={column === 0 ? 'min-w-0 flex-[2]' : column === 1 ? 'min-w-0 flex-1' : 'hidden min-w-0 flex-1 sm:block'}>
                <Skeleton widthClass={row % 2 ? 'w-2/3' : 'w-4/5'} />
                {column === 0 && <Skeleton className="mt-2 sm:hidden" heightClass="h-3" widthClass="w-1/2" />}
              </div>
            ))}
          </div>
        ))}
      </div>
    </Card>
  )
}
