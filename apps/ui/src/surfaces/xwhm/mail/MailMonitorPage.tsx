import { RefreshCw } from 'lucide-react';
import { useMemo, useState } from 'react';
import {
  Button,
  Card,
  CardBody,
  CardFooter,
  CardHeader,
  Columns,
  DataTable,
  EmptyState,
  ErrorState,
  Field,
  Input,
  LiveFormNotice,
  LiveReadState,
  PageHeader,
  Select,
  Skeleton,
  StatStrip,
  StatusBadge,
  Tabs,
  useForm,
  useToast,
  type DataTableColumn,
} from '../../../components/index.ts';
import { Bdi } from '../../../components/Bdi.tsx';
import { apiGet, apiPut } from '../../../lib/api-client.ts';
import { useLiveForm, useLiveResource } from '../../../lib/live-resource.ts';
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

type WindowPreset = '1h' | '6h' | '24h' | '7d';

interface MailMonitorResponse {
  state: 'read' | 'unavailable';
  observedAt: string;
  window: { since: string; until: string };
  lineLimitReached: boolean;
  reason?: string;
  counts: {
    records: number;
    events: number;
    skipped: number;
    unparsed: number;
    untrusted: number;
  };
  summary: {
    messages: number;
    statuses: {
      sent: number;
      deferred: number;
      bounced: number;
      expired: number;
      rejected: number;
      queued: number;
    };
    topSenders: Array<{ address: string; messages: number }>;
    topRecipientDomains: Array<{ domain: string; recipients: number }>;
    deferralReasons: Array<{ dsn: string; reason: string; count: number }>;
  };
}

interface RelayerRow {
  user: string;
  domain: string;
  account: string;
  messages: number;
  recipients: number;
  sent: number;
  deferred: number;
  failed: number;
  bytes: number;
}

interface RelayersResponse {
  state: 'read' | 'unavailable';
  observedAt: string;
  rows: RelayerRow[];
  omitted: number;
  reason?: string;
}

interface SentSummaryRow {
  domain: string;
  account: string;
  messages: number;
  sent: number;
  deferred: number;
  failed: number;
  bytes: number;
  overHourly?: boolean;
  overDeferFail?: boolean;
}

interface SentSummaryResponse {
  state: 'read' | 'unavailable';
  observedAt: string;
  view: string;
  limits: {
    domainHourlyLimit: number;
    deferFailPercent: number;
    deferFailMinimum: number;
  };
  rows: SentSummaryRow[];
  omitted: number;
  reason?: string;
}

interface SendLimitsResponse {
  domainHourlyLimit: number;
  deferFailPercent: number;
  deferFailMinimum: number;
}

function buildIsoWindow(preset: WindowPreset): { since: string; until: string } {
  const now = Date.now();
  const hours = preset === '1h' ? 1 : preset === '6h' ? 6 : preset === '24h' ? 24 : 168;
  const since = new Date(now - hours * 3600 * 1000).toISOString().replace(/\.\d{3}Z$/, 'Z');
  const until = new Date(now).toISOString().replace(/\.\d{3}Z$/, 'Z');
  return { since, until };
}

export function MailMonitorPage({ surface, section, page }: WorkspacePageProps) {
  const { locale, t, tPage, tSection } = useI18n();
  const { pushToast } = useToast();

  const [preset, setPreset] = useState<WindowPreset>('24h');
  const [activeTab, setActiveTab] = useState('overview');
  const report = useLiveResource(
    async (signal) => {
      const { since, until } = buildIsoWindow(preset);
      const [monitor, relayers, sentSummary, limits] = await Promise.all([
        apiGet<MailMonitorResponse>(
          `/api/server/mail-log/monitor?since=${encodeURIComponent(since)}&until=${encodeURIComponent(until)}`,
          { signal },
        ),
        apiGet<RelayersResponse>(
          `/api/server/mail-reports/relayers?since=${encodeURIComponent(since)}&until=${encodeURIComponent(until)}`,
          { signal },
        ),
        apiGet<SentSummaryResponse>(
          `/api/server/mail-reports/sent-summary?since=${encodeURIComponent(since)}&until=${encodeURIComponent(until)}`,
          { signal },
        ),
        apiGet<SendLimitsResponse>('/api/server/mail-reports/send-limits', { signal }),
      ]);
      return { monitor, relayers, sentSummary, limits };
    },
    { deps: [preset] },
  );
  const { loading, reload: loadData } = report;
  const error = report.error ? extractErrorMessage(report.error, locale).message : null;
  const monitor = report.data?.monitor ?? null;
  const relayers = report.data?.relayers ?? null;
  const sentSummary = report.data?.sentSummary ?? null;
  const limits: SendLimitsResponse = report.data?.limits ?? {
    domainHourlyLimit: 0,
    deferFailPercent: 0,
    deferFailMinimum: 0,
  };
  const savedLimits = useMemo(
    () =>
      report.data
        ? {
            hourly: String(report.data.limits.domainHourlyLimit),
            deferPercent: String(report.data.limits.deferFailPercent),
            deferMin: String(report.data.limits.deferFailMinimum),
          }
        : null,
    [report.data],
  );
  const limitsForm = useLiveForm(savedLimits, { hourly: '0', deferPercent: '0', deferMin: '0' });
  const { hourly: hourlyDraft, deferPercent: deferPercentDraft, deferMin: deferMinDraft } = limitsForm.values;
  const setHourlyDraft = (value: string) => limitsForm.set('hourly', value);
  const setDeferPercentDraft = (value: string) => limitsForm.set('deferPercent', value);
  const setDeferMinDraft = (value: string) => limitsForm.set('deferMin', value);
  const [savingLimits, setSavingLimits] = useState(false);
  const limitsCheck = useForm();

  const handleSaveLimits = async () => {
    if (!limitsCheck.check()) return;
    const domainHourlyLimit = Number(hourlyDraft);
    const deferFailPercent = Number(deferPercentDraft);
    const deferFailMinimum = Number(deferMinDraft);

    setSavingLimits(true);
    try {
      await apiPut<SendLimitsResponse>('/api/server/mail-reports/send-limits', {
        domainHourlyLimit,
        deferFailPercent,
        deferFailMinimum,
      });
      limitsForm.markSaved();
      pushToast({
        tone: 'ok',
        title: translate(locale, 'xwhmMail.mailMonitor.sendLimitsSaved'),
      });
      await loadData();
    } catch (err) {
      pushToast({
        tone: 'bad',
        title: translate(locale, 'xwhmMail.mailMonitor.failedSaveLimits'),
        description: extractErrorMessage(err, locale).message,
      });
    } finally {
      setSavingLimits(false);
    }
  };

  const relayerColumns: DataTableColumn<RelayerRow>[] = [
    {
      id: 'user',
      header: translate(locale, 'xwhmMail.mailMonitor.senderUser'),
      sortValue: (r) => r.user,
      cell: (r) => (
        <div className="flex min-w-0 flex-wrap items-baseline gap-x-2">
          <Bdi>{r.user}</Bdi>
          <span className="text-muted text-[12px]">{r.account}</span>
        </div>
      ),
    },
    {
      id: 'domain',
      header: translate(locale, 'xwhmMail.common.domain'),
      sortValue: (r) => r.domain,
      cell: (r) => <Bdi>{r.domain}</Bdi>,
    },
    {
      id: 'messages',
      header: translate(locale, 'xwhmMail.mailMonitor.messages'),
      align: 'end',
      numeric: true,
      sortValue: (r) => r.messages,
      cell: (r) => formatNumber(r.messages, locale),
    },
    {
      id: 'sent',
      header: translate(locale, 'xwhmMail.mailMonitor.sent'),
      align: 'end',
      numeric: true,
      sortValue: (r) => r.sent,
      cell: (r) => formatNumber(r.sent, locale),
    },
    {
      id: 'deferred',
      header: translate(locale, 'xwhmMail.mailMonitor.deferred'),
      align: 'end',
      numeric: true,
      sortValue: (r) => r.deferred,
      cell: (r) => formatNumber(r.deferred, locale),
    },
    {
      id: 'failed',
      header: translate(locale, 'xwhmMail.mailMonitor.failed'),
      align: 'end',
      numeric: true,
      sortValue: (r) => r.failed,
      cell: (r) => (
        <StatusBadge
          tone={r.failed > 0 ? 'bad' : 'neutral'}
          label={formatNumber(r.failed, locale)}
        />
      ),
    },
    {
      id: 'bytes',
      header: translate(locale, 'xwhmMail.mailMonitor.volume'),
      align: 'end',
      numeric: true,
      sortValue: (r) => r.bytes,
      cell: (r) => formatBytes(r.bytes, locale),
    },
  ];

  const summaryColumns: DataTableColumn<SentSummaryRow>[] = [
    {
      id: 'domain',
      header: translate(locale, 'xwhmMail.common.domain'),
      sortValue: (r) => r.domain,
      cell: (r) => (
        <div className="flex min-w-0 flex-wrap items-baseline gap-x-2">
          <Bdi>{r.domain}</Bdi>
          <span className="text-muted text-[12px]">{r.account}</span>
        </div>
      ),
    },
    {
      id: 'messages',
      header: translate(locale, 'xwhmMail.mailMonitor.messages'),
      align: 'end',
      numeric: true,
      sortValue: (r) => r.messages,
      cell: (r) => formatNumber(r.messages, locale),
    },
    {
      id: 'sent',
      header: translate(locale, 'xwhmMail.mailMonitor.sent'),
      align: 'end',
      numeric: true,
      sortValue: (r) => r.sent,
      cell: (r) => formatNumber(r.sent, locale),
    },
    {
      id: 'deferred',
      header: translate(locale, 'xwhmMail.mailMonitor.deferred'),
      align: 'end',
      numeric: true,
      sortValue: (r) => r.deferred,
      cell: (r) => formatNumber(r.deferred, locale),
    },
    {
      id: 'failed',
      header: translate(locale, 'xwhmMail.mailMonitor.failed'),
      align: 'end',
      numeric: true,
      sortValue: (r) => r.failed,
      cell: (r) => formatNumber(r.failed, locale),
    },
    {
      id: 'alerts',
      header: translate(locale, 'xwhmMail.mailMonitor.thresholds'),
      cell: (r) => {
        if (r.overHourly || r.overDeferFail) {
          return (
            <StatusBadge
              tone="warn"
              label={
                r.overHourly && r.overDeferFail
                  ? translate(locale, 'xwhmMail.mailMonitor.hourlyDeferFail')
                  : r.overHourly
                    ? translate(locale, 'xwhmMail.mailMonitor.overHourlyLimit')
                    : translate(locale, 'xwhmMail.mailMonitor.deferFailAlert')
              }
            />
          );
        }
        return <StatusBadge tone="ok" label={translate(locale, 'xwhmMail.mailMonitor.withinLimits')} />;
      },
    },
  ];

  const pageTitle = tPage(surface, page.id, page.name);
  const sectionTitle = tSection(surface, section.id, section.name);

  const statItems = monitor
    ? [
        {
          id: 'messages',
          label: translate(locale, 'xwhmMail.mailMonitor.messagesObserved'),
          value: formatNumber(monitor.summary.messages, locale),
          helper: translate(locale, 'xwhmMail.mailMonitor.eventsLogEvents', { events: formatNumber(monitor.counts.events, locale) }),
        },
        {
          id: 'sent',
          label: translate(locale, 'xwhmMail.common.sent'),
          value: formatNumber(monitor.summary.statuses.sent, locale),
          badge: { tone: 'ok' as const, label: translate(locale, 'xwhmMail.mailMonitor.delivered') },
        },
        {
          id: 'deferred',
          label: translate(locale, 'xwhmMail.common.deferred'),
          value: formatNumber(monitor.summary.statuses.deferred, locale),
          badge: {
            tone: monitor.summary.statuses.deferred > 0 ? ('warn' as const) : ('neutral' as const),
            label: translate(locale, 'xwhmMail.mailMonitor.retrying'),
          },
        },
        {
          id: 'bounced',
          label: translate(locale, 'xwhmMail.mailMonitor.bouncedRejected'),
          value: formatNumber(
            monitor.summary.statuses.bounced +
              monitor.summary.statuses.rejected +
              monitor.summary.statuses.expired,
            locale,
          ),
          badge: {
            tone:
              monitor.summary.statuses.bounced + monitor.summary.statuses.rejected > 0
                ? ('bad' as const)
                : ('neutral' as const),
            label: translate(locale, 'xwhmMail.mailMonitor.failures'),
          },
        },
      ]
    : [];

  return (
    <div className="space-y-6">
      <PageHeader
        title={pageTitle}
        subtitle={translate(locale, 'xwhmMail.mailMonitor.mailTransferTelemetryTopRelayers')}
        breadcrumbs={buildBreadcrumbs(surface, sectionTitle, pageTitle, page.route)}
        statusPill={
          <>
            {monitor && (
              <LiveReadState
                state={monitor.state === 'read' ? 'verified' : 'unavailable'}
                detail={formatTimestamp(monitor.observedAt, locale)}
              />
            )}
            {monitor?.lineLimitReached && <StatusBadge tone="warn" label={translate(locale, 'xwhmMail.shared.olderLogLinesNotRead')} />}
            {/* The window scopes every tab, so it sits on the header's status line. */}
            <Select
              ariaLabel={translate(locale, 'xwhmMail.common.timeWindow')}
              className="w-44"
              value={preset}
              onValueChange={(val) => setPreset(val as WindowPreset)}
              options={[
                { value: '1h', label: translate(locale, 'xwhmMail.mailMonitor.last1Hour') },
                { value: '6h', label: translate(locale, 'xwhmMail.mailMonitor.last6Hours') },
                { value: '24h', label: translate(locale, 'xwhmMail.mailMonitor.last24Hours') },
                { value: '7d', label: translate(locale, 'xwhmMail.mailMonitor.last7Days') },
              ]}
            />
          </>
        }
        primaryAction={{
          label: t('common.refresh'),
          icon: <RefreshCw className="size-4" />,
          onClick: () => void loadData(),
          disabled: loading,
        }}
      />

      {error ? (
        <ErrorState
          title={translate(locale, 'xwhmMail.mailMonitor.unableReadMailTelemetry')}
          message={error}
          onRetry={() => void loadData()}
        />
      ) : loading && !monitor ? (
        <Skeleton heightClass="h-48" />
      ) : monitor && monitor.state === 'unavailable' ? (
        <Card>
          <CardBody>
            <EmptyState
              title={translate(locale, 'xwhmMail.mailMonitor.mailLogTelemetryUnavailable')}
              description={
                reasonLabel(locale, monitor.reason) ??
                translate(locale, 'xwhmMail.mailMonitor.mailDeliveryLogsNotAccessible')
              }
              action={<LiveReadState state="unavailable" detail={formatTimestamp(monitor.observedAt, locale)} />}
            />
          </CardBody>
        </Card>
      ) : (
        <Tabs
          value={activeTab}
          onValueChange={setActiveTab}
          items={[
            {
              value: 'overview',
              label: translate(locale, 'xwhmMail.mailMonitor.overview'),
              content: monitor ? (
                <div className="space-y-6">
                  <StatStrip items={statItems} />

                  <Columns peers>
                    <Card>
                      <CardHeader
                        title={translate(locale, 'xwhmMail.mailMonitor.topSenders')}
                        subtitle={translate(locale, 'xwhmMail.common.observedObservedat', { observedAt: formatTimestamp(monitor.observedAt, locale) })}
                      />
                      <CardBody>
                        {monitor.summary.topSenders.length === 0 ? (
                          <p className="text-muted">
                            {translate(locale, 'xwhmMail.mailMonitor.noSendersRecordedWindow')}
                          </p>
                        ) : (
                          <ul className="space-y-2">
                            {monitor.summary.topSenders.map((item) => (
                              <li key={item.address} className="flex items-center justify-between gap-2">
                                <Bdi>{item.address}</Bdi>
                                <StatusBadge
                                  className="shrink-0"
                                  tone="info"
                                  label={formatNumber(item.messages, locale)}
                                />
                              </li>
                            ))}
                          </ul>
                        )}
                      </CardBody>
                    </Card>

                    <Card>
                      <CardHeader
                        title={translate(locale, 'xwhmMail.mailMonitor.topRecipientDomains')}
                        subtitle={translate(locale, 'xwhmMail.mailMonitor.recipientVolumeDomain')}
                      />
                      <CardBody>
                        {monitor.summary.topRecipientDomains.length === 0 ? (
                          <p className="text-muted">
                            {translate(locale, 'xwhmMail.mailMonitor.noRecipientDomainsRecorded')}
                          </p>
                        ) : (
                          <ul className="space-y-2">
                            {monitor.summary.topRecipientDomains.map((item) => (
                              <li key={item.domain} className="flex items-center justify-between gap-2">
                                <Bdi>{item.domain}</Bdi>
                                <StatusBadge
                                  className="shrink-0"
                                  tone="neutral"
                                  label={formatNumber(item.recipients, locale)}
                                />
                              </li>
                            ))}
                          </ul>
                        )}
                      </CardBody>
                    </Card>
                  </Columns>

                  <Card>
                    <CardHeader
                      title={translate(locale, 'xwhmMail.mailMonitor.deferralReasons')}
                      subtitle={translate(locale, 'xwhmMail.mailMonitor.groupedDsnSmtpDiagnosticText')}
                    />
                    <CardBody>
                      {monitor.summary.deferralReasons.length === 0 ? (
                        <p className="text-muted">
                          {translate(locale, 'xwhmMail.mailMonitor.noDeferralsRecordedWindow')}
                        </p>
                      ) : (
                        <ul className="grid gap-x-16 gap-y-2 @min-[50rem]/page:grid-cols-2">
                          {monitor.summary.deferralReasons.map((item, idx) => (
                            <li key={`${item.dsn}-${idx}`} className="flex items-center justify-between gap-2">
                              <div className="flex min-w-0 items-baseline gap-x-2">
                                <Bdi className="shrink-0">{item.dsn || '-'}</Bdi>
                                {item.reason && <span className="text-muted text-[12px]">{item.reason}</span>}
                              </div>
                              <StatusBadge className="shrink-0" tone="warn" label={formatNumber(item.count, locale)} />
                            </li>
                          ))}
                        </ul>
                      )}
                    </CardBody>
                  </Card>
                </div>
              ) : null,
            },
            {
              value: 'relayers',
              label: translate(locale, 'xwhmMail.mailMonitor.relayers'),
              content: (
                <DataTable
                  rows={relayers?.rows ?? []}
                  columns={relayerColumns}
                  getRowId={(r) => `${r.user}:${r.domain}`}
                  searchable
                  searchPlaceholder={translate(locale, 'xwhmMail.mailMonitor.searchSenderDomain')}
                  toolbarExtra={relayers && relayers.omitted > 0 && <CutNotice shown={relayers.rows.length} locale={locale} />}
                  emptyTitle={translate(locale, 'xwhmMail.mailMonitor.noRelayerActivity')}
                  emptyDescription={translate(locale, 'xwhmMail.mailMonitor.noOutboundRelaysMatchedSelected')}
                />
              ),
            },
            {
              value: 'summary',
              label: translate(locale, 'xwhmMail.mailMonitor.domainSummary'),
              content: (
                <DataTable
                  rows={sentSummary?.rows ?? []}
                  columns={summaryColumns}
                  getRowId={(r) => r.domain}
                  searchable
                  searchPlaceholder={translate(locale, 'xwhmMail.common.searchDomainAccount')}
                  toolbarExtra={sentSummary && sentSummary.omitted > 0 && <CutNotice shown={sentSummary.rows.length} locale={locale} />}
                  emptyTitle={translate(locale, 'xwhmMail.mailMonitor.noDomainSendTotals')}
                  emptyDescription={translate(locale, 'xwhmMail.mailMonitor.noSentMessagesGroupedDomain')}
                />
              ),
            },
            {
              value: 'limits',
              label: translate(locale, 'xwhmMail.mailMonitor.reportAlerts'),
              content: (
                <Card form={limitsCheck}>
                  <CardHeader
                    title={translate(locale, 'xwhmMail.mailMonitor.mailReportThresholdAlerts')}
                    subtitle={translate(locale, 'xwhmMail.mailMonitor.currentHourlyLimitDomainhourlylimit', { domainHourlyLimit: formatNumber(limits.domainHourlyLimit, locale) })}
                  />
                  <CardBody>
                    <LiveFormNotice form={limitsForm} className="mb-4" />
                    <div className="grid grid-cols-1 sm:grid-cols-3 gap-4">
                      <Field label={translate(locale, 'xwhmMail.mailMonitor.domainHourlySendThreshold')} required>
                        {({ id, describedBy, invalid }) => (
                          <Input
                            id={id}
                            aria-describedby={describedBy}
                            aria-invalid={invalid}
                            technicalLtr
                            type="number"
                            min={0}
                            step={1}
                            value={hourlyDraft}
                            onChange={(e) => setHourlyDraft(e.target.value)}
                          />
                        )}
                      </Field>
                      <Field label={translate(locale, 'xwhmMail.mailMonitor.deferFailAlertPercentage')} required>
                        {({ id, describedBy, invalid }) => (
                          <Input
                            id={id}
                            aria-describedby={describedBy}
                            aria-invalid={invalid}
                            technicalLtr
                            type="number"
                            min={0}
                            max={100}
                            step={1}
                            value={deferPercentDraft}
                            onChange={(e) => setDeferPercentDraft(e.target.value)}
                          />
                        )}
                      </Field>
                      <Field label={translate(locale, 'xwhmMail.mailMonitor.minimumMessagesBeforeAlert')} required>
                        {({ id, describedBy, invalid }) => (
                          <Input
                            id={id}
                            aria-describedby={describedBy}
                            aria-invalid={invalid}
                            technicalLtr
                            type="number"
                            min={0}
                            step={1}
                            value={deferMinDraft}
                            onChange={(e) => setDeferMinDraft(e.target.value)}
                          />
                        )}
                      </Field>
                    </div>
                  </CardBody>
                  <CardFooter>
                    <Button variant="primary" loading={savingLimits} onClick={() => void handleSaveLimits()}>
                      {t('common.save')}
                    </Button>
                  </CardFooter>
                </Card>
              ),
            },
          ]}
        />
      )}
    </div>
  );
}
