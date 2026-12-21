import { ShieldCheck } from 'lucide-react';
import { useMemo, useState } from 'react';
import {
  Button,
  Card,
  CardBody,
  CardFooter,
  CardHeader,
  DataTable,
  ErrorState,
  Field,
  Input,
  LiveFormNotice,
  PageHeader,
  Select,
  StatusBadge,
  TableSkeleton,
  Tabs,
  useToast,
  type DataTableColumn,
} from '../../../components/index.ts';
import { Bdi } from '../../../components/Bdi.tsx';
import { apiGet, apiPost, apiPut } from '../../../lib/api-client.ts';
import { useLiveForm, useLiveResource } from '../../../lib/live-resource.ts';
import { formatNumber } from '../../../lib/formatters.ts';
import { useI18n } from '../../../lib/i18n.tsx';
import {
  Textarea,
  bi,
  buildBreadcrumbs,
  extractErrorMessage,
  formatTimestamp,
  type WorkspacePageProps,
} from './shared.tsx';
import { stateLabel } from '../../../lib/state-labels.ts'

type CheckState = 'pass' | 'warn' | 'fail' | 'unknown';

interface QualityCheckOutcome {
  state: CheckState;
  cause: string;
  fix: string;
  detail: string;
}

interface QualityDomainRow {
  domain: string;
  account: string;
  mailboxes: number;
  zone: boolean;
}

interface QualityDomainResult {
  domain: string;
  mx: QualityCheckOutcome;
  spf: QualityCheckOutcome;
  dkim: QualityCheckOutcome;
  dmarc: QualityCheckOutcome;
  ptr: QualityCheckOutcome;
}

interface MailQualityResponse {
  hostname: string;
  helo: string;
  addresses: Array<{ address: string; version: 4 | 6; public: boolean }>;
  domains: QualityDomainRow[];
  truncated: boolean;
  maxCheck: number;
}

interface MailQualityCheckResponse {
  checkedAt: string;
  timedOut: boolean;
  results: QualityDomainResult[];
}

type OutboundIpMode = 'server-default' | 'account-ip' | 'domain-ip' | 'custom-map';

interface DomainMailIpOverride {
  domainName: string;
  ipv4?: string;
  ipv6?: string;
  heloHostname?: string;
}

interface MailIpPolicy {
  mode: OutboundIpMode;
  defaultIpv4?: string;
  defaultIpv6?: string;
  defaultHelo?: string;
  domainOverrides: DomainMailIpOverride[];
}

interface CombinedDomainRow extends QualityDomainRow {
  check?: QualityDomainResult;
}

export function MailQualityPage({ surface, section, page }: WorkspacePageProps) {
  const { locale, t, tPage, tSection } = useI18n();
  const { pushToast } = useToast();

  const [activeTab, setActiveTab] = useState('checks');
  const qualityResource = useLiveResource(async (signal) => {
    const [quality, ips] = await Promise.all([
      apiGet<MailQualityResponse>('/api/server/mail-quality', { signal }),
      // Null until a policy is saved; the form then shows the server default.
      apiGet<MailIpPolicy | null>('/api/mail/ips', { signal }),
    ]);
    return { quality, ips };
  });
  const { loading, reload: loadData } = qualityResource;
  const error = qualityResource.error ? extractErrorMessage(qualityResource.error, locale).message : null;
  const quality = qualityResource.data?.quality ?? null;
  const [checkResults, setCheckResults] = useState<Record<string, QualityDomainResult>>({});
  const [checkedAt, setCheckedAt] = useState<string | null>(null);
  const [checking, setChecking] = useState(false);
  const [provisioningAuth, setProvisioningAuth] = useState(false);

  const savedIps = qualityResource.data?.ips ?? null;
  const savedIpForm = useMemo(
    () =>
      savedIps
        ? {
            ipPolicy: savedIps,
            defaultIpv4: savedIps.defaultIpv4 ?? '',
            defaultIpv6: savedIps.defaultIpv6 ?? '',
            defaultHelo: savedIps.defaultHelo ?? '',
            rawJson: JSON.stringify(savedIps, null, 2),
          }
        : null,
    [savedIps],
  );
  const ipForm = useLiveForm(savedIpForm, {
    ipPolicy: { mode: 'server-default', domainOverrides: [] } as MailIpPolicy,
    defaultIpv4: '',
    defaultIpv6: '',
    defaultHelo: '',
    rawJson: '',
  });
  const { ipPolicy, defaultIpv4, defaultIpv6, defaultHelo, rawJson: rawJsonDraft } = ipForm.values;
  const setIpPolicy = (value: MailIpPolicy) => ipForm.set('ipPolicy', value);
  const setDefaultIpv4 = (value: string) => ipForm.set('defaultIpv4', value);
  const setDefaultIpv6 = (value: string) => ipForm.set('defaultIpv6', value);
  const setDefaultHelo = (value: string) => ipForm.set('defaultHelo', value);
  const setRawJsonDraft = (value: string) => ipForm.set('rawJson', value);
  const [useRawJson, setUseRawJson] = useState(false);
  const [savingIps, setSavingIps] = useState(false);

  const handleRunChecks = async (domainsToCheck: string[]) => {
    if (domainsToCheck.length === 0) return;
    setChecking(true);
    try {
      const limit = quality?.maxCheck ?? 50;
      const slice = domainsToCheck.slice(0, limit);
      const res = await apiPost<MailQualityCheckResponse>('/api/server/mail-quality/check', {
        domains: slice,
      });
      setCheckedAt(res.checkedAt);
      setCheckResults((prev) => {
        const next = { ...prev };
        for (const item of res.results) {
          next[item.domain] = item;
        }
        return next;
      });
      pushToast({
        tone: res.timedOut ? 'warn' : 'ok',
        title: bi(locale, 'DNS and mail quality check completed', 'اكتمل فحص جودة البريد وDNS'),
        description: bi(
          locale,
          `Checked ${formatNumber(res.results.length, locale)} domain(s).`,
          `تم فحص ${formatNumber(res.results.length, locale)} نطاق.`,
        ),
      });
    } catch (err) {
      pushToast({
        tone: 'bad',
        title: bi(locale, 'Quality check failed', 'فشل فحص الجودة'),
        description: extractErrorMessage(err, locale).message,
      });
    } finally {
      setChecking(false);
    }
  };

  const handleProvisionAuth = async (domains?: string[]) => {
    setProvisioningAuth(true);
    try {
      await apiPost('/api/dns/email-auth/batch', domains ? { domains } : {});
      pushToast({
        tone: 'ok',
        title: bi(locale, 'SPF/DKIM/DMARC records provisioned', 'تم تجهيز سجلات SPF/DKIM/DMARC'),
      });
      if (domains && domains.length > 0) {
        void handleRunChecks(domains);
      }
    } catch (err) {
      pushToast({
        tone: 'bad',
        title: bi(locale, 'Email auth provisioning failed', 'فشل تجهيز سجلات توثيق البريد'),
        description: extractErrorMessage(err, locale).message,
      });
    } finally {
      setProvisioningAuth(false);
    }
  };

  const handleSaveMailIps = async () => {
    let payload: MailIpPolicy;
    if (useRawJson) {
      try {
        payload = JSON.parse(rawJsonDraft) as MailIpPolicy;
      } catch {
        pushToast({
          tone: 'bad',
          title: bi(locale, 'Invalid JSON payload', 'صيغة JSON غير صالحة'),
        });
        return;
      }
    } else {
      payload = {
        mode: ipPolicy.mode,
        ...(defaultIpv4.trim() ? { defaultIpv4: defaultIpv4.trim() } : {}),
        ...(defaultIpv6.trim() ? { defaultIpv6: defaultIpv6.trim() } : {}),
        ...(defaultHelo.trim() ? { defaultHelo: defaultHelo.trim() } : {}),
        domainOverrides: ipPolicy.domainOverrides,
      };
    }

    setSavingIps(true);
    try {
      await apiPut<MailIpPolicy>('/api/mail/ips', payload);
      ipForm.markSaved();
      pushToast({
        tone: 'ok',
        title: bi(locale, 'Outbound mail IP policy saved', 'تم حفظ سياسة عناوين IP للبريد الصادر'),
      });
      await loadData();
    } catch (err) {
      pushToast({
        tone: 'bad',
        title: bi(locale, 'Failed to save mail IP policy', 'تعذر حفظ سياسة عناوين IP للبريد'),
        description: extractErrorMessage(err, locale).message,
      });
    } finally {
      setSavingIps(false);
    }
  };

  const stateBadge = (outcome?: QualityCheckOutcome) => {
    if (!outcome) return <StatusBadge tone="neutral" label={bi(locale, 'Pending', 'قيد الانتظار')} />;
    const tone =
      outcome.state === 'pass'
        ? 'ok'
        : outcome.state === 'warn'
          ? 'warn'
          : outcome.state === 'fail'
            ? 'bad'
            : 'neutral';
    return <StatusBadge tone={tone} label={stateLabel(locale, outcome.state)} />;
  };

  const rows: CombinedDomainRow[] = (quality?.domains ?? []).map((item) => ({
    ...item,
    check: checkResults[item.domain],
  }));

  const columns: DataTableColumn<CombinedDomainRow>[] = [
    {
      id: 'domain',
      header: bi(locale, 'Domain', 'النطاق'),
      sortValue: (r) => r.domain,
      cell: (r) => (
        <div className="space-y-2">
          <Bdi>{r.domain}</Bdi>
          <span className="text-muted text-[12px]">{r.account}</span>
        </div>
      ),
    },
    {
      id: 'mx',
      header: 'MX',
      sortValue: (r) => r.check?.mx.state ?? 'unknown',
      cell: (r) => stateBadge(r.check?.mx),
    },
    {
      id: 'spf',
      header: 'SPF',
      sortValue: (r) => r.check?.spf.state ?? 'unknown',
      cell: (r) => stateBadge(r.check?.spf),
    },
    {
      id: 'dkim',
      header: 'DKIM',
      sortValue: (r) => r.check?.dkim.state ?? 'unknown',
      cell: (r) => stateBadge(r.check?.dkim),
    },
    {
      id: 'dmarc',
      header: 'DMARC',
      sortValue: (r) => r.check?.dmarc.state ?? 'unknown',
      cell: (r) => stateBadge(r.check?.dmarc),
    },
    {
      id: 'ptr',
      header: 'PTR',
      sortValue: (r) => r.check?.ptr.state ?? 'unknown',
      cell: (r) => stateBadge(r.check?.ptr),
    },
    {
      id: 'actions',
      header: t('common.actions'),
      align: 'end',
      cell: (r) => (
        <div className="flex flex-wrap items-center gap-2 justify-end">
          <Button
            size="sm"
            variant="secondary"
            loading={checking}
            onClick={() => void handleRunChecks([r.domain])}
          >
            {bi(locale, 'Check', 'فحص')}
          </Button>
          <Button
            size="sm"
            variant="ghost"
            loading={provisioningAuth}
            onClick={() => void handleProvisionAuth([r.domain])}
          >
            {bi(locale, 'Fix DNS', 'إصلاح DNS')}
          </Button>
        </div>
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
          quality ? (
            <StatusBadge
              tone="info"
              label={
                checkedAt
                  ? bi(
                      locale,
                      `Checked ${formatTimestamp(checkedAt, locale)}`,
                      `تم الفحص ${formatTimestamp(checkedAt, locale)}`,
                    )
                  : `HELO ${quality.helo}`
              }
            />
          ) : undefined
        }
        primaryAction={{
          label: bi(locale, 'Check deliverability', 'فحص قابلية التسليم'),
          icon: <ShieldCheck className="size-4" />,
          onClick: () => void handleRunChecks(rows.map((r) => r.domain)),
          disabled: checking || rows.length === 0,
        }}
        secondaryActions={[
          {
            id: 'provision-auth',
            label: bi(locale, 'Provision missing auth DNS', 'تجهيز سجلات التوثيق الناقصة'),
            onSelect: () => void handleProvisionAuth(),
            disabled: provisioningAuth,
          },
          {
            id: 'refresh',
            label: t('common.refresh'),
            onSelect: () => void loadData(),
            disabled: loading,
          },
        ]}
      />

      {error ? (
        <ErrorState
          title={bi(locale, 'Unable to load mail quality inventory', 'تعذر تحميل جرد جودة البريد')}
          message={error}
          onRetry={() => void loadData()}
        />
      ) : loading && !quality ? (
        <TableSkeleton rows={6} columns={7} />
      ) : (
        <Tabs
          value={activeTab}
          onValueChange={setActiveTab}
          items={[
            {
              value: 'checks',
              label: bi(locale, 'Domain deliverability', 'قابلية تسليم النطاقات'),
              content: (
                <DataTable
                  rows={rows}
                  columns={columns}
                  getRowId={(r) => r.domain}
                  getRowLabel={(r) => r.domain}
                  selectable
                  searchable
                  searchPlaceholder={bi(locale, 'Search domain or account', 'ابحث بالنطاق أو الحساب')}
                  searchMatcher={(r, q) =>
                    r.domain.toLowerCase().includes(q) || r.account.toLowerCase().includes(q)
                  }
                  bulkActions={[
                    {
                      id: 'check-selected',
                      label: bi(locale, 'Run check', 'تشغيل الفحص'),
                      onAction: (selected) => void handleRunChecks(selected.map((r) => r.domain)),
                    },
                    {
                      id: 'auth-selected',
                      label: bi(locale, 'Provision SPF/DKIM/DMARC', 'تجهيز SPF/DKIM/DMARC'),
                      onAction: (selected) => void handleProvisionAuth(selected.map((r) => r.domain)),
                    },
                  ]}
                  emptyTitle={bi(locale, 'No hosted domains', 'لا توجد نطاقات مستضافة')}
                  emptyDescription={bi(
                    locale,
                    'Domains added to accounts will appear here for MX, SPF, DKIM, DMARC, and PTR diagnostics.',
                    'تظهر النطاقات المضافة للحسابات هنا لفحص MX وSPF وDKIM وDMARC وPTR.',
                  )}
                />
              ),
            },
            {
              value: 'ips',
              label: bi(locale, 'Outbound IP & HELO policy', 'سياسة IP الصادر وHELO'),
              content: (
                <Card>
                  <CardHeader
                    title={bi(locale, 'Outbound mail IP binding policy', 'سياسة ربط عناوين IP للبريد الصادر')}
                    subtitle={bi(
                      locale,
                      'Configured directly via JSON outbound IP policy.',
                      'يُضبط مباشرة عبر سياسة عناوين IP الصادرة بصيغة JSON.',
                    )}
                    actions={
                      <Button
                        size="sm"
                        variant="ghost"
                        onClick={() => {
                          if (!useRawJson) {
                            const draft: MailIpPolicy = {
                              mode: ipPolicy.mode,
                              ...(defaultIpv4.trim() ? { defaultIpv4: defaultIpv4.trim() } : {}),
                              ...(defaultIpv6.trim() ? { defaultIpv6: defaultIpv6.trim() } : {}),
                              ...(defaultHelo.trim() ? { defaultHelo: defaultHelo.trim() } : {}),
                              domainOverrides: ipPolicy.domainOverrides,
                            };
                            setRawJsonDraft(JSON.stringify(draft, null, 2));
                          }
                          setUseRawJson((prev) => !prev);
                        }}
                      >
                        {useRawJson
                          ? bi(locale, 'Structured editor', 'المحرر المنظم')
                          : bi(locale, 'Raw JSON editor', 'محرر JSON مباشر')}
                      </Button>
                    }
                  />
                  <CardBody>
                    <LiveFormNotice form={ipForm} className="mb-4" />
                    {useRawJson ? (
                      <Field label={bi(locale, 'Mail IP policy JSON', 'بيانات JSON لسياسة IP البريد')}>
                        {({ id, describedBy }) => (
                          <Textarea
                            id={id}
                            aria-describedby={describedBy}
                            technicalLtr
                            rows={12}
                            value={rawJsonDraft}
                            onChange={(e) => setRawJsonDraft(e.target.value)}
                          />
                        )}
                      </Field>
                    ) : (
                      <div className="space-y-4">
                        <div className="grid grid-cols-1 sm:grid-cols-2 gap-4">
                          <Field label={bi(locale, 'IP selection mode', 'وضع اختيار IP')}>
                            {({ id, describedBy }) => (
                              <Select
                                id={id}
                                ariaDescribedBy={describedBy}
                                value={ipPolicy.mode}
                                onValueChange={(val) =>
                                  setIpPolicy({ ...ipPolicy, mode: val as OutboundIpMode })
                                }
                                options={[
                                  {
                                    value: 'server-default',
                                    label: bi(locale, 'Server default IP', 'عنوان IP الافتراضي للخادم'),
                                  },
                                  {
                                    value: 'account-ip',
                                    label: bi(locale, 'Dedicated account IP', 'عنوان IP المخصص للحساب'),
                                  },
                                  {
                                    value: 'domain-ip',
                                    label: bi(locale, 'Domain IP', 'عنوان IP النطاق'),
                                  },
                                  {
                                    value: 'custom-map',
                                    label: bi(locale, 'Custom domain map', 'خريطة نطاقات مخصصة'),
                                  },
                                ]}
                              />
                            )}
                          </Field>
                          <Field label={bi(locale, 'Default outbound IPv4', 'عنوان IPv4 الافتراضي للصادر')}>
                            {({ id, describedBy }) => (
                              <Input
                                id={id}
                                aria-describedby={describedBy}
                                technicalLtr
                                value={defaultIpv4}
                                onChange={(e) => setDefaultIpv4(e.target.value)}
                                placeholder={quality?.addresses.find((a) => a.version === 4)?.address ?? ''}
                              />
                            )}
                          </Field>
                          <Field label={bi(locale, 'Default outbound IPv6', 'عنوان IPv6 الافتراضي للصادر')}>
                            {({ id, describedBy }) => (
                              <Input
                                id={id}
                                aria-describedby={describedBy}
                                technicalLtr
                                value={defaultIpv6}
                                onChange={(e) => setDefaultIpv6(e.target.value)}
                              />
                            )}
                          </Field>
                          <Field label={bi(locale, 'Default HELO hostname', 'اسم مضيف HELO الافتراضي')}>
                            {({ id, describedBy }) => (
                              <Input
                                id={id}
                                aria-describedby={describedBy}
                                technicalLtr
                                value={defaultHelo}
                                onChange={(e) => setDefaultHelo(e.target.value)}
                                placeholder={quality?.helo ?? ''}
                              />
                            )}
                          </Field>
                        </div>

                        <div className="space-y-2">
                          <span className="text-muted text-[12px]">
                            {bi(
                              locale,
                              `Domain overrides (${formatNumber(ipPolicy.domainOverrides.length, locale)}) — edit full per-domain overrides in Raw JSON editor if needed.`,
                              `استثناءات النطاقات (${formatNumber(ipPolicy.domainOverrides.length, locale)}) — استخدم محرر JSON المباشر لتعديل استثناءات النطاقات التفصيلية.`,
                            )}
                          </span>
                        </div>
                      </div>
                    )}
                  </CardBody>
                  <CardFooter>
                    <Button variant="primary" loading={savingIps} onClick={() => void handleSaveMailIps()}>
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
