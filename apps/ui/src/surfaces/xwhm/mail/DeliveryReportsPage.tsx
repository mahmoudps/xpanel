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
  useForm,
  useToast,
  type DataTableColumn,
  type RowAction,
} from '../../../components/index.ts';
import { Bdi, DateCell } from '../../../components/Bdi.tsx';
import { apiGet, apiPost } from '../../../lib/api-client.ts';
import { useLiveResource } from '../../../lib/live-resource.ts';
import { formatBytes, formatNumber } from '../../../lib/formatters.ts';
import { isEmail } from '../../../lib/form-rules.ts';
import { translate, useI18n } from '../../../lib/i18n.tsx';
import {
  CutNotice,
  buildBreadcrumbs,
  extractErrorMessage,
  formatTimestamp,
  type WorkspacePageProps,
} from './shared.tsx';
import { reasonLabel, stateLabel } from '../../../lib/state-labels.ts'
import './messages.ts'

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
  const traceForm = useForm();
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
    if (!traceForm.check()) return;
    const address = traceAddress.trim();
    setTracing(true);
    try {
      const res = await apiPost<MailTraceResponse>('/api/server/mail-reports/mail-trace', { address });
      setTraceResult(res);
    } catch (err) {
      pushToast({
        tone: 'bad',
        title: translate(locale, 'xwhmMail.deliveryReports.traceFailed'),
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
      header: translate(locale, 'xwhmMail.common.time'),
      sortValue: (r) => r.lastSeen,
      cell: (r) => <DateCell>{formatTimestamp(r.lastSeen, locale)}</DateCell>,
    },
    {
      id: 'sender',
      header: translate(locale, 'xwhmMail.common.sender'),
      sortValue: (r) => r.sender,
      cell: (r) => (
        <div className="flex min-w-0 flex-wrap items-baseline gap-x-2">
          <Bdi>{r.sender || '<>'}</Bdi>
          {r.saslUsername ? <Bdi className="text-muted text-[12px]">{r.saslUsername}</Bdi> : null}
        </div>
      ),
    },
    {
      id: 'recipients',
      header: translate(locale, 'xwhmMail.common.recipients'),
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
      header: translate(locale, 'common.status'),
      sortValue: (r) => r.status,
      cell: (r) => <StatusBadge tone={statusTone(r.status)} label={stateLabel(locale, r.status)} />,
    },
    {
      id: 'dsn',
      header: 'DSN',
      cell: (r) => <Bdi>{r.dsn ?? '-'}</Bdi>,
    },
  ];

  const rowActions: readonly RowAction<DeliveryMessage>[] = [
    {
      id: 'inspect',
      action: r => (
        <Button size="sm" variant="ghost" onClick={() => setSelectedMessage(r)}>
          {translate(locale, 'xwhmMail.common.inspect')}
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
                  ? translate(locale, 'xwhmMail.deliveryReports.matchedMatched', { matched: formatNumber(data.matched, locale) })
                  : translate(locale, 'xwhmMail.deliveryReports.logsUnavailable')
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
            label: translate(locale, 'xwhmMail.deliveryReports.deliveryLog'),
            content: error ? (
              <ErrorState
                title={translate(locale, 'xwhmMail.deliveryReports.unableReadDeliveryLogs')}
                message={error}
                onRetry={() => void loadDelivery()}
              />
            ) : loading && !data ? (
              <TableSkeleton rows={6} columns={6} />
            ) : data && data.state === 'unavailable' ? (
              <Card>
                <CardBody>
                  <EmptyState
                    title={translate(locale, 'xwhmMail.deliveryReports.deliveryLogTelemetryUnavailable')}
                    description={reasonLabel(locale, data.reason) ?? translate(locale, 'xwhmMail.deliveryReports.logObservationUnavailable')}
                    action={<LiveReadState state="unavailable" detail={formatTimestamp(data.observedAt, locale)} />}
                  />
                </CardBody>
              </Card>
            ) : (
              <div className="space-y-6">
                <DataTable
                  rows={data?.messages ?? []}
                  columns={columns}
                  rowActions={rowActions}
                  getRowId={(r) => r.queueId ?? `refused-${(data?.messages ?? []).indexOf(r)}`}
                  searchable
                  searchPlaceholder={translate(locale, 'xwhmMail.deliveryReports.filterTableRows')}
                  searchMatcher={(r, q) =>
                    (r.queueId?.toLowerCase().includes(q) ?? false) ||
                    r.sender.toLowerCase().includes(q) ||
                    r.recipients.some((rec) => rec.address.toLowerCase().includes(q))
                  }
                  toolbarExtra={
                    <>
                      <Select
                        ariaLabel={translate(locale, 'xwhmMail.common.timeWindow')}
                        className="w-44"
                        value={windowPreset}
                        onValueChange={(val) => setWindowPreset(val as '6h' | '24h' | '72h' | '7d')}
                        options={[
                          { value: '6h', label: translate(locale, 'xwhmMail.deliveryReports.6Hours') },
                          { value: '24h', label: translate(locale, 'xwhmMail.deliveryReports.24Hours') },
                          { value: '72h', label: translate(locale, 'xwhmMail.deliveryReports.72Hours') },
                          { value: '7d', label: translate(locale, 'xwhmMail.deliveryReports.7Days') },
                        ]}
                      />
                      <Select
                        ariaLabel={translate(locale, 'xwhmMail.deliveryReports.deliveryStatus')}
                        className="w-44"
                        value={statusFilter}
                        onValueChange={(val) => setStatusFilter(val as 'all' | DeliveryStatus)}
                        options={[
                          { value: 'all', label: translate(locale, 'xwhmMail.deliveryReports.allStatuses') },
                          { value: 'sent', label: translate(locale, 'xwhmMail.common.sent') },
                          { value: 'deferred', label: translate(locale, 'xwhmMail.common.deferred') },
                          { value: 'bounced', label: translate(locale, 'xwhmMail.deliveryReports.bounced') },
                          { value: 'rejected', label: translate(locale, 'xwhmMail.deliveryReports.rejected') },
                          { value: 'queued', label: translate(locale, 'xwhmMail.deliveryReports.queued') },
                        ]}
                      />
                      {data && data.omittedMessages > 0 && <CutNotice shown={data.messages.length} locale={locale} />}
                      {data?.lineLimitReached && <StatusBadge tone="warn" label={translate(locale, 'xwhmMail.shared.olderLogLinesNotRead')} />}
                    </>
                  }
                  emptyTitle={translate(locale, 'xwhmMail.deliveryReports.noMatchingDeliveryRecords')}
                  emptyDescription={translate(locale, 'xwhmMail.deliveryReports.adjustTimeWindowFiltersQuery')}
                />

                <Card>
                  <CardHeader title={translate(locale, 'xwhmMail.deliveryReports.serverLogQueryFilters')} />
                  <CardBody>
                    <div className="grid grid-cols-1 sm:grid-cols-2 gap-4">
                      <Field label={translate(locale, 'xwhmMail.deliveryReports.senderSubstring')}>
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
                      <Field label={translate(locale, 'xwhmMail.deliveryReports.recipientSubstring')}>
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
                        label={translate(locale, 'xwhmMail.deliveryReports.includeSuccessfulDeliveries')}
                      />
                    </div>
                  </CardBody>
                  <CardFooter>
                    <Button variant="secondary" onClick={() => void loadDelivery()} loading={loading}>
                      {translate(locale, 'xwhmMail.deliveryReports.runQuery')}
                    </Button>
                  </CardFooter>
                </Card>
              </div>
            ),
          },
          {
            value: 'trace',
            label: translate(locale, 'xwhmMail.deliveryReports.addressTrace'),
            content: (
              <div className="space-y-6">
                <Card form={traceForm}>
                  <CardHeader
                    title={translate(locale, 'xwhmMail.deliveryReports.mailDeliveryPathTrace')}
                    subtitle={translate(locale, 'xwhmMail.deliveryReports.testDnsMxDnssecSmtp')}
                  />
                  <CardBody>
                    <div className="flex flex-wrap items-end gap-4">
                      <Field
                        className="w-80"
                        label={translate(locale, 'xwhmMail.deliveryReports.destinationEmailAddress')}
                        required
                        problem={isEmail(traceAddress.trim()) ? null : t('forms.email')}
                      >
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
                        {translate(locale, 'xwhmMail.deliveryReports.traceRoute')}
                      </Button>
                    </div>
                  </CardBody>
                </Card>

                {traceResult ? (
                  <Card>
                    <CardHeader
                      title={<Bdi>{traceResult.address}</Bdi>}
                      subtitle={translate(locale, 'xwhmMail.deliveryReports.routeRouteObservedObservedat', { route: stateLabel(locale, traceResult.route), observedAt: formatTimestamp(traceResult.observedAt, locale) })}
                      actions={
                        <StatusBadge
                          tone={traceResult.deliverable ? 'ok' : 'bad'}
                          label={
                            traceResult.deliverable
                              ? translate(locale, 'xwhmMail.deliveryReports.deliverable')
                              : translate(locale, 'xwhmMail.deliveryReports.blocked')
                          }
                        />
                      }
                    />
                    <CardBody>
                      <div className="space-y-2">
                        {traceResult.steps.map((step, idx) => (
                          <div key={`${step.step}-${idx}`} className="flex items-center justify-between gap-2">
                            <div className="flex min-w-0 flex-wrap items-baseline gap-x-2">
                              <span>{stateLabel(locale, step.step)}</span>
                              {step.reason ? (
                                <span className="text-muted text-[12px]">{reasonLabel(locale, step.reason)}</span>
                              ) : null}
                            </div>
                            <StatusBadge
                              className="shrink-0"
                              tone={step.state === 'passed' ? 'ok' : 'bad'}
                              label={
                                step.state === 'passed'
                                  ? translate(locale, 'xwhmMail.deliveryReports.passed')
                                  : translate(locale, 'common.failed')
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
        title={selectedMessage ? selectedMessage.queueId ?? translate(locale, 'xwhmMail.deliveryReports.refusedBeforeQueueing') : ''}
        description={selectedMessage ? formatTimestamp(selectedMessage.lastSeen, locale) : undefined}
      >
        {selectedMessage ? (
          <div className="space-y-4">
            <div className="flex items-center justify-between gap-2">
              <span className="text-muted">{translate(locale, 'xwhmMail.common.sender')}</span>
              <Bdi>{selectedMessage.sender || '<>'}</Bdi>
            </div>
            <div className="flex items-center justify-between gap-2">
              <span className="text-muted">{translate(locale, 'xwhmMail.common.size')}</span>
              <span>
                {selectedMessage.size !== null ? formatBytes(selectedMessage.size, locale) : '-'}
              </span>
            </div>
            {selectedMessage.client ? (
              <div className="flex items-center justify-between gap-2">
                <span className="text-muted">{translate(locale, 'xwhmMail.deliveryReports.client')}</span>
                <Bdi>{selectedMessage.client}</Bdi>
              </div>
            ) : null}

            <div className="space-y-2">
              <h3 className="text-[15px] font-semibold text-text">{translate(locale, 'xwhmMail.common.recipients')}</h3>
              {selectedMessage.recipients.map((rec, idx) => (
                <div key={`${rec.address}-${idx}`} className="ds-card p-4 space-y-2">
                  <div className="flex items-center justify-between gap-2">
                    <Bdi>{rec.address}</Bdi>
                    <StatusBadge className="shrink-0" tone={statusTone(rec.status)} label={stateLabel(locale, rec.status)} />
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
              <h3 className="text-[15px] font-semibold text-text">{translate(locale, 'xwhmMail.deliveryReports.timelineEvents')}</h3>
              {selectedMessage.events.map((ev, idx) => (
                <div key={`${ev.at}-${idx}`} className="ds-card p-4 space-y-2">
                  <div className="flex items-center justify-between gap-2">
                    <span className="text-muted text-[12px]">{formatTimestamp(ev.at, locale)}</span>
                    <StatusBadge className="shrink-0" tone="neutral" label={`${ev.source}:${ev.kind}`} />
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
