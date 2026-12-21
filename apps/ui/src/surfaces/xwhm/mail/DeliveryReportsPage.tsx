import { RefreshCw } from 'lucide-react';
import { useState } from 'react';
import {
  Button,
  Card,
  CardBody,
  CardFooter,
  CardHeader,
  DataTable,
  Drawer,
  EmptyState,
  ErrorState,
  Field,
  Input,
  LiveReadState,
  PageHeader,
  Select,
  StatusBadge,
  Switch,
  TableSkeleton,
  Tabs,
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
import { stateLabel } from '../../../lib/state-labels.ts'

type DeliveryStatus = 'sent' | 'deferred' | 'bounced' | 'expired' | 'rejected' | 'queued';

interface DeliveryRecipient {
  address: string;
  status: DeliveryStatus;
  dsn: string | null;
  relay: string | null;
  response: string | null;
  at: string;
  attempts: number;
}

interface DeliveryEvent {
  at: string;
  source: string;
  kind: string;
  text: string;
}

interface DeliveryMessage {
  /** Null for a message refused before it was queued (NOQUEUE). */
  queueId: string | null;
  firstSeen: string;
  lastSeen: string;
  sender: string;
  size: number | null;
  recipientCount: number | null;
  messageId: string | null;
  client: string | null;
  saslUsername: string | null;
  status: DeliveryStatus;
  dsn: string | null;
  spamScore: number | null;
  recipients: DeliveryRecipient[];
  events: DeliveryEvent[];
}

interface DeliveryLogResponse {
  state: 'read' | 'unavailable';
  observedAt: string;
  window: { since: string; until: string };
  lineLimitReached: boolean;
  reason?: string;
  matched: number;
  messages: DeliveryMessage[];
  omittedMessages: number;
}

interface MailTraceResponse {
  address: string;
  route: string;
  deliverable: boolean;
  failedStep: string | null;
  dnssec: string;
  hosts: Array<{
    host: string;
    priority: number;
    addresses: string[];
    connected: boolean;
  }>;
  relayHost: string | null;
  destination: string | null;
  steps: Array<{
    step: string;
    state: 'passed' | 'failed';
    reason: string | null;
  }>;
  observedAt: string;
}

export function DeliveryReportsPage({ surface, section, page }: WorkspacePageProps) {
  const { locale, t, tPage, tSection } = useI18n();
  const { pushToast } = useToast();

  const [activeTab, setActiveTab] = useState('delivery');
  const [windowPreset, setWindowPreset] = useState<'6h' | '24h' | '72h' | '7d'>('24h');
  const [statusFilter, setStatusFilter] = useState<'all' | DeliveryStatus>('all');
  const [showDeliveries, setShowDeliveries] = useState(true);
  const [senderFilter, setSenderFilter] = useState('');
  const [recipientFilter, setRecipientFilter] = useState('');
  const [selectedMessage, setSelectedMessage] = useState<DeliveryMessage | null>(null);

  const [traceAddress, setTraceAddress] = useState('');
  const [tracing, setTracing] = useState(false);
  const [traceResult, setTraceResult] = useState<MailTraceResponse | null>(null);

  const delivery = useLiveResource(
    (signal) => {
      const hours =
        windowPreset === '6h' ? 6 : windowPreset === '24h' ? 24 : windowPreset === '72h' ? 72 : 168;
      const now = Date.now();
      const since = new Date(now - hours * 3600 * 1000).toISOString().replace(/\.\d{3}Z$/, 'Z');
      const until = new Date(now).toISOString().replace(/\.\d{3}Z$/, 'Z');

      const params = new URLSearchParams({
        since,
        until,
        show_deliveries: showDeliveries ? '1' : '0',
      });
      if (statusFilter !== 'all') params.set('status', statusFilter);
      if (senderFilter.trim()) params.set('sender', senderFilter.trim());
      if (recipientFilter.trim()) params.set('recipient', recipientFilter.trim());

      return apiGet<DeliveryLogResponse>(`/api/server/mail-log/delivery?${params.toString()}`, { signal });
    },
    { deps: [recipientFilter, senderFilter, showDeliveries, statusFilter, windowPreset] },
  );
  const { data, loading, reload: loadDelivery } = delivery;
  const error = delivery.error ? extractErrorMessage(delivery.error, locale).message : null;

  const handleTrace = async () => {
    const address = traceAddress.trim();
    if (!address.includes('@')) {
      pushToast({
        tone: 'bad',
        title: bi(locale, 'Enter a full email address', 'أدخل عنوان بريد إلكتروني كاملاً'),
      });
      return;
    }
    setTracing(true);
    try {
      const res = await apiPost<MailTraceResponse>('/api/server/mail-reports/mail-trace', { address });
      setTraceResult(res);
    } catch (err) {
      pushToast({
        tone: 'bad',
        title: bi(locale, 'Trace failed', 'فشل تتبع المسار'),
        description: extractErrorMessage(err, locale).message,
      });
    } finally {
      setTracing(false);
    }
  };

  const statusTone = (status: DeliveryStatus): 'ok' | 'warn' | 'bad' | 'info' | 'neutral' => {
    if (status === 'sent') return 'ok';
    if (status === 'deferred' || status === 'queued') return 'warn';
    if (status === 'bounced' || status === 'expired' || status === 'rejected') return 'bad';
    return 'neutral';
  };

  const columns: DataTableColumn<DeliveryMessage>[] = [
    {
      id: 'lastSeen',
      header: bi(locale, 'Time', 'الوقت'),
      sortValue: (r) => r.lastSeen,
      cell: (r) => formatTimestamp(r.lastSeen, locale),
    },
    {
      id: 'sender',
      header: bi(locale, 'Sender', 'المرسل'),
      sortValue: (r) => r.sender,
      cell: (r) => (
        <div className="space-y-2">
          <Bdi>{r.sender || '<>'}</Bdi>
          {r.saslUsername ? <Bdi className="text-muted text-[12px]">{r.saslUsername}</Bdi> : null}
        </div>
      ),
    },
    {
      id: 'recipients',
      header: bi(locale, 'Recipients', 'المستلمون'),
      cell: (r) => {
        const first = r.recipients[0];
        const extra = (r.recipientCount ?? r.recipients.length) - 1;
        return (
          <div className="flex flex-wrap items-center gap-2">
            <Bdi>{first ? first.address : '-'}</Bdi>
            {extra > 0 ? <StatusBadge tone="neutral" label={`+${formatNumber(extra, locale)}`} /> : null}
          </div>
        );
      },
    },
    {
      id: 'status',
      header: bi(locale, 'Status', 'الحالة'),
      sortValue: (r) => r.status,
      cell: (r) => <StatusBadge tone={statusTone(r.status)} label={stateLabel(locale, r.status)} />,
    },
    {
      id: 'dsn',
      header: 'DSN',
      cell: (r) => <Bdi>{r.dsn ?? '-'}</Bdi>,
    },
    {
      id: 'actions',
      header: t('common.actions'),
      align: 'end',
      cell: (r) => (
        <Button size="sm" variant="ghost" onClick={() => setSelectedMessage(r)}>
          {bi(locale, 'Inspect', 'معاينة')}
        </Button>
      ),
    },
  ];

  const pageTitle = tPage(surface, page.id, page.name);
  const sectionTitle = tSection(surface, section.id, section.name);

  return (
    <div className="space-y-6">
      <PageHeader
        title={pageTitle}
        breadcrumbs={buildBreadcrumbs(surface, sectionTitle, pageTitle, page.route)}
        statusPill={
          data ? (
            <StatusBadge
              tone={data.state === 'read' ? 'ok' : 'warn'}
              label={
                data.state === 'read'
                  ? bi(
                      locale,
                      `${formatNumber(data.matched, locale)} matched`,
                      `${formatNumber(data.matched, locale)} مطابق`,
                    )
                  : bi(locale, 'Logs unavailable', 'السجلات غير متاحة')
              }
            />
          ) : undefined
        }
        primaryAction={{
          label: t('common.refresh'),
          icon: <RefreshCw className="size-4" />,
          onClick: () => void loadDelivery(),
          disabled: loading,
        }}
      />

      <Tabs
        value={activeTab}
        onValueChange={setActiveTab}
        items={[
          {
            value: 'delivery',
            label: bi(locale, 'Delivery log', 'سجل التسليم'),
            content: error ? (
              <ErrorState
                title={bi(locale, 'Unable to read delivery logs', 'تعذر قراءة سجلات التسليم')}
                message={error}
                onRetry={() => void loadDelivery()}
              />
            ) : loading && !data ? (
              <TableSkeleton rows={6} columns={6} />
            ) : data && data.state === 'unavailable' ? (
              <Card>
                <CardBody>
                  <EmptyState
                    title={bi(locale, 'Delivery log telemetry unavailable', 'سجل التسليم غير متاح')}
                    description={data.reason ?? bi(locale, 'Log observation unavailable.', 'مراقبة السجل غير متاحة.')}
                    action={<LiveReadState state="unavailable" detail={formatTimestamp(data.observedAt, locale)} />}
                  />
                </CardBody>
              </Card>
            ) : (
              <div className="space-y-4">
                <DataTable
                  rows={data?.messages ?? []}
                  columns={columns}
                  getRowId={(r) => r.queueId ?? `refused-${(data?.messages ?? []).indexOf(r)}`}
                  searchable
                  searchPlaceholder={bi(locale, 'Filter table rows', 'تصفية صفوف الجدول')}
                  searchMatcher={(r, q) =>
                    (r.queueId?.toLowerCase().includes(q) ?? false) ||
                    r.sender.toLowerCase().includes(q) ||
                    r.recipients.some((rec) => rec.address.toLowerCase().includes(q))
                  }
                  toolbarExtra={
                    <div className="flex flex-wrap items-center gap-2">
                      <div className="w-44">
                        <Select
                          ariaLabel={bi(locale, 'Time window', 'النطاق الزمني')}
                          value={windowPreset}
                          onValueChange={(val) => setWindowPreset(val as '6h' | '24h' | '72h' | '7d')}
                          options={[
                            { value: '6h', label: bi(locale, '6 hours', '6 ساعات') },
                            { value: '24h', label: bi(locale, '24 hours', '24 ساعة') },
                            { value: '72h', label: bi(locale, '72 hours', '72 ساعة') },
                            { value: '7d', label: bi(locale, '7 days', '7 أيام') },
                          ]}
                        />
                      </div>
                      <div className="w-44">
                        <Select
                          ariaLabel={bi(locale, 'Delivery status', 'حالة التسليم')}
                          value={statusFilter}
                          onValueChange={(val) => setStatusFilter(val as 'all' | DeliveryStatus)}
                          options={[
                            { value: 'all', label: bi(locale, 'All statuses', 'كل الحالات') },
                            { value: 'sent', label: bi(locale, 'Sent', 'مرسل') },
                            { value: 'deferred', label: bi(locale, 'Deferred', 'مؤجل') },
                            { value: 'bounced', label: bi(locale, 'Bounced', 'مرتد') },
                            { value: 'rejected', label: bi(locale, 'Rejected', 'مرفوض') },
                            { value: 'queued', label: bi(locale, 'Queued', 'في الطابور') },
                          ]}
                        />
                      </div>
                    </div>
                  }
                  emptyTitle={bi(locale, 'No matching delivery records', 'لا توجد سجلات تسليم مطابقة')}
                  emptyDescription={bi(
                    locale,
                    'Adjust the time window or filters to query another interval.',
                    'عدّل النطاق الزمني أو عوامل التصفية للاستعلام عن فترة أخرى.',
                  )}
                />

                <Card>
                  <CardHeader title={bi(locale, 'Server log query filters', 'مرشحات استعلام السجل')} />
                  <CardBody>
                    <div className="grid grid-cols-1 sm:grid-cols-2 gap-4">
                      <Field label={bi(locale, 'Sender substring', 'جزء من عنوان المرسل')}>
                        {({ id, describedBy }) => (
                          <Input
                            id={id}
                            aria-describedby={describedBy}
                            technicalLtr
                            value={senderFilter}
                            onChange={(e) => setSenderFilter(e.target.value)}
                            placeholder="user@domain.tld"
                          />
                        )}
                      </Field>
                      <Field label={bi(locale, 'Recipient substring', 'جزء من عنوان المستلم')}>
                        {({ id, describedBy }) => (
                          <Input
                            id={id}
                            aria-describedby={describedBy}
                            technicalLtr
                            value={recipientFilter}
                            onChange={(e) => setRecipientFilter(e.target.value)}
                            placeholder="recipient@domain.tld"
                          />
                        )}
                      </Field>
                      <Switch
                        checked={showDeliveries}
                        onCheckedChange={setShowDeliveries}
                        label={bi(locale, 'Include successful deliveries', 'تضمين عمليات التسليم الناجحة')}
                      />
                    </div>
                  </CardBody>
                  <CardFooter>
                    <Button variant="secondary" onClick={() => void loadDelivery()} loading={loading}>
                      {bi(locale, 'Run query', 'تنفيذ الاستعلام')}
                    </Button>
                  </CardFooter>
                </Card>
              </div>
            ),
          },
          {
            value: 'trace',
            label: bi(locale, 'Address trace', 'تتبع المسار'),
            content: (
              <div className="space-y-4">
                <Card>
                  <CardHeader
                    title={bi(locale, 'Mail delivery path trace', 'تتبع مسار تسليم البريد')}
                    subtitle={bi(
                      locale,
                      'Test DNS, MX, DNSSEC, and SMTP reachability for a destination address.',
                      'اختبر DNS وMX وDNSSEC وإمكانية الوصول عبر SMTP لعنوان الوجهة.',
                    )}
                  />
                  <CardBody>
                    <div className="flex flex-wrap items-center gap-2">
                      <Field label={bi(locale, 'Destination email address', 'عنوان البريد الوجهة')}>
                        {({ id, describedBy }) => (
                          <Input
                            id={id}
                            aria-describedby={describedBy}
                            technicalLtr
                            value={traceAddress}
                            onChange={(e) => setTraceAddress(e.target.value)}
                            placeholder="recipient@example.com"
                          />
                        )}
                      </Field>
                      <Button variant="primary" loading={tracing} onClick={() => void handleTrace()}>
                        {bi(locale, 'Trace route', 'تتبع المسار')}
                      </Button>
                    </div>
                  </CardBody>
                </Card>

                {traceResult ? (
                  <Card>
                    <CardHeader
                      title={<Bdi>{traceResult.address}</Bdi>}
                      subtitle={bi(
                        locale,
                        `Route: ${traceResult.route} • Observed ${formatTimestamp(traceResult.observedAt, locale)}`,
                        `المسار: ${traceResult.route} • رُصد ${formatTimestamp(traceResult.observedAt, locale)}`,
                      )}
                      actions={
                        <StatusBadge
                          tone={traceResult.deliverable ? 'ok' : 'bad'}
                          label={
                            traceResult.deliverable
                              ? bi(locale, 'Deliverable', 'قابل للتسليم')
                              : bi(locale, 'Blocked', 'متعذر')
                          }
                        />
                      }
                    />
                    <CardBody>
                      <div className="space-y-2">
                        {traceResult.steps.map((step, idx) => (
                          <div key={`${step.step}-${idx}`} className="flex items-center justify-between gap-2">
                            <div className="space-y-2">
                              <Bdi>{step.step}</Bdi>
                              {step.reason ? (
                                <span className="text-muted text-[12px]">{step.reason}</span>
                              ) : null}
                            </div>
                            <StatusBadge
                              tone={step.state === 'passed' ? 'ok' : 'bad'}
                              label={
                                step.state === 'passed'
                                  ? bi(locale, 'Passed', 'ناجح')
                                  : bi(locale, 'Failed', 'فشل')
                              }
                            />
                          </div>
                        ))}
                      </div>
                    </CardBody>
                  </Card>
                ) : null}
              </div>
            ),
          },
        ]}
      />

      <Drawer
        open={selectedMessage !== null}
        onOpenChange={(open) => {
          if (!open) setSelectedMessage(null);
        }}
        title={selectedMessage ? selectedMessage.queueId ?? bi(locale, 'Refused before queueing', 'رُفضت قبل دخول الطابور') : ''}
        description={selectedMessage ? formatTimestamp(selectedMessage.lastSeen, locale) : undefined}
      >
        {selectedMessage ? (
          <div className="space-y-4">
            <div className="flex items-center justify-between gap-2">
              <span className="text-muted">{bi(locale, 'Sender', 'المرسل')}</span>
              <Bdi>{selectedMessage.sender || '<>'}</Bdi>
            </div>
            <div className="flex items-center justify-between gap-2">
              <span className="text-muted">{bi(locale, 'Size', 'الحجم')}</span>
              <span>
                {selectedMessage.size !== null ? formatBytes(selectedMessage.size, locale) : '-'}
              </span>
            </div>
            {selectedMessage.client ? (
              <div className="flex items-center justify-between gap-2">
                <span className="text-muted">{bi(locale, 'Client', 'العميل')}</span>
                <Bdi>{selectedMessage.client}</Bdi>
              </div>
            ) : null}

            <div className="space-y-2">
              <h3 className="text-[15px] font-semibold text-text">{bi(locale, 'Recipients', 'المستلمون')}</h3>
              {selectedMessage.recipients.map((rec, idx) => (
                <div key={`${rec.address}-${idx}`} className="ds-card p-4 space-y-2">
                  <div className="flex items-center justify-between gap-2">
                    <Bdi>{rec.address}</Bdi>
                    <StatusBadge tone={statusTone(rec.status)} label={stateLabel(locale, rec.status)} />
                  </div>
                  {rec.relay ? (
                    <span className="text-muted text-[12px]">
                      <Bdi>{rec.relay}</Bdi>
                    </span>
                  ) : null}
                  {rec.response ? <p className="text-muted text-[12px]">{rec.response}</p> : null}
                </div>
              ))}
            </div>

            <div className="space-y-2">
              <h3 className="text-[15px] font-semibold text-text">{bi(locale, 'Timeline events', 'الخط الزمني للأحداث')}</h3>
              {selectedMessage.events.map((ev, idx) => (
                <div key={`${ev.at}-${idx}`} className="ds-card p-4 space-y-2">
                  <div className="flex items-center justify-between gap-2">
                    <span className="text-muted text-[12px]">{formatTimestamp(ev.at, locale)}</span>
                    <StatusBadge tone="neutral" label={`${ev.source}:${ev.kind}`} />
                  </div>
                  <p className="text-[12px]">{ev.text}</p>
                </div>
              ))}
            </div>
          </div>
        ) : null}
      </Drawer>
    </div>
  );
}
