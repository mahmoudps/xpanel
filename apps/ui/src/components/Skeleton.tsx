import { useI18n } from '../lib/i18n.tsx'

export interface SkeletonProps {
  readonly className?: string
  readonly heightClass?: string
  readonly widthClass?: string
}

export function Skeleton({ className = '', heightClass = 'h-4', widthClass = 'w-full' }: SkeletonProps) {
  return <div className={`ds-skeleton ${heightClass} ${widthClass} ${className}`.trim()} aria-hidden="true" />
}

export function TableSkeleton({ rows = 5, columns = 4 }: { readonly rows?: number; readonly columns?: number }) {
  const { t } = useI18n()
  const rowList = Array.from({ length: rows }, (_, i) => i)
  const colList = Array.from({ length: columns }, (_, i) => i)

  return (
    <div className="ds-card ds-card--flush" aria-busy="true">
      <span className="sr-only" role="status">
        {t('common.loading')}
      </span>
      <div className="p-4 space-y-3">
        <Skeleton heightClass="h-9" widthClass="w-64" />
        <div className="space-y-3 pt-2">
          {rowList.map(r => (
            <div key={r} className="grid grid-cols-4 gap-4 items-center">
              {colList.map(c => (
                <Skeleton key={c} heightClass="h-5" />
              ))}
            </div>
          ))}
        </div>
      </div>
    </div>
  )
}
