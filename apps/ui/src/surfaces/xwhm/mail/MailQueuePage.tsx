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
import { Bdi } from '../../../components/Bdi.tsx';
import { apiGet, apiPost } from '../../../lib/api-client.ts';
import { useLiveResource } from '../../../lib/live-resource.ts';
import { formatBytes, formatNumber } from '../../../lib/formatters.ts';
import { useI18n } from '../../../lib/i18n.tsx';
import {
  bi,
  buildBreadcrumbs,
  extractErrorMessage,
  formatTimestamp,
  type WorkspacePageProps,
} from './shared.tsx';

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
        return bi(locale, 'Maildrop', 'مُسقط');
      case 'incoming':
        return bi(locale, 'Incoming', 'وارد');
      case 'active':
        return bi(locale, 'Active', 'نشط');
      case 'deferred':
        return bi(locale, 'Deferred', 'مؤجل');
      case 'hold':
        return bi(locale, 'Hold', 'موقوف');
    }
  };

  const actionLabel = (action: QueueAction): string => {
    switch (action) {
      case 'deliver':
        return bi(locale, 'Flush / deliver now', 'إرسال فوري');
      case 'requeue':
        return bi(locale, 'Requeue', 'إعادة جدولة');
      case 'hold':
        return bi(locale, 'Hold', 'تعليق');
      case 'release':
        return bi(locale, 'Release hold', 'فك التعليق');
      case 'delete':
        return bi(locale, 'Delete from queue', 'حذف من الطابور');
    }
  };

  const runQueueActions = async (action: QueueAction, rows: readonly MailQueueMessage[]) => {
    const actionable = rows.filter((r) => r.queue !== 'maildrop');
    if (actionable.length === 0) {
      pushToast({
        tone: 'warn',
        title: bi(locale, 'No actionable messages selected', 'لا توجد رسائل قابلة للتنفيذ'),
        description: bi(
          locale,
          'Messages in maildrop are read-only until Postfix picks them up.',
          'الرسائل في طابور maildrop للقراءة فقط حتى يستلمها Postfix.',
        ),
      });
      setPendingAction(null);
      return;
    }

    if (!data?.revision) {
      pushToast({
        tone: 'bad',
        title: bi(locale, 'Missing queue revision', 'مراجعة الطابور مفقودة'),
        description: bi(locale, 'Refresh the queue and try again.', 'حدّث الطابور وحاول مجدداً.'),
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
        title: bi(locale, 'Queue operation stopped', 'توقفت عملية الطابور'),
        description: lastError,
      });
    } else if (unknownCount > 0) {
      pushToast({
        tone: 'warn',
        title: bi(locale, 'Queue action verification required', 'يتطلب التحقق من إجراء الطابور'),
        description: bi(
          locale,
          `${succeeded} confirmed, ${unknownCount} require refresh verification.`,
          `تم تأكيد ${succeeded}، ويتطلب ${unknownCount} تحديث التحقق.`,
        ),
      });
    } else {
      pushToast({
        tone: 'ok',
        title: bi(locale, 'Queue action completed', 'اكتمل إجراء الطابور'),
        description: bi(
          locale,
          `Processed ${formatNumber(succeeded, locale)} message(s).`,
          `تمت معالجة ${formatNumber(succeeded, locale)} رسالة.`,
        ),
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
      header: bi(locale, 'Queue ID', 'معرف الطابور'),
      sortValue: (r) => r.queueId,
      cell: (r) => <Bdi>{r.queueId}</Bdi>,
    },
    {
      id: 'queue',
      header: bi(locale, 'Queue', 'الطابور'),
      sortValue: (r) => r.queue,
      cell: (r) => <StatusBadge tone={queueTone(r.queue)} label={queueLabel(r.queue)} />,
    },
    {
      id: 'sender',
      header: bi(locale, 'Sender', 'المرسل'),
      sortValue: (r) => r.sender,
      cell: (r) => <Bdi>{r.sender || '<>'}</Bdi>,
    },
    {
      id: 'recipients',
      header: bi(locale, 'Recipients', 'المستلمون'),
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
      header: bi(locale, 'Size', 'الحجم'),
      align: 'end',
      numeric: true,
      sortValue: (r) => r.sizeBytes,
      cell: (r) => formatBytes(r.sizeBytes, locale),
    },
    {
      id: 'arrival',
      header: bi(locale, 'Arrived', 'وقت الوصول'),
      sortValue: (r) => r.arrivalTime,
      cell: (r) => formatTimestamp(r.arrivalTime, locale),
    },
    {
      id: 'actions',
      header: t('common.actions'),
      align: 'end',
      cell: (r) => {
        const isMaildrop = r.queue === 'maildrop';
        return (
          <div className="flex flex-wrap items-center gap-2 justify-end">
            <Button size="sm" variant="ghost" onClick={() => setSelectedRow(r)}>
              {bi(locale, 'Details', 'التفاصيل')}
            </Button>
            {!isMaildrop ? (
              <ActionMenu
                label={bi(locale, `Actions for ${r.queueId}`, `إجراءات ${r.queueId}`)}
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
        subtitle={bi(
          locale,
          'Inspect Postfix queue buckets and flush, requeue, hold, release, or delete messages.',
          'فحص طوابير Postfix وتنفيذ الإرسال الفوري وإعادة الجدولة والتعليق والفك والحذف.',
        )}
        breadcrumbs={buildBreadcrumbs(surface, sectionTitle, pageTitle, page.route)}
        statusPill={
          data ? (
            <StatusBadge
              tone={data.state === 'read' ? 'ok' : 'warn'}
              label={
                data.state === 'read'
                  ? bi(
                      locale,
                      `${formatNumber(data.messages.length, locale)} queued`,
                      `${formatNumber(data.messages.length, locale)} في الطابور`,
                    )
                  : bi(locale, 'Queue unavailable', 'الطابور غير متاح')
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
                  label: bi(locale, 'Flush deferred', 'إرسال المؤجل'),
                  onSelect: () => startAction('deliver', flushableRows),
                },
              ]
            : undefined
        }
      />

      {error ? (
        <ErrorState
          title={bi(locale, 'Unable to load mail queue', 'تعذر تحميل طابور البريد')}
          message={error}
          onRetry={() => void loadQueue()}
        />
      ) : loading && !data ? (
        <TableSkeleton rows={6} columns={6} />
      ) : data && data.state === 'unavailable' ? (
        <Card>
          <CardBody>
            <EmptyState
              title={bi(locale, 'Mail queue unavailable', 'طابور البريد غير متاح')}
              description={
                data.reason ??
                bi(locale, 'Postfix queue observation is currently unavailable.', 'قراءة طابور Postfix غير متاحة حالياً.')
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
          searchPlaceholder={bi(locale, 'Filter by queue ID, sender, or recipient', 'تصفية بمعرف الطابور أو المرسل أو المستلم')}
          searchMatcher={(r, q) =>
            r.queueId.toLowerCase().includes(q) ||
            r.sender.toLowerCase().includes(q) ||
            r.recipients.some((rec) => rec.address.toLowerCase().includes(q))
          }
          toolbarExtra={
            <Select
              ariaLabel={bi(locale, 'Filter by queue bucket', 'تصفية حسب حالة الطابور')}
              value={queueFilter}
              onValueChange={(val) => setQueueFilter(val as 'all' | QueueBucket)}
              options={[
                {
                  value: 'all',
                  label: bi(
                    locale,
                    `All queues (${formatNumber(data?.messages.length ?? 0, locale)})`,
                    `كل الطوابير (${formatNumber(data?.messages.length ?? 0, locale)})`,
                  ),
                },
                {
                  value: 'deferred',
                  label: bi(
                    locale,
                    `Deferred (${formatNumber(data?.counts.deferred ?? 0, locale)})`,
                    `المؤجل (${formatNumber(data?.counts.deferred ?? 0, locale)})`,
                  ),
                },
                {
                  value: 'active',
                  label: bi(
                    locale,
                    `Active (${formatNumber(data?.counts.active ?? 0, locale)})`,
                    `النشط (${formatNumber(data?.counts.active ?? 0, locale)})`,
                  ),
                },
                {
                  value: 'hold',
                  label: bi(
                    locale,
                    `Hold (${formatNumber(data?.counts.hold ?? 0, locale)})`,
                    `الموقوف (${formatNumber(data?.counts.hold ?? 0, locale)})`,
                  ),
                },
                {
                  value: 'incoming',
                  label: bi(
                    locale,
                    `Incoming (${formatNumber(data?.counts.incoming ?? 0, locale)})`,
                    `الوارد (${formatNumber(data?.counts.incoming ?? 0, locale)})`,
                  ),
                },
                {
                  value: 'maildrop',
                  label: bi(
                    locale,
                    `Maildrop (${formatNumber(data?.counts.maildrop ?? 0, locale)})`,
                    `المُسقط (${formatNumber(data?.counts.maildrop ?? 0, locale)})`,
                  ),
                },
              ]}
            />
          }
          bulkActions={[
            {
              id: 'deliver',
              label: bi(locale, 'Flush selected', 'إرسال المحدد'),
              onAction: (rows) => startAction('deliver', rows.filter((r) => r.queue === 'deferred')),
            },
            {
              id: 'requeue',
              label: bi(locale, 'Requeue selected', 'إعادة جدولة المحدد'),
              onAction: (rows) => startAction('requeue', rows),
            },
            {
              id: 'hold',
              label: bi(locale, 'Hold selected', 'تعليق المحدد'),
              onAction: (rows) => startAction('hold', rows.filter((r) => r.queue !== 'hold')),
            },
            {
              id: 'release',
              label: bi(locale, 'Release selected', 'فك تعليق المحدد'),
              onAction: (rows) => startAction('release', rows.filter((r) => r.queue === 'hold')),
            },
            {
              id: 'delete',
              label: bi(locale, 'Delete selected', 'حذف المحدد'),
              variant: 'danger',
              onAction: (rows) => startAction('delete', rows),
            },
          ]}
          emptyTitle={bi(locale, 'Queue is empty', 'طابور البريد فارغ')}
          emptyDescription={bi(
            locale,
            'No queued messages matched the selected bucket.',
            'لا توجد رسائل في الطابور تطابق التصفية المحددة.',
          )}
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
              <span className="text-muted">{bi(locale, 'Sender', 'المرسل')}</span>
              <Bdi>{selectedRow.sender || '<>'}</Bdi>
            </div>
            <div className="flex items-center justify-between gap-2">
              <span className="text-muted">{bi(locale, 'Message size', 'حجم الرسالة')}</span>
              <span>{formatBytes(selectedRow.sizeBytes, locale)}</span>
            </div>
            <div className="flex items-center justify-between gap-2">
              <span className="text-muted">{bi(locale, 'Forced expire', 'انتهاء قسري')}</span>
              <StatusBadge
                tone={selectedRow.forcedExpire ? 'warn' : 'neutral'}
                label={selectedRow.forcedExpire ? bi(locale, 'Yes', 'نعم') : bi(locale, 'No', 'لا')}
              />
            </div>

            <div className="space-y-2">
              <h3 className="text-[15px] font-semibold text-text">{bi(locale, 'Recipients', 'المستلمون')}</h3>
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
            ? bi(
                locale,
                pendingAction.action === 'delete'
                  ? 'These messages are deleted and never delivered. This cannot be undone.'
                  : 'Held messages go out at once and cannot be called back.',
                pendingAction.action === 'delete'
                  ? 'تُحذف هذه الرسائل ولن تُسلَّم أبدًا. لا يمكن التراجع.'
                  : 'تُرسل الرسائل المعلقة فورًا ولا يمكن استرجاعها.',
              )
            : ''
        }
        targetLabel={pendingAction?.rows.map((r) => r.queueId).join(', ')}
        confirmLabel={pendingAction ? actionLabel(pendingAction.action) : undefined}
      />
    </div>
  );
}
