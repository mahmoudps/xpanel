import { Eye, RefreshCw } from 'lucide-react'
import { useMemo, useState } from 'react'
import { Bdi } from '../../../components/Bdi.tsx'
import { Button } from '../../../components/Button.tsx'
import { DataTable, type DataTableColumn, type RowAction } from '../../../components/DataTable.tsx'
import { Drawer } from '../../../components/Drawer.tsx'
import { ErrorState } from '../../../components/ErrorState.tsx'
import { PageHeader } from '../../../components/PageHeader.tsx'
import { Select } from '../../../components/Select.tsx'
import { StatusBadge, type StatusTone } from '../../../components/StatusBadge.tsx'
import { apiGet } from '../../../lib/api-client.ts'
import { useLiveResource } from '../../../lib/live-resource.ts'
import { formatBytes, formatDateTime, formatNumber } from '../../../lib/formatters.ts'
import {
  formatApiError,
  KeyValueRow,
  SettingsLoadError,
  SettingsTableLoading,
  TechnicalValue,
  useXmailPageMeta,
  type WorkspacePageProps,
} from './shared.tsx'
import { stateLabel } from '../../../lib/state-labels.ts'
import { translate } from '../../../lib/i18n.tsx'
import './messages.ts'

type DeliveryStatus = 'sent' | 'deferred' | 'bounced' | 'expired' | 'rejected' | 'queued'

interface MailboxDeliveryRecipient {
  readonly address: string
  readonly status: string
  readonly dsn: string | null
  readonly relay: string | null
  readonly response: string | null
  readonly at: string
  readonly attempts: number
}

interface MailboxDeliveryEvent {
  readonly at: string
  readonly kind: string
  readonly status?: string
  readonly dsn?: string | null
}

interface MailboxDeliveryMessage {
  readonly queueId: string
  readonly role: 'sender' | 'recipient' | 'both'
  readonly firstSeen: string
  readonly lastSeen: string
  readonly sender: string | null
  readonly size: number | null
  readonly status: DeliveryStatus
  readonly dsn: string | null
  readonly recipients: readonly MailboxDeliveryRecipient[]
  readonly otherRecipients: number
  readonly events: readonly MailboxDeliveryEvent[]
  readonly eventsOmitted: number
}

interface TrackDeliveryResponse {
  readonly scope: 'mailbox'
  readonly mailbox: string
  readonly state: 'read' | 'unavailable'
  readonly reason?: string
  readonly observedAt: string
  readonly window: { readonly since: string; readonly until: string }
  readonly complete: boolean
  readonly messages: readonly MailboxDeliveryMessage[]
  readonly omittedMessages: number
}

function windowParams(hours: number): string {
  const untilMs = Math.floor(Date.now() / 1000) * 1000
  const sinceMs = untilMs - hours * 3_600_000
  const iso = (ms: number) => `${new Date(ms).toISOString().slice(0, 19)}Z`
  return new URLSearchParams({ since: iso(sinceMs), until: iso(untilMs) }).toString()
}

function statusTone(status: DeliveryStatus): StatusTone {
  if (status === 'sent') return 'ok'
  if (status === 'deferred' || status === 'queued') return 'warn'
  return 'bad'
}

export function TrackDeliveryPage(props: WorkspacePageProps) {
  const { locale, t, pageTitle, breadcrumbs } = useXmailPageMeta(props)

  const [windowHours, setWindowHours] = useState<'24' | '72' | '168'>('24')
  const [statusFilter, setStatusFilter] = useState<'all' | DeliveryStatus>('all')
  const { data, loading, error, stale, reload } = useLiveResource(
    (signal) => {
      const qs = windowHours === '24' ? '' : `?${windowParams(Number(windowHours))}`
      return apiGet<TrackDeliveryResponse>(`/api/webmail/track-delivery${qs}`, { signal })
    },
    { topics: ['state', 'job', 'mail.received'], deps: [windowHours] },
  )
  const loadError = error ? formatApiError(error, locale) : null
  const [selectedRow, setSelectedRow] = useState<MailboxDeliveryMessage | null>(null)

  const filteredMessages = useMemo(() => {
    const list = data?.messages ?? []
    if (statusFilter === 'all') return list
    return list.filter(m => m.status === statusFilter)
  }, [data, statusFilter])

  const columns = useMemo<DataTableColumn<MailboxDeliveryMessage>[]>(() => [
    {
      id: 'queueId',
      header: translate(locale, 'xmailSettings.trackDelivery.queueIdSender'),
      mobileRole: 'primary',
      sortValue: row => row.queueId,
      cell: row => (
        <div className="space-y-0.5">
          <Bdi className="font-mono text-[13px] leading-[20px] font-medium text-text">{row.queueId}</Bdi>
          <div className="text-[12px] leading-[18px] text-muted">
            <Bdi>{row.sender ?? '—'}</Bdi>
          </div>
        </div>
      ),
    },
    {
      id: 'role',
      header: translate(locale, 'xmailSettings.trackDelivery.direction'),
      mobileRole: 'secondary',
      sortValue: row => row.role,
      cell: row => (
        <span className="text-[13px] leading-[20px] text-text-2">
          {row.role === 'sender'
            ? translate(locale, 'xmailSettings.trackDelivery.outbound')
            : row.role === 'recipient'
              ? translate(locale, 'xmailSettings.trackDelivery.inbound')
              : translate(locale, 'xmailSettings.trackDelivery.self')}
        </span>
      ),
    },
    {
      id: 'status',
      header: t('common.status'),
      mobileRole: 'metric',
      sortValue: row => row.status,
      cell: row => (
        <div className="inline-flex flex-wrap items-center gap-x-2 gap-y-1">
          <StatusBadge tone={statusTone(row.status)} label={stateLabel(locale, row.status)} />
          {row.dsn && <Bdi className="font-mono text-[12px] text-muted">{row.dsn}</Bdi>}
        </div>
      ),
    },
    {
      id: 'lastSeen',
      header: translate(locale, 'xmailSettings.trackDelivery.lastEvent'),
      sortValue: row => row.lastSeen,
      cell: row => (
        <Bdi className="text-[13px] leading-[20px] text-text-2 tabular-nums">
          {formatDateTime(row.lastSeen, locale)}
        </Bdi>
      ),
    },
  ], [locale, t])

  const rowActions = useMemo<readonly RowAction<MailboxDeliveryMessage>[]>(() => [
    {
      id: 'details',
      action: row => (
        <Button
          variant="secondary"
          size="sm"
          leadingIcon={<Eye className="size-3.5" />}
          onClick={() => setSelectedRow(row)}
        >
          {t('common.details')}
        </Button>
      ),
    },
  ], [t])

  return (
    <div className="space-y-6">
      <PageHeader
        title={pageTitle}
        breadcrumbs={breadcrumbs}
        statusPill={
          data && !stale && !loading && !loadError ? (
            <StatusBadge
              tone={data.state === 'unavailable' ? 'warn' : data.complete ? 'ok' : 'info'}
              label={
                data.state === 'unavailable'
                  ? translate(locale, 'xmailSettings.trackDelivery.hostLogUnavailable')
                  : data.complete
                    ? t('states.verified')
                    : translate(locale, 'xmailSettings.trackDelivery.partialWindow')
              }
            />
          ) : undefined
        }
        primaryAction={{
          label: t('common.refresh'),
          icon: <RefreshCw className="size-4" />,
          disabled: loading,
          onClick: () => {
            void reload()
          },
        }}
      />

      {stale && <ErrorState tone="warn" message={t('states.stale')} onRetry={reload} />}
      {loading ? (
        <SettingsTableLoading rows={5} columns={5} />
      ) : loadError ? (
        <SettingsLoadError error={loadError} onRetry={() => { void reload() }} />
      ) : data && data.state === 'unavailable' ? (
        <ErrorState
          title={translate(locale, 'xmailSettings.trackDelivery.deliveryLogUnavailable')}
          message={data.reason ?? translate(locale, 'xmailSettings.trackDelivery.mailDeliveryJournalUnavailableHost')}
          onRetry={() => {
            void reload()
          }}
        />
      ) : data ? (
        <DataTable
          rows={filteredMessages}
          columns={columns}
          rowActions={rowActions}
          getRowId={row => `${row.queueId}-${row.firstSeen}`}
          getRowLabel={row => row.queueId}
          searchable
          searchPlaceholder={translate(locale, 'xmailSettings.trackDelivery.searchQueueIdSenderDsn')}
          searchMatcher={(row, q) =>
            row.queueId.toLowerCase().includes(q)
            || (row.sender ?? '').toLowerCase().includes(q)
            || (row.dsn ?? '').toLowerCase().includes(q)
            || row.status.toLowerCase().includes(q)
            || stateLabel(locale, row.status).toLowerCase().includes(q)
            || row.recipients.some(r => (r.response ?? '').toLowerCase().includes(q))
          }
          toolbarExtra={
            <div className="flex flex-wrap items-center gap-2">
              <Select
                ariaLabel={translate(locale, 'xmailSettings.trackDelivery.timeWindow')}
                value={windowHours}
                onValueChange={val => setWindowHours(val as '24' | '72' | '168')}
                options={[
                  { value: '24', label: translate(locale, 'xmailSettings.trackDelivery.last24Hours') },
                  { value: '72', label: translate(locale, 'xmailSettings.trackDelivery.last3Days') },
                  { value: '168', label: translate(locale, 'xmailSettings.trackDelivery.last7Days') },
                ]}
              />
              <Select
                ariaLabel={t('common.status')}
                value={statusFilter}
                onValueChange={val => setStatusFilter(val as 'all' | DeliveryStatus)}
                options={[
                  { value: 'all', label: t('common.all') },
                  { value: 'sent', label: stateLabel(locale, 'sent') },
                  { value: 'deferred', label: stateLabel(locale, 'deferred') },
                  { value: 'bounced', label: stateLabel(locale, 'bounced') },
                  { value: 'rejected', label: stateLabel(locale, 'rejected') },
                  { value: 'queued', label: stateLabel(locale, 'queued') },
                  { value: 'expired', label: stateLabel(locale, 'expired') },
                ]}
              />
            </div>
          }
          emptyTitle={translate(locale, 'xmailSettings.trackDelivery.noDeliveryEventsWindow')}
          emptyDescription={translate(locale, 'xmailSettings.trackDelivery.noPostfixJournalEntriesMatched')}
        />
      ) : null}

      <Drawer
        open={Boolean(selectedRow)}
        onOpenChange={(open) => {
          if (!open) setSelectedRow(null)
        }}
        title={translate(locale, 'xmailSettings.trackDelivery.deliveryTrace')}
        description={selectedRow?.queueId}
      >
        {selectedRow && (
          <div className="space-y-6">
            <div>
              <KeyValueRow label={translate(locale, 'xmailSettings.trackDelivery.queueId')} value={<TechnicalValue value={selectedRow.queueId} />} />
              <KeyValueRow label={translate(locale, 'xmailSettings.trackDelivery.sender')} value={<TechnicalValue value={selectedRow.sender} />} />
              <KeyValueRow
                label={t('common.status')}
                value={<StatusBadge tone={statusTone(selectedRow.status)} label={stateLabel(locale, selectedRow.status)} />}
              />
              <KeyValueRow label="DSN" value={<TechnicalValue value={selectedRow.dsn} />} />
              <KeyValueRow
                label={translate(locale, 'xmailSettings.trackDelivery.messageSize')}
                value={selectedRow.size !== null ? formatBytes(selectedRow.size, locale) : '—'}
              />
            </div>

            {(selectedRow.recipients.length > 0 || selectedRow.otherRecipients > 0) && (
              <div className="space-y-2">
                <h3 className="text-[16px] leading-[24px] font-semibold text-text">
                  {translate(locale, 'xmailSettings.trackDelivery.deliveryDetails')}
                </h3>
                {selectedRow.recipients.map((rec, idx) => (
                  <div key={idx} className="rounded-control border border-line bg-subtle p-3 space-y-1 text-[13px] leading-[20px]">
                    <div className="flex flex-wrap items-center gap-2">
                      <Bdi className="min-w-0 grow basis-40 font-mono text-text wrap-anywhere">{rec.address}</Bdi>
                      <StatusBadge tone={rec.status === 'sent' ? 'ok' : 'warn'} label={stateLabel(locale, rec.status)} />
                    </div>
                    {rec.relay && (
                      <div className="text-muted">
                        {translate(locale, 'xmailSettings.trackDelivery.relay')} <Bdi className="font-mono">{rec.relay}</Bdi>
                      </div>
                    )}
                    {rec.response && (
                      <div className="text-text-2 break-words">
                        <Bdi className="font-mono text-[12px]">{rec.response}</Bdi>
                      </div>
                    )}
                  </div>
                ))}
                {selectedRow.otherRecipients > 0 && (
                  <p className="text-[13px] leading-(--ds-lh-13) text-text-2">
                    {translate(locale, 'xmailSettings.trackDelivery.otherRecipients', { count: formatNumber(selectedRow.otherRecipients, locale) })}
                  </p>
                )}
              </div>
            )}

            {selectedRow.events.length > 0 && (
              <div className="space-y-2">
                <h3 className="text-[16px] leading-[24px] font-semibold text-text">
                  {translate(locale, 'xmailSettings.trackDelivery.journalTimeline')}
                </h3>
                <ul className="p-0 list-none divide-y divide-line">
                  {selectedRow.events.map((ev, idx) => (
                    <li key={idx} className="py-2 grid grid-cols-2 items-start gap-2 wrap-anywhere text-[13px] leading-(--ds-lh-13)">
                      <span className="font-medium text-text">{ev.kind}{ev.status ? ` (${stateLabel(locale, ev.status)})` : ''}</span>
                      <Bdi className="text-muted tabular-nums">{formatDateTime(ev.at, locale)}</Bdi>
                    </li>
                  ))}
                </ul>
                {selectedRow.eventsOmitted > 0 && (
                  <p className="text-[13px] leading-(--ds-lh-13) text-text-2">
                    {translate(locale, 'xmailSettings.trackDelivery.earlierEvents', { count: formatNumber(selectedRow.eventsOmitted, locale) })}
                  </p>
                )}
              </div>
            )}
          </div>
        )}
      </Drawer>
    </div>
  )
}
