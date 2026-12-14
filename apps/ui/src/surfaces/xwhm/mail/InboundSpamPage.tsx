import { Check } from 'lucide-react';
import { useCallback, useEffect, useState } from 'react';
import {
  Button,
  Card,
  CardBody,
  CardFooter,
  CardHeader,
  ErrorState,
  Field,
  Input,
  PageHeader,
  Skeleton,
  StatusBadge,
  Switch,
  Tabs,
  useToast,
} from '../../../components/index.ts';
import { apiGet, apiPost, apiPut } from '../../../lib/api-client.ts';
import { useI18n } from '../../../lib/i18n.tsx';
import {
  Textarea,
  bi,
  buildBreadcrumbs,
  describeMailxApplication,
  extractErrorMessage,
  mailxStateLabel,
  mailxStateTone,
  type MailxApplicationResult,
  type MailxSectionResponse,
  type WorkspacePageProps,
} from './shared.tsx';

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

export function InboundSpamPage({ surface, section, page }: WorkspacePageProps) {
  const { locale, t, tPage, tSection } = useI18n();
  const { pushToast } = useToast();

  const [activeTab, setActiveTab] = useState('filtering');
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [saving, setSaving] = useState(false);
  const [applying, setApplying] = useState(false);

  const [spamRes, setSpamRes] = useState<MailxSectionResponse<SpamPolicy> | null>(null);
  const [greylistRes, setGreylistRes] = useState<MailxSectionResponse<GreylistPolicy> | null>(null);
  const [spamdRes, setSpamdRes] = useState<MailxSectionResponse<SpamdPolicy> | null>(null);
  const [countryRes, setCountryRes] = useState<CountryResponse | null>(null);

  const [enabled, setEnabled] = useState(true);
  const [headerScore, setHeaderScore] = useState('');
  const [greylistScore, setGreylistScore] = useState('');
  const [rejectScore, setRejectScore] = useState('');
  const [blockedDomainsText, setBlockedDomainsText] = useState('');

  const [greylistDomainsText, setGreylistDomainsText] = useState('');

  const [allowedIpsText, setAllowedIpsText] = useState('');
  const [childrenDraft, setChildrenDraft] = useState('');
  const [maxConnDraft, setMaxConnDraft] = useState('');
  const [timeoutTcpDraft, setTimeoutTcpDraft] = useState('');
  const [timeoutChildDraft, setTimeoutChildDraft] = useState('');

  const [blockedCountriesText, setBlockedCountriesText] = useState('');

  const loadAll = useCallback(async () => {
    setLoading(true);
    setError(null);
    try {
      const [spam, greylist, spamd, country] = await Promise.all([
        apiGet<MailxSectionResponse<SpamPolicy>>('/api/server/mailx/spam'),
        apiGet<MailxSectionResponse<GreylistPolicy>>('/api/server/mailx/greylist'),
        apiGet<MailxSectionResponse<SpamdPolicy>>('/api/server/mailx/spamd'),
        apiGet<CountryResponse>('/api/server/mailx/country'),
      ]);
      setSpamRes(spam);
      setEnabled(spam.policy.enabled);
      setHeaderScore(spam.policy.headerScore !== null ? String(spam.policy.headerScore) : '');
      setGreylistScore(spam.policy.greylistScore !== null ? String(spam.policy.greylistScore) : '');
      setRejectScore(spam.policy.rejectScore !== null ? String(spam.policy.rejectScore) : '');
      setBlockedDomainsText(spam.policy.blockedDomains.join('\n'));

      setGreylistRes(greylist);
      setGreylistDomainsText(greylist.policy.domains.join('\n'));

      setSpamdRes(spamd);
      setAllowedIpsText(spamd.policy.allowedIps.join('\n'));
      setChildrenDraft(spamd.policy.children !== null ? String(spamd.policy.children) : '');
      setMaxConnDraft(
        spamd.policy.maxConnPerChild !== null ? String(spamd.policy.maxConnPerChild) : '',
      );
      setTimeoutTcpDraft(spamd.policy.timeoutTcp !== null ? String(spamd.policy.timeoutTcp) : '');
      setTimeoutChildDraft(
        spamd.policy.timeoutChild !== null ? String(spamd.policy.timeoutChild) : '',
      );

      setCountryRes(country);
      setBlockedCountriesText(country.policy.blocked.join(', '));
    } catch (err) {
      setError(extractErrorMessage(err, locale).message);
    } finally {
      setLoading(false);
    }
  }, [locale]);

  useEffect(() => {
    void loadAll();
  }, [loadAll]);

  const handleSaveSpam = async () => {
    if (!spamRes) return;
    setSaving(true);
    try {
      const updated = await apiPut<MailxSectionResponse<SpamPolicy>>('/api/server/mailx/spam', {
        expectedRevision: spamRes.revision,
        policy: {
          enabled,
          headerScore: parseNullableNumber(headerScore),
          greylistScore: parseNullableNumber(greylistScore),
          rejectScore: parseNullableNumber(rejectScore),
          blockedDomains: parseLines(blockedDomainsText),
        },
      });
      setSpamRes(updated);
      pushToast(describeMailxApplication(updated.application, locale));
    } catch (err) {
      pushToast({
        tone: 'bad',
        title: bi(locale, 'Save failed', 'فشل الحفظ'),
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
          expectedRevision: greylistRes.revision,
          policy: {
            domains: parseLines(greylistDomainsText),
          },
        },
      );
      setGreylistRes(updated);
      pushToast(describeMailxApplication(updated.application, locale));
    } catch (err) {
      pushToast({
        tone: 'bad',
        title: bi(locale, 'Save failed', 'فشل الحفظ'),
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
        expectedRevision: spamdRes.revision,
        policy: {
          allowedIps: parseLines(allowedIpsText),
          children: parseNullableNumber(childrenDraft),
          maxConnPerChild: parseNullableNumber(maxConnDraft),
          timeoutTcp: parseNullableNumber(timeoutTcpDraft),
          timeoutChild: parseNullableNumber(timeoutChildDraft),
        },
      });
      setSpamdRes(updated);
      pushToast(describeMailxApplication(updated.application, locale));
    } catch (err) {
      pushToast({
        tone: 'bad',
        title: bi(locale, 'Save failed', 'فشل الحفظ'),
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
        expectedRevision: countryRes.revision,
        policy: { blocked: codes },
      });
      setCountryRes(updated);
      setBlockedCountriesText(updated.policy.blocked.join(', '));
      pushToast(describeMailxApplication(updated.application, locale));
    } catch (err) {
      pushToast({
        tone: 'bad',
        title: bi(locale, 'Save failed', 'فشل الحفظ'),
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
        title: bi(locale, 'Apply failed', 'فشل التطبيق'),
        description: extractErrorMessage(err, locale).message,
      });
    } finally {
      setApplying(false);
    }
  };

  const pageTitle = tPage(surface, page.id, page.name);
  const sectionTitle = tSection(surface, section.id, section.name);

  return (
    <div className="ds-stack-lg">
      <PageHeader
        title={pageTitle}
        subtitle={bi(
          locale,
          'Configure Rspamd thresholds, per-domain greylisting, spamd workers, and GeoIP country blocks.',
          'ضبط عتبات Rspamd والقائمة الرمادية للنطاقات ومعاملات spamd وحظر الدول عبر GeoIP.',
        )}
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
          label: bi(locale, 'Apply mail policy', 'تطبيق سياسة البريد'),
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

      {error ? (
        <ErrorState
          title={bi(locale, 'Unable to load inbound spam policy', 'تعذر تحميل سياسة البريد المزعج الوارد')}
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
              label: bi(locale, 'Spam scoring & blocks', 'تقييم البريد المزعج والحظر'),
              content: (
                <Card>
                  <CardHeader
                    title={bi(locale, 'Rspamd scoring thresholds', 'عتبات تقييم Rspamd')}
                    subtitle={bi(
                      locale,
                      'Configure header marking, greylist threshold, rejection threshold, and blocked sender domains.',
                      'اضبط علامات الترويسة وعتبة القائمة الرمادية وعتبة الرفض ونطاقات المرسلين المحظورة.',
                    )}
                  />
                  <CardBody>
                    <div className="ds-stack-md">
                      <Switch
                        checked={enabled}
                        onCheckedChange={setEnabled}
                        label={bi(locale, 'Enable inbound spam filtering', 'تفعيل تصفية البريد المزعج الوارد')}
                      />
                      <div className="ds-form-grid">
                        <Field label={bi(locale, 'Add spam header score', 'درجة إضافة ترويسة مزعج')}>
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
                        <Field label={bi(locale, 'Greylist score', 'درجة القائمة الرمادية')}>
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
                        <Field label={bi(locale, 'Reject score', 'درجة الرفض')}>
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
                        label={bi(locale, 'Blocked sender domains (one per line)', 'نطاقات المرسلين المحظورة (نطاق لكل سطر)')}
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
              label: bi(locale, 'Greylisting', 'القائمة الرمادية'),
              content: (
                <Card>
                  <CardHeader
                    title={bi(locale, 'Per-domain greylist targets', 'نطاقات القائمة الرمادية')}
                    subtitle={bi(
                      locale,
                      'Specify recipient domains subjected to temporary deferral on unknown senders.',
                      'حدد نطاقات المستلمين الخاضعة للتأجيل المؤقت للمرسلين غير المعروفين.',
                    )}
                  />
                  <CardBody>
                    <Field label={bi(locale, 'Domains (one per line)', 'النطاقات (نطاق لكل سطر)')}>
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
              label: bi(locale, 'Spamd daemon', 'خدمة Spamd'),
              content: (
                <Card>
                  <CardHeader title={bi(locale, 'SpamAssassin spamd tuning', 'ضبط خدمة SpamAssassin')} />
                  <CardBody>
                    <div className="ds-stack-md">
                      <div className="ds-form-grid">
                        <Field label={bi(locale, 'Max child workers', 'أقصى عدد للعمليات الفرعية')}>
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
                        <Field label={bi(locale, 'Max connections per child', 'أقصى اتصالات لكل عملية')}>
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
                        <Field label={bi(locale, 'TCP timeout (seconds)', 'مهلة TCP (بالثواني)')}>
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
                        <Field label={bi(locale, 'Child timeout (seconds)', 'مهلة العملية الفرعية (بالثواني)')}>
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
                      <Field label={bi(locale, 'Allowed client IPs / CIDRs (one per line)', 'عناوين IP المسموحة (سطر لكل عنوان)')}>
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
              label: bi(locale, 'Country blocking', 'حظر الدول'),
              content: (
                <Card>
                  <CardHeader
                    title={bi(locale, 'GeoIP country blocks', 'حظر الدول عبر GeoIP')}
                    actions={
                      countryRes?.geoip ? (
                        <StatusBadge
                          tone={countryRes.geoip.installed ? 'ok' : 'warn'}
                          label={
                            countryRes.geoip.installed
                              ? bi(
                                  locale,
                                  `GeoIP ready (${countryRes.geoip.month ?? 'current'})`,
                                  `GeoIP جاهز (${countryRes.geoip.month ?? 'الحالي'})`,
                                )
                              : bi(locale, 'GeoIP database missing', 'قاعدة GeoIP مفقودة')
                          }
                        />
                      ) : undefined
                    }
                  />
                  <CardBody>
                    <Field
                      label={bi(
                        locale,
                        'Blocked ISO country codes (comma or newline separated, e.g. KP, SY)',
                        'رموز الدول المحظورة بصيغة ISO (مفصولة بفاصلة أو سطر)',
                      )}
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
