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
  type RowAction,
} from '../../../components/index.ts';
import { Bdi, DateCell } from '../../../components/Bdi.tsx';
import { apiGet, apiPost, apiPut } from '../../../lib/api-client.ts';
import { useLiveForm, useLiveResource } from '../../../lib/live-resource.ts';
import { formatNumber } from '../../../lib/formatters.ts';
import { translate, useI18n } from '../../../lib/i18n.tsx';
import {
  buildBreadcrumbs,
  extractErrorMessage,
  formatTimestamp,
  type WorkspacePageProps,
} from './shared.tsx';
import { SmtpRestrictionCard } from '../security/AccessPolicies.tsx';
import { stateLabel } from '../../../lib/state-labels.ts'
import './messages.ts'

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
  observedAt: string | null;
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
        title: translate(locale, 'xwhmMail.outboundSpam.outboundRatePolicyUpdated'),
      });
      await loadData();
    } catch (err) {
      pushToast({
        tone: 'bad',
        title: translate(locale, 'xwhmMail.outboundSpam.failedSaveOutboundPolicy'),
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
            ? translate(locale, 'xwhmMail.outboundSpam.holdReleased')
            : translate(locale, 'xwhmMail.outboundSpam.heldMessagesDeleted'),
      });
      setHoldAction(null);
      void loadData();
    } catch (err) {
      pushToast({
        tone: 'bad',
        title: translate(locale, 'xwhmMail.outboundSpam.holdActionFailed'),
        description: extractErrorMessage(err, locale).message,
      });
    }
  };

  const handleAddRule = () => {
    if (!policyDraft) return;
    const target = newTarget.trim();
    const hourly = Number(newHourly);
    const daily = Number(newDaily);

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
      header: translate(locale, 'xwhmMail.outboundSpam.heldEntity'),
      sortValue: (r) => r.key,
      cell: (r) => <Bdi>{r.key}</Bdi>,
    },
    {
      id: 'scope',
      header: translate(locale, 'xwhmMail.outboundSpam.scope'),
      cell: (r) => <StatusBadge tone="warn" label={`${stateLabel(locale, r.scope)} (${stateLabel(locale, r.window)})`} />,
    },
    {
      id: 'count',
      header: translate(locale, 'xwhmMail.outboundSpam.countLimit'),
      align: 'end',
      numeric: true,
      sortValue: (r) => r.count,
      cell: (r) => `${formatNumber(r.count, locale)} / ${formatNumber(r.limit, locale)}`,
    },
    {
      id: 'at',
      header: translate(locale, 'xwhmMail.outboundSpam.held'),
      sortValue: (r) => r.at,
      cell: (r) => <DateCell>{formatTimestamp(r.at, locale)}</DateCell>,
    },
  ];

  const holdActions: readonly RowAction<OutboundHold>[] = [
    {
      id: 'release',
      action: r => (
        <Button
          size="sm"
          variant="secondary"
          onClick={() => setHoldAction({ action: 'release', hold: r })}
        >
          {translate(locale, 'xwhmMail.outboundSpam.release')}
        </Button>
      ),
    },
    {
      id: 'delete',
      action: r => (
        <Button
          size="sm"
          variant="danger"
          onClick={() => setHoldAction({ action: 'delete', hold: r })}
        >
          {translate(locale, 'common.delete')}
        </Button>
      ),
    },
  ];

  const ruleColumns: DataTableColumn<OutboundRule>[] = [
    {
      id: 'scope',
      header: translate(locale, 'xwhmMail.outboundSpam.scope'),
      sortValue: (r) => r.scope,
      cell: (r) => <StatusBadge tone="info" label={stateLabel(locale, r.scope)} />,
    },
    {
      id: 'target',
      header: translate(locale, 'xwhmMail.outboundSpam.target'),
      sortValue: (r) => r.target,
      cell: (r) => <Bdi>{r.target}</Bdi>,
    },
    {
      id: 'hourly',
      header: translate(locale, 'xwhmMail.outboundSpam.hourlyLimit'),
      align: 'end',
      numeric: true,
      sortValue: (r) => r.hourly,
      cell: (r) => formatNumber(r.hourly, locale),
    },
    {
      id: 'daily',
      header: translate(locale, 'xwhmMail.outboundSpam.dailyLimit'),
      align: 'end',
      numeric: true,
      sortValue: (r) => r.daily,
      cell: (r) => formatNumber(r.daily, locale),
    },
  ];

  const ruleActions: readonly RowAction<OutboundRule>[] = [
    {
      id: 'delete',
      action: r => (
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
      header: translate(locale, 'xwhmMail.outboundSpam.scope'),
      cell: (r) => <StatusBadge tone="neutral" label={stateLabel(locale, r.scope)} />,
    },
    {
      id: 'target',
      header: translate(locale, 'xwhmMail.outboundSpam.target'),
      sortValue: (r) => r.target,
      cell: (r) => <Bdi>{r.target}</Bdi>,
    },
    {
      id: 'hourly',
      header: translate(locale, 'xwhmMail.outboundSpam.lastHour'),
      align: 'end',
      numeric: true,
      sortValue: (r) => r.hourly,
      cell: (r) => formatNumber(r.hourly, locale),
    },
    {
      id: 'daily',
      header: translate(locale, 'xwhmMail.outboundSpam.last24h'),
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
                  ? translate(locale, 'xwhmMail.outboundSpam.rateLimitsActive')
                  : translate(locale, 'xwhmMail.outboundSpam.rateLimitsDisabled')
              }
            />
          ) : undefined
        }
        primaryAction={{
          label: translate(locale, 'xwhmMail.outboundSpam.addScopeOverride'),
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
          title={translate(locale, 'xwhmMail.outboundSpam.unableLoadOutboundProtection')}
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
              label: translate(locale, 'xwhmMail.outboundSpam.activeHoldsHoldscount', { holdsCount: formatNumber(data?.holds.length ?? 0, locale) }),
              content: (
                <DataTable
                  rows={data?.holds ?? []}
                  columns={holdColumns}
                  rowActions={holdActions}
                  getRowId={(r) => `${r.scope}:${r.window}:${r.key}`}
                  searchable
                  searchPlaceholder={translate(locale, 'xwhmMail.outboundSpam.searchHeldSendersDomains')}
                  emptyTitle={translate(locale, 'xwhmMail.outboundSpam.noActiveOutboundHolds')}
                  emptyDescription={translate(locale, 'xwhmMail.outboundSpam.sendersExceedingHourlyDailyLimits')}
                />
              ),
            },
            {
              value: 'policy',
              label: translate(locale, 'xwhmMail.outboundSpam.rateLimitsOverrides'),
              content: policyDraft ? (
                <div className="space-y-6">
                  <Card>
                    <CardHeader title={translate(locale, 'xwhmMail.outboundSpam.globalOutboundQuotas')} />
                    <CardBody>
                      <div className="space-y-4">
                        <LiveFormNotice form={policyForm} className="mb-4" />
                        <Switch
                          checked={policyDraft.enabled}
                          onCheckedChange={(checked) =>
                            setPolicyDraft({ ...policyDraft, enabled: checked })
                          }
                          label={translate(locale, 'xwhmMail.outboundSpam.enforceOutboundRateLimits')}
                        />
                        <div className="grid grid-cols-1 sm:grid-cols-2 gap-4">
                          <Field label={translate(locale, 'xwhmMail.outboundSpam.mailboxHourly')}>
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
                          <Field label={translate(locale, 'xwhmMail.outboundSpam.mailboxDaily')}>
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
                          <Field label={translate(locale, 'xwhmMail.outboundSpam.accountHourly')}>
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
                          <Field label={translate(locale, 'xwhmMail.outboundSpam.accountDaily')}>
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
                          <Field label={translate(locale, 'xwhmMail.outboundSpam.domainHourly')}>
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
                          <Field label={translate(locale, 'xwhmMail.outboundSpam.domainDaily')}>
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
                    rowActions={ruleActions}
                    getRowId={(r) => `${r.scope}:${r.target}`}
                    emptyTitle={translate(locale, 'xwhmMail.outboundSpam.noCustomOverrides')}
                    emptyDescription={translate(locale, 'xwhmMail.outboundSpam.addPerplanPeraccountPerdomainPermailbox')}
                  />
                </div>
              ) : null,
            },
            {
              value: 'usage',
              label: translate(locale, 'xwhmMail.outboundSpam.liveUsage'),
              content: (
                <DataTable
                  rows={data?.usage ?? []}
                  columns={usageColumns}
                  getRowId={(r) => `${r.scope}:${r.target}`}
                  searchable
                  searchPlaceholder={translate(locale, 'xwhmMail.outboundSpam.searchTargets')}
                  emptyTitle={translate(locale, 'xwhmMail.outboundSpam.noUsageCounters')}
                  emptyDescription={translate(locale, 'xwhmMail.outboundSpam.usageCountersAppearAccountsSend')}
                />
              ),
            },
            {
              value: 'postfix',
              label: translate(locale, 'xwhmMail.outboundSpam.postfixLimits'),
              content: (
                <Card>
                  <CardHeader
                    title={translate(locale, 'xwhmMail.outboundSpam.postfixOutboundRateParameters')}
                    subtitle={
                      serverData?.observedAt
                        ? translate(locale, 'xwhmMail.common.observedObservedat', { observedAt: formatTimestamp(serverData.observedAt, locale) })
                        : undefined
                    }
                  />
                  <CardBody>
                    <div className="grid gap-x-16 gap-y-2 @min-[50rem]/page:grid-cols-2">
                      {(serverData?.settings ?? []).map((item) => (
                        <div key={item.key} className="flex items-center justify-between gap-2">
                          <div className="flex min-w-0 flex-wrap items-baseline gap-x-2">
                            <Bdi>{item.key}</Bdi>
                            <span className="text-muted text-[12px]">
                              <Bdi>{item.observed ?? '-'}</Bdi>
                            </span>
                          </div>
                          <StatusBadge
                            className="shrink-0"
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
              label: translate(locale, 'xwhmMail.outboundSpam.directSmtp'),
              content: <SmtpRestrictionCard />,
            },
          ]}
        />
      )}

      <Dialog
        open={addRuleOpen}
        onOpenChange={setAddRuleOpen}
        title={translate(locale, 'xwhmMail.outboundSpam.addOutboundRateOverride')}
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
          <Field label={translate(locale, 'xwhmMail.outboundSpam.scope')}>
            {({ id, describedBy }) => (
              <Select
                id={id}
                ariaDescribedBy={describedBy}
                value={newScope}
                onValueChange={(val) => setNewScope(val as OutboundScope)}
                options={[
                  { value: 'domain', label: translate(locale, 'xwhmMail.outboundSpam.domain') },
                  { value: 'account', label: translate(locale, 'xwhmMail.outboundSpam.account') },
                  { value: 'mailbox', label: translate(locale, 'xwhmMail.outboundSpam.mailbox') },
                  { value: 'plan', label: translate(locale, 'xwhmMail.outboundSpam.plan') },
                ]}
              />
            )}
          </Field>
          <Field label={translate(locale, 'xwhmMail.outboundSpam.targetIdentifier')} required>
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
            <Field label={translate(locale, 'xwhmMail.outboundSpam.hourlyLimit')} required>
              {({ id, describedBy }) => (
                <Input
                  id={id}
                  aria-describedby={describedBy}
                  technicalLtr
                  type="number"
                  min={0}
                  step={1}
                  value={newHourly}
                  onChange={(e) => setNewHourly(e.target.value)}
                />
              )}
            </Field>
            <Field label={translate(locale, 'xwhmMail.outboundSpam.dailyLimit')} required>
              {({ id, describedBy }) => (
                <Input
                  id={id}
                  aria-describedby={describedBy}
                  technicalLtr
                  type="number"
                  min={0}
                  step={1}
                  value={newDaily}
                  onChange={(e) => setNewDaily(e.target.value)}
                />
              )}
            </Field>
          </div>
        </div>
      </Dialog>

      <ConfirmDialog
        reversible={false}
        open={holdAction !== null}
        onOpenChange={(open) => {
          if (!open) setHoldAction(null);
        }}
        onConfirm={handleHoldConfirm}
        destructive={holdAction?.action === 'delete'}
        title={
          holdAction?.action === 'release'
            ? translate(locale, 'xwhmMail.outboundSpam.releaseOutboundHold')
            : translate(locale, 'xwhmMail.outboundSpam.deleteHeldMessages')
        }
        description={
          holdAction
            ? holdAction.action === 'release' ? translate(locale, 'xwhmMail.outboundSpam.heldMessagesGoOutOnce') : translate(locale, 'xwhmMail.outboundSpam.heldMessagesDeletedNeverDelivered')
            : ''
        }
        targetLabel={holdAction?.hold.key ?? ''}
        confirmLabel={holdAction?.action === 'release' ? translate(locale, 'xwhmMail.outboundSpam.release') : t('common.delete')}
      />
    </div>
  );
}
