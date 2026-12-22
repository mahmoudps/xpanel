import { Wrench } from 'lucide-react';
import { useState } from 'react';
import {
  CutNotice,
  ActionMenu,
  Button,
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
  type RowAction,
} from '../../../components/index.ts';
import { Bdi } from '../../../components/Bdi.tsx';
import { JobProgress, RunningJobs } from '../../../components/ProgressMeter.tsx';
import { useJobRun } from '../../../lib/jobs.ts';
import { apiGet, apiPost } from '../../../lib/api-client.ts';
import { useLiveResource } from '../../../lib/live-resource.ts';
import { mailFolderLabel } from '../../../lib/mail-folders.ts';
import { formatBytes, formatNumber } from '../../../lib/formatters.ts';
import { translate, useI18n } from '../../../lib/i18n.tsx';
import { reasonLabel, stateLabel } from '../../../lib/state-labels.ts';
import { MailingListsSection } from './MailingListsSection.tsx';
import { mailboxesToast, maintainMailboxes, type MaintenanceOp } from './bulk.ts';
import {
  buildBreadcrumbs,
  extractErrorMessage,
  type WorkspacePageProps,
} from './shared.tsx';
import './messages.ts';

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
  const run = useJobRun();
  // Mailboxes of the selection that later jobs take: this page starts each job after the one before.
  const [waiting, setWaiting] = useState(0);
  const [activeTab, setActiveTab] = useState('mailboxes');

  const maintenance = useLiveResource((signal) =>
    apiGet<MaintenanceResponse>('/api/server/mail-maintenance', { signal }),
  );
  const { data, loading, reload: loadList } = maintenance;
  const error = maintenance.error ? extractErrorMessage(maintenance.error, locale).message : null;

  const [inspectingLogin, setInspectingLogin] = useState<string | null>(null);
  const [inspectLoading, setInspectLoading] = useState(false);
  const [report, setReport] = useState<MailboxReport | null>(null);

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
        title: translate(locale, 'xwhmMail.mailboxMaintenance.unableInspectMailbox'),
        description: extractErrorMessage(err, locale).message,
      });
      setInspectingLogin(null);
    } finally {
      setInspectLoading(false);
    }
  };

  // The job's own meter shows each mailbox as it goes; the toast says how it ended.
  const runJob = async (operation: MaintenanceOp, mailboxes: readonly string[]) => {
    if (mailboxes.length === 0) return;
    const result = await maintainMailboxes(operation, mailboxes, run.follow, setWaiting);
    setWaiting(0);
    pushToast(
      result.error === undefined
        ? { tone: 'ok', title: opLabel(operation), description: t('progress.status.succeeded') }
        : mailboxesToast(result, locale),
    );
  };

  const handleRepairPermissions = async () => {
    try {
      const res = await apiPost<{ accounts: number; jobs: Array<{ id: string; kind: string; status: string }> }>(
        '/api/server/mail-reports/repair',
        { accounts: 'all' },
      );
      pushToast({
        tone: 'ok',
        title: translate(locale, 'xwhmMail.mailboxMaintenance.mailboxPermissionRepairStarted'),
        description: translate(locale, 'xwhmMail.mailboxMaintenance.queuedJobscountJobSAcross', { jobsCount: formatNumber(res.jobs.length, locale), accounts: formatNumber(res.accounts, locale) }),
      });
    } catch (err) {
      pushToast({
        tone: 'bad',
        title: translate(locale, 'xwhmMail.mailboxMaintenance.permissionRepairFailed'),
        description: extractErrorMessage(err, locale).message,
      });
    }
  };

  const opLabel = (op: MaintenanceOp): string => {
    if (op === 'quota-recalc') return translate(locale, 'xwhmMail.mailboxMaintenance.recalculateDovecotQuota');
    if (op === 'resync') return translate(locale, 'xwhmMail.mailboxMaintenance.forceMdboxMaildirResync');
    return translate(locale, 'xwhmMail.mailboxMaintenance.rebuildFtsIndex');
  };

  const columns: DataTableColumn<MailboxSummary>[] = [
    {
      id: 'login',
      header: translate(locale, 'xwhmMail.mailboxMaintenance.mailbox'),
      sortValue: (r) => r.login,
      cell: (r) => <Bdi>{r.login}</Bdi>,
    },
    {
      id: 'account',
      header: translate(locale, 'xwhmMail.common.account'),
      sortValue: (r) => r.account,
      cell: (r) => <Bdi>{r.account}</Bdi>,
    },
    {
      id: 'quota',
      header: translate(locale, 'xwhmMail.mailboxMaintenance.savedQuota'),
      align: 'end',
      numeric: true,
      sortValue: (r) => r.savedQuotaMb ?? -1,
      cell: (r) =>
        r.savedQuotaMb !== null
          ? formatBytes(r.savedQuotaMb * 1_048_576, locale)
          : translate(locale, 'xwhmMail.mailboxMaintenance.unlimited'),
    },
  ];

  const rowActions: readonly RowAction<MailboxSummary>[] = [
    {
      id: 'inspect',
      action: r => (
        <Button size="sm" variant="ghost" onClick={() => void handleInspect(r.login)}>
          {translate(locale, 'xwhmMail.common.inspect')}
        </Button>
      ),
    },
    {
      id: 'more',
      action: r => data?.jobsAvailable && (
        <ActionMenu
          label={translate(locale, 'xwhmMail.mailboxMaintenance.maintenanceActionsLogin', { login: r.login })}
          items={[
            {
              id: 'quota-recalc',
              label: opLabel('quota-recalc'),
              onSelect: () => void runJob('quota-recalc', [r.login]),
            },
            {
              id: 'resync',
              label: opLabel('resync'),
              onSelect: () => void runJob('resync', [r.login]),
            },
            ...(data.fts === 'configured'
              ? [
                  {
                    id: 'index',
                    label: opLabel('index'),
                    onSelect: () => void runJob('index', [r.login]),
                  },
                ]
              : []),
          ]}
        />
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
          data ? (
            <StatusBadge
              tone={data.fts === 'configured' ? 'ok' : data.fts === 'not_configured' ? 'info' : 'warn'}
              label={
                data.fts === 'configured'
                  ? translate(locale, 'xwhmMail.mailboxMaintenance.ftsConfigured')
                  : data.fts === 'not_configured'
                    ? translate(locale, 'xwhmMail.mailboxMaintenance.ftsNotConfigured')
                    : translate(locale, 'xwhmMail.common.hostUnavailable')
              }
            />
          ) : undefined
        }
        primaryAction={{
          label: translate(locale, 'xwhmMail.mailboxMaintenance.repairPermissions'),
          icon: <Wrench className="size-4" />,
          onClick: () => void handleRepairPermissions(),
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

      {run.job && <JobProgress job={run.job} />}
      {waiting > 0 && (
        <p role="status" className="text-[13px] text-text-2">
          {translate(locale, 'xwhmMail.bulk.waitingMailboxes', { count: formatNumber(waiting, locale) })}
        </p>
      )}
      <RunningJobs kindPrefix="mail.maintenance." except={run.job?.id} />

      <Tabs
        value={activeTab}
        onValueChange={setActiveTab}
        items={[
          {
            value: 'mailboxes',
            label: translate(locale, 'xwhmMail.mailboxMaintenance.mailboxes'),
            content: error ? (
              <ErrorState
                title={translate(locale, 'xwhmMail.mailboxMaintenance.unableLoadMailboxInventory')}
                message={error}
                onRetry={() => void loadList()}
              />
            ) : loading && !data ? (
              <TableSkeleton rows={6} columns={4} />
            ) : (
              <DataTable
                rows={data?.mailboxes ?? []}
                columns={columns}
                rowActions={rowActions}
                getRowId={(r) => r.login}
                getRowLabel={(r) => r.login}
                selectable={Boolean(data?.jobsAvailable)}
                searchable
                searchPlaceholder={translate(locale, 'xwhmMail.mailboxMaintenance.searchMailboxAccount')}
                searchMatcher={(r, q) =>
                  r.login.toLowerCase().includes(q) || r.account.toLowerCase().includes(q)
                }
                bulkActions={
                  data?.jobsAvailable
                    ? [
                        {
                          id: 'quota-recalc',
                          label: opLabel('quota-recalc'),
                          onAction: (rows) => void runJob('quota-recalc', rows.map((r) => r.login)),
                        },
                        {
                          id: 'resync',
                          label: opLabel('resync'),
                          onAction: (rows) => void runJob('resync', rows.map((r) => r.login)),
                        },
                        ...(data.fts === 'configured'
                          ? [
                              {
                                id: 'index',
                                label: opLabel('index'),
                                onAction: (rows: readonly MailboxSummary[]) => void runJob('index', rows.map((r) => r.login)),
                              },
                            ]
                          : []),
                      ]
                    : undefined
                }
                toolbarExtra={data?.mailboxesTruncated && <CutNotice shown={data.mailboxes.length} />}
                emptyTitle={translate(locale, 'xwhmMail.mailboxMaintenance.noMailboxesFound')}
                emptyDescription={translate(locale, 'xwhmMail.mailboxMaintenance.mailboxesProvisionedAcrossHostingAccounts')}
              />
            ),
          },
          {
            value: 'lists',
            label: translate(locale, 'xwhmMail.mailboxMaintenance.mailingLists'),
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
            title={translate(locale, 'xwhmMail.mailboxMaintenance.mailboxReportUnavailable')}
            description={translate(locale, 'xwhmMail.mailboxMaintenance.dovecotInspectionReturnedNoReport')}
            action={<LiveReadState state="unavailable" />}
          />
        ) : (
          <div className="space-y-4">
            <div className="flex items-center justify-between gap-2">
              <span className="text-muted">{translate(locale, 'xwhmMail.mailboxMaintenance.totalMessages')}</span>
              <span>{formatNumber(report.folders.totalMessages, locale)}</span>
            </div>
            <div className="flex items-center justify-between gap-2">
              <span className="text-muted">{translate(locale, 'xwhmMail.mailboxMaintenance.totalMailboxSize')}</span>
              <span>{formatBytes(report.folders.totalVsizeBytes, locale)}</span>
            </div>

            {report.quota.resources.length > 0 ? (
              <div className="space-y-2">
                <h3 className="text-[15px] font-semibold text-text">{translate(locale, 'xwhmMail.mailboxMaintenance.liveDovecotQuota')}</h3>
                {report.quota.resources.map((res, idx) => (
                  <div key={`${res.root}-${res.type}-${idx}`} className="flex items-center justify-between gap-2">
                    <span>{res.root ? `${res.root} (${stateLabel(locale, res.type)})` : stateLabel(locale, res.type)}</span>
                    <StatusBadge
                      className="shrink-0"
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
              <h3 className="text-[15px] font-semibold text-text">{translate(locale, 'xwhmMail.mailboxMaintenance.imapFolders')}</h3>
              {report.folders.folders.length === 0 ? (
                <p className="text-muted">
                  {reasonLabel(locale, report.folders.reason) ?? translate(locale, 'xwhmMail.mailboxMaintenance.noFoldersObserved')}
                </p>
              ) : (
                report.folders.folders.map((folder) => (
                  <div key={folder.name} className="flex items-center justify-between gap-2">
                    <Bdi>{mailFolderLabel(folder.name, locale)}</Bdi>
                    <span className="text-muted text-[12px]">
                      {`${formatNumber(folder.messages, locale)} • ${formatBytes(folder.vsizeBytes, locale)}`}
                    </span>
                  </div>
                ))
              )}
              {report.folders.truncated && <CutNotice shown={report.folders.folders.length} />}
            </div>
          </div>
        )}
      </Drawer>
    </div>
  );
}
