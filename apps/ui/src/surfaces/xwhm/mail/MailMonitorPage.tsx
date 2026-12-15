import { RefreshCw } from 'lucide-react';
import { useCallback, useEffect, useState } from 'react';
import {
  Button,
  Card,
  CardBody,
  CardFooter,
  CardHeader,
  DataTable,
  EmptyState,
  ErrorState,
  Field,
  Input,
  LiveReadState,
  PageHeader,
  Select,
  Skeleton,
  StatStrip,
  StatusBadge,
  Tabs,
  useToast,
  type DataTableColumn,
} from '../../../components/index.ts';
import { Bdi } from '../../../components/Bdi.tsx';
import { apiGet, apiPut } from '../../../lib/api-client.ts';
import { formatBytes, formatNumber } from '../../../lib/formatters.ts';
import { useI18n } from '../../../lib/i18n.tsx';
import {
  bi,
  buildBreadcrumbs,
  extractErrorMessage,
  formatTimestamp,
  type WorkspacePageProps,
} from './shared.tsx';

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
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [monitor, setMonitor] = useState<MailMonitorResponse | null>(null);
  const [relayers, setRelayers] = useState<RelayersResponse | null>(null);
  const [sentSummary, setSentSummary] = useState<SentSummaryResponse | null>(null);
  const [limits, setLimits] = useState<SendLimitsResponse>({
    domainHourlyLimit: 0,
    deferFailPercent: 0,
    deferFailMinimum: 0,
  });
  const [hourlyDraft, setHourlyDraft] = useState('0');
  const [deferPercentDraft, setDeferPercentDraft] = useState('0');
  const [deferMinDraft, setDeferMinDraft] = useState('0');
  const [savingLimits, setSavingLimits] = useState(false);

  const loadData = useCallback(async (selectedPreset: WindowPreset) => {
    setLoading(true);
    setError(null);
    const { since, until } = buildIsoWindow(selectedPreset);
    try {
      const [monData, relData, sentData, limitsData] = await Promise.all([
        apiGet<MailMonitorResponse>(
          `/api/server/mail-log/monitor?since=${encodeURIComponent(since)}&until=${encodeURIComponent(until)}`,
        ),
        apiGet<RelayersResponse>(
          `/api/server/mail-reports/relayers?since=${encodeURIComponent(since)}&until=${encodeURIComponent(until)}`,
        ),
        apiGet<SentSummaryResponse>(
          `/api/server/mail-reports/sent-summary?since=${encodeURIComponent(since)}&until=${encodeURIComponent(until)}`,
        ),
        apiGet<SendLimitsResponse>('/api/server/mail-reports/send-limits'),
      ]);
      setMonitor(monData);
      setRelayers(relData);
      setSentSummary(sentData);
      setLimits(limitsData);
      setHourlyDraft(String(limitsData.domainHourlyLimit));
      setDeferPercentDraft(String(limitsData.deferFailPercent));
      setDeferMinDraft(String(limitsData.deferFailMinimum));
    } catch (err) {
      setError(extractErrorMessage(err, locale).message);
    } finally {
      setLoading(false);
    }
  }, [locale]);

  useEffect(() => {
    void loadData(preset);
  }, [loadData, preset]);

  const handleSaveLimits = async () => {
    const domainHourlyLimit = Number.parseInt(hourlyDraft, 10);
    const deferFailPercent = Number.parseInt(deferPercentDraft, 10);
    const deferFailMinimum = Number.parseInt(deferMinDraft, 10);
    if (
      !Number.isFinite(domainHourlyLimit) ||
      domainHourlyLimit < 0 ||
      !Number.isFinite(deferFailPercent) ||
      deferFailPercent < 0 ||
      deferFailPercent > 100 ||
      !Number.isFinite(deferFailMinimum) ||
      deferFailMinimum < 0
    ) {
      pushToast({
        tone: 'bad',
        title: bi(locale, 'Invalid threshold values', 'قيم حدود غير صالحة'),
        description: bi(
          locale,
          'Enter non-negative integers and a percentage between 0 and 100.',
          'أدخل أعداداً صحيحة غير سالبة ونسبة مئوية بين 0 و100.',
        ),
      });
      return;
    }

    setSavingLimits(true);
    try {
      const updated = await apiPut<SendLimitsResponse>('/api/server/mail-reports/send-limits', {
        domainHourlyLimit,
        deferFailPercent,
        deferFailMinimum,
      });
      setLimits(updated);
      pushToast({
        tone: 'ok',
        title: bi(locale, 'Send limits saved', 'تم حفظ حدود الإرسال'),
      });
      void loadData(preset);
    } catch (err) {
      pushToast({
        tone: 'bad',
        title: bi(locale, 'Failed to save limits', 'تعذر حفظ الحدود'),
        description: extractErrorMessage(err, locale).message,
      });
    } finally {
      setSavingLimits(false);
    }
  };

  const relayerColumns: DataTableColumn<RelayerRow>[] = [
    {
      id: 'user',
      header: bi(locale, 'Sender / User', 'المرسل / المستخدم'),
      sortValue: (r) => r.user,
      cell: (r) => (
        <div className="ds-stack-xs">
          <Bdi>{r.user}</Bdi>
          <span className="ds-text-muted ds-text-xs">{r.account}</span>
        </div>
      ),
    },
    {
      id: 'domain',
      header: bi(locale, 'Domain', 'النطاق'),
      sortValue: (r) => r.domain,
      cell: (r) => <Bdi>{r.domain}</Bdi>,
    },
    {
      id: 'messages',
      header: bi(locale, 'Messages', 'الرسائل'),
      align: 'end',
      numeric: true,
      sortValue: (r) => r.messages,
      cell: (r) => formatNumber(r.messages, locale),
    },
    {
      id: 'sent',
      header: bi(locale, 'Sent', 'المرسل'),
      align: 'end',
      numeric: true,
      sortValue: (r) => r.sent,
      cell: (r) => formatNumber(r.sent, locale),
    },
    {
      id: 'deferred',
      header: bi(locale, 'Deferred', 'المؤجل'),
      align: 'end',
      numeric: true,
      sortValue: (r) => r.deferred,
      cell: (r) => formatNumber(r.deferred, locale),
    },
    {
      id: 'failed',
      header: bi(locale, 'Failed', 'الفاشل'),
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
      header: bi(locale, 'Volume', 'الحجم'),
      align: 'end',
      numeric: true,
      sortValue: (r) => r.bytes,
      cell: (r) => formatBytes(r.bytes, locale),
    },
  ];

  const summaryColumns: DataTableColumn<SentSummaryRow>[] = [
    {
      id: 'domain',
      header: bi(locale, 'Domain', 'النطاق'),
      sortValue: (r) => r.domain,
      cell: (r) => (
        <div className="ds-stack-xs">
          <Bdi>{r.domain}</Bdi>
          <span className="ds-text-muted ds-text-xs">{r.account}</span>
        </div>
      ),
    },
    {
      id: 'messages',
      header: bi(locale, 'Messages', 'الرسائل'),
      align: 'end',
      numeric: true,
      sortValue: (r) => r.messages,
      cell: (r) => formatNumber(r.messages, locale),
    },
    {
      id: 'sent',
      header: bi(locale, 'Sent', 'المرسل'),
      align: 'end',
      numeric: true,
      sortValue: (r) => r.sent,
      cell: (r) => formatNumber(r.sent, locale),
    },
    {
      id: 'deferred',
      header: bi(locale, 'Deferred', 'المؤجل'),
      align: 'end',
      numeric: true,
      sortValue: (r) => r.deferred,
      cell: (r) => formatNumber(r.deferred, locale),
    },
    {
      id: 'failed',
      header: bi(locale, 'Failed', 'الفاشل'),
      align: 'end',
      numeric: true,
      sortValue: (r) => r.failed,
      cell: (r) => formatNumber(r.failed, locale),
    },
    {
      id: 'alerts',
      header: bi(locale, 'Thresholds', 'الحدود'),
      cell: (r) => {
        if (r.overHourly || r.overDeferFail) {
          return (
            <StatusBadge
              tone="warn"
              label={
                r.overHourly && r.overDeferFail
                  ? bi(locale, 'Hourly & defer/fail', 'حد الساعة والتأجيل/الفشل')
                  : r.overHourly
                    ? bi(locale, 'Over hourly limit', 'تجاوز حد الساعة')
                    : bi(locale, 'Defer/fail alert', 'تنبيه التأجيل/الفشل')
              }
            />
          );
        }
        return <StatusBadge tone="ok" label={bi(locale, 'Within limits', 'ضمن الحدود')} />;
      },
    },
  ];

  const pageTitle = tPage(surface, page.id, page.name);
  const sectionTitle = tSection(surface, section.id, section.name);

  const statItems = monitor
    ? [
        {
          id: 'messages',
          label: bi(locale, 'Messages observed', 'الرسائل المرصودة'),
          value: formatNumber(monitor.summary.messages, locale),
          helper: bi(
            locale,
            `${formatNumber(monitor.counts.events, locale)} log events`,
            `${formatNumber(monitor.counts.events, locale)} حدث سجل`,
          ),
        },
        {
          id: 'sent',
          label: bi(locale, 'Sent', 'مرسل'),
          value: formatNumber(monitor.summary.statuses.sent, locale),
          badge: { tone: 'ok' as const, label: bi(locale, 'Delivered', 'تم التسليم') },
        },
        {
          id: 'deferred',
          label: bi(locale, 'Deferred', 'مؤجل'),
          value: formatNumber(monitor.summary.statuses.deferred, locale),
          badge: {
            tone: monitor.summary.statuses.deferred > 0 ? ('warn' as const) : ('neutral' as const),
            label: bi(locale, 'Retrying', 'إعادة محاولة'),
          },
        },
        {
          id: 'bounced',
          label: bi(locale, 'Bounced & rejected', 'مرتد ومرفوض'),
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
            label: bi(locale, 'Failures', 'إخفاقات'),
          },
        },
      ]
    : [];

  return (
    <div className="ds-stack-lg">
      <PageHeader
        title={pageTitle}
        subtitle={bi(
          locale,
          'Mail transfer telemetry, top relayers, and domain send-limit alerts.',
          'قياسات نقل البريد وأكثر المرسلين وتنبيهات حدود الإرسال للنطاقات.',
        )}
        breadcrumbs={buildBreadcrumbs(surface, sectionTitle, pageTitle, page.route)}
        statusPill={
          monitor ? (
            <LiveReadState
              state={monitor.state === 'read' ? 'verified' : 'unavailable'}
              detail={formatTimestamp(monitor.observedAt, locale)}
            />
          ) : undefined
        }
        primaryAction={{
          label: t('common.refresh'),
          icon: <RefreshCw className="size-4" />,
          onClick: () => void loadData(preset),
          disabled: loading,
        }}
        secondaryActions={[
          { id: 'win-1h', label: bi(locale, 'Window: Last 1 hour', 'النطاق: آخر ساعة'), onSelect: () => setPreset('1h') },
          { id: 'win-6h', label: bi(locale, 'Window: Last 6 hours', 'النطاق: آخر 6 ساعات'), onSelect: () => setPreset('6h') },
          { id: 'win-24h', label: bi(locale, 'Window: Last 24 hours', 'النطاق: آخر 24 ساعة'), onSelect: () => setPreset('24h') },
          { id: 'win-7d', label: bi(locale, 'Window: Last 7 days', 'النطاق: آخر 7 أيام'), onSelect: () => setPreset('7d') },
        ]}
      />

      {error ? (
        <ErrorState
          title={bi(locale, 'Unable to read mail telemetry', 'تعذر قراءة قياسات البريد')}
          message={error}
          onRetry={() => void loadData(preset)}
        />
      ) : loading && !monitor ? (
        <Skeleton heightClass="h-48" />
      ) : monitor && monitor.state === 'unavailable' ? (
        <Card>
          <CardBody>
            <EmptyState
              title={bi(locale, 'Mail log telemetry unavailable', 'سجلات قياس البريد غير متاحة')}
              description={
                monitor.reason ??
                bi(
                  locale,
                  'Mail delivery logs are not accessible from the host observation service.',
                  'تعذر الوصول إلى سجلات تسليم البريد من خدمة المراقبة.',
                )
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
              label: bi(locale, 'Overview', 'نظرة عامة'),
              content: monitor ? (
                <div className="ds-stack-lg">
                  <div className="flex flex-wrap items-center justify-end gap-3">
                    <Select
                      ariaLabel={bi(locale, 'Time window', 'النطاق الزمني')}
                      value={preset}
                      onValueChange={(val) => setPreset(val as WindowPreset)}
                      options={[
                        { value: '1h', label: bi(locale, 'Last 1 hour', 'آخر ساعة') },
                        { value: '6h', label: bi(locale, 'Last 6 hours', 'آخر 6 ساعات') },
                        { value: '24h', label: bi(locale, 'Last 24 hours', 'آخر 24 ساعة') },
                        { value: '7d', label: bi(locale, 'Last 7 days', 'آخر 7 أيام') },
                      ]}
                    />
                  </div>

                  <StatStrip items={statItems} />

                  <div className="ds-grid-2">
                    <Card>
                      <CardHeader
                        title={bi(locale, 'Top senders', 'أكثر المرسلين')}
                        subtitle={bi(
                          locale,
                          `Observed ${formatTimestamp(monitor.observedAt, locale)}`,
                          `آخر رصد ${formatTimestamp(monitor.observedAt, locale)}`,
                        )}
                      />
                      <CardBody>
                        {monitor.summary.topSenders.length === 0 ? (
                          <p className="ds-text-muted">
                            {bi(locale, 'No senders recorded in this window.', 'لا يوجد مرسلون في هذا النطاق.')}
                          </p>
                        ) : (
                          <ul className="ds-stack-sm">
                            {monitor.summary.topSenders.map((item) => (
                              <li key={item.address} className="ds-split-row">
                                <Bdi>{item.address}</Bdi>
                                <StatusBadge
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
                        title={bi(locale, 'Top recipient domains', 'أكثر نطاقات المستلمين')}
                        subtitle={bi(locale, 'Recipient volume by domain', 'حجم المستلمين حسب النطاق')}
                      />
                      <CardBody>
                        {monitor.summary.topRecipientDomains.length === 0 ? (
                          <p className="ds-text-muted">
                            {bi(locale, 'No recipient domains recorded.', 'لم تُسجّل نطاقات مستلمين.')}
                          </p>
                        ) : (
                          <ul className="ds-stack-sm">
                            {monitor.summary.topRecipientDomains.map((item) => (
                              <li key={item.domain} className="ds-split-row">
                                <Bdi>{item.domain}</Bdi>
                                <StatusBadge
                                  tone="neutral"
                                  label={formatNumber(item.recipients, locale)}
                                />
                              </li>
                            ))}
                          </ul>
                        )}
                      </CardBody>
                    </Card>
                  </div>

                  <Card>
                    <CardHeader
                      title={bi(locale, 'Deferral reasons', 'أسباب التأجيل')}
                      subtitle={bi(
                        locale,
                        'Grouped by DSN and SMTP diagnostic text',
                        'مجمعة حسب رمز DSN ونص استجابة SMTP',
                      )}
                    />
                    <CardBody>
                      {monitor.summary.deferralReasons.length === 0 ? (
                        <p className="ds-text-muted">
                          {bi(locale, 'No deferrals recorded in this window.', 'لا توجد رسائل مؤجلة في هذا النطاق.')}
                        </p>
                      ) : (
                        <ul className="ds-stack-sm">
                          {monitor.summary.deferralReasons.map((item, idx) => (
                            <li key={`${item.dsn}-${idx}`} className="ds-split-row">
                              <div className="ds-stack-xs">
                                <Bdi>{item.dsn || '-'}</Bdi>
                                <span className="ds-text-muted ds-text-xs">{item.reason}</span>
                              </div>
                              <StatusBadge tone="warn" label={formatNumber(item.count, locale)} />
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
              label: bi(locale, 'Relayers', 'المرحلون'),
              content: (
                <DataTable
                  rows={relayers?.rows ?? []}
                  columns={relayerColumns}
                  getRowId={(r) => `${r.user}:${r.domain}`}
                  searchable
                  searchPlaceholder={bi(locale, 'Search sender or domain', 'ابحث بالمرسل أو النطاق')}
                  emptyTitle={bi(locale, 'No relayer activity', 'لا يوجد نشاط ترحيل')}
                  emptyDescription={bi(
                    locale,
                    'No outbound relays matched the selected time window.',
                    'لم يطابق أي ترحيل صادر النطاق الزمني المحدد.',
                  )}
                />
              ),
            },
            {
              value: 'summary',
              label: bi(locale, 'Domain summary', 'ملخص النطاقات'),
              content: (
                <DataTable
                  rows={sentSummary?.rows ?? []}
                  columns={summaryColumns}
                  getRowId={(r) => r.domain}
                  searchable
                  searchPlaceholder={bi(locale, 'Search domain or account', 'ابحث بالنطاق أو الحساب')}
                  emptyTitle={bi(locale, 'No domain send totals', 'لا توجد إجماليات إرسال')}
                  emptyDescription={bi(
                    locale,
                    'No sent messages were grouped by domain in this window.',
                    'لم تُجمع رسائل مرسلة حسب النطاق في هذا النطاق الزمني.',
                  )}
                />
              ),
            },
            {
              value: 'limits',
              label: bi(locale, 'Report alerts', 'تنبيهات التقارير'),
              content: (
                <Card>
                  <CardHeader
                    title={bi(locale, 'Mail report threshold alerts', 'حدود تنبيه تقارير البريد')}
                    subtitle={bi(
                      locale,
                      `Current hourly limit: ${formatNumber(limits.domainHourlyLimit, locale)}`,
                      `الحد الساعي الحالي: ${formatNumber(limits.domainHourlyLimit, locale)}`,
                    )}
                  />
                  <CardBody>
                    <div className="ds-form-grid">
                      <Field label={bi(locale, 'Domain hourly send threshold', 'حد الإرسال الساعي للنطاق')}>
                        {({ id, describedBy, invalid }) => (
                          <Input
                            id={id}
                            aria-describedby={describedBy}
                            aria-invalid={invalid}
                            technicalLtr
                            type="number"
                            min={0}
                            value={hourlyDraft}
                            onChange={(e) => setHourlyDraft(e.target.value)}
                          />
                        )}
                      </Field>
                      <Field label={bi(locale, 'Defer/fail alert percentage', 'نسبة تنبيه التأجيل/الفشل')}>
                        {({ id, describedBy, invalid }) => (
                          <Input
                            id={id}
                            aria-describedby={describedBy}
                            aria-invalid={invalid}
                            technicalLtr
                            type="number"
                            min={0}
                            max={100}
                            value={deferPercentDraft}
                            onChange={(e) => setDeferPercentDraft(e.target.value)}
                          />
                        )}
                      </Field>
                      <Field label={bi(locale, 'Minimum messages before alert', 'الحد الأدنى للرسائل قبل التنبيه')}>
                        {({ id, describedBy, invalid }) => (
                          <Input
                            id={id}
                            aria-describedby={describedBy}
                            aria-invalid={invalid}
                            technicalLtr
                            type="number"
                            min={0}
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
