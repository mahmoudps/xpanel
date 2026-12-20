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
import { useI18n } from '../../../lib/i18n.tsx';
import {
  Textarea,
  bi,
  buildBreadcrumbs,
  describeMailxApplication,
  extractErrorMessage,
  formatTimestamp,
  type MailxSectionResponse,
  type WorkspacePageProps,
} from './shared.tsx';
import { stateLabel } from '../../../lib/state-labels.ts'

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
        title: bi(locale, 'Action failed', 'فشل تنفيذ الإجراء'),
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
        title: bi(locale, 'Complete all required campaign fields', 'أكمل جميع حقول الحملة المطلوبة'),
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
      bi(locale, 'Campaign saved', 'تم حفظ الحملة'),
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
      bi(locale, 'Subscriber list created', 'تم إنشاء قائمة المشتركين'),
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
      bi(locale, 'Subscribers imported', 'تم استيراد المشتركين'),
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
        title: bi(locale, 'Name, subject, and text body are required', 'الاسم والموضوع والنص مطلوبة'),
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
      bi(locale, 'Template saved', 'تم حفظ القالب'),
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
        title: bi(locale, 'Failed to save bulk rate limits', 'تعذر حفظ حدود الإرسال الجماعي'),
        description: extractErrorMessage(err, locale).message,
      });
    } finally {
      setMutating(false);
    }
  };

  const campaignColumns: DataTableColumn<MarketingCampaign>[] = [
    {
      id: 'name',
      header: bi(locale, 'Campaign', 'الحملة'),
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
      header: bi(locale, 'List / Template', 'القائمة / القالب'),
      cell: (r) => `${r.group ?? '-'} • ${r.template ?? '-'}`,
    },
    {
      id: 'status',
      header: bi(locale, 'Status', 'الحالة'),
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
      header: bi(locale, 'Sent / Failed', 'المرسل / الفاشل'),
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
                  bi(locale, 'Campaign started', 'تم بدء الحملة'),
                )
              }
            >
              {bi(locale, 'Start', 'بدء')}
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
                  bi(locale, 'Campaign paused', 'تم إيقاف الحملة مؤقتاً'),
                )
              }
            >
              {bi(locale, 'Pause', 'إيقاف مؤقت')}
            </Button>
          ) : null}
          <Button size="sm" variant="ghost" onClick={() => setTestCampaign(r)}>
            {bi(locale, 'Test', 'اختبار')}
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
      header: bi(locale, 'Address', 'البريد الإلكتروني'),
      sortValue: (r) => r.address,
      cell: (r) => <Bdi>{r.address}</Bdi>,
    },
    {
      id: 'groups',
      header: bi(locale, 'Lists', 'القوائم'),
      cell: (r) => r.groups || '-',
    },
    {
      id: 'status',
      header: bi(locale, 'Status', 'الحالة'),
      sortValue: (r) => r.status,
      cell: (r) => (
        <StatusBadge tone={r.status === 'subscribed' ? 'ok' : 'warn'} label={stateLabel(locale, r.status)} />
      ),
    },
    {
      id: 'addedAt',
      header: bi(locale, 'Added', 'تاريخ الإضافة'),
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
                bi(locale, 'Subscriber status updated', 'تم تحديث حالة المشترك'),
              )
            }
          >
            {r.status === 'subscribed'
              ? bi(locale, 'Unsubscribe', 'إلغاء الاشتراك')
              : bi(locale, 'Resubscribe', 'إعادة الاشتراك')}
          </Button>
          <Button
            size="sm"
            variant="ghost"
            onClick={() =>
              void runAction(
                'subscribers/remove',
                { address: r.address },
                bi(locale, 'Subscriber removed', 'تم حذف المشترك'),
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
      header: bi(locale, 'Template name', 'اسم القالب'),
      sortValue: (r) => r.name,
      cell: (r) => r.name,
    },
    {
      id: 'subject',
      header: bi(locale, 'Subject', 'الموضوع'),
      cell: (r) => r.subject,
    },
    {
      id: 'format',
      header: bi(locale, 'Format', 'التنسيق'),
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
                bi(locale, 'Template duplicated', 'تم تكرار القالب'),
              )
            }
          >
            {bi(locale, 'Duplicate', 'تكرار')}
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
      header: bi(locale, 'Automation flow', 'مسار الأتمتة'),
      sortValue: (r) => r.name,
      cell: (r) => r.name,
    },
    {
      id: 'group',
      header: bi(locale, 'Trigger list', 'قائمة التشغيل'),
      cell: (r) => r.group ?? '-',
    },
    {
      id: 'steps',
      header: bi(locale, 'Steps', 'الخطوات'),
      align: 'end',
      numeric: true,
      sortValue: (r) => r.steps,
      cell: (r) => formatNumber(r.steps, locale),
    },
    {
      id: 'status',
      header: bi(locale, 'State', 'الحالة'),
      cell: (r) => (
        <StatusBadge
          tone={r.enabled ? 'ok' : 'neutral'}
          label={r.enabled ? bi(locale, 'Enabled', 'مفعّل') : bi(locale, 'Disabled', 'معطّل')}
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
                bi(locale, 'Flow state toggled', 'تم تبديل حالة المسار'),
              )
            }
          >
            {r.enabled ? bi(locale, 'Disable', 'تعطيل') : bi(locale, 'Enable', 'تفعيل')}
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
              label={bi(
                locale,
                `${formatNumber(data.subscribersTotal, locale)} subscribers • ${formatNumber(data.suppressedTotal, locale)} suppressed`,
                `${formatNumber(data.subscribersTotal, locale)} مشترك • ${formatNumber(data.suppressedTotal, locale)} محظور`,
              )}
            />
          ) : undefined
        }
        primaryAction={{
          label: bi(locale, 'New campaign', 'حملة جديدة'),
          icon: <Plus className="size-4" />,
          onClick: () => setCampaignDialogOpen(true),
          disabled: !data,
        }}
        secondaryActions={[
          {
            id: 'new-list',
            label: bi(locale, 'New list', 'قائمة جديدة'),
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
          title={bi(locale, 'Unable to load mail marketing workspace', 'تعذر تحميل مساحة التسويق البريدي')}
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
              label: bi(locale, 'Campaigns', 'الحملات'),
              content: (
                <DataTable
                  rows={data?.campaigns ?? []}
                  columns={campaignColumns}
                  getRowId={(r) => r.id}
                  searchable
                  searchPlaceholder={bi(locale, 'Search campaign or sender', 'ابحث باسم الحملة أو المرسل')}
                  searchMatcher={(r, q) =>
                    r.name.toLowerCase().includes(q) || r.fromAddress.toLowerCase().includes(q)
                  }
                  emptyTitle={bi(locale, 'No campaigns created', 'لا توجد حملات بريدية')}
                  emptyDescription={bi(
                    locale,
                    'Create a subscriber list and template first, then schedule or launch a campaign.',
                    'أنشئ قائمة مشتركين وقالباً أولاً، ثم جدول أو أطلق حملة.',
                  )}
                />
              ),
            },
            {
              value: 'subscribers',
              label: bi(locale, 'Lists & subscribers', 'القوائم والمشتركون'),
              content: (
                <div className="space-y-6">
                  <DataTable
                    rows={data?.subscribers ?? []}
                    columns={subscriberColumns}
                    getRowId={(r) => r.address}
                    searchable
                    searchPlaceholder={bi(locale, 'Search subscriber email', 'ابحث ببريد المشترك')}
                    searchMatcher={(r, q) => r.address.toLowerCase().includes(q)}
                    toolbarExtra={
                      <div className="flex flex-wrap items-center gap-2">
                        <Button variant="secondary" onClick={() => setImportDialogOpen(true)}>
                          {bi(locale, 'Import addresses', 'استيراد عناوين')}
                        </Button>
                        <Button
                          variant="ghost"
                          onClick={() =>
                            void runAction(
                              'suppressed/scan',
                              {},
                              bi(locale, 'Invalid MX suppression scan finished', 'اكتمل فحص حظر النطاقات غير الصالحة'),
                            )
                          }
                        >
                          {bi(locale, 'Scan dead MX domains', 'فحص النطاقات غير الصالحة')}
                        </Button>
                      </div>
                    }
                    emptyTitle={bi(locale, 'No subscribers imported', 'لا يوجد مشتركون مستوردون')}
                    emptyDescription={bi(
                      locale,
                      'Import email addresses into a subscriber list to target campaigns.',
                      'استورد عناوين البريد الإلكتروني في قائمة مشتركين لاستهدافها في الحملات.',
                    )}
                  />
                </div>
              ),
            },
            {
              value: 'templates',
              label: bi(locale, 'Templates', 'القوالب'),
              content: (
                <DataTable
                  rows={data?.templates ?? []}
                  columns={templateColumns}
                  getRowId={(r) => r.id}
                  toolbarExtra={
                    <Button variant="secondary" onClick={() => setTemplateDialogOpen(true)}>
                      {bi(locale, 'New template', 'قالب جديد')}
                    </Button>
                  }
                  emptyTitle={bi(locale, 'No message templates', 'لا توجد قوالب رسائل')}
                  emptyDescription={bi(
                    locale,
                    'Create reusable plain-text and HTML email templates with unsubscribe links.',
                    'أنشئ قوالب بريد نصية وHTML قابلة لإعادة الاستخدام مع روابط إلغاء الاشتراك.',
                  )}
                />
              ),
            },
            {
              value: 'flows',
              label: bi(locale, 'Flows & sending limits', 'الأتمتة وحدود الإرسال'),
              content: (
                <div className="space-y-6">
                  <DataTable
                    rows={data?.flows ?? []}
                    columns={flowColumns}
                    getRowId={(r) => r.id}
                    emptyTitle={bi(locale, 'No automation flows', 'لا توجد مسارات أتمتة')}
                    emptyDescription={bi(
                      locale,
                      'Flows automatically queue follow-up messages when subscribers join a list.',
                      'تجدول مسارات الأتمتة رسائل المتابعة تلقائياً عند انضمام مشتركين للقائمة.',
                    )}
                  />

                  {throttleDraft ? (
                    <Card>
                      <CardHeader
                        title={bi(locale, 'Postfix marketing throttle limits', 'حدود معدل الإرسال في Postfix')}
                        subtitle={bi(
                          locale,
                          'Server-wide Postfix pacing applied to outbound campaign deliveries.',
                          'ضبط سرعة Postfix على مستوى الخادم لحملات التسويق الصادرة.',
                        )}
                      />
                      <CardBody>
                        <LiveFormNotice form={throttleForm} className="mb-4" />
                        <div className="grid grid-cols-1 sm:grid-cols-2 gap-4">
                          <Field label={bi(locale, 'Message rate limit (0 = unlimited)', 'حد معدل الرسائل')}>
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
                          <Field label={bi(locale, 'Recipient rate limit', 'حد معدل المستلمين')}>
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
                          <Field label={bi(locale, 'Recipients per message', 'المستلمون لكل رسالة')}>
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
                          <Field label={bi(locale, 'Destination delay (seconds)', 'تأخير الوجهة (ثوانٍ)')}>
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
                          <Field label={bi(locale, 'Destination concurrency', 'توازي الوجهات')}>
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
                          <Field label={bi(locale, 'Rate window (seconds)', 'نافذة المعدل (ثوانٍ)')}>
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
        title={bi(locale, 'Create mail campaign', 'إنشاء حملة بريدية')}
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
          <Field label={bi(locale, 'Campaign name', 'اسم الحملة')} required>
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
            <Field label={bi(locale, 'From name', 'اسم المرسل')} required>
              {({ id, describedBy }) => (
                <Input
                  id={id}
                  aria-describedby={describedBy}
                  value={campFromName}
                  onChange={(e) => setCampFromName(e.target.value)}
                />
              )}
            </Field>
            <Field label={bi(locale, 'From email (hosted domain)', 'بريد المرسل (نطاق مستضاف)')} required>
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
          <Field label={bi(locale, 'Subject override (optional)', 'تجاوز الموضوع (اختياري)')}>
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
            <Field label={bi(locale, 'Subscriber list', 'قائمة المشتركين')} required>
              {({ id, describedBy }) => (
                <Select
                  id={id}
                  ariaDescribedBy={describedBy}
                  value={campGroup || (groupOptions[0]?.value ?? '')}
                  onValueChange={setCampGroup}
                  options={groupOptions}
                  placeholder={bi(locale, 'Choose list', 'اختر قائمة')}
                />
              )}
            </Field>
            <Field label={bi(locale, 'Template', 'القالب')} required>
              {({ id, describedBy }) => (
                <Select
                  id={id}
                  ariaDescribedBy={describedBy}
                  value={campTemplate || (templateOptions[0]?.value ?? '')}
                  onValueChange={setCampTemplate}
                  options={templateOptions}
                  placeholder={bi(locale, 'Choose template', 'اختر قالباً')}
                />
              )}
            </Field>
          </div>
          <Field label={bi(locale, 'Messages per minute', 'رسالة في الدقيقة')}>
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
        title={bi(locale, 'Create subscriber list', 'إنشاء قائمة مشتركين')}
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
        <Field label={bi(locale, 'List name', 'اسم القائمة')} required>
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
        title={bi(locale, 'Import subscribers', 'استيراد مشتركين')}
        footer={
          <div className="flex flex-wrap items-center gap-2">
            <Button variant="ghost" onClick={() => setImportDialogOpen(false)}>
              {t('common.cancel')}
            </Button>
            <Button variant="primary" loading={mutating} onClick={() => void handleImportSubscribers()}>
              {bi(locale, 'Import', 'استيراد')}
            </Button>
          </div>
        }
      >
        <div className="space-y-4">
          <Field label={bi(locale, 'Target subscriber list', 'القائمة المستهدفة')} required>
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
          <Field label={bi(locale, 'Email addresses (one per line or comma separated)', 'عناوين البريد (سطر لكل عنوان)')} required>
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
        title={bi(locale, 'Create email template', 'إنشاء قالب بريد')}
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
          <Field label={bi(locale, 'Template name', 'اسم القالب')} required>
            {({ id, describedBy }) => (
              <Input
                id={id}
                aria-describedby={describedBy}
                value={tplName}
                onChange={(e) => setTplName(e.target.value)}
              />
            )}
          </Field>
          <Field label={bi(locale, 'Default subject', 'الموضوع الافتراضي')} required>
            {({ id, describedBy }) => (
              <Input
                id={id}
                aria-describedby={describedBy}
                value={tplSubject}
                onChange={(e) => setTplSubject(e.target.value)}
              />
            )}
          </Field>
          <Field label={bi(locale, 'Plain text body', 'النص العادي')} required>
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
          <Field label={bi(locale, 'HTML body (optional)', 'محتوى HTML (اختياري)')}>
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
        title={bi(locale, 'Send test campaign email', 'إرسال بريد اختباري للحملة')}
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
                  bi(locale, 'Test email queued', 'تم إرسال رسالة الاختبار'),
                );
                if (ok) {
                  setTestCampaign(null);
                  setTestRecipient('');
                }
              }}
            >
              {bi(locale, 'Send test', 'إرسال اختبار')}
            </Button>
          </div>
        }
      >
        <Field label={bi(locale, 'Test recipient address', 'عنوان المستلم للاختبار')} required>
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
        open={confirmDelete !== null}
        onOpenChange={(open) => {
          if (!open) setConfirmDelete(null);
        }}
        onConfirm={async () => {
          if (!confirmDelete) return;
          const ok = await runAction(
            confirmDelete.op,
            confirmDelete.payload,
            bi(locale, 'Item deleted', 'تم الحذف'),
          );
          if (ok) setConfirmDelete(null);
        }}
        destructive
        title={t('common.delete')}
        description={
          confirmDelete
            ? confirmDelete.op === 'campaigns/remove'
              ? bi(locale, 'The campaign is deleted. This cannot be undone.', 'تُحذف الحملة، ولا يمكن التراجع.')
              : confirmDelete.op === 'templates/remove'
                ? bi(locale, 'The template is deleted. This cannot be undone.', 'يُحذف القالب، ولا يمكن التراجع.')
                : bi(locale, 'The flow stops and is deleted. This cannot be undone.', 'يتوقف المسار ويُحذف، ولا يمكن التراجع.')
            : ''
        }
        targetLabel={confirmDelete?.label}
        confirmLabel={t('common.delete')}
      />
    </div>
  );
}
