import { Wrench } from 'lucide-react';
import { useState } from 'react';
import {
  ActionMenu,
  Button,
  ConfirmDialog,
  DataTable,
  Drawer,
  EmptyState,
  ErrorState,
  LiveReadState,
  PageHeader,
  StatusBadge,
  TableSkeleton,
  Tabs,
  useToast,
  type DataTableColumn,
} from '../../../components/index.ts';
import { Bdi } from '../../../components/Bdi.tsx';
import { apiGet, apiPost } from '../../../lib/api-client.ts';
import { useLiveResource } from '../../../lib/live-resource.ts';
import { formatBytes, formatNumber } from '../../../lib/formatters.ts';
import { useI18n } from '../../../lib/i18n.tsx';
import { MailingListsSection } from './MailingListsSection.tsx';
import {
  bi,
  buildBreadcrumbs,
  extractErrorMessage,
  type WorkspacePageProps,
} from './shared.tsx';

type MaintenanceOp = 'quota-recalc' | 'resync' | 'index';

interface MailboxSummary {
  login: string;
  account: string;
  savedQuotaMb: number | null;
}

interface QuotaResource {
  root: string;
  type: string;
  value: number;
  limit: number;
  percent: number | null;
}

interface MailboxFolderStat {
  name: string;
  messages: number;
  vsizeBytes: number;
}

interface MailboxReport {
  mailbox: string;
  account: string;
  savedQuotaMb: number | null;
  quota: {
    state: string;
    reason?: string;
    resources: QuotaResource[];
  };
  folders: {
    state: string;
    reason?: string;
    folders: MailboxFolderStat[];
    truncated: boolean;
    totalMessages: number;
    totalVsizeBytes: number;
  };
}

interface MaintenanceResponse {
  observedAt: string;
  fts: 'configured' | 'not_configured' | 'unavailable';
  jobsAvailable: boolean;
  mailboxes: MailboxSummary[];
  mailboxesTruncated: boolean;
  report: MailboxReport | null;
}

export function MailboxMaintenancePage({ surface, section, page }: WorkspacePageProps) {
  const { locale, t, tPage, tSection } = useI18n();
  const { pushToast } = useToast();
  const [activeTab, setActiveTab] = useState('mailboxes');

  const maintenance = useLiveResource((signal) =>
    apiGet<MaintenanceResponse>('/api/server/mail-maintenance', { signal }),
  );
  const { data, loading, reload: loadList } = maintenance;
  const error = maintenance.error ? extractErrorMessage(maintenance.error, locale).message : null;

  const [inspectingLogin, setInspectingLogin] = useState<string | null>(null);
  const [inspectLoading, setInspectLoading] = useState(false);
  const [report, setReport] = useState<MailboxReport | null>(null);

  const [pendingJob, setPendingJob] = useState<{
    operation: MaintenanceOp;
    mailboxes: string[];
  } | null>(null);
  const [confirmRepair, setConfirmRepair] = useState(false);

  const handleInspect = async (login: string) => {
    setInspectingLogin(login);
    setInspectLoading(true);
    setReport(null);
    try {
      const res = await apiGet<MaintenanceResponse>(
        `/api/server/mail-maintenance?mailbox=${encodeURIComponent(login)}`,
      );
      setReport(res.report);
    } catch (err) {
      pushToast({
        tone: 'bad',
        title: bi(locale, 'Unable to inspect mailbox', 'تعذر فحص صندوق البريد'),
        description: extractErrorMessage(err, locale).message,
      });
      setInspectingLogin(null);
    } finally {
      setInspectLoading(false);
    }
  };

  const handleConfirmJob = async () => {
    if (!pendingJob) return;
    const targets = pendingJob.mailboxes.slice(0, 32);
    if (targets.length === 0) return;

    try {
      const res = await apiPost<{ job: { id: string; kind: string; status: string } }>(
        '/api/server/mail-maintenance/jobs',
        {
          operation: pendingJob.operation,
          mailboxes: targets,
        },
      );
      pushToast({
        tone: 'ok',
        title: bi(locale, 'Maintenance job queued', 'تمت جدولة مهمة الصيانة'),
        description: bi(
          locale,
          `Job ${res.job.id} (${res.job.status}) for ${formatNumber(targets.length, locale)} mailbox(es).`,
          `المهمة ${res.job.id} (${res.job.status}) لـ ${formatNumber(targets.length, locale)} صندوق بريد.`,
        ),
      });
      setPendingJob(null);
    } catch (err) {
      pushToast({
        tone: 'bad',
        title: bi(locale, 'Maintenance job failed', 'فشلت مهمة الصيانة'),
        description: extractErrorMessage(err, locale).message,
      });
    }
  };

  const handleRepairPermissions = async () => {
    try {
      const res = await apiPost<{ accounts: number; jobs: Array<{ id: string; kind: string; status: string }> }>(
        '/api/server/mail-reports/repair',
        { accounts: 'all' },
      );
      pushToast({
        tone: 'ok',
        title: bi(locale, 'Mailbox permission repair started', 'بدأ إصلاح أذونات صناديق البريد'),
        description: bi(
          locale,
          `Queued ${formatNumber(res.jobs.length, locale)} job(s) across ${formatNumber(res.accounts, locale)} account(s) with mail.`,
          `تمت جدولة ${formatNumber(res.jobs.length, locale)} مهمة عبر ${formatNumber(res.accounts, locale)} حساب لديه بريد.`,
        ),
      });
      setConfirmRepair(false);
    } catch (err) {
      pushToast({
        tone: 'bad',
        title: bi(locale, 'Permission repair failed', 'فشل إصلاح الأذونات'),
        description: extractErrorMessage(err, locale).message,
      });
    }
  };

  const opLabel = (op: MaintenanceOp): string => {
    if (op === 'quota-recalc') return bi(locale, 'Recalculate Dovecot quota', 'إعادة حساب حصة Dovecot');
    if (op === 'resync') return bi(locale, 'Force mdbox/Maildir resync', 'إعادة مزامنة الفهرس');
    return bi(locale, 'Rebuild FTS index', 'إعادة بناء فهرس البحث النصي');
  };

  const columns: DataTableColumn<MailboxSummary>[] = [
    {
      id: 'login',
      header: bi(locale, 'Mailbox', 'صندوق البريد'),
      sortValue: (r) => r.login,
      cell: (r) => <Bdi>{r.login}</Bdi>,
    },
    {
      id: 'account',
      header: bi(locale, 'Account', 'الحساب'),
      sortValue: (r) => r.account,
      cell: (r) => <Bdi>{r.account}</Bdi>,
    },
    {
      id: 'quota',
      header: bi(locale, 'Saved quota', 'الحصة المحفوظة'),
      align: 'end',
      numeric: true,
      sortValue: (r) => r.savedQuotaMb ?? -1,
      cell: (r) =>
        r.savedQuotaMb !== null
          ? `${formatNumber(r.savedQuotaMb, locale)} MB`
          : bi(locale, 'Unlimited', 'غير محدود'),
    },
    {
      id: 'actions',
      header: t('common.actions'),
      align: 'end',
      cell: (r) => (
        <div className="flex flex-wrap items-center gap-2 justify-end">
          <Button size="sm" variant="ghost" onClick={() => void handleInspect(r.login)}>
            {bi(locale, 'Inspect', 'معاينة')}
          </Button>
          {data?.jobsAvailable ? (
            <ActionMenu
              label={bi(locale, `Maintenance actions for ${r.login}`, `إجراءات صيانة ${r.login}`)}
              items={[
                {
                  id: 'quota-recalc',
                  label: opLabel('quota-recalc'),
                  onSelect: () => setPendingJob({ operation: 'quota-recalc', mailboxes: [r.login] }),
                },
                {
                  id: 'resync',
                  label: opLabel('resync'),
                  onSelect: () => setPendingJob({ operation: 'resync', mailboxes: [r.login] }),
                },
                ...(data.fts === 'configured'
                  ? [
                      {
                        id: 'index',
                        label: opLabel('index'),
                        onSelect: () => setPendingJob({ operation: 'index', mailboxes: [r.login] }),
                      },
                    ]
                  : []),
              ]}
            />
          ) : null}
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
        subtitle={bi(
          locale,
          'Inspect Dovecot folders, recalculate quotas, force resync, rebuild FTS indexes, and repair permissions.',
          'فحص مجلدات Dovecot وإعادة حساب الحصص والمزامنة وبناء فهارس البحث وإصلاح الأذونات.',
        )}
        breadcrumbs={buildBreadcrumbs(surface, sectionTitle, pageTitle, page.route)}
        statusPill={
          data ? (
            <StatusBadge
              tone={data.fts === 'configured' ? 'ok' : data.fts === 'not_configured' ? 'info' : 'warn'}
              label={
                data.fts === 'configured'
                  ? bi(locale, 'FTS configured', 'البحث النصي مفعّل')
                  : data.fts === 'not_configured'
                    ? bi(locale, 'FTS not configured', 'البحث النصي غير مهيأ')
                    : bi(locale, 'Host unavailable', 'الخادم غير متاح')
              }
            />
          ) : undefined
        }
        primaryAction={{
          label: bi(locale, 'Repair permissions', 'إصلاح الأذونات'),
          icon: <Wrench className="size-4" />,
          onClick: () => setConfirmRepair(true),
        }}
        secondaryActions={[
          {
            id: 'refresh',
            label: t('common.refresh'),
            onSelect: () => void loadList(),
            disabled: loading,
          },
        ]}
      />

      <Tabs
        value={activeTab}
        onValueChange={setActiveTab}
        items={[
          {
            value: 'mailboxes',
            label: bi(locale, 'Mailboxes', 'صناديق البريد'),
            content: error ? (
              <ErrorState
                title={bi(locale, 'Unable to load mailbox inventory', 'تعذر تحميل جرد صناديق البريد')}
                message={error}
                onRetry={() => void loadList()}
              />
            ) : loading && !data ? (
              <TableSkeleton rows={6} columns={4} />
            ) : (
              <DataTable
                rows={data?.mailboxes ?? []}
                columns={columns}
                getRowId={(r) => r.login}
                getRowLabel={(r) => r.login}
                selectable={Boolean(data?.jobsAvailable)}
                searchable
                searchPlaceholder={bi(locale, 'Search mailbox or account', 'ابحث بصندوق البريد أو الحساب')}
                searchMatcher={(r, q) =>
                  r.login.toLowerCase().includes(q) || r.account.toLowerCase().includes(q)
                }
                bulkActions={
                  data?.jobsAvailable
                    ? [
                        {
                          id: 'quota-recalc',
                          label: opLabel('quota-recalc'),
                          onAction: (rows) =>
                            setPendingJob({
                              operation: 'quota-recalc',
                              mailboxes: rows.map((r) => r.login),
                            }),
                        },
                        {
                          id: 'resync',
                          label: opLabel('resync'),
                          onAction: (rows) =>
                            setPendingJob({
                              operation: 'resync',
                              mailboxes: rows.map((r) => r.login),
                            }),
                        },
                        ...(data.fts === 'configured'
                          ? [
                              {
                                id: 'index',
                                label: opLabel('index'),
                                onAction: (rows: readonly MailboxSummary[]) =>
                                  setPendingJob({
                                    operation: 'index',
                                    mailboxes: rows.map((r) => r.login),
                                  }),
                              },
                            ]
                          : []),
                      ]
                    : undefined
                }
                emptyTitle={bi(locale, 'No mailboxes found', 'لا توجد صناديق بريد')}
                emptyDescription={bi(
                  locale,
                  'Mailboxes provisioned across hosting accounts appear here for quota, resync, and index maintenance.',
                  'تظهر صناديق البريد المنشأة عبر حسابات الاستضافة هنا لصيانة الحصة والمزامنة والفهرسة.',
                )}
              />
            ),
          },
          {
            value: 'lists',
            label: bi(locale, 'Mailing lists', 'القوائم البريدية'),
            content: <MailingListsSection />,
          },
        ]}
      />

      <Drawer
        open={inspectingLogin !== null}
        onOpenChange={(open) => {
          if (!open) {
            setInspectingLogin(null);
            setReport(null);
          }
        }}
        title={inspectingLogin ?? ''}
        description={report ? report.account : undefined}
      >
        {inspectLoading ? (
          <TableSkeleton rows={4} columns={3} />
        ) : !report ? (
          <EmptyState
            title={bi(locale, 'Mailbox report unavailable', 'تقرير صندوق البريد غير متاح')}
            description={bi(locale, 'Dovecot inspection returned no report.', 'لم يرجع فحص Dovecot تقريراً.')}
            action={<LiveReadState state="unavailable" />}
          />
        ) : (
          <div className="space-y-4">
            <div className="flex items-center justify-between gap-2">
              <span className="text-muted">{bi(locale, 'Total messages', 'إجمالي الرسائل')}</span>
              <span>{formatNumber(report.folders.totalMessages, locale)}</span>
            </div>
            <div className="flex items-center justify-between gap-2">
              <span className="text-muted">{bi(locale, 'Total mailbox size', 'الحجم الإجمالي')}</span>
              <span>{formatBytes(report.folders.totalVsizeBytes, locale)}</span>
            </div>

            {report.quota.resources.length > 0 ? (
              <div className="space-y-2">
                <h3 className="text-[15px] font-semibold text-text">{bi(locale, 'Live Dovecot quota', 'الحصة المباشرة في Dovecot')}</h3>
                {report.quota.resources.map((res, idx) => (
                  <div key={`${res.root}-${res.type}-${idx}`} className="flex items-center justify-between gap-2">
                    <span>{`${res.root || 'User'} (${res.type})`}</span>
                    <StatusBadge
                      tone={res.percent !== null && res.percent >= 90 ? 'warn' : 'info'}
                      label={
                        res.limit > 0
                          ? `${formatNumber(res.value, locale)} / ${formatNumber(res.limit, locale)}`
                          : formatNumber(res.value, locale)
                      }
                    />
                  </div>
                ))}
              </div>
            ) : null}

            <div className="space-y-2">
              <h3 className="text-[15px] font-semibold text-text">{bi(locale, 'IMAP folders', 'مجلدات IMAP')}</h3>
              {report.folders.folders.length === 0 ? (
                <p className="text-muted">
                  {report.folders.reason ?? bi(locale, 'No folders observed.', 'لم تُرصد مجلدات.')}
                </p>
              ) : (
                report.folders.folders.map((folder) => (
                  <div key={folder.name} className="flex items-center justify-between gap-2">
                    <Bdi>{folder.name}</Bdi>
                    <span className="text-muted text-[12px]">
                      {`${formatNumber(folder.messages, locale)} • ${formatBytes(folder.vsizeBytes, locale)}`}
                    </span>
                  </div>
                ))
              )}
            </div>
          </div>
        )}
      </Drawer>

      <ConfirmDialog
        open={pendingJob !== null}
        onOpenChange={(open) => {
          if (!open) setPendingJob(null);
        }}
        onConfirm={handleConfirmJob}
        title={pendingJob ? opLabel(pendingJob.operation) : ''}
        description={
          pendingJob
            ? bi(
                locale,
                `Queue "${opLabel(pendingJob.operation)}" for ${formatNumber(Math.min(pendingJob.mailboxes.length, 32), locale)} mailbox(es)?`,
                `جدولة "${opLabel(pendingJob.operation)}" لـ ${formatNumber(Math.min(pendingJob.mailboxes.length, 32), locale)} صندوق بريد؟`,
              )
            : ''
        }
        confirmLabel={t('common.confirm')}
      />

      <ConfirmDialog
        open={confirmRepair}
        onOpenChange={setConfirmRepair}
        onConfirm={handleRepairPermissions}
        title={bi(locale, 'Repair mailbox permissions', 'إصلاح أذونات صناديق البريد')}
        description={bi(
          locale,
          'Queue background permission and ownership verification across all hosted mail accounts?',
          'جدولة فحص وإصلاح الأذونات والملكية عبر جميع حسابات البريد المستضافة؟',
        )}
        confirmLabel={t('common.confirm')}
      />
    </div>
  );
}
