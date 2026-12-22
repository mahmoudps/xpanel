import { RefreshCw } from 'lucide-react';
import { useMemo, useState } from 'react';
import {
  ActionMenu,
  Button,
  Card,
  CardBody,
  ConfirmDialog,
  DataTable,
  Drawer,
  EmptyState,
  ErrorState,
  LiveReadState,
  PageHeader,
  Select,
  StatusBadge,
  TableSkeleton,
  useToast,
  type DataTableColumn,
} from '../../../components/index.ts';
import { Bdi, DateCell } from '../../../components/Bdi.tsx';
import { apiGet, apiPost } from '../../../lib/api-client.ts';
import { useLiveResource } from '../../../lib/live-resource.ts';
import { formatBytes, formatNumber } from '../../../lib/formatters.ts';
import { translate, useI18n } from '../../../lib/i18n.tsx';
import { reasonLabel } from '../../../lib/state-labels.ts';
import {
  CutNotice,
  buildBreadcrumbs,
  extractErrorMessage,
  formatTimestamp,
  type WorkspacePageProps,
} from './shared.tsx';
import './messages.ts';

type QueueBucket = 'maildrop' | 'incoming' | 'active' | 'deferred' | 'hold';
type MutableQueueBucket = 'incoming' | 'active' | 'deferred' | 'hold';
type QueueAction = 'deliver' | 'requeue' | 'hold' | 'release' | 'delete';

interface QueueRecipient {
  address: string;
  delayReason: string | null;
}

interface MailQueueMessage {
  queueId: string;
  queue: QueueBucket;
  arrivalTime: string;
  sizeBytes: number;
  sender: string;
  recipients: QueueRecipient[];
  recipientCount: number;
  forcedExpire: boolean;
}

interface MailQueueResponse {
  state: 'read' | 'unavailable';
  observedAt: string;
  revision: string | null;
  truncated: boolean;
  reason?: string;
  counts: Record<QueueBucket, number>;
  messages: MailQueueMessage[];
}

interface QueueActionResponse {
  action: QueueAction;
  queueId: string;
  queue: MutableQueueBucket;
  outcome: 'confirmed' | 'attempted' | 'unknown';
  verificationRequired: boolean;
  after: {
    present: boolean;
    queue: QueueBucket | null;
  };
  revision: string;
  observedAt: string;
}

export function MailQueuePage({ surface, section, page }: WorkspacePageProps) {
  const { locale, t, tPage, tSection } = useI18n();
  const { pushToast } = useToast();

  const queue = useLiveResource(
    (signal) => apiGet<MailQueueResponse>('/api/server/mail-queue', { signal }),
    { topics: ['state', 'job', 'host:mailQueue'] },
  );
  const { data, loading, reload: loadQueue } = queue;
  const error = queue.error ? extractErrorMessage(queue.error, locale).message : null;
  const [queueFilter, setQueueFilter] = useState<'all' | QueueBucket>('all');
  const [selectedRow, setSelectedRow] = useState<MailQueueMessage | null>(null);
  const [pendingAction, setPendingAction] = useState<{
    action: QueueAction;
    rows: readonly MailQueueMessage[];
  } | null>(null);

  const filteredMessages = useMemo(() => {
    const all = data?.messages ?? [];
    if (queueFilter === 'all') return all;
    return all.filter((m) => m.queue === queueFilter);
  }, [data?.messages, queueFilter]);

  const queueTone = (bucket: QueueBucket): 'ok' | 'warn' | 'bad' | 'info' | 'neutral' => {
    if (bucket === 'active' || bucket === 'incoming') return 'info';
    if (bucket === 'deferred') return 'warn';
    if (bucket === 'hold') return 'bad';
    return 'neutral';
  };

  const queueLabel = (bucket: QueueBucket): string => {
    switch (bucket) {
      case 'maildrop':
        return translate(locale, 'xwhmMail.mailQueue.maildrop');
      case 'incoming':
        return translate(locale, 'xwhmMail.mailQueue.incoming');
      case 'active':
        return translate(locale, 'common.active');
      case 'deferred':
        return translate(locale, 'xwhmMail.common.deferred');
      case 'hold':
        return translate(locale, 'xwhmMail.mailQueue.hold');
    }
  };

  const actionLabel = (action: QueueAction): string => {
    switch (action) {
      case 'deliver':
        return translate(locale, 'xwhmMail.mailQueue.flushDeliverNow');
      case 'requeue':
        return translate(locale, 'xwhmMail.mailQueue.requeue');
      case 'hold':
        return translate(locale, 'xwhmMail.mailQueue.holdAction');
      case 'release':
        return translate(locale, 'xwhmMail.mailQueue.releaseHold');
      case 'delete':
        return translate(locale, 'xwhmMail.mailQueue.deleteQueue');
    }
  };

  const runQueueActions = async (action: QueueAction, rows: readonly MailQueueMessage[]) => {
    const actionable = rows.filter((r) => r.queue !== 'maildrop');
    if (actionable.length === 0) {
      pushToast({
        tone: 'warn',
        title: translate(locale, 'xwhmMail.mailQueue.noActionableMessagesSelected'),
        description: translate(locale, 'xwhmMail.mailQueue.messagesMaildropReadonlyUntilPostfix'),
      });
      setPendingAction(null);
      return;
    }

    if (!data?.revision) {
      pushToast({
        tone: 'bad',
        title: translate(locale, 'xwhmMail.mailQueue.missingQueueRevision'),
        description: translate(locale, 'xwhmMail.mailQueue.refreshQueueTryAgain'),
      });
      setPendingAction(null);
      return;
    }

    let currentRevision = data.revision;
    let succeeded = 0;
    let unknownCount = 0;
    let lastError: string | null = null;

    for (const row of actionable) {
      try {
        const res = await apiPost<QueueActionResponse>('/api/server/mail-queue/action', {
          action,
          queueId: row.queueId,
          queue: row.queue as MutableQueueBucket,
          expectedRevision: currentRevision,
        });
        currentRevision = res.revision;
        if (res.outcome === 'unknown' || res.verificationRequired) {
          unknownCount += 1;
        } else {
          succeeded += 1;
        }
      } catch (err) {
        const parsed = extractErrorMessage(err, locale);
        lastError = parsed.message;
        break;
      }
    }

    setPendingAction(null);

    if (lastError) {
      pushToast({
        tone: 'bad',
        title: translate(locale, 'xwhmMail.mailQueue.queueOperationStopped'),
        description: lastError,
      });
    } else if (unknownCount > 0) {
      pushToast({
        tone: 'warn',
        title: translate(locale, 'xwhmMail.mailQueue.queueActionVerificationRequired'),
        description: translate(locale, 'xwhmMail.mailQueue.succeededConfirmedUnknowncountRequireRefresh', { succeeded, unknownCount }),
      });
    } else {
      pushToast({
        tone: 'ok',
        title: translate(locale, 'xwhmMail.mailQueue.queueActionCompleted'),
        description: translate(locale, 'xwhmMail.mailQueue.processedSucceededMessageS', { succeeded: formatNumber(succeeded, locale) }),
      });
    }

    void loadQueue();
  };

  // Deleting a message, or sending one that was held, cannot be taken back: those ask first.
  const startAction = (action: QueueAction, rows: readonly MailQueueMessage[]) => {
    if (action === 'delete' || rows.some((r) => r.queue === 'hold')) setPendingAction({ action, rows });
    else void runQueueActions(action, rows);
  };

  const columns: DataTableColumn<MailQueueMessage>[] = [
    {
      id: 'queueId',
      header: translate(locale, 'xwhmMail.mailQueue.queueId'),
      sortValue: (r) => r.queueId,
      cell: (r) => <Bdi>{r.queueId}</Bdi>,
    },
    {
      id: 'queue',
      header: translate(locale, 'xwhmMail.mailQueue.queue'),
      sortValue: (r) => r.queue,
      cell: (r) => <StatusBadge tone={queueTone(r.queue)} label={queueLabel(r.queue)} />,
    },
    {
      id: 'sender',
      header: translate(locale, 'xwhmMail.common.sender'),
      sortValue: (r) => r.sender,
      cell: (r) => <Bdi>{r.sender || '<>'}</Bdi>,
    },
    {
      id: 'recipients',
      header: translate(locale, 'xwhmMail.common.recipients'),
      cell: (r) => {
        const first = r.recipients[0];
        const extra = r.recipientCount - 1;
        return (
          <div className="space-y-2">
            <div className="flex flex-wrap items-center gap-2">
              <Bdi>{first ? first.address : '-'}</Bdi>
              {extra > 0 ? (
                <StatusBadge tone="neutral" label={`+${formatNumber(extra, locale)}`} />
              ) : null}
            </div>
            {first?.delayReason ? (
              <span className="text-muted text-[12px]">{first.delayReason}</span>
            ) : null}
          </div>
        );
      },
    },
    {
      id: 'size',
      header: translate(locale, 'xwhmMail.common.size'),
      align: 'end',
      numeric: true,
      sortValue: (r) => r.sizeBytes,
      cell: (r) => formatBytes(r.sizeBytes, locale),
    },
    {
      id: 'arrival',
      header: translate(locale, 'xwhmMail.mailQueue.arrived'),
      sortValue: (r) => r.arrivalTime,
      cell: (r) => <DateCell>{formatTimestamp(r.arrivalTime, locale)}</DateCell>,
    },
    {
      id: 'actions',
      mobileRole: 'actions',
      header: t('common.actions'),
      align: 'end',
      cell: (r) => {
        const isMaildrop = r.queue === 'maildrop';
        return (
          <div className="flex flex-wrap items-center gap-2 justify-end">
            <Button size="sm" variant="ghost" onClick={() => setSelectedRow(r)}>
              {translate(locale, 'common.details')}
            </Button>
            {!isMaildrop ? (
              <ActionMenu
                label={translate(locale, 'xwhmMail.mailQueue.actionsQueueid', { queueId: r.queueId })}
                items={[
                  ...(r.queue === 'deferred'
                    ? [
                        {
                          id: 'deliver',
                          label: actionLabel('deliver'),
                          onSelect: () => startAction('deliver', [r]),
                        },
                      ]
                    : []),
                  {
                    id: 'requeue',
                    label: actionLabel('requeue'),
                    onSelect: () => startAction('requeue', [r]),
                  },
                  ...(r.queue !== 'hold'
                    ? [
                        {
                          id: 'hold',
                          label: actionLabel('hold'),
                          onSelect: () => startAction('hold', [r]),
                        },
                      ]
                    : [
                        {
                          id: 'release',
                          label: actionLabel('release'),
                          onSelect: () => startAction('release', [r]),
                        },
                      ]),
                  {
                    id: 'delete',
                    label: actionLabel('delete'),
                    destructive: true,
                    onSelect: () => startAction('delete', [r]),
                  },
                ]}
              />
            ) : null}
          </div>
        );
      },
    },
  ];

  const pageTitle = tPage(surface, page.id, page.name);
  const sectionTitle = tSection(surface, section.id, section.name);
  const flushableRows = filteredMessages.filter((m) => m.queue === 'deferred');

  return (
    <div className="space-y-6">
      <PageHeader
        title={pageTitle}
        subtitle={translate(locale, 'xwhmMail.mailQueue.inspectPostfixQueueBucketsFlush')}
        breadcrumbs={buildBreadcrumbs(surface, sectionTitle, pageTitle, page.route)}
        statusPill={
          data ? (
            <StatusBadge
              tone={data.state === 'read' ? 'ok' : 'warn'}
              label={
                data.state === 'read'
                  ? translate(locale, 'xwhmMail.mailQueue.messagescountQueued', { messagesCount: formatNumber(data.messages.length, locale) })
                  : translate(locale, 'xwhmMail.mailQueue.queueUnavailable')
              }
            />
          ) : undefined
        }
        primaryAction={{
          label: t('common.refresh'),
          icon: <RefreshCw className="size-4" />,
          onClick: () => void loadQueue(),
          disabled: loading,
        }}
        secondaryActions={
          flushableRows.length > 0
            ? [
                {
                  id: 'flush-deferred',
                  label: translate(locale, 'xwhmMail.mailQueue.flushDeferred'),
                  onSelect: () => startAction('deliver', flushableRows),
                },
              ]
            : undefined
        }
      />

      {error ? (
        <ErrorState
          title={translate(locale, 'xwhmMail.mailQueue.unableLoadMailQueue')}
          message={error}
          onRetry={() => void loadQueue()}
        />
      ) : loading && !data ? (
        <TableSkeleton rows={6} columns={6} />
      ) : data && data.state === 'unavailable' ? (
        <Card>
          <CardBody>
            <EmptyState
              title={translate(locale, 'xwhmMail.mailQueue.mailQueueUnavailable')}
              description={
                reasonLabel(locale, data.reason) ??
                translate(locale, 'xwhmMail.mailQueue.postfixQueueObservationCurrentlyUnavailable')
              }
              action={<LiveReadState state="unavailable" detail={formatTimestamp(data.observedAt, locale)} />}
            />
          </CardBody>
        </Card>
      ) : (
        <DataTable
          rows={filteredMessages}
          columns={columns}
          getRowId={(r) => r.queueId}
          getRowLabel={(r) => r.queueId}
          selectable
          searchable
          searchPlaceholder={translate(locale, 'xwhmMail.mailQueue.filterQueueIdSenderRecipient')}
          searchMatcher={(r, q) =>
            r.queueId.toLowerCase().includes(q) ||
            r.sender.toLowerCase().includes(q) ||
            r.recipients.some((rec) => rec.address.toLowerCase().includes(q))
          }
          toolbarExtra={
            <>
              <Select
                ariaLabel={translate(locale, 'xwhmMail.mailQueue.filterQueueBucket')}
                value={queueFilter}
                onValueChange={(val) => setQueueFilter(val as 'all' | QueueBucket)}
                options={[
                  {
                    value: 'all',
                    label: translate(locale, 'xwhmMail.mailQueue.allQueuesMessagescount', { messagesCount: formatNumber(data?.messages.length ?? 0, locale) }),
                  },
                  {
                    value: 'deferred',
                    label: translate(locale, 'xwhmMail.mailQueue.deferredDeferred', { deferred: formatNumber(data?.counts.deferred ?? 0, locale) }),
                  },
                  {
                    value: 'active',
                    label: translate(locale, 'xwhmMail.mailQueue.activeActive', { active: formatNumber(data?.counts.active ?? 0, locale) }),
                  },
                  {
                    value: 'hold',
                    label: translate(locale, 'xwhmMail.mailQueue.holdHold', { hold: formatNumber(data?.counts.hold ?? 0, locale) }),
                  },
                  {
                    value: 'incoming',
                    label: translate(locale, 'xwhmMail.mailQueue.incomingIncoming', { incoming: formatNumber(data?.counts.incoming ?? 0, locale) }),
                  },
                  {
                    value: 'maildrop',
                    label: translate(locale, 'xwhmMail.mailQueue.maildropMaildrop', { maildrop: formatNumber(data?.counts.maildrop ?? 0, locale) }),
                  },
                ]}
              />
              {data?.truncated && <CutNotice shown={data.messages.length} locale={locale} />}
            </>
          }
          bulkActions={[
            {
              id: 'deliver',
              label: translate(locale, 'xwhmMail.mailQueue.flushSelected'),
              onAction: (rows) => startAction('deliver', rows.filter((r) => r.queue === 'deferred')),
            },
            {
              id: 'requeue',
              label: translate(locale, 'xwhmMail.mailQueue.requeueSelected'),
              onAction: (rows) => startAction('requeue', rows),
            },
            {
              id: 'hold',
              label: translate(locale, 'xwhmMail.mailQueue.holdSelected'),
              onAction: (rows) => startAction('hold', rows.filter((r) => r.queue !== 'hold')),
            },
            {
              id: 'release',
              label: translate(locale, 'xwhmMail.mailQueue.releaseSelected'),
              onAction: (rows) => startAction('release', rows.filter((r) => r.queue === 'hold')),
            },
            {
              id: 'delete',
              label: translate(locale, 'xwhmMail.mailQueue.deleteSelected'),
              variant: 'danger',
              onAction: (rows) => startAction('delete', rows),
            },
          ]}
          emptyTitle={translate(locale, 'xwhmMail.mailQueue.queueEmpty')}
          emptyDescription={translate(locale, 'xwhmMail.mailQueue.noQueuedMessagesMatchedSelected')}
        />
      )}

      <Drawer
        open={selectedRow !== null}
        onOpenChange={(open) => {
          if (!open) setSelectedRow(null);
        }}
        title={selectedRow ? selectedRow.queueId : ''}
        description={
          selectedRow
            ? `${queueLabel(selectedRow.queue)} • ${formatTimestamp(selectedRow.arrivalTime, locale)}`
            : undefined
        }
      >
        {selectedRow ? (
          <div className="space-y-4">
            <div className="flex items-center justify-between gap-2">
              <span className="text-muted">{translate(locale, 'xwhmMail.common.sender')}</span>
              <Bdi>{selectedRow.sender || '<>'}</Bdi>
            </div>
            <div className="flex items-center justify-between gap-2">
              <span className="text-muted">{translate(locale, 'xwhmMail.mailQueue.messageSize')}</span>
              <span>{formatBytes(selectedRow.sizeBytes, locale)}</span>
            </div>
            <div className="flex items-center justify-between gap-2">
              <span className="text-muted">{translate(locale, 'xwhmMail.mailQueue.forcedExpire')}</span>
              <StatusBadge
                tone={selectedRow.forcedExpire ? 'warn' : 'neutral'}
                label={selectedRow.forcedExpire ? translate(locale, 'common.yes') : translate(locale, 'common.no')}
              />
            </div>

            <div className="space-y-2">
              <h3 className="text-[15px] font-semibold text-text">{translate(locale, 'xwhmMail.common.recipients')}</h3>
              {selectedRow.recipients.map((rec, idx) => (
                <div key={`${rec.address}-${idx}`} className="ds-card p-4 space-y-2">
                  <Bdi>{rec.address}</Bdi>
                  {rec.delayReason ? (
                    <p className="text-muted text-[12px]">{rec.delayReason}</p>
                  ) : null}
                </div>
              ))}
            </div>
          </div>
        ) : null}
      </Drawer>

      <ConfirmDialog
        reversible={false}
        open={pendingAction !== null}
        onOpenChange={(open) => {
          if (!open) setPendingAction(null);
        }}
        onConfirm={() => {
          if (pendingAction) {
            return runQueueActions(pendingAction.action, pendingAction.rows);
          }
          return undefined;
        }}
        destructive={pendingAction?.action === 'delete'}
        title={pendingAction ? actionLabel(pendingAction.action) : ''}
        description={
          pendingAction
            ? pendingAction.action === 'delete' ? translate(locale, 'xwhmMail.mailQueue.messagesDeletedNeverDeliveredCannot') : translate(locale, 'xwhmMail.mailQueue.heldMessagesGoOutOnce')
            : ''
        }
        targetLabel={pendingAction?.rows.map((r) => r.queueId).join(', ') ?? ''}
        confirmLabel={pendingAction ? actionLabel(pendingAction.action) : undefined}
      />
    </div>
  );
}
