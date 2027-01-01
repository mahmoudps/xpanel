import { Bdi, DateCell } from '../../components/Bdi.tsx'
import { DataTable, type DataTableColumn } from '../../components/DataTable.tsx'
import { StatusBadge } from '../../components/StatusBadge.tsx'
import { formatDateTime, formatNumber } from '../../lib/formatters.ts'
import { useI18n } from '../../lib/i18n.tsx'
import { channelTypeLabel, sendError } from './channel-words.ts'
import { resultTone, ruleTitle, severityTone } from './labels.ts'
import type { DeliveriesView, DeliveryEntry } from './types.ts'

/** What each send did, newest first: a send counts only when the receiver accepted it. */
export function DeliveriesTab({ view }: { readonly view: DeliveriesView }) {
  const { locale, t } = useI18n()

  const columns: DataTableColumn<DeliveryEntry>[] = [
    {
      id: 'at',
      header: t('alerting.deliveries.colAt'),
      mobileRole: 'secondary',
      sortValue: e => e.at,
      cell: e => <DateCell>{formatDateTime(e.at, locale)}</DateCell>,
    },
    {
      id: 'notice',
      header: t('alerting.deliveries.colNotice'),
      mobileRole: 'primary',
      sortValue: e => ruleTitle(t, e.rule),
      cell: e => (
        <div className="flex min-w-0 flex-col gap-1">
          <span className="font-medium text-text">{ruleTitle(t, e.rule)}</span>
          <span className="flex flex-wrap items-center gap-2 text-sm text-muted">
            {t(`alerting.kind.${e.kind}`)}
            <StatusBadge tone={severityTone[e.severity]} label={t(`alerting.severity.${e.severity}`)} />
          </span>
        </div>
      ),
    },
    {
      id: 'channel',
      header: t('alerting.deliveries.colChannel'),
      sortValue: e => e.channelName,
      cell: e => (
        <div className="flex min-w-0 flex-col gap-1">
          <span>{e.channelName}</span>
          <span className="text-sm text-muted">
            {channelTypeLabel(t, e.channelType)}
            {e.to ? <> · <Bdi>{e.to}</Bdi></> : null}
          </span>
        </div>
      ),
    },
    {
      id: 'result',
      header: t('alerting.deliveries.colResult'),
      mobileRole: 'metric',
      sortValue: e => e.result,
      cell: e => (
        <div className="flex flex-col items-start gap-1">
          <span className="flex flex-wrap items-center gap-2 text-sm text-muted">
            <StatusBadge tone={resultTone[e.result]} label={t(`alerting.result.${e.result}`)} />
            {e.attempt > 1 ? t('alerting.deliveries.attempt', { count: formatNumber(e.attempt, locale) }) : null}
          </span>
          {e.error ? <span className="text-sm text-muted">{sendError(t, e.error, e.status)}</span> : null}
          {e.providerMessage ? <span className="text-sm text-muted">{t('alerting.deliveries.providerSaid')} <Bdi>{e.providerMessage}</Bdi></span> : null}
        </div>
      ),
    },
  ]

  return (
    <DataTable
      rows={view.entries}
      columns={columns}
      getRowId={e => `${e.noticeId}:${e.channel}:${e.to ?? ''}:${e.at}:${e.attempt}`}
      getRowLabel={e => ruleTitle(t, e.rule)}
      searchable
      searchPlaceholder={t('alerting.deliveries.search')}
      searchMatcher={(e, q) => [ruleTitle(t, e.rule), e.channelName, e.to ?? '', e.result]
        .some(s => s.toLowerCase().includes(q.toLowerCase()))}
      toolbarExtra={(
        <p className="text-sm text-muted">
          {t('alerting.deliveries.queue', {
            pending: formatNumber(view.pending, locale),
            held: formatNumber(view.held, locale),
          })}
        </p>
      )}
      scrollRegionLabel={t('alerting.tabs.deliveries')}
      emptyTitle={t('alerting.deliveries.emptyTitle')}
      emptyDescription={t('alerting.deliveries.emptyBody')}
    />
  )
}
