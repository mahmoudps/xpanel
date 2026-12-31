import { Check, RefreshCw } from 'lucide-react';
import { useState } from 'react';
import {
  CutNotice,
  Button,
  DataTable,
  Dialog,
  ErrorState,
  Field,
  PageHeader,
  Select,
  StatusBadge,
  Switch,
  TableSkeleton,
  useToast,
  type DataTableColumn,
  type RowAction,
} from '../../../components/index.ts';
import { Bdi } from '../../../components/Bdi.tsx';
import { apiGet, apiPost, apiPut } from '../../../lib/api-client.ts';
import { useLiveResource } from '../../../lib/live-resource.ts';
import { translate, useI18n } from '../../../lib/i18n.tsx';
import {
  buildBreadcrumbs,
  describeMailxApplication,
  extractErrorMessage,
  mailxStateLabel,
  mailxStateTone,
  type MailxApplicationResult,
  type MailxSectionResponse,
  type WorkspacePageProps,
} from './shared.tsx';
import { stateLabel } from '../../../lib/state-labels.ts'
import './messages.ts'

type RoutingMode = 'local' | 'backup' | 'remote';

interface ObservedRoutingRow {
  domain: string;
  account: string;
  mailboxes: number;
  zone: boolean;
  mx: Array<{ priority: number; host: string }>;
  state: 'mx-saved' | 'mx-missing' | 'zone-missing' | 'no-mailboxes';
  mode: RoutingMode;
}

interface ObservedRoutingResponse {
  domains: ObservedRoutingRow[];
  truncated: boolean;
}

interface PolicyRoutingEntry {
  domain: string;
  mode: RoutingMode;
  auto: boolean;
}

interface RoutingPolicy {
  domains: PolicyRoutingEntry[];
}

interface MergedRoutingRow extends ObservedRoutingRow {
  policyMode: RoutingMode;
  autoDetect: boolean;
}

export function MailRoutingPage({ surface, section, page }: WorkspacePageProps) {
  const { locale, t, tPage, tSection } = useI18n();
  const { pushToast } = useToast();

  const routing = useLiveResource(async (signal) => {
    const obs = await apiGet<ObservedRoutingResponse>('/api/server/mail-server/routing', { signal });
    try {
      const pol = await apiGet<MailxSectionResponse<RoutingPolicy>>('/api/server/mailx/routing', { signal });
      return { observed: obs, policyRes: pol, policyReadOnly: false };
    } catch (polErr) {
      const parsed = extractErrorMessage(polErr, locale);
      if (parsed.code === '403' || parsed.message.toLowerCase().includes('forbidden')) {
        return { observed: obs, policyRes: null, policyReadOnly: true };
      }
      throw polErr;
    }
  });
  const { loading, reload: loadData } = routing;
  const error = routing.error ? extractErrorMessage(routing.error, locale).message : null;
  const observed = routing.data?.observed ?? null;
  const policyRes = routing.data?.policyRes ?? null;
  const policyReadOnly = routing.data?.policyReadOnly ?? false;

  const [editRow, setEditRow] = useState<MergedRoutingRow | null>(null);
  const [modeDraft, setModeDraft] = useState<RoutingMode>('local');
  const [autoDraft, setAutoDraft] = useState(false);
  // The policy revision the edit dialog opened on: a concurrent change is refused, not overwritten.
  const [editRevision, setEditRevision] = useState('');
  const [saving, setSaving] = useState(false);
  const [applying, setApplying] = useState(false);

  const policyMap = new Map<string, PolicyRoutingEntry>();
  for (const item of policyRes?.policy.domains ?? []) {
    policyMap.set(item.domain, item);
  }

  const rows: MergedRoutingRow[] = (observed?.domains ?? []).map((item) => {
    const entry = policyMap.get(item.domain);
    return {
      ...item,
      policyMode: entry ? entry.mode : item.mode,
      autoDetect: entry ? entry.auto : false,
    };
  });

  const handleOpenEdit = (row: MergedRoutingRow) => {
    setEditRow(row);
    setEditRevision(policyRes?.revision ?? '');
    setModeDraft(row.policyMode);
    setAutoDraft(row.autoDetect);
  };

  const handleSaveEdit = async () => {
    if (!editRow || !policyRes) return;
    setSaving(true);
    try {
      const existing = policyRes.policy.domains.filter((d) => d.domain !== editRow.domain);
      const nextDomains: PolicyRoutingEntry[] =
        modeDraft === 'local' && !autoDraft
          ? existing
          : [...existing, { domain: editRow.domain, mode: modeDraft, auto: autoDraft }];

      const updated = await apiPut<MailxSectionResponse<RoutingPolicy>>(
        '/api/server/mailx/routing',
        {
          expectedRevision: editRevision,
          policy: { domains: nextDomains },
        },
      );
      setEditRow(null);
      pushToast(describeMailxApplication(updated.application, locale));
      void loadData();
    } catch (err) {
      pushToast({
        tone: 'bad',
        title: translate(locale, 'xwhmMail.mailRouting.failedUpdateRouting'),
        description: extractErrorMessage(err, locale).message,
      });
    } finally {
      setSaving(false);
    }
  };

  const handleApply = async () => {
    const rev = policyRes?.compositeRevision;
    if (!rev) return;
    setApplying(true);
    try {
      const res = await apiPost<{ application: MailxApplicationResult }>(
        '/api/server/mailx/apply',
        { expectedRevision: rev },
      );
      pushToast(describeMailxApplication(res.application, locale));
      void loadData();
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

  const modeBadge = (mode: RoutingMode) => {
    if (mode === 'local') return <StatusBadge tone="ok" label={translate(locale, 'xwhmMail.mailRouting.local')} />;
    if (mode === 'backup') return <StatusBadge tone="warn" label={translate(locale, 'xwhmMail.mailRouting.backupMx')} />;
    return <StatusBadge tone="info" label={translate(locale, 'xwhmMail.mailRouting.remote')} />;
  };

  const columns: DataTableColumn<MergedRoutingRow>[] = [
    {
      id: 'domain',
      header: translate(locale, 'xwhmMail.common.domain'),
      sortValue: (r) => r.domain,
      cell: (r) => (
        <div className="flex min-w-0 flex-wrap items-baseline gap-x-2">
          <Bdi>{r.domain}</Bdi>
          <span className="text-muted text-[12px]">{r.account}</span>
        </div>
      ),
    },
    {
      id: 'mode',
      header: translate(locale, 'xwhmMail.mailRouting.routingMode'),
      sortValue: (r) => r.policyMode,
      cell: (r) => (
        <div className="flex flex-wrap items-center gap-2">
          {modeBadge(r.policyMode)}
          {r.autoDetect ? <StatusBadge tone="neutral" label={translate(locale, 'xwhmMail.mailRouting.auto')} /> : null}
        </div>
      ),
    },
    {
      id: 'mx',
      header: translate(locale, 'xwhmMail.mailRouting.mxRecords'),
      className: 'sm:min-w-40',
      cell: (r) =>
        r.mx.length === 0 ? (
          <StatusBadge tone="warn" label={stateLabel(locale, r.state)} />
        ) : (
          <div className="grid justify-items-start gap-1 text-[12px]">
            {r.mx.map((m) => (
              <Bdi key={`${m.priority}-${m.host}`}>{`${m.priority} ${m.host}`}</Bdi>
            ))}
          </div>
        ),
    },
  ];

  const rowActions: readonly RowAction<MergedRoutingRow>[] = [
    {
      id: 'configure',
      action: r => !policyReadOnly && policyRes ? (
        <Button size="sm" variant="secondary" onClick={() => handleOpenEdit(r)}>
          {translate(locale, 'xwhmMail.mailRouting.configure')}
        </Button>
      ) : <span className="text-muted text-[12px]">{translate(locale, 'xwhmMail.mailRouting.rootOnly')}</span>,
    },
  ];

  const pageTitle = tPage(surface, page.id, page.name);
  const sectionTitle = tSection(surface, section.id, section.name);

  return (
    <div className="space-y-6">
      <PageHeader
        title={pageTitle}
        subtitle={translate(locale, 'xwhmMail.mailRouting.controlLocalBackupMxRemote')}
        breadcrumbs={buildBreadcrumbs(surface, sectionTitle, pageTitle, page.route)}
        statusPill={
          policyRes ? (
            <StatusBadge
              tone={mailxStateTone(policyRes.state)}
              label={mailxStateLabel(policyRes.state, locale)}
            />
          ) : undefined
        }
        primaryAction={
          policyRes && !policyReadOnly
            ? {
                label: translate(locale, 'xwhmMail.mailRouting.applyRouting'),
                icon: <Check className="size-4" />,
                onClick: () => void handleApply(),
                disabled: applying,
              }
            : {
                label: t('common.refresh'),
                icon: <RefreshCw className="size-4" />,
                onClick: () => void loadData(),
                disabled: loading,
              }
        }
        secondaryActions={
          policyRes && !policyReadOnly
            ? [
                {
                  id: 'refresh',
                  label: t('common.refresh'),
                  onSelect: () => void loadData(),
                  disabled: loading,
                },
              ]
            : undefined
        }
      />

      {error ? (
        <ErrorState
          title={translate(locale, 'xwhmMail.mailRouting.unableLoadMailRouting')}
          message={error}
          onRetry={() => void loadData()}
        />
      ) : loading && !observed ? (
        <TableSkeleton rows={6} columns={4} />
      ) : (
        <DataTable
          rows={rows}
          columns={columns}
          rowActions={rowActions}
          getRowId={(r) => r.domain}
          searchable
          searchPlaceholder={translate(locale, 'xwhmMail.common.searchDomainAccount')}
          searchMatcher={(r, q) =>
            r.domain.toLowerCase().includes(q) || r.account.toLowerCase().includes(q)
          }
          toolbarExtra={observed?.truncated && <CutNotice shown={observed.domains.length} />}
          emptyTitle={translate(locale, 'xwhmMail.mailRouting.noDomainsAvailable')}
          emptyDescription={translate(locale, 'xwhmMail.mailRouting.hostedDomainsAppearHereManage')}
        />
      )}

      <Dialog
        open={editRow !== null}
        onOpenChange={(open) => {
          if (!open) setEditRow(null);
        }}
        title={editRow ? editRow.domain : ''}
        description={translate(locale, 'xwhmMail.mailRouting.configurePostfixTransportRoutingDomain')}
        footer={
          <div className="flex flex-wrap items-center gap-2">
            <Button variant="ghost" onClick={() => setEditRow(null)}>
              {t('common.cancel')}
            </Button>
            <Button variant="primary" loading={saving} onClick={() => void handleSaveEdit()}>
              {t('common.save')}
            </Button>
          </div>
        }
      >
        <div className="space-y-4">
          <Field label={translate(locale, 'xwhmMail.mailRouting.mailExchangerMode')}>
            {({ id, describedBy }) => (
              <Select
                id={id}
                ariaDescribedBy={describedBy}
                value={modeDraft}
                onValueChange={(val) => setModeDraft(val as RoutingMode)}
                options={[
                  {
                    value: 'local',
                    label: translate(locale, 'xwhmMail.mailRouting.localMailExchangerDeliverServer'),
                  },
                  {
                    value: 'backup',
                    label: translate(locale, 'xwhmMail.mailRouting.backupMailExchangerQueueRelay'),
                  },
                  {
                    value: 'remote',
                    label: translate(locale, 'xwhmMail.mailRouting.remoteMailExchangerDoNot'),
                  },
                ]}
              />
            )}
          </Field>
          <Switch
            checked={autoDraft}
            onCheckedChange={setAutoDraft}
            label={translate(locale, 'xwhmMail.mailRouting.allowAutomaticMxDetection')}
          />
        </div>
      </Dialog>
    </div>
  );
}
