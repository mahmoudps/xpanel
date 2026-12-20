import { Plus } from 'lucide-react';
import { useMemo, useState } from 'react';
import {
  Button,
  Card,
  CardBody,
  CardFooter,
  CardHeader,
  ConfirmDialog,
  DataTable,
  Dialog,
  ErrorState,
  Field,
  Input,
  LiveFormNotice,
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
import { apiGet, apiPost, apiPut } from '../../../lib/api-client.ts';
import { useLiveForm, useLiveResource } from '../../../lib/live-resource.ts';
import { formatNumber } from '../../../lib/formatters.ts';
import { useI18n } from '../../../lib/i18n.tsx';
import {
  bi,
  buildBreadcrumbs,
  extractErrorMessage,
  formatTimestamp,
  type WorkspacePageProps,
} from './shared.tsx';
import { SmtpRestrictionCard } from '../security/AccessPolicies.tsx';
import { stateLabel } from '../../../lib/state-labels.ts'

type OutboundScope = 'plan' | 'account' | 'domain' | 'mailbox';

interface OutboundRule {
  scope: OutboundScope;
  target: string;
  hourly: number;
  daily: number;
}

interface OutboundPolicy {
  enabled: boolean;
  mailboxHourly: number;
  mailboxDaily: number;
  accountHourly: number;
  accountDaily: number;
  domainHourly: number;
  domainDaily: number;
  rules: OutboundRule[];
}

interface OutboundHold {
  key: string;
  scope: OutboundScope;
  window: 'hourly' | 'daily';
  count: number;
  limit: number;
  at: string;
}

interface OutboundUsage {
  scope: OutboundScope;
  target: string;
  hourly: number;
  daily: number;
}

interface OutboundSpamResponse {
  revision: string;
  policy: OutboundPolicy;
  holds: OutboundHold[];
  usage: OutboundUsage[];
}

interface OutboundServerSetting {
  key: string;
  observed: string | null;
  desired: string | null;
  state: 'match' | 'drift' | 'not-managed' | 'unknown';
}

interface OutboundServerResponse {
  host: string;
  observedAt: string;
  settings: OutboundServerSetting[];
}

export function OutboundSpamPage({ surface, section, page }: WorkspacePageProps) {
  const { locale, t, tPage, tSection } = useI18n();
  const { pushToast } = useToast();

  const [activeTab, setActiveTab] = useState('holds');
  const outbound = useLiveResource(async (signal) => {
    const [spam, server] = await Promise.all([
      apiGet<OutboundSpamResponse>('/api/server/sec/outbound-spam', { signal }),
      apiGet<OutboundServerResponse>('/api/server/mail-server/outbound', { signal }),
    ]);
    return { spam, server };
  });
  const { loading, reload: loadData } = outbound;
  const error = outbound.error ? extractErrorMessage(outbound.error, locale).message : null;
  const data = outbound.data?.spam ?? null;
  const serverData = outbound.data?.server ?? null;
  const savedPolicy = useMemo(
    () => (data ? { policy: data.policy as OutboundPolicy | null, revision: data.revision } : null),
    [data],
  );
  const policyForm = useLiveForm(savedPolicy, { policy: null, revision: '' });
  const policyDraft = policyForm.values.policy;
  const setPolicyDraft = (value: OutboundPolicy) => policyForm.set('policy', value);
  const [saving, setSaving] = useState(false);

  const [holdAction, setHoldAction] = useState<{
    action: 'release' | 'delete';
    hold: OutboundHold;
  } | null>(null);

  const [addRuleOpen, setAddRuleOpen] = useState(false);
  const [newScope, setNewScope] = useState<OutboundScope>('domain');
  const [newTarget, setNewTarget] = useState('');
  const [newHourly, setNewHourly] = useState('100');
  const [newDaily, setNewDaily] = useState('500');

  const handleSavePolicy = async (nextPolicy: OutboundPolicy) => {
    if (!data) return;
    setSaving(true);
    try {
      await apiPut<OutboundSpamResponse>('/api/server/sec/outbound-spam', {
        expectedRevision: policyForm.values.revision,
        policy: nextPolicy,
      });
      policyForm.markSaved();
      pushToast({
        tone: 'ok',
        title: bi(locale, 'Outbound rate policy updated', 'تم تحديث سياسة معدل الصادر'),
      });
      await loadData();
    } catch (err) {
      pushToast({
        tone: 'bad',
        title: bi(locale, 'Failed to save outbound policy', 'تعذر حفظ سياسة الصادر'),
        description: extractErrorMessage(err, locale).message,
      });
    } finally {
      setSaving(false);
    }
  };

  const handleHoldConfirm = async () => {
    if (!holdAction) return;
    try {
      const endpoint =
        holdAction.action === 'release'
          ? '/api/server/mail/outbound/holds/release'
          : '/api/server/mail/outbound/holds/delete';
      await apiPost(endpoint, { key: holdAction.hold.key });
      pushToast({
        tone: 'ok',
        title:
          holdAction.action === 'release'
            ? bi(locale, 'Hold released', 'تم فك التعليق')
            : bi(locale, 'Held messages deleted', 'تم حذف الرسائل المعلقة'),
      });
      setHoldAction(null);
      void loadData();
    } catch (err) {
      pushToast({
        tone: 'bad',
        title: bi(locale, 'Hold action failed', 'فشل إجراء التعليق'),
        description: extractErrorMessage(err, locale).message,
      });
    }
  };

  const handleAddRule = () => {
    if (!policyDraft) return;
    const target = newTarget.trim();
    const hourly = Number.parseInt(newHourly, 10);
    const daily = Number.parseInt(newDaily, 10);
    if (!target || !Number.isFinite(hourly) || hourly < 0 || !Number.isFinite(daily) || daily < 0) {
      pushToast({
        tone: 'bad',
        title: bi(locale, 'Invalid rule fields', 'حقول قاعدة غير صالحة'),
      });
      return;
    }

    const updated: OutboundPolicy = {
      ...policyDraft,
      rules: [
        ...policyDraft.rules.filter((r) => !(r.scope === newScope && r.target === target)),
        { scope: newScope, target, hourly, daily },
      ],
    };
    setPolicyDraft(updated);
    setAddRuleOpen(false);
    setNewTarget('');
    void handleSavePolicy(updated);
  };

  const holdColumns: DataTableColumn<OutboundHold>[] = [
    {
      id: 'key',
      header: bi(locale, 'Held entity', 'الكيان المعلق'),
      sortValue: (r) => r.key,
      cell: (r) => <Bdi>{r.key}</Bdi>,
    },
    {
      id: 'scope',
      header: bi(locale, 'Scope', 'النطاق'),
      cell: (r) => <StatusBadge tone="warn" label={`${r.scope} (${r.window})`} />,
    },
    {
      id: 'count',
      header: bi(locale, 'Count / limit', 'العدد / الحد'),
      align: 'end',
      numeric: true,
      sortValue: (r) => r.count,
      cell: (r) => `${formatNumber(r.count, locale)} / ${formatNumber(r.limit, locale)}`,
    },
    {
      id: 'at',
      header: bi(locale, 'Held at', 'تاريخ التعليق'),
      sortValue: (r) => r.at,
      cell: (r) => formatTimestamp(r.at, locale),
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
            onClick={() => setHoldAction({ action: 'release', hold: r })}
          >
            {bi(locale, 'Release', 'فك التعليق')}
          </Button>
          <Button
            size="sm"
            variant="danger"
            onClick={() => setHoldAction({ action: 'delete', hold: r })}
          >
            {bi(locale, 'Delete', 'حذف')}
          </Button>
        </div>
      ),
    },
  ];

  const ruleColumns: DataTableColumn<OutboundRule>[] = [
    {
      id: 'scope',
      header: bi(locale, 'Scope', 'النطاق'),
      sortValue: (r) => r.scope,
      cell: (r) => <StatusBadge tone="info" label={stateLabel(locale, r.scope)} />,
    },
    {
      id: 'target',
      header: bi(locale, 'Target', 'الهدف'),
      sortValue: (r) => r.target,
      cell: (r) => <Bdi>{r.target}</Bdi>,
    },
    {
      id: 'hourly',
      header: bi(locale, 'Hourly limit', 'الحد الساعي'),
      align: 'end',
      numeric: true,
      sortValue: (r) => r.hourly,
      cell: (r) => formatNumber(r.hourly, locale),
    },
    {
      id: 'daily',
      header: bi(locale, 'Daily limit', 'الحد اليومي'),
      align: 'end',
      numeric: true,
      sortValue: (r) => r.daily,
      cell: (r) => formatNumber(r.daily, locale),
    },
    {
      id: 'actions',
      header: t('common.actions'),
      align: 'end',
      cell: (r) => (
        <Button
          size="sm"
          variant="ghost"
          onClick={() => {
            if (!policyDraft) return;
            const next = {
              ...policyDraft,
              rules: policyDraft.rules.filter(
                (item) => !(item.scope === r.scope && item.target === r.target),
              ),
            };
            setPolicyDraft(next);
            void handleSavePolicy(next);
          }}
        >
          {t('common.delete')}
        </Button>
      ),
    },
  ];

  const usageColumns: DataTableColumn<OutboundUsage>[] = [
    {
      id: 'scope',
      header: bi(locale, 'Scope', 'النطاق'),
      cell: (r) => <StatusBadge tone="neutral" label={stateLabel(locale, r.scope)} />,
    },
    {
      id: 'target',
      header: bi(locale, 'Target', 'الهدف'),
      sortValue: (r) => r.target,
      cell: (r) => <Bdi>{r.target}</Bdi>,
    },
    {
      id: 'hourly',
      header: bi(locale, 'Last hour', 'آخر ساعة'),
      align: 'end',
      numeric: true,
      sortValue: (r) => r.hourly,
      cell: (r) => formatNumber(r.hourly, locale),
    },
    {
      id: 'daily',
      header: bi(locale, 'Last 24h', 'آخر 24 ساعة'),
      align: 'end',
      numeric: true,
      sortValue: (r) => r.daily,
      cell: (r) => formatNumber(r.daily, locale),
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
              tone={data.policy.enabled ? 'ok' : 'warn'}
              label={
                data.policy.enabled
                  ? bi(locale, 'Rate limits active', 'حدود الإرسال نشطة')
                  : bi(locale, 'Rate limits disabled', 'حدود الإرسال معطلة')
              }
            />
          ) : undefined
        }
        primaryAction={{
          label: bi(locale, 'Add scope override', 'إضافة استثناء نطاق'),
          icon: <Plus className="size-4" />,
          onClick: () => setAddRuleOpen(true),
          disabled: !policyDraft,
        }}
        secondaryActions={[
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
          title={bi(locale, 'Unable to load outbound protection', 'تعذر تحميل حماية الصادر')}
          message={error}
          onRetry={() => void loadData()}
        />
      ) : loading && !data ? (
        <TableSkeleton rows={5} columns={5} />
      ) : (
        <Tabs
          value={activeTab}
          onValueChange={setActiveTab}
          items={[
            {
              value: 'holds',
              label: bi(
                locale,
                `Active holds (${formatNumber(data?.holds.length ?? 0, locale)})`,
                `التعليقات النشطة (${formatNumber(data?.holds.length ?? 0, locale)})`,
              ),
              content: (
                <DataTable
                  rows={data?.holds ?? []}
                  columns={holdColumns}
                  getRowId={(r) => `${r.scope}:${r.window}:${r.key}`}
                  searchable
                  searchPlaceholder={bi(locale, 'Search held senders or domains', 'ابحث عن المرسلين أو النطاقات المعلقة')}
                  emptyTitle={bi(locale, 'No active outbound holds', 'لا توجد تعليقات صادر نشطة')}
                  emptyDescription={bi(
                    locale,
                    'Senders exceeding hourly or daily limits appear here for release or deletion.',
                    'يظهر المرسلون الذين يتجاوزون الحدود الساعية أو اليومية هنا لفك التعليق أو الحذف.',
                  )}
                />
              ),
            },
            {
              value: 'policy',
              label: bi(locale, 'Rate limits & overrides', 'الحدود والاستثناءات'),
              content: policyDraft ? (
                <div className="space-y-6">
                  <Card>
                    <CardHeader title={bi(locale, 'Global outbound quotas', 'حصص الإرسال الصادر العامة')} />
                    <CardBody>
                      <div className="space-y-4">
                        <LiveFormNotice form={policyForm} className="mb-4" />
                        <Switch
                          checked={policyDraft.enabled}
                          onCheckedChange={(checked) =>
                            setPolicyDraft({ ...policyDraft, enabled: checked })
                          }
                          label={bi(locale, 'Enforce outbound rate limits', 'تطبيق حدود معدل الإرسال الصادر')}
                        />
                        <div className="grid grid-cols-1 sm:grid-cols-2 gap-4">
                          <Field label={bi(locale, 'Mailbox hourly', 'الساعة لصندوق البريد')}>
                            {({ id, describedBy }) => (
                              <Input
                                id={id}
                                aria-describedby={describedBy}
                                technicalLtr
                                type="number"
                                min={0}
                                value={String(policyDraft.mailboxHourly)}
                                onChange={(e) =>
                                  setPolicyDraft({
                                    ...policyDraft,
                                    mailboxHourly: Number.parseInt(e.target.value || '0', 10) || 0,
                                  })
                                }
                              />
                            )}
                          </Field>
                          <Field label={bi(locale, 'Mailbox daily', 'اليومي لصندوق البريد')}>
                            {({ id, describedBy }) => (
                              <Input
                                id={id}
                                aria-describedby={describedBy}
                                technicalLtr
                                type="number"
                                min={0}
                                value={String(policyDraft.mailboxDaily)}
                                onChange={(e) =>
                                  setPolicyDraft({
                                    ...policyDraft,
                                    mailboxDaily: Number.parseInt(e.target.value || '0', 10) || 0,
                                  })
                                }
                              />
                            )}
                          </Field>
                          <Field label={bi(locale, 'Account hourly', 'الساعة للحساب')}>
                            {({ id, describedBy }) => (
                              <Input
                                id={id}
                                aria-describedby={describedBy}
                                technicalLtr
                                type="number"
                                min={0}
                                value={String(policyDraft.accountHourly)}
                                onChange={(e) =>
                                  setPolicyDraft({
                                    ...policyDraft,
                                    accountHourly: Number.parseInt(e.target.value || '0', 10) || 0,
                                  })
                                }
                              />
                            )}
                          </Field>
                          <Field label={bi(locale, 'Account daily', 'اليومي للحساب')}>
                            {({ id, describedBy }) => (
                              <Input
                                id={id}
                                aria-describedby={describedBy}
                                technicalLtr
                                type="number"
                                min={0}
                                value={String(policyDraft.accountDaily)}
                                onChange={(e) =>
                                  setPolicyDraft({
                                    ...policyDraft,
                                    accountDaily: Number.parseInt(e.target.value || '0', 10) || 0,
                                  })
                                }
                              />
                            )}
                          </Field>
                          <Field label={bi(locale, 'Domain hourly', 'الساعة للنطاق')}>
                            {({ id, describedBy }) => (
                              <Input
                                id={id}
                                aria-describedby={describedBy}
                                technicalLtr
                                type="number"
                                min={0}
                                value={String(policyDraft.domainHourly)}
                                onChange={(e) =>
                                  setPolicyDraft({
                                    ...policyDraft,
                                    domainHourly: Number.parseInt(e.target.value || '0', 10) || 0,
                                  })
                                }
                              />
                            )}
                          </Field>
                          <Field label={bi(locale, 'Domain daily', 'اليومي للنطاق')}>
                            {({ id, describedBy }) => (
                              <Input
                                id={id}
                                aria-describedby={describedBy}
                                technicalLtr
                                type="number"
                                min={0}
                                value={String(policyDraft.domainDaily)}
                                onChange={(e) =>
                                  setPolicyDraft({
                                    ...policyDraft,
                                    domainDaily: Number.parseInt(e.target.value || '0', 10) || 0,
                                  })
                                }
                              />
                            )}
                          </Field>
                        </div>
                      </div>
                    </CardBody>
                    <CardFooter>
                      <Button
                        variant="primary"
                        loading={saving}
                        onClick={() => void handleSavePolicy(policyDraft)}
                      >
                        {t('common.save')}
                      </Button>
                    </CardFooter>
                  </Card>

                  <DataTable
                    rows={policyDraft.rules}
                    columns={ruleColumns}
                    getRowId={(r) => `${r.scope}:${r.target}`}
                    emptyTitle={bi(locale, 'No custom overrides', 'لا توجد استثناءات مخصصة')}
                    emptyDescription={bi(
                      locale,
                      'Add per-plan, per-account, per-domain, or per-mailbox overrides as needed.',
                      'أضف استثناءات لكل باقة أو حساب أو نطاق أو صندوق بريد عند الحاجة.',
                    )}
                  />
                </div>
              ) : null,
            },
            {
              value: 'usage',
              label: bi(locale, 'Live usage', 'الاستخدام الحالي'),
              content: (
                <DataTable
                  rows={data?.usage ?? []}
                  columns={usageColumns}
                  getRowId={(r) => `${r.scope}:${r.target}`}
                  searchable
                  searchPlaceholder={bi(locale, 'Search targets', 'ابحث عن الأهداف')}
                  emptyTitle={bi(locale, 'No usage counters', 'لا توجد عدادات استخدام')}
                  emptyDescription={bi(
                    locale,
                    'Usage counters appear as accounts send mail.',
                    'تظهر عدادات الاستخدام عند إرسال الحسابات للبريد.',
                  )}
                />
              ),
            },
            {
              value: 'postfix',
              label: bi(locale, 'Postfix limits', 'حدود Postfix'),
              content: (
                <Card>
                  <CardHeader
                    title={bi(locale, 'Postfix outbound rate parameters', 'معاملات معدل الصادر في Postfix')}
                    subtitle={
                      serverData
                        ? bi(
                            locale,
                            `Observed ${formatTimestamp(serverData.observedAt, locale)}`,
                            `آخر رصد ${formatTimestamp(serverData.observedAt, locale)}`,
                          )
                        : undefined
                    }
                  />
                  <CardBody>
                    <div className="space-y-2">
                      {(serverData?.settings ?? []).map((item) => (
                        <div key={item.key} className="flex items-center justify-between gap-2">
                          <div className="space-y-2">
                            <Bdi>{item.key}</Bdi>
                            <span className="text-muted text-[12px]">
                              <Bdi>{item.observed ?? '-'}</Bdi>
                            </span>
                          </div>
                          <StatusBadge
                            tone={
                              item.state === 'match'
                                ? 'ok'
                                : item.state === 'drift'
                                  ? 'warn'
                                  : 'neutral'
                            }
                            label={stateLabel(locale, item.state)}
                          />
                        </div>
                      ))}
                    </div>
                  </CardBody>
                </Card>
              ),
            },
            {
              value: 'direct-smtp',
              label: bi(locale, 'Direct SMTP', 'SMTP المباشر'),
              content: <SmtpRestrictionCard />,
            },
          ]}
        />
      )}

      <Dialog
        open={addRuleOpen}
        onOpenChange={setAddRuleOpen}
        title={bi(locale, 'Add outbound rate override', 'إضافة استثناء معدل صادر')}
        footer={
          <div className="flex flex-wrap items-center gap-2">
            <Button variant="ghost" onClick={() => setAddRuleOpen(false)}>
              {t('common.cancel')}
            </Button>
            <Button variant="primary" loading={saving} onClick={handleAddRule}>
              {t('common.save')}
            </Button>
          </div>
        }
      >
        <div className="space-y-4">
          <Field label={bi(locale, 'Scope', 'النطاق')}>
            {({ id, describedBy }) => (
              <Select
                id={id}
                ariaDescribedBy={describedBy}
                value={newScope}
                onValueChange={(val) => setNewScope(val as OutboundScope)}
                options={[
                  { value: 'domain', label: bi(locale, 'Domain', 'نطاق') },
                  { value: 'account', label: bi(locale, 'Account', 'حساب') },
                  { value: 'mailbox', label: bi(locale, 'Mailbox', 'صندوق بريد') },
                  { value: 'plan', label: bi(locale, 'Plan', 'باقة') },
                ]}
              />
            )}
          </Field>
          <Field label={bi(locale, 'Target identifier', 'معرف الهدف')} required>
            {({ id, describedBy }) => (
              <Input
                id={id}
                aria-describedby={describedBy}
                technicalLtr
                value={newTarget}
                onChange={(e) => setNewTarget(e.target.value)}
                placeholder="example.com"
              />
            )}
          </Field>
          <div className="grid grid-cols-1 sm:grid-cols-2 gap-4">
            <Field label={bi(locale, 'Hourly limit', 'الحد الساعي')} required>
              {({ id, describedBy }) => (
                <Input
                  id={id}
                  aria-describedby={describedBy}
                  technicalLtr
                  type="number"
                  min={0}
                  value={newHourly}
                  onChange={(e) => setNewHourly(e.target.value)}
                />
              )}
            </Field>
            <Field label={bi(locale, 'Daily limit', 'الحد اليومي')} required>
              {({ id, describedBy }) => (
                <Input
                  id={id}
                  aria-describedby={describedBy}
                  technicalLtr
                  type="number"
                  min={0}
                  value={newDaily}
                  onChange={(e) => setNewDaily(e.target.value)}
                />
              )}
            </Field>
          </div>
        </div>
      </Dialog>

      <ConfirmDialog
        open={holdAction !== null}
        onOpenChange={(open) => {
          if (!open) setHoldAction(null);
        }}
        onConfirm={handleHoldConfirm}
        destructive={holdAction?.action === 'delete'}
        title={
          holdAction?.action === 'release'
            ? bi(locale, 'Release outbound hold', 'فك تعليق الصادر')
            : bi(locale, 'Delete held messages', 'حذف الرسائل المعلقة')
        }
        description={
          holdAction
            ? bi(
                locale,
                holdAction.action === 'release'
                  ? 'The held messages go out at once and cannot be called back.'
                  : 'The held messages are deleted and never delivered. This cannot be undone.',
                holdAction.action === 'release'
                  ? 'تُرسل الرسائل المعلقة فورًا ولا يمكن استرجاعها.'
                  : 'تُحذف الرسائل المعلقة ولن تُسلَّم أبدًا. لا يمكن التراجع.',
              )
            : ''
        }
        targetLabel={holdAction?.hold.key}
        confirmLabel={holdAction?.action === 'release' ? bi(locale, 'Release', 'فك التعليق') : t('common.delete')}
      />
    </div>
  );
}
