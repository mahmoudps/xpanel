import { ShieldCheck } from 'lucide-react';
import { useMemo, useState } from 'react';
import {
  CutNotice,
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
  type RowAction,
} from '../../../components/index.ts';
import { Bdi } from '../../../components/Bdi.tsx';
import { apiGet, apiPost, apiPut } from '../../../lib/api-client.ts';
import { useLiveForm, useLiveResource } from '../../../lib/live-resource.ts';
import { formatNumber } from '../../../lib/formatters.ts';
import { translate, useI18n } from '../../../lib/i18n.tsx';
import { checkDomains, checksToast, type QualityCheckOutcome, type QualityDomainResult } from './bulk.ts';
import {
  Textarea,
  buildBreadcrumbs,
  extractErrorMessage,
  formatTimestamp,
  type WorkspacePageProps,
} from './shared.tsx';
import { stateLabel } from '../../../lib/state-labels.ts'
import { Reputation, type ReputationView } from './Reputation.tsx'
import './messages.ts'

interface QualityDomainRow {
  domain: string;
  account: string;
  mailboxes: number;
  zone: boolean;
}

interface MailQualityResponse {
  hostname: string;
  helo: string;
  addresses: Array<{ address: string; version: 4 | 6; public: boolean }>;
  domains: QualityDomainRow[];
  truncated: boolean;
  maxCheck: number;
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

const SEVERITY = ['pass', 'unknown', 'warn', 'fail'];
const worse = (a: QualityCheckOutcome, b: QualityCheckOutcome) =>
  SEVERITY.indexOf(b.state) > SEVERITY.indexOf(a.state) ? b : a;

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
  const reputation = useLiveResource((signal) => apiGet<ReputationView>('/api/server/sec/reputation', { signal }), { everyMs: 60_000 });
  const listed = (reputation.data?.addresses ?? []).filter((row) => row.listed.length > 0).length;
  const [asking, setAsking] = useState(false);
  const askLists = async () => {
    setAsking(true);
    try {
      await apiPost('/api/server/sec/reputation/check', {});
      pushToast({ tone: 'ok', title: t('xwhmMail.reputation.asked') });
      await reputation.reload();
    } catch (err) {
      pushToast({ tone: 'bad', title: t('xwhmMail.reputation.askFailed'), description: extractErrorMessage(err, locale).message });
    } finally {
      setAsking(false);
    }
  };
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
    let timedOut = false;
    const run = await checkDomains(domainsToCheck, quality?.maxCheck ?? 50, (res) => {
      timedOut ||= res.timedOut;
      setCheckedAt(res.checkedAt);
      setCheckResults((prev) => ({ ...prev, ...Object.fromEntries(res.results.map((item) => [item.domain, item])) }));
    });
    setChecking(false);
    pushToast(checksToast(run, timedOut, locale));
  };

  const handleProvisionAuth = async (domains?: string[]) => {
    setProvisioningAuth(true);
    try {
      await apiPost('/api/dns/email-auth/batch', domains ? { domains } : {});
      pushToast({
        tone: 'ok',
        title: translate(locale, 'xwhmMail.mailQuality.spfDkimDmarcRecordsProvisioned'),
      });
      if (domains && domains.length > 0) {
        void handleRunChecks(domains);
      }
    } catch (err) {
      pushToast({
        tone: 'bad',
        title: translate(locale, 'xwhmMail.mailQuality.emailAuthProvisioningFailed'),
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
          title: translate(locale, 'xwhmMail.mailQuality.invalidJsonPayload'),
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
        title: translate(locale, 'xwhmMail.mailQuality.outboundMailIpPolicySaved'),
      });
      await loadData();
    } catch (err) {
      pushToast({
        tone: 'bad',
        title: translate(locale, 'xwhmMail.mailQuality.failedSaveMailIpPolicy'),
        description: extractErrorMessage(err, locale).message,
      });
    } finally {
      setSavingIps(false);
    }
  };

  const stateBadge = (outcome?: QualityCheckOutcome) => {
    if (!outcome) return <StatusBadge tone="neutral" label={translate(locale, 'common.pending')} />;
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
      header: translate(locale, 'xwhmMail.common.domain'),
      className: 'sm:min-w-40',
      sortValue: (r) => r.domain,
      cell: (r) => (
        <div className="flex min-w-0 flex-wrap items-baseline gap-x-2">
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
      id: 'address',
      header: translate(locale, 'xwhmMail.mailQuality.sendingAddress'),
      sortValue: (r) => (r.check ? worse(r.check.ptr, r.check.blockLists).state : 'unknown'),
      cell: (r) => (
        <div className="flex min-w-0 flex-col items-start gap-1">
          {stateBadge(r.check && worse(r.check.ptr, r.check.blockLists))}
          {r.check && r.check.ptr.state !== 'pass' && <span className="text-muted text-[12px]">PTR</span>}
          {r.check && r.check.blockLists.state !== 'pass' && (
            <span className="text-muted text-[12px]">
              {translate(locale, 'xwhmMail.mailQuality.blockLists')}
              {r.check.blockLists.detail && <Bdi className="block">{r.check.blockLists.detail}</Bdi>}
            </span>
          )}
        </div>
      ),
    },
  ];

  const rowActions: readonly RowAction<CombinedDomainRow>[] = [
    {
      id: 'check',
      action: r => (
        <Button
          size="sm"
          variant="secondary"
          loading={checking}
          onClick={() => void handleRunChecks([r.domain])}
        >
          {translate(locale, 'xwhmMail.mailQuality.check')}
        </Button>
      ),
    },
    {
      id: 'repair',
      action: r => (
        <Button
          size="sm"
          variant="ghost"
          loading={provisioningAuth}
          onClick={() => void handleProvisionAuth([r.domain])}
        >
          {translate(locale, 'xwhmMail.mailQuality.fixDns')}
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
          quality ? (
            <StatusBadge
              tone="info"
              label={
                checkedAt
                  ? translate(locale, 'xwhmMail.mailQuality.checkedCheckedat', { checkedAt: formatTimestamp(checkedAt, locale) })
                  : `HELO ${quality.helo}`
              }
            />
          ) : undefined
        }
        primaryAction={{
          label: translate(locale, 'xwhmMail.mailQuality.checkDeliverability'),
          icon: <ShieldCheck className="size-4" />,
          onClick: () => void handleRunChecks(rows.map((r) => r.domain)),
          disabled: checking || rows.length === 0,
        }}
        secondaryActions={[
          {
            id: 'provision-auth',
            label: translate(locale, 'xwhmMail.mailQuality.provisionMissingAuthDns'),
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
          title={translate(locale, 'xwhmMail.mailQuality.unableLoadMailQualityInventory')}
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
              label: translate(locale, 'xwhmMail.mailQuality.domainDeliverability'),
              content: (
                <DataTable
                  rows={rows}
                  columns={columns}
                  rowActions={rowActions}
                  getRowId={(r) => r.domain}
                  getRowLabel={(r) => r.domain}
                  selectable
                  searchable
                  searchPlaceholder={translate(locale, 'xwhmMail.common.searchDomainAccount')}
                  searchMatcher={(r, q) =>
                    r.domain.toLowerCase().includes(q) || r.account.toLowerCase().includes(q)
                  }
                  toolbarExtra={quality?.truncated && <CutNotice shown={quality.domains.length} />}
                  bulkActions={[
                    {
                      id: 'check-selected',
                      label: translate(locale, 'xwhmMail.mailQuality.runCheck'),
                      onAction: (selected) => void handleRunChecks(selected.map((r) => r.domain)),
                    },
                    {
                      id: 'auth-selected',
                      label: translate(locale, 'xwhmMail.mailQuality.provisionSpfDkimDmarc'),
                      onAction: (selected) => void handleProvisionAuth(selected.map((r) => r.domain)),
                    },
                  ]}
                  emptyTitle={translate(locale, 'xwhmMail.mailQuality.noHostedDomains')}
                  emptyDescription={translate(locale, 'xwhmMail.mailQuality.domainsAddedAccountsAppearHere')}
                />
              ),
            },
            {
              value: 'reputation',
              label: listed > 0 ? t('xwhmMail.reputation.tabWarned', { count: formatNumber(listed, locale) }) : t('xwhmMail.reputation.tab'),
              content: reputation.data ? (
                <Reputation data={reputation.data} checking={asking} onCheck={() => void askLists()} />
              ) : reputation.error ? (
                <ErrorState
                  title={translate(locale, 'xwhmMail.mailQuality.unableLoadMailQualityInventory')}
                  message={extractErrorMessage(reputation.error, locale).message}
                  onRetry={() => void reputation.reload()}
                />
              ) : (
                <TableSkeleton rows={4} columns={2} />
              ),
            },
            {
              value: 'ips',
              label: translate(locale, 'xwhmMail.mailQuality.outboundIpHeloPolicy'),
              content: (
                <Card>
                  <CardHeader
                    title={translate(locale, 'xwhmMail.mailQuality.outboundMailIpBindingPolicy')}
                    subtitle={translate(locale, 'xwhmMail.mailQuality.configuredDirectlyViaJsonOutbound')}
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
                          ? translate(locale, 'xwhmMail.mailQuality.structuredEditor')
                          : translate(locale, 'xwhmMail.mailQuality.rawJsonEditor')}
                      </Button>
                    }
                  />
                  <CardBody>
                    <LiveFormNotice form={ipForm} className="mb-4" />
                    {useRawJson ? (
                      <Field label={translate(locale, 'xwhmMail.mailQuality.mailIpPolicyJson')}>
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
                          <Field label={translate(locale, 'xwhmMail.mailQuality.ipSelectionMode')}>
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
                                    label: translate(locale, 'xwhmMail.mailQuality.serverDefaultIp'),
                                  },
                                  {
                                    value: 'account-ip',
                                    label: translate(locale, 'xwhmMail.mailQuality.dedicatedAccountIp'),
                                  },
                                  {
                                    value: 'domain-ip',
                                    label: translate(locale, 'xwhmMail.mailQuality.domainIp'),
                                  },
                                  {
                                    value: 'custom-map',
                                    label: translate(locale, 'xwhmMail.mailQuality.customDomainMap'),
                                  },
                                ]}
                              />
                            )}
                          </Field>
                          <Field label={translate(locale, 'xwhmMail.mailQuality.defaultOutboundIpv4')}>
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
                          <Field label={translate(locale, 'xwhmMail.mailQuality.defaultOutboundIpv6')}>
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
                          <Field label={translate(locale, 'xwhmMail.mailQuality.defaultHeloHostname')}>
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
                            {translate(locale, 'xwhmMail.mailQuality.domainOverridesDomainoverridescountEditFull', { domainOverridesCount: formatNumber(ipPolicy.domainOverrides.length, locale) })}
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
