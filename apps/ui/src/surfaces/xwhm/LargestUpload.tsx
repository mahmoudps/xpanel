import { Link } from 'react-router'
import { formatMib } from '../../lib/formatters.ts'
import { useI18n } from '../../lib/i18n.tsx'

/** The largest upload to a site on a page that only shows it, with the way to the one that sets it. */
export function LargestUpload({ mb, label, className = '' }: { readonly mb: number | undefined; readonly label?: string; readonly className?: string }) {
  const { locale, t } = useI18n()
  return (
    <div className={`ds-field min-w-0 wrap-anywhere ${className}`.trim()}>
      <span className="text-[14px] leading-(--ds-lh-14) font-medium text-text">{label ?? t('common.largestUpload')}</span>
      <div className="flex min-h-10 flex-wrap items-center gap-x-3">
        <span className="text-text">{mb === undefined ? '—' : formatMib(mb, locale)}</span>
        <Link to="/whm/services/web" className="inline-flex min-h-6 items-center text-accent underline underline-offset-2">
          {t('common.changeOnWebServer')}
        </Link>
      </div>
    </div>
  )
}
