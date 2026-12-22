import { formatNumber } from '../lib/formatters.ts'
import { useI18n } from '../lib/i18n.tsx'
import { StatusBadge } from './StatusBadge.tsx'

export interface CutNoticeProps {
  /** How many records arrived. Without it the cut is in time: older lines of a log were not read. */
  readonly shown?: number
}

/** The server sent only a part of a list. Stands in the toolbar of its table or the header of its card. */
export function CutNotice({ shown }: CutNoticeProps) {
  const { locale, t } = useI18n()
  return <StatusBadge tone="warn" label={shown === undefined ? t('table.olderLinesNotRead') : t('table.onlyFirstShown', { count: formatNumber(shown, locale) })} />
}
