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
  TableSkeleton,
  Tabs,
  useToast,
  type DataTableColumn,
} from '../../../components/index.ts';
import { Bdi } from '../../../components/Bdi.tsx';
import { apiGet, apiPost, apiPut } from '../../../lib/api-client.ts';
import { useLiveForm, useLiveResource } from '../../../lib/live-resource.ts';
import { formatNumber } from '../../../lib/formatters.ts';
import { translate, useI18n } from '../../../lib/i18n.tsx';
import {
  Textarea,
  buildBreadcrumbs,
  describeMailxApplication,
  extractErrorMessage,
  formatTimestamp,
  type MailxSectionResponse,
  type WorkspacePageProps,
} from './shared.tsx';
import { stateLabel } from '../../../lib/state-labels.ts'
import './messages.ts'

interface MarketingGroup {
  id: string;
  name: string;
  count: number;
}

interface MarketingSubscriber {
  address: string;
  groups: string;
  status: 'subscribed' | 'unsubscribed';
  addedAt: string;
}

interface MarketingSuppressed {
  address: string;
  reason: string;
  at: string;
}

interface MarketingTemplate {
  id: string;
  name: string;
  subject: string;
  format: 'html' | 'text';
}

interface MarketingCampaign {
  id: string;
  name: string;
  fromAddress: string;
  fromName: string;
  subject: string;
  group: string | null;
  template: string | null;
  ratePerMinute: number;
  scheduledAt: string | null;
  status: 'draft' | 'scheduled' | 'sending' | 'paused' | 'finished';
  sent: number;
  failed: number;
  skipped: number;
  delivered: number;
  bounced: number;
  lastError: string | null;
}

interface MarketingFlow {
  id: string;
  name: string;
  group: string | null;
  enabled: boolean;
  steps: number;
  waiting: number;
  sent: number;
  failed: number;
  delivered: number;
  bounced: number;
}

interface MarketingWorkspaceResponse {
  revision: string;
  groups: MarketingGroup[];
  subscribersTotal: number;
  subscribers: MarketingSubscriber[];
  suppressedTotal: number;
  suppressed: MarketingSuppressed[];
  templates: MarketingTemplate[];
  campaigns: MarketingCampaign[];
  flows: MarketingFlow[];
}

interface MailxMarketingPolicy {
  messageRateLimit: number;
  recipientRateLimit: number;
  recipientsPerMessage: number;
  destinationRateDelay: number;
  destinationConcurrency: number;
  rateWindow: number;
}

export function MailMarketingPage({ surface, section, page }: WorkspacePageProps) {
  const { locale, t, tPage, tSection } = useI18n();
  const { pushToast } = useToast();

  const [activeTab, setActiveTab] = useState('campaigns');
  const marketing = useLiveResource(async (signal) => {
    const [workspace, throttle] = await Promise.all([
      apiGet<MarketingWorkspaceResponse>('/api/server/mail/marketing', { signal }),
      apiGet<MailxSectionResponse<MailxMarketingPolicy>>('/api/server/mailx/marketing', { signal }),
    ]);
    return { workspace, throttle };
  });
  const { loading, reload: loadData } = marketing;
  const error = marketing.error ? extractErrorMessage(marketing.error, locale).message : null;
  const data = marketing.data?.workspace ?? null;
  const throttleRes = marketing.data?.throttle ?? null;
  const savedThrottle = useMemo(
    () =>
      throttleRes
        ? { policy: throttleRes.policy as MailxMarketingPolicy | null, revision: throttleRes.revision }
        : null,
    [throttleRes],
  );
  const throttleForm = useLiveForm(savedThrottle, { policy: null, revision: '' });
  const throttleDraft = throttleForm.values.policy;
  const setThrottleDraft = (value: MailxMarketingPolicy) => throttleForm.set('policy', value);
  const [mutating, setMutating] = useState(false);
  // Create/edit dialogs send the workspace revision they opened on: a concurrent change is refused,
  // not overwritten. One-click row actions send the latest revision.
  const [dialogRevision, setDialogRevision] = useState('');
  const captureDialogRevision = () => setDialogRevision(data?.revision ?? '');

  const [campaignDialogOpen, setCampaignDialogOpenState] = useState(false);
  const setCampaignDialogOpen = (open: boolean) => {
    if (open) captureDialogRevision();
    setCampaignDialogOpenState(open);
  };
  const [campName, setCampName] = useState('');
  const [campFromName, setCampFromName] = useState('');
  const [campFromAddress, setCampFromAddress] = useState('');
  const [campSubject, setCampSubject] = useState('');
  const [campGroupChoice, setCampGroup] = useState('');
  const [campTemplateChoice, setCampTemplate] = useState('');
  const campGroup = campGroupChoice || (data?.groups[0]?.name ?? '');
  const campTemplate = campTemplateChoice || (data?.templates[0]?.name ?? '');
  const [campRate, setCampRate] = useState('30');

  const [groupDialogOpen, setGroupDialogOpenState] = useState(false);
  const setGroupDialogOpen = (open: boolean) => {
    if (open) captureDialogRevision();
    setGroupDialogOpenState(open);
  };
  const [newGroupName, setNewGroupName] = useState('');

  const [importDialogOpen, setImportDialogOpenState] = useState(false);
  const setImportDialogOpen = (open: boolean) => {
    if (open) captureDialogRevision();
    setImportDialogOpenState(open);
  };
  const [importGroupChoice, setImportGroup] = useState('');
  const importGroup = importGroupChoice || (data?.groups[0]?.name ?? '');
  const [importAddresses, setImportAddresses] = useState('');

  const [templateDialogOpen, setTemplateDialogOpenState] = useState(false);
  const setTemplateDialogOpen = (open: boolean) => {
    if (open) captureDialogRevision();
    setTemplateDialogOpenState(open);
  };
  const [tplName, setTplName] = useState('');
  const [tplSubject, setTplSubject] = useState('');
  const [tplText, setTplText] = useState('');
  const [tplHtml, setTplHtml] = useState('');

  const [testCampaign, setTestCampaign] = useState<MarketingCampaign | null>(null);
  const [testRecipient, setTestRecipient] = useState('');

  const [confirmDelete, setConfirmDelete] = useState<{
    op: string;
    payload: Record<string, unknown>;
    label: string;
  } | null>(null);

  const runAction = async (
    op: string,
    payload: Record<string, unknown>,
    successTitle: string,
    expectedRevision?: string,
  ): Promise<boolean> => {
    if (!data) return false;
    setMutating(true);
    try {
      await apiPost<MarketingWorkspaceResponse>(
        `/api/server/mail/marketing/${op}`,
        {
          expectedRevision: expectedRevision ?? data.revision,
          ...payload,
        },
      );
      pushToast({ tone: 'ok', title: successTitle });
      await loadData();
      return true;
    } catch (err) {
      pushToast({
        tone: 'bad',
        title: translate(locale, 'xwhmMail.mailMarketing.actionFailed'),
        description: extractErrorMessage(err, locale).message,
      });
      return false;
    } finally {
      setMutating(false);
    }
  };

  const handleSaveCampaign = async () => {
    const ratePerMinute = Number.parseInt(campRate, 10);
    if (
      !campName.trim() ||
      !campFromName.trim() ||
      !campFromAddress.trim() ||
      !campGroup ||
      !campTemplate
    ) {
      pushToast({
        tone: 'bad',
        title: translate(locale, 'xwhmMail.mailMarketing.completeAllRequiredCampaignFields'),
      });
      return;
    }
    const ok = await runAction(
      'campaigns/save',
      {
        name: campName.trim(),
        fromName: campFromName.trim(),
        fromAddress: campFromAddress.trim(),
        subject: campSubject.trim(),
        group: campGroup,
        template: campTemplate,
        ratePerMinute: Number.isFinite(ratePerMinute) ? ratePerMinute : 30,
      },
      translate(locale, 'xwhmMail.mailMarketing.campaignSaved'),
      dialogRevision,
    );
    if (ok) {
      setCampaignDialogOpen(false);
      setCampName('');
      setCampSubject('');
    }
  };

  const handleSaveGroup = async () => {
    if (!newGroupName.trim()) return;
    const ok = await runAction(
      'groups/add',
      { name: newGroupName.trim() },
      translate(locale, 'xwhmMail.mailMarketing.subscriberListCreated'),
      dialogRevision,
    );
    if (ok) {
      setGroupDialogOpen(false);
      setNewGroupName('');
    }
  };

  const handleImportSubscribers = async () => {
    if (!importGroup || !importAddresses.trim()) return;
    const ok = await runAction(
      'subscribers/import',
      { group: importGroup, addresses: importAddresses },
      translate(locale, 'xwhmMail.mailMarketing.subscribersImported'),
      dialogRevision,
    );
    if (ok) {
      setImportDialogOpen(false);
      setImportAddresses('');
    }
  };

  const handleSaveTemplate = async () => {
    if (!tplName.trim() || !tplSubject.trim() || !tplText.trim()) {
      pushToast({
        tone: 'bad',
        title: translate(locale, 'xwhmMail.mailMarketing.nameSubjectTextBodyRequired'),
      });
      return;
    }
    const ok = await runAction(
      'templates/save',
      {
        name: tplName.trim(),
        subject: tplSubject.trim(),
        text: tplText,
        html: tplHtml,
      },
      translate(locale, 'xwhmMail.mailMarketing.templateSaved'),
      dialogRevision,
    );
    if (ok) {
      setTemplateDialogOpen(false);
      setTplName('');
      setTplSubject('');
      setTplText('');
      setTplHtml('');
    }
  };

  const handleSaveThrottle = async () => {
    if (!throttleRes || !throttleDraft) return;
    setMutating(true);
    try {
      const updated = await apiPut<MailxSectionResponse<MailxMarketingPolicy>>(
        '/api/server/mailx/marketing',
        {
          expectedRevision: throttleForm.values.revision,
          policy: throttleDraft,
        },
      );
      throttleForm.markSaved();
      pushToast(describeMailxApplication(updated.application, locale));
      await loadData();
    } catch (err) {
      pushToast({
        tone: 'bad',
        title: translate(locale, 'xwhmMail.mailMarketing.failedSaveBulkRateLimits'),
        description: extractErrorMessage(err, locale).message,
      });
    } finally {
      setMutating(false);
    }
  };

  const campaignColumns: DataTableColumn<MarketingCampaign>[] = [
    {
      id: 'name',
      header: translate(locale, 'xwhmMail.mailMarketing.campaign'),
      sortValue: (r) => r.name,
      cell: (r) => (
        <div className="space-y-2">
          <span>{r.name}</span>
          <Bdi className="text-muted text-[12px]">{r.fromAddress}</Bdi>
        </div>
      ),
    },
    {
      id: 'group',
      header: translate(locale, 'xwhmMail.mailMarketing.listTemplate'),
      cell: (r) => `${r.group ?? '-'} • ${r.template ?? '-'}`,
    },
    {
      id: 'status',
      header: translate(locale, 'common.status'),
      sortValue: (r) => r.status,
      cell: (r) => (
        <StatusBadge
          tone={
            r.status === 'sending' || r.status === 'finished'
              ? 'ok'
              : r.status === 'scheduled' || r.status === 'paused'
                ? 'warn'
                : 'neutral'
          }
          label={stateLabel(locale, r.status)}
        />
      ),
    },
    {
      id: 'sent',
      header: translate(locale, 'xwhmMail.mailMarketing.sentFailed'),
      align: 'end',
      numeric: true,
      sortValue: (r) => r.sent,
      cell: (r) => `${formatNumber(r.sent, locale)} / ${formatNumber(r.failed, locale)}`,
    },
    {
      id: 'actions',
      header: t('common.actions'),
      align: 'end',
      cell: (r) => (
        <div className="flex flex-wrap items-center gap-2 justify-end">
          {r.status === 'draft' || r.status === 'paused' ? (
            <Button
              size="sm"
              variant="primary"
              onClick={() =>
                void runAction(
                  'campaigns/start',
                  { id: r.id },
                  translate(locale, 'xwhmMail.mailMarketing.campaignStarted'),
                )
              }
            >
              {translate(locale, 'xwhmMail.mailMarketing.start')}
            </Button>
          ) : null}
          {r.status === 'sending' || r.status === 'scheduled' ? (
            <Button
              size="sm"
              variant="secondary"
              onClick={() =>
                void runAction(
                  'campaigns/pause',
                  { id: r.id },
                  translate(locale, 'xwhmMail.mailMarketing.campaignPaused'),
                )
              }
            >
              {translate(locale, 'xwhmMail.mailMarketing.pause')}
            </Button>
          ) : null}
          <Button size="sm" variant="ghost" onClick={() => setTestCampaign(r)}>
            {translate(locale, 'xwhmMail.mailMarketing.test')}
          </Button>
          <Button
            size="sm"
            variant="ghost"
            onClick={() =>
              setConfirmDelete({
                op: 'campaigns/remove',
                payload: { id: r.id },
                label: r.name,
              })
            }
          >
            {t('common.delete')}
          </Button>
        </div>
      ),
    },
  ];

  const subscriberColumns: DataTableColumn<MarketingSubscriber>[] = [
    {
      id: 'address',
      header: translate(locale, 'xwhmMail.mailMarketing.address'),
      sortValue: (r) => r.address,
      cell: (r) => <Bdi>{r.address}</Bdi>,
    },
    {
      id: 'groups',
      header: translate(locale, 'xwhmMail.mailMarketing.lists'),
      cell: (r) => r.groups || '-',
    },
    {
      id: 'status',
      header: translate(locale, 'common.status'),
      sortValue: (r) => r.status,
      cell: (r) => (
        <StatusBadge tone={r.status === 'subscribed' ? 'ok' : 'warn'} label={stateLabel(locale, r.status)} />
      ),
    },
    {
      id: 'addedAt',
      header: translate(locale, 'xwhmMail.mailMarketing.added'),
      sortValue: (r) => r.addedAt,
      cell: (r) => formatTimestamp(r.addedAt, locale),
    },
    {
      id: 'actions',
      header: t('common.actions'),
      align: 'end',
      cell: (r) => (
        <div className="flex flex-wrap items-center gap-2 justify-end">
          <Button
            size="sm"
            variant="ghost"
            onClick={() =>
              void runAction(
                'subscribers/status',
                {
                  address: r.address,
                  status: r.status === 'subscribed' ? 'unsubscribed' : 'subscribed',
                },
                translate(locale, 'xwhmMail.mailMarketing.subscriberStatusUpdated'),
              )
            }
          >
            {r.status === 'subscribed'
              ? translate(locale, 'xwhmMail.mailMarketing.unsubscribe')
              : translate(locale, 'xwhmMail.mailMarketing.resubscribe')}
          </Button>
          <Button
            size="sm"
            variant="ghost"
            onClick={() =>
              void runAction(
                'subscribers/remove',
                { address: r.address },
                translate(locale, 'xwhmMail.mailMarketing.subscriberRemoved'),
              )
            }
          >
            {t('common.delete')}
          </Button>
        </div>
      ),
    },
  ];

  const templateColumns: DataTableColumn<MarketingTemplate>[] = [
    {
      id: 'name',
      header: translate(locale, 'xwhmMail.mailMarketing.templateName'),
      sortValue: (r) => r.name,
      cell: (r) => r.name,
    },
    {
      id: 'subject',
      header: translate(locale, 'xwhmMail.mailMarketing.subject'),
      cell: (r) => r.subject,
    },
    {
      id: 'format',
      header: translate(locale, 'xwhmMail.mailMarketing.format'),
      cell: (r) => <StatusBadge tone="info" label={r.format.toUpperCase()} />,
    },
    {
      id: 'actions',
      header: t('common.actions'),
      align: 'end',
      cell: (r) => (
        <div className="flex flex-wrap items-center gap-2 justify-end">
          <Button
            size="sm"
            variant="ghost"
            onClick={() =>
              void runAction(
                'templates/duplicate',
                { id: r.id },
                translate(locale, 'xwhmMail.mailMarketing.templateDuplicated'),
              )
            }
          >
            {translate(locale, 'xwhmMail.mailMarketing.duplicate')}
          </Button>
          <Button
            size="sm"
            variant="ghost"
            onClick={() =>
              setConfirmDelete({
                op: 'templates/remove',
                payload: { id: r.id },
                label: r.name,
              })
            }
          >
            {t('common.delete')}
          </Button>
        </div>
      ),
    },
  ];

  const flowColumns: DataTableColumn<MarketingFlow>[] = [
    {
      id: 'name',
      header: translate(locale, 'xwhmMail.mailMarketing.automationFlow'),
      sortValue: (r) => r.name,
      cell: (r) => r.name,
    },
    {
      id: 'group',
      header: translate(locale, 'xwhmMail.mailMarketing.triggerList'),
      cell: (r) => r.group ?? '-',
    },
    {
      id: 'steps',
      header: translate(locale, 'xwhmMail.mailMarketing.steps'),
      align: 'end',
      numeric: true,
      sortValue: (r) => r.steps,
      cell: (r) => formatNumber(r.steps, locale),
    },
    {
      id: 'status',
      header: translate(locale, 'xwhmMail.common.state'),
      cell: (r) => (
        <StatusBadge
          tone={r.enabled ? 'ok' : 'neutral'}
          label={r.enabled ? translate(locale, 'common.enabled') : translate(locale, 'common.disabled')}
        />
      ),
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
            onClick={() =>
              void runAction(
                'flows/toggle',
                { id: r.id },
                translate(locale, 'xwhmMail.mailMarketing.flowStateToggled'),
              )
            }
          >
            {r.enabled ? translate(locale, 'xwhmMail.mailMarketing.disable') : translate(locale, 'xwhmMail.mailMarketing.enable')}
          </Button>
          <Button
            size="sm"
            variant="ghost"
            onClick={() =>
              setConfirmDelete({
                op: 'flows/remove',
                payload: { id: r.id },
                label: r.name,
              })
            }
          >
            {t('common.delete')}
          </Button>
        </div>
      ),
    },
  ];

  const pageTitle = tPage(surface, page.id, page.name);
  const sectionTitle = tSection(surface, section.id, section.name);
  const groupOptions = (data?.groups ?? []).map((g) => ({ value: g.name, label: `${g.name} (${g.count})` }));
  const templateOptions = (data?.templates ?? []).map((tpl) => ({ value: tpl.name, label: tpl.name }));

  return (
    <div className="space-y-6">
      <PageHeader
        title={pageTitle}
        breadcrumbs={buildBreadcrumbs(surface, sectionTitle, pageTitle, page.route)}
        statusPill={
          data ? (
            <StatusBadge
              tone="info"
              label={translate(locale, 'xwhmMail.mailMarketing.subscriberstotalSubscribersSuppressedtotalSuppressed', { subscribersTotal: formatNumber(data.subscribersTotal, locale), suppressedTotal: formatNumber(data.suppressedTotal, locale) })}
            />
          ) : undefined
        }
        primaryAction={{
          label: translate(locale, 'xwhmMail.mailMarketing.newCampaign'),
          icon: <Plus className="size-4" />,
          onClick: () => setCampaignDialogOpen(true),
          disabled: !data,
        }}
        secondaryActions={[
          {
            id: 'new-list',
            label: translate(locale, 'xwhmMail.mailMarketing.newList'),
            onSelect: () => setGroupDialogOpen(true),
            disabled: !data,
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
          title={translate(locale, 'xwhmMail.mailMarketing.unableLoadMailMarketingWorkspace')}
          message={error}
          onRetry={() => void loadData()}
        />
      ) : loading && !data ? (
        <TableSkeleton rows={6} columns={5} />
      ) : (
        <Tabs
          value={activeTab}
          onValueChange={setActiveTab}
          items={[
            {
              value: 'campaigns',
              label: translate(locale, 'xwhmMail.mailMarketing.campaigns'),
              content: (
                <DataTable
                  rows={data?.campaigns ?? []}
                  columns={campaignColumns}
                  getRowId={(r) => r.id}
                  searchable
                  searchPlaceholder={translate(locale, 'xwhmMail.mailMarketing.searchCampaignSender')}
                  searchMatcher={(r, q) =>
                    r.name.toLowerCase().includes(q) || r.fromAddress.toLowerCase().includes(q)
                  }
                  emptyTitle={translate(locale, 'xwhmMail.mailMarketing.noCampaignsCreated')}
                  emptyDescription={translate(locale, 'xwhmMail.mailMarketing.createSubscriberListTemplateFirst')}
                />
              ),
            },
            {
              value: 'subscribers',
              label: translate(locale, 'xwhmMail.mailMarketing.listsSubscribers'),
              content: (
                <div className="space-y-6">
                  <DataTable
                    rows={data?.subscribers ?? []}
                    columns={subscriberColumns}
                    getRowId={(r) => r.address}
                    searchable
                    searchPlaceholder={translate(locale, 'xwhmMail.mailMarketing.searchSubscriberEmail')}
                    searchMatcher={(r, q) => r.address.toLowerCase().includes(q)}
                    toolbarExtra={
                      <div className="flex flex-wrap items-center gap-2">
                        <Button variant="secondary" onClick={() => setImportDialogOpen(true)}>
                          {translate(locale, 'xwhmMail.mailMarketing.importAddresses')}
                        </Button>
                        <Button
                          variant="ghost"
                          onClick={() =>
                            void runAction(
                              'suppressed/scan',
                              {},
                              translate(locale, 'xwhmMail.mailMarketing.invalidMxSuppressionScanFinished'),
                            )
                          }
                        >
                          {translate(locale, 'xwhmMail.mailMarketing.scanDeadMxDomains')}
                        </Button>
                      </div>
                    }
                    emptyTitle={translate(locale, 'xwhmMail.mailMarketing.noSubscribersImported')}
                    emptyDescription={translate(locale, 'xwhmMail.mailMarketing.importEmailAddressesSubscriberList')}
                  />
                </div>
              ),
            },
            {
              value: 'templates',
              label: translate(locale, 'xwhmMail.mailMarketing.templates'),
              content: (
                <DataTable
                  rows={data?.templates ?? []}
                  columns={templateColumns}
                  getRowId={(r) => r.id}
                  toolbarExtra={
                    <Button variant="secondary" onClick={() => setTemplateDialogOpen(true)}>
                      {translate(locale, 'xwhmMail.mailMarketing.newTemplate')}
                    </Button>
                  }
                  emptyTitle={translate(locale, 'xwhmMail.mailMarketing.noMessageTemplates')}
                  emptyDescription={translate(locale, 'xwhmMail.mailMarketing.createReusablePlaintextHtmlEmail')}
                />
              ),
            },
            {
              value: 'flows',
              label: translate(locale, 'xwhmMail.mailMarketing.flowsSendingLimits'),
              content: (
                <div className="space-y-6">
                  <DataTable
                    rows={data?.flows ?? []}
                    columns={flowColumns}
                    getRowId={(r) => r.id}
                    emptyTitle={translate(locale, 'xwhmMail.mailMarketing.noAutomationFlows')}
                    emptyDescription={translate(locale, 'xwhmMail.mailMarketing.flowsAutomaticallyQueueFollowupMessages')}
                  />

                  {throttleDraft ? (
                    <Card>
                      <CardHeader
                        title={translate(locale, 'xwhmMail.mailMarketing.postfixMarketingThrottleLimits')}
                        subtitle={translate(locale, 'xwhmMail.mailMarketing.serverwidePostfixPacingAppliedOutbound')}
                      />
                      <CardBody>
                        <LiveFormNotice form={throttleForm} className="mb-4" />
                        <div className="grid grid-cols-1 sm:grid-cols-2 gap-4">
                          <Field label={translate(locale, 'xwhmMail.mailMarketing.messageRateLimit0Unlimited')}>
                            {({ id, describedBy }) => (
                              <Input
                                id={id}
                                aria-describedby={describedBy}
                                technicalLtr
                                type="number"
                                min={0}
                                value={String(throttleDraft.messageRateLimit)}
                                onChange={(e) =>
                                  setThrottleDraft({
                                    ...throttleDraft,
                                    messageRateLimit: Number.parseInt(e.target.value || '0', 10) || 0,
                                  })
                                }
                              />
                            )}
                          </Field>
                          <Field label={translate(locale, 'xwhmMail.mailMarketing.recipientRateLimit')}>
                            {({ id, describedBy }) => (
                              <Input
                                id={id}
                                aria-describedby={describedBy}
                                technicalLtr
                                type="number"
                                min={0}
                                value={String(throttleDraft.recipientRateLimit)}
                                onChange={(e) =>
                                  setThrottleDraft({
                                    ...throttleDraft,
                                    recipientRateLimit: Number.parseInt(e.target.value || '0', 10) || 0,
                                  })
                                }
                              />
                            )}
                          </Field>
                          <Field label={translate(locale, 'xwhmMail.mailMarketing.recipientsPerMessage')}>
                            {({ id, describedBy }) => (
                              <Input
                                id={id}
                                aria-describedby={describedBy}
                                technicalLtr
                                type="number"
                                min={1}
                                value={String(throttleDraft.recipientsPerMessage)}
                                onChange={(e) =>
                                  setThrottleDraft({
                                    ...throttleDraft,
                                    recipientsPerMessage:
                                      Number.parseInt(e.target.value || '1', 10) || 1,
                                  })
                                }
                              />
                            )}
                          </Field>
                          <Field label={translate(locale, 'xwhmMail.mailMarketing.destinationDelaySeconds')}>
                            {({ id, describedBy }) => (
                              <Input
                                id={id}
                                aria-describedby={describedBy}
                                technicalLtr
                                type="number"
                                min={0}
                                value={String(throttleDraft.destinationRateDelay)}
                                onChange={(e) =>
                                  setThrottleDraft({
                                    ...throttleDraft,
                                    destinationRateDelay:
                                      Number.parseInt(e.target.value || '0', 10) || 0,
                                  })
                                }
                              />
                            )}
                          </Field>
                          <Field label={translate(locale, 'xwhmMail.mailMarketing.destinationConcurrency')}>
                            {({ id, describedBy }) => (
                              <Input
                                id={id}
                                aria-describedby={describedBy}
                                technicalLtr
                                type="number"
                                min={1}
                                value={String(throttleDraft.destinationConcurrency)}
                                onChange={(e) =>
                                  setThrottleDraft({
                                    ...throttleDraft,
                                    destinationConcurrency:
                                      Number.parseInt(e.target.value || '1', 10) || 1,
                                  })
                                }
                              />
                            )}
                          </Field>
                          <Field label={translate(locale, 'xwhmMail.mailMarketing.rateWindowSeconds')}>
                            {({ id, describedBy }) => (
                              <Input
                                id={id}
                                aria-describedby={describedBy}
                                technicalLtr
                                type="number"
                                min={60}
                                value={String(throttleDraft.rateWindow)}
                                onChange={(e) =>
                                  setThrottleDraft({
                                    ...throttleDraft,
                                    rateWindow: Number.parseInt(e.target.value || '60', 10) || 60,
                                  })
                                }
                              />
                            )}
                          </Field>
                        </div>
                      </CardBody>
                      <CardFooter>
                        <Button
                          variant="primary"
                          loading={mutating}
                          onClick={() => void handleSaveThrottle()}
                        >
                          {t('common.save')}
                        </Button>
                      </CardFooter>
                    </Card>
                  ) : null}
                </div>
              ),
            },
          ]}
        />
      )}

      <Dialog
        open={campaignDialogOpen}
        onOpenChange={setCampaignDialogOpen}
        title={translate(locale, 'xwhmMail.mailMarketing.createMailCampaign')}
        footer={
          <div className="flex flex-wrap items-center gap-2">
            <Button variant="ghost" onClick={() => setCampaignDialogOpen(false)}>
              {t('common.cancel')}
            </Button>
            <Button variant="primary" loading={mutating} onClick={() => void handleSaveCampaign()}>
              {t('common.save')}
            </Button>
          </div>
        }
      >
        <div className="space-y-4">
          <Field label={translate(locale, 'xwhmMail.mailMarketing.campaignName')} required>
            {({ id, describedBy }) => (
              <Input
                id={id}
                aria-describedby={describedBy}
                value={campName}
                onChange={(e) => setCampName(e.target.value)}
              />
            )}
          </Field>
          <div className="grid grid-cols-1 sm:grid-cols-2 gap-4">
            <Field label={translate(locale, 'xwhmMail.mailMarketing.name')} required>
              {({ id, describedBy }) => (
                <Input
                  id={id}
                  aria-describedby={describedBy}
                  value={campFromName}
                  onChange={(e) => setCampFromName(e.target.value)}
                />
              )}
            </Field>
            <Field label={translate(locale, 'xwhmMail.mailMarketing.emailHostedDomain')} required>
              {({ id, describedBy }) => (
                <Input
                  id={id}
                  aria-describedby={describedBy}
                  technicalLtr
                  value={campFromAddress}
                  onChange={(e) => setCampFromAddress(e.target.value)}
                  placeholder="newsletter@example.com"
                />
              )}
            </Field>
          </div>
          <Field label={translate(locale, 'xwhmMail.mailMarketing.subjectOverrideOptional')}>
            {({ id, describedBy }) => (
              <Input
                id={id}
                aria-describedby={describedBy}
                value={campSubject}
                onChange={(e) => setCampSubject(e.target.value)}
              />
            )}
          </Field>
          <div className="grid grid-cols-1 sm:grid-cols-2 gap-4">
            <Field label={translate(locale, 'xwhmMail.mailMarketing.subscriberList')} required>
              {({ id, describedBy }) => (
                <Select
                  id={id}
                  ariaDescribedBy={describedBy}
                  value={campGroup || (groupOptions[0]?.value ?? '')}
                  onValueChange={setCampGroup}
                  options={groupOptions}
                  placeholder={translate(locale, 'xwhmMail.mailMarketing.chooseList')}
                />
              )}
            </Field>
            <Field label={translate(locale, 'xwhmMail.mailMarketing.template')} required>
              {({ id, describedBy }) => (
                <Select
                  id={id}
                  ariaDescribedBy={describedBy}
                  value={campTemplate || (templateOptions[0]?.value ?? '')}
                  onValueChange={setCampTemplate}
                  options={templateOptions}
                  placeholder={translate(locale, 'xwhmMail.mailMarketing.chooseTemplate')}
                />
              )}
            </Field>
          </div>
          <Field label={translate(locale, 'xwhmMail.mailMarketing.messagesPerMinute')}>
            {({ id, describedBy }) => (
              <Input
                id={id}
                aria-describedby={describedBy}
                technicalLtr
                type="number"
                min={1}
                value={campRate}
                onChange={(e) => setCampRate(e.target.value)}
              />
            )}
          </Field>
        </div>
      </Dialog>

      <Dialog
        open={groupDialogOpen}
        onOpenChange={setGroupDialogOpen}
        title={translate(locale, 'xwhmMail.mailMarketing.createSubscriberList')}
        footer={
          <div className="flex flex-wrap items-center gap-2">
            <Button variant="ghost" onClick={() => setGroupDialogOpen(false)}>
              {t('common.cancel')}
            </Button>
            <Button variant="primary" loading={mutating} onClick={() => void handleSaveGroup()}>
              {t('common.save')}
            </Button>
          </div>
        }
      >
        <Field label={translate(locale, 'xwhmMail.mailMarketing.listName')} required>
          {({ id, describedBy }) => (
            <Input
              id={id}
              aria-describedby={describedBy}
              value={newGroupName}
              onChange={(e) => setNewGroupName(e.target.value)}
            />
          )}
        </Field>
      </Dialog>

      <Dialog
        open={importDialogOpen}
        onOpenChange={setImportDialogOpen}
        title={translate(locale, 'xwhmMail.mailMarketing.importSubscribers')}
        footer={
          <div className="flex flex-wrap items-center gap-2">
            <Button variant="ghost" onClick={() => setImportDialogOpen(false)}>
              {t('common.cancel')}
            </Button>
            <Button variant="primary" loading={mutating} onClick={() => void handleImportSubscribers()}>
              {translate(locale, 'xwhmMail.mailMarketing.import')}
            </Button>
          </div>
        }
      >
        <div className="space-y-4">
          <Field label={translate(locale, 'xwhmMail.mailMarketing.targetSubscriberList')} required>
            {({ id, describedBy }) => (
              <Select
                id={id}
                ariaDescribedBy={describedBy}
                value={importGroup || (groupOptions[0]?.value ?? '')}
                onValueChange={setImportGroup}
                options={groupOptions}
              />
            )}
          </Field>
          <Field label={translate(locale, 'xwhmMail.mailMarketing.emailAddressesOnePerLine')} required>
            {({ id, describedBy }) => (
              <Textarea
                id={id}
                aria-describedby={describedBy}
                technicalLtr
                rows={6}
                value={importAddresses}
                onChange={(e) => setImportAddresses(e.target.value)}
                placeholder="alice@example.com"
              />
            )}
          </Field>
        </div>
      </Dialog>

      <Dialog
        open={templateDialogOpen}
        onOpenChange={setTemplateDialogOpen}
        title={translate(locale, 'xwhmMail.mailMarketing.createEmailTemplate')}
        footer={
          <div className="flex flex-wrap items-center gap-2">
            <Button variant="ghost" onClick={() => setTemplateDialogOpen(false)}>
              {t('common.cancel')}
            </Button>
            <Button variant="primary" loading={mutating} onClick={() => void handleSaveTemplate()}>
              {t('common.save')}
            </Button>
          </div>
        }
      >
        <div className="space-y-4">
          <Field label={translate(locale, 'xwhmMail.mailMarketing.templateName')} required>
            {({ id, describedBy }) => (
              <Input
                id={id}
                aria-describedby={describedBy}
                value={tplName}
                onChange={(e) => setTplName(e.target.value)}
              />
            )}
          </Field>
          <Field label={translate(locale, 'xwhmMail.mailMarketing.defaultSubject')} required>
            {({ id, describedBy }) => (
              <Input
                id={id}
                aria-describedby={describedBy}
                value={tplSubject}
                onChange={(e) => setTplSubject(e.target.value)}
              />
            )}
          </Field>
          <Field label={translate(locale, 'xwhmMail.mailMarketing.plainTextBody')} required>
            {({ id, describedBy }) => (
              <Textarea
                id={id}
                aria-describedby={describedBy}
                rows={4}
                value={tplText}
                onChange={(e) => setTplText(e.target.value)}
              />
            )}
          </Field>
          <Field label={translate(locale, 'xwhmMail.mailMarketing.htmlBodyOptional')}>
            {({ id, describedBy }) => (
              <Textarea
                id={id}
                aria-describedby={describedBy}
                technicalLtr
                rows={4}
                value={tplHtml}
                onChange={(e) => setTplHtml(e.target.value)}
              />
            )}
          </Field>
        </div>
      </Dialog>

      <Dialog
        open={testCampaign !== null}
        onOpenChange={(open) => {
          if (!open) setTestCampaign(null);
        }}
        title={translate(locale, 'xwhmMail.mailMarketing.sendTestCampaignEmail')}
        footer={
          <div className="flex flex-wrap items-center gap-2">
            <Button variant="ghost" onClick={() => setTestCampaign(null)}>
              {t('common.cancel')}
            </Button>
            <Button
              variant="primary"
              loading={mutating}
              onClick={async () => {
                if (!testCampaign || !testRecipient.trim()) return;
                const ok = await runAction(
                  'campaigns/test',
                  { id: testCampaign.id, to: testRecipient.trim() },
                  translate(locale, 'xwhmMail.mailMarketing.testEmailQueued'),
                );
                if (ok) {
                  setTestCampaign(null);
                  setTestRecipient('');
                }
              }}
            >
              {translate(locale, 'xwhmMail.mailMarketing.sendTest')}
            </Button>
          </div>
        }
      >
        <Field label={translate(locale, 'xwhmMail.mailMarketing.testRecipientAddress')} required>
          {({ id, describedBy }) => (
            <Input
              id={id}
              aria-describedby={describedBy}
              technicalLtr
              value={testRecipient}
              onChange={(e) => setTestRecipient(e.target.value)}
              placeholder="tester@example.com"
            />
          )}
        </Field>
      </Dialog>

      <ConfirmDialog
        reversible={false}
        open={confirmDelete !== null}
        onOpenChange={(open) => {
          if (!open) setConfirmDelete(null);
        }}
        onConfirm={async () => {
          if (!confirmDelete) return;
          const ok = await runAction(
            confirmDelete.op,
            confirmDelete.payload,
            translate(locale, 'xwhmMail.mailMarketing.itemDeleted'),
          );
          if (ok) setConfirmDelete(null);
        }}
        destructive
        title={t('common.delete')}
        description={
          confirmDelete
            ? confirmDelete.op === 'campaigns/remove'
              ? translate(locale, 'xwhmMail.mailMarketing.campaignDeletedCannotUndone')
              : confirmDelete.op === 'templates/remove'
                ? translate(locale, 'xwhmMail.mailMarketing.templateDeletedCannotUndone')
                : translate(locale, 'xwhmMail.mailMarketing.flowStopsDeletedCannotUndone')
            : ''
        }
        targetLabel={confirmDelete?.label ?? ''}
        confirmLabel={t('common.delete')}
      />
    </div>
  );
}
