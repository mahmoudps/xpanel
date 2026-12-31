import { Check } from 'lucide-react';
import { useMemo, useState } from 'react';
import { useNavigate } from 'react-router';
import {
  Button,
  Card,
  CardBody,
  CardFooter,
  CardHeader,
  ErrorState,
  Field,
  Input,
  LiveFormNotice,
  PageHeader,
  Skeleton,
  StatusBadge,
  Switch,
  Tabs,
  useToast,
} from '../../../components/index.ts';
import { apiGet, apiPost, apiPut } from '../../../lib/api-client.ts';
import { useLiveForm, useLiveResource } from '../../../lib/live-resource.ts';
import { translate, useI18n } from '../../../lib/i18n.tsx';
import { ConfirmationBand } from '../security/shared.tsx';
import {
  Textarea,
  buildBreadcrumbs,
  describeMailxApplication,
  extractErrorMessage,
  mailxStateLabel,
  mailxStateTone,
  type MailxApplicationResult,
  type MailxSectionResponse,
  type WorkspacePageProps,
} from './shared.tsx';
import './messages.ts';

interface SpamPolicy {
  enabled: boolean;
  rejectScore: number | null;
  headerScore: number | null;
  greylistScore: number | null;
  blockedDomains: string[];
}

interface GreylistPolicy {
  domains: string[];
}

interface SpamdPolicy {
  allowedIps: string[];
  maxConnPerChild: number | null;
  children: number | null;
  timeoutTcp: number | null;
  timeoutChild: number | null;
}

interface CountryPolicy {
  blocked: string[];
}

interface CountryResponse extends MailxSectionResponse<CountryPolicy> {
  geoip?: {
    installed: boolean;
    month: string | null;
  };
}

function parseLines(text: string): string[] {
  return text
    .split(/[\n,]+/)
    .map((line) => line.trim())
    .filter(Boolean);
}

function parseNullableNumber(raw: string): number | null {
  const trimmed = raw.trim();
  if (!trimmed) return null;
  const num = Number(trimmed);
  return Number.isFinite(num) ? num : null;
}

export function NoSpamFilter({ onOpen }: { readonly onOpen: () => void }) {
  const { t } = useI18n();
  return (
    <ConfirmationBand
      title={t('xwhmMail.inboundSpam.noFilter')}
      action={<Button variant="primary" onClick={onOpen}>{t('xwhmMail.inboundSpam.openSoftwareCenter')}</Button>}
    >
      <p>{t('xwhmMail.inboundSpam.noFilterHint')}</p>
      <p>{t('xwhmMail.inboundSpam.noFilterSystems')}</p>
    </ConfirmationBand>
  );
}

export function InboundSpamPage({ surface, section, page }: WorkspacePageProps) {
  const { locale, t, tPage, tSection } = useI18n();
  const { pushToast } = useToast();
  const navigate = useNavigate();

  const [activeTab, setActiveTab] = useState('filtering');
  const [saving, setSaving] = useState(false);
  const [applying, setApplying] = useState(false);

  const sections = useLiveResource(async (signal) => {
    const [spam, greylist, spamd, country] = await Promise.all([
      apiGet<MailxSectionResponse<SpamPolicy>>('/api/server/mailx/spam', { signal }),
      apiGet<MailxSectionResponse<GreylistPolicy>>('/api/server/mailx/greylist', { signal }),
      apiGet<MailxSectionResponse<SpamdPolicy>>('/api/server/mailx/spamd', { signal }),
      apiGet<CountryResponse>('/api/server/mailx/country', { signal }),
    ]);
    return { spam, greylist, spamd, country };
  });
  const { loading, reload: loadAll } = sections;
  const error = sections.error ? extractErrorMessage(sections.error, locale).message : null;
  const spamRes = sections.data?.spam ?? null;
  const greylistRes = sections.data?.greylist ?? null;
  const spamdRes = sections.data?.spamd ?? null;
  const countryRes = sections.data?.country ?? null;

  const savedSpam = useMemo(
    () =>
      spamRes
        ? {
            enabled: spamRes.policy.enabled,
            headerScore: spamRes.policy.headerScore !== null ? String(spamRes.policy.headerScore) : '',
            greylistScore: spamRes.policy.greylistScore !== null ? String(spamRes.policy.greylistScore) : '',
            rejectScore: spamRes.policy.rejectScore !== null ? String(spamRes.policy.rejectScore) : '',
            blockedDomainsText: spamRes.policy.blockedDomains.join('\n'),
            revision: spamRes.revision,
          }
        : null,
    [spamRes],
  );
  const spamForm = useLiveForm(savedSpam, {
    enabled: true,
    headerScore: '',
    greylistScore: '',
    rejectScore: '',
    blockedDomainsText: '',
    revision: '',
  });
  const { enabled, headerScore, greylistScore, rejectScore, blockedDomainsText } = spamForm.values;
  const setEnabled = (value: boolean) => spamForm.set('enabled', value);
  const setHeaderScore = (value: string) => spamForm.set('headerScore', value);
  const setGreylistScore = (value: string) => spamForm.set('greylistScore', value);
  const setRejectScore = (value: string) => spamForm.set('rejectScore', value);
  const setBlockedDomainsText = (value: string) => spamForm.set('blockedDomainsText', value);

  const savedGreylist = useMemo(
    () =>
      greylistRes
        ? { domainsText: greylistRes.policy.domains.join('\n'), revision: greylistRes.revision }
        : null,
    [greylistRes],
  );
  const greylistForm = useLiveForm(savedGreylist, { domainsText: '', revision: '' });
  const greylistDomainsText = greylistForm.values.domainsText;
  const setGreylistDomainsText = (value: string) => greylistForm.set('domainsText', value);

  const savedSpamd = useMemo(
    () =>
      spamdRes
        ? {
            allowedIpsText: spamdRes.policy.allowedIps.join('\n'),
            children: spamdRes.policy.children !== null ? String(spamdRes.policy.children) : '',
            maxConn: spamdRes.policy.maxConnPerChild !== null ? String(spamdRes.policy.maxConnPerChild) : '',
            timeoutTcp: spamdRes.policy.timeoutTcp !== null ? String(spamdRes.policy.timeoutTcp) : '',
            timeoutChild: spamdRes.policy.timeoutChild !== null ? String(spamdRes.policy.timeoutChild) : '',
            revision: spamdRes.revision,
          }
        : null,
    [spamdRes],
  );
  const spamdForm = useLiveForm(savedSpamd, {
    allowedIpsText: '',
    children: '',
    maxConn: '',
    timeoutTcp: '',
    timeoutChild: '',
    revision: '',
  });
  const {
    allowedIpsText,
    children: childrenDraft,
    maxConn: maxConnDraft,
    timeoutTcp: timeoutTcpDraft,
    timeoutChild: timeoutChildDraft,
  } = spamdForm.values;
  const setAllowedIpsText = (value: string) => spamdForm.set('allowedIpsText', value);
  const setChildrenDraft = (value: string) => spamdForm.set('children', value);
  const setMaxConnDraft = (value: string) => spamdForm.set('maxConn', value);
  const setTimeoutTcpDraft = (value: string) => spamdForm.set('timeoutTcp', value);
  const setTimeoutChildDraft = (value: string) => spamdForm.set('timeoutChild', value);

  const savedCountry = useMemo(
    () =>
      countryRes
        ? { blockedText: countryRes.policy.blocked.join(', '), revision: countryRes.revision }
        : null,
    [countryRes],
  );
  const countryForm = useLiveForm(savedCountry, { blockedText: '', revision: '' });
  const blockedCountriesText = countryForm.values.blockedText;
  const setBlockedCountriesText = (value: string) => countryForm.set('blockedText', value);

  const handleSaveSpam = async () => {
    if (!spamRes) return;
    setSaving(true);
    try {
      const updated = await apiPut<MailxSectionResponse<SpamPolicy>>('/api/server/mailx/spam', {
        expectedRevision: spamForm.values.revision,
        policy: {
          enabled,
          headerScore: parseNullableNumber(headerScore),
          greylistScore: parseNullableNumber(greylistScore),
          rejectScore: parseNullableNumber(rejectScore),
          blockedDomains: parseLines(blockedDomainsText),
        },
      });
      spamForm.markSaved();
      pushToast(describeMailxApplication(updated.application, locale));
      await loadAll();
    } catch (err) {
      pushToast({
        tone: 'bad',
        title: translate(locale, 'xwhmMail.common.saveFailed'),
        description: extractErrorMessage(err, locale).message,
      });
    } finally {
      setSaving(false);
    }
  };

  const handleSaveGreylist = async () => {
    if (!greylistRes) return;
    setSaving(true);
    try {
      const updated = await apiPut<MailxSectionResponse<GreylistPolicy>>(
        '/api/server/mailx/greylist',
        {
          expectedRevision: greylistForm.values.revision,
          policy: {
            domains: parseLines(greylistDomainsText),
          },
        },
      );
      greylistForm.markSaved();
      pushToast(describeMailxApplication(updated.application, locale));
      await loadAll();
    } catch (err) {
      pushToast({
        tone: 'bad',
        title: translate(locale, 'xwhmMail.common.saveFailed'),
        description: extractErrorMessage(err, locale).message,
      });
    } finally {
      setSaving(false);
    }
  };

  const handleSaveSpamd = async () => {
    if (!spamdRes) return;
    setSaving(true);
    try {
      const updated = await apiPut<MailxSectionResponse<SpamdPolicy>>('/api/server/mailx/spamd', {
        expectedRevision: spamdForm.values.revision,
        policy: {
          allowedIps: parseLines(allowedIpsText),
          children: parseNullableNumber(childrenDraft),
          maxConnPerChild: parseNullableNumber(maxConnDraft),
          timeoutTcp: parseNullableNumber(timeoutTcpDraft),
          timeoutChild: parseNullableNumber(timeoutChildDraft),
        },
      });
      spamdForm.markSaved();
      pushToast(describeMailxApplication(updated.application, locale));
      await loadAll();
    } catch (err) {
      pushToast({
        tone: 'bad',
        title: translate(locale, 'xwhmMail.common.saveFailed'),
        description: extractErrorMessage(err, locale).message,
      });
    } finally {
      setSaving(false);
    }
  };

  const handleSaveCountries = async () => {
    if (!countryRes) return;
    setSaving(true);
    try {
      const codes = parseLines(blockedCountriesText).map((c) => c.toUpperCase());
      const updated = await apiPut<CountryResponse>('/api/server/mailx/country', {
        expectedRevision: countryForm.values.revision,
        policy: { blocked: codes },
      });
      countryForm.markSaved();
      pushToast(describeMailxApplication(updated.application, locale));
      await loadAll();
    } catch (err) {
      pushToast({
        tone: 'bad',
        title: translate(locale, 'xwhmMail.common.saveFailed'),
        description: extractErrorMessage(err, locale).message,
      });
    } finally {
      setSaving(false);
    }
  };

  const handleApplyAll = async () => {
    const rev =
      spamRes?.compositeRevision ??
      greylistRes?.compositeRevision ??
      spamdRes?.compositeRevision ??
      countryRes?.compositeRevision;
    if (!rev) return;
    setApplying(true);
    try {
      const res = await apiPost<{ application: MailxApplicationResult }>(
        '/api/server/mailx/apply',
        { expectedRevision: rev },
      );
      pushToast(describeMailxApplication(res.application, locale));
      void loadAll();
    } catch (err) {
      pushToast({
        tone: 'bad',
        title: translate(locale, 'xwhmMail.common.applyFailed'),
        description: extractErrorMessage(err, locale).message,
      });
    } finally {
      setApplying(false);
    }
  };

  const pageTitle = tPage(surface, page.id, page.name);
  const sectionTitle = tSection(surface, section.id, section.name);

  return (
    <div className="space-y-6">
      <PageHeader
        title={pageTitle}
        subtitle={translate(locale, 'xwhmMail.inboundSpam.configureRspamdThresholdsPerdomainGreylisting')}
        breadcrumbs={buildBreadcrumbs(surface, sectionTitle, pageTitle, page.route)}
        statusPill={
          spamRes ? (
            <StatusBadge
              tone={mailxStateTone(spamRes.state)}
              label={mailxStateLabel(spamRes.state, locale)}
            />
          ) : undefined
        }
        primaryAction={{
          label: translate(locale, 'xwhmMail.inboundSpam.applyMailPolicy'),
          icon: <Check className="size-4" />,
          onClick: () => void handleApplyAll(),
          disabled: applying || !spamRes,
        }}
        secondaryActions={[
          {
            id: 'refresh',
            label: t('common.refresh'),
            onSelect: () => void loadAll(),
            disabled: loading,
          },
        ]}
      />

      {spamRes?.engine?.engine === null && <NoSpamFilter onOpen={() => void navigate('/whm/software/catalog')} />}

      {error ? (
        <ErrorState
          title={translate(locale, 'xwhmMail.inboundSpam.unableLoadInboundSpamPolicy')}
          message={error}
          onRetry={() => void loadAll()}
        />
      ) : loading && !spamRes ? (
        <Skeleton heightClass="h-48" />
      ) : (
        <Tabs
          value={activeTab}
          onValueChange={setActiveTab}
          items={[
            {
              value: 'filtering',
              label: translate(locale, 'xwhmMail.inboundSpam.spamScoringBlocks'),
              content: (
                <Card>
                  <CardHeader
                    title={translate(locale, 'xwhmMail.inboundSpam.rspamdScoringThresholds')}
                    subtitle={translate(locale, 'xwhmMail.inboundSpam.configureHeaderMarkingGreylistThreshold')}
                  />
                  <CardBody>
                    <div className="space-y-4">
                      <LiveFormNotice form={spamForm} className="mb-4" />
                      <div className="grid grid-cols-1 sm:grid-cols-2 @min-[50rem]/page:grid-cols-4 gap-4">
                        <div className="flex items-end">
                          <Switch
                            checked={enabled}
                            onCheckedChange={setEnabled}
                            label={translate(locale, 'xwhmMail.inboundSpam.enableInboundSpamFiltering')}
                          />
                        </div>
                        <Field label={translate(locale, 'xwhmMail.inboundSpam.addSpamHeaderScore')}>
                          {({ id, describedBy }) => (
                            <Input
                              id={id}
                              aria-describedby={describedBy}
                              technicalLtr
                              type="number"
                              step="0.5"
                              value={headerScore}
                              onChange={(e) => setHeaderScore(e.target.value)}
                            />
                          )}
                        </Field>
                        <Field label={translate(locale, 'xwhmMail.inboundSpam.greylistScore')}>
                          {({ id, describedBy }) => (
                            <Input
                              id={id}
                              aria-describedby={describedBy}
                              technicalLtr
                              type="number"
                              step="0.5"
                              value={greylistScore}
                              onChange={(e) => setGreylistScore(e.target.value)}
                            />
                          )}
                        </Field>
                        <Field label={translate(locale, 'xwhmMail.inboundSpam.rejectScore')}>
                          {({ id, describedBy }) => (
                            <Input
                              id={id}
                              aria-describedby={describedBy}
                              technicalLtr
                              type="number"
                              step="0.5"
                              value={rejectScore}
                              onChange={(e) => setRejectScore(e.target.value)}
                            />
                          )}
                        </Field>
                      </div>
                      <Field
                        label={translate(locale, 'xwhmMail.inboundSpam.blockedSenderDomainsOnePer')}
                      >
                        {({ id, describedBy }) => (
                          <Textarea
                            id={id}
                            aria-describedby={describedBy}
                            technicalLtr
                            rows={5}
                            value={blockedDomainsText}
                            onChange={(e) => setBlockedDomainsText(e.target.value)}
                            placeholder="spam-example.com"
                          />
                        )}
                      </Field>
                    </div>
                  </CardBody>
                  <CardFooter>
                    <Button variant="primary" loading={saving} onClick={() => void handleSaveSpam()}>
                      {t('common.save')}
                    </Button>
                  </CardFooter>
                </Card>
              ),
            },
            {
              value: 'greylist',
              label: translate(locale, 'xwhmMail.inboundSpam.greylisting'),
              content: (
                <Card>
                  <CardHeader
                    title={translate(locale, 'xwhmMail.inboundSpam.perdomainGreylistTargets')}
                    subtitle={translate(locale, 'xwhmMail.inboundSpam.specifyRecipientDomainsSubjectedTemporary')}
                  />
                  <CardBody>
                    <LiveFormNotice form={greylistForm} className="mb-4" />
                    <Field label={translate(locale, 'xwhmMail.inboundSpam.domainsOnePerLine')}>
                      {({ id, describedBy }) => (
                        <Textarea
                          id={id}
                          aria-describedby={describedBy}
                          technicalLtr
                          rows={8}
                          value={greylistDomainsText}
                          onChange={(e) => setGreylistDomainsText(e.target.value)}
                          placeholder="example.com"
                        />
                      )}
                    </Field>
                  </CardBody>
                  <CardFooter>
                    <Button variant="primary" loading={saving} onClick={() => void handleSaveGreylist()}>
                      {t('common.save')}
                    </Button>
                  </CardFooter>
                </Card>
              ),
            },
            {
              value: 'spamd',
              label: translate(locale, 'xwhmMail.inboundSpam.spamdDaemon'),
              content: (
                <Card>
                  <CardHeader title={translate(locale, 'xwhmMail.inboundSpam.spamassassinSpamdTuning')} />
                  <CardBody>
                    <div className="space-y-4">
                      <LiveFormNotice form={spamdForm} className="mb-4" />
                      <div className="grid grid-cols-1 sm:grid-cols-2 gap-4">
                        <Field label={translate(locale, 'xwhmMail.inboundSpam.maxChildWorkers')}>
                          {({ id, describedBy }) => (
                            <Input
                              id={id}
                              aria-describedby={describedBy}
                              technicalLtr
                              type="number"
                              min={1}
                              value={childrenDraft}
                              onChange={(e) => setChildrenDraft(e.target.value)}
                            />
                          )}
                        </Field>
                        <Field label={translate(locale, 'xwhmMail.inboundSpam.maxConnectionsPerChild')}>
                          {({ id, describedBy }) => (
                            <Input
                              id={id}
                              aria-describedby={describedBy}
                              technicalLtr
                              type="number"
                              min={1}
                              value={maxConnDraft}
                              onChange={(e) => setMaxConnDraft(e.target.value)}
                            />
                          )}
                        </Field>
                        <Field label={translate(locale, 'xwhmMail.inboundSpam.tcpTimeoutSeconds')}>
                          {({ id, describedBy }) => (
                            <Input
                              id={id}
                              aria-describedby={describedBy}
                              technicalLtr
                              type="number"
                              min={1}
                              value={timeoutTcpDraft}
                              onChange={(e) => setTimeoutTcpDraft(e.target.value)}
                            />
                          )}
                        </Field>
                        <Field label={translate(locale, 'xwhmMail.inboundSpam.childTimeoutSeconds')}>
                          {({ id, describedBy }) => (
                            <Input
                              id={id}
                              aria-describedby={describedBy}
                              technicalLtr
                              type="number"
                              min={1}
                              value={timeoutChildDraft}
                              onChange={(e) => setTimeoutChildDraft(e.target.value)}
                            />
                          )}
                        </Field>
                      </div>
                      <Field label={translate(locale, 'xwhmMail.inboundSpam.allowedClientIpsCidrsOne')}>
                        {({ id, describedBy }) => (
                          <Textarea
                            id={id}
                            aria-describedby={describedBy}
                            technicalLtr
                            rows={4}
                            value={allowedIpsText}
                            onChange={(e) => setAllowedIpsText(e.target.value)}
                            placeholder="127.0.0.1"
                          />
                        )}
                      </Field>
                    </div>
                  </CardBody>
                  <CardFooter>
                    <Button variant="primary" loading={saving} onClick={() => void handleSaveSpamd()}>
                      {t('common.save')}
                    </Button>
                  </CardFooter>
                </Card>
              ),
            },
            {
              value: 'country',
              label: translate(locale, 'xwhmMail.inboundSpam.countryBlocking'),
              content: (
                <Card>
                  <CardHeader
                    title={translate(locale, 'xwhmMail.inboundSpam.geoipCountryBlocks')}
                    actions={
                      countryRes?.geoip ? (
                        <StatusBadge
                          tone={countryRes.geoip.installed ? 'ok' : 'warn'}
                          label={
                            countryRes.geoip.installed
                              ? translate(locale, 'xwhmMail.inboundSpam.geoipReady', {
                                  month: countryRes.geoip.month ?? translate(locale, 'xwhmMail.inboundSpam.geoipCurrentMonth'),
                                })
                              : translate(locale, 'xwhmMail.inboundSpam.geoipDatabaseMissing')
                          }
                        />
                      ) : undefined
                    }
                  />
                  <CardBody>
                    <LiveFormNotice form={countryForm} className="mb-4" />
                    <Field
                      label={translate(locale, 'xwhmMail.inboundSpam.blockedIsoCountryCodesComma')}
                    >
                      {({ id, describedBy }) => (
                        <Textarea
                          id={id}
                          aria-describedby={describedBy}
                          technicalLtr
                          rows={4}
                          value={blockedCountriesText}
                          onChange={(e) => setBlockedCountriesText(e.target.value)}
                          placeholder="AA, BB"
                        />
                      )}
                    </Field>
                  </CardBody>
                  <CardFooter>
                    <Button variant="primary" loading={saving} onClick={() => void handleSaveCountries()}>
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
