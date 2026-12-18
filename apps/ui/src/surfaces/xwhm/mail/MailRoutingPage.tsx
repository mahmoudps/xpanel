import { Check, RefreshCw } from 'lucide-react';
import { useState } from 'react';
import {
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
} from '../../../components/index.ts';
import { Bdi } from '../../../components/Bdi.tsx';
import { apiGet, apiPost, apiPut } from '../../../lib/api-client.ts';
import { useLiveResource } from '../../../lib/live-resource.ts';
import { useI18n } from '../../../lib/i18n.tsx';
import {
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
import { stateLabel } from '../../../lib/state-labels.ts'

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
        title: bi(locale, 'Failed to update routing', 'تعذر تحديث التوجيه'),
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
        title: bi(locale, 'Apply failed', 'فشل التطبيق'),
        description: extractErrorMessage(err, locale).message,
      });
    } finally {
      setApplying(false);
    }
  };

  const modeBadge = (mode: RoutingMode) => {
    if (mode === 'local') return <StatusBadge tone="ok" label={bi(locale, 'Local', 'محلي')} />;
    if (mode === 'backup') return <StatusBadge tone="warn" label={bi(locale, 'Backup MX', 'احتياطي')} />;
    return <StatusBadge tone="info" label={bi(locale, 'Remote', 'خارجي')} />;
  };

  const columns: DataTableColumn<MergedRoutingRow>[] = [
    {
      id: 'domain',
      header: bi(locale, 'Domain', 'النطاق'),
      sortValue: (r) => r.domain,
      cell: (r) => (
        <div className="space-y-2">
          <Bdi>{r.domain}</Bdi>
          <span className="text-muted text-[12px]">{r.account}</span>
        </div>
      ),
    },
    {
      id: 'mode',
      header: bi(locale, 'Routing mode', 'وضع التوجيه'),
      sortValue: (r) => r.policyMode,
      cell: (r) => (
        <div className="flex flex-wrap items-center gap-2">
          {modeBadge(r.policyMode)}
          {r.autoDetect ? <StatusBadge tone="neutral" label={bi(locale, 'Auto', 'تلقائي')} /> : null}
        </div>
      ),
    },
    {
      id: 'mx',
      header: bi(locale, 'MX records', 'سجلات MX'),
      cell: (r) =>
        r.mx.length === 0 ? (
          <StatusBadge tone="warn" label={stateLabel(locale, r.state)} />
        ) : (
          <div className="space-y-2">
            {r.mx.slice(0, 2).map((m, idx) => (
              <span key={`${m.host}-${idx}`} className="text-[12px]">
                <Bdi>{`${m.priority} ${m.host}`}</Bdi>
              </span>
            ))}
          </div>
        ),
    },
    {
      id: 'actions',
      header: t('common.actions'),
      align: 'end',
      cell: (r) =>
        !policyReadOnly && policyRes ? (
          <Button size="sm" variant="secondary" onClick={() => handleOpenEdit(r)}>
            {bi(locale, 'Configure', 'ضبط')}
          </Button>
        ) : (
          <span className="text-muted text-[12px]">{bi(locale, 'Root only', 'للمشرف فقط')}</span>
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
          'Control local, backup MX, and remote transport routing per hosted domain.',
          'التحكم في توجيه البريد المحلي أو الاحتياطي أو الخارجي لكل نطاق مستضاف.',
        )}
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
                label: bi(locale, 'Apply routing', 'تطبيق التوجيه'),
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
          title={bi(locale, 'Unable to load mail routing', 'تعذر تحميل توجيه البريد')}
          message={error}
          onRetry={() => void loadData()}
        />
      ) : loading && !observed ? (
        <TableSkeleton rows={6} columns={4} />
      ) : (
        <DataTable
          rows={rows}
          columns={columns}
          getRowId={(r) => r.domain}
          searchable
          searchPlaceholder={bi(locale, 'Search domain or account', 'ابحث بالنطاق أو الحساب')}
          searchMatcher={(r, q) =>
            r.domain.toLowerCase().includes(q) || r.account.toLowerCase().includes(q)
          }
          emptyTitle={bi(locale, 'No domains available', 'لا توجد نطاقات متاحة')}
          emptyDescription={bi(
            locale,
            'Hosted domains will appear here to manage local, backup, or remote mail exchanger routing.',
            'تظهر النطاقات المستضافة هنا لإدارة التوجيه المحلي أو الاحتياطي أو الخارجي للبريد.',
          )}
        />
      )}

      <Dialog
        open={editRow !== null}
        onOpenChange={(open) => {
          if (!open) setEditRow(null);
        }}
        title={editRow ? editRow.domain : ''}
        description={bi(locale, 'Configure Postfix transport routing for this domain', 'ضبط توجيه النقل في Postfix لهذا النطاق')}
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
          <Field label={bi(locale, 'Mail exchanger mode', 'وضع خادم البريد')}>
            {({ id, describedBy }) => (
              <Select
                id={id}
                ariaDescribedBy={describedBy}
                value={modeDraft}
                onValueChange={(val) => setModeDraft(val as RoutingMode)}
                options={[
                  {
                    value: 'local',
                    label: bi(locale, 'Local mail exchanger (deliver on this server)', 'خادم بريد محلي (التسليم على هذا الخادم)'),
                  },
                  {
                    value: 'backup',
                    label: bi(locale, 'Backup mail exchanger (queue & relay when primary returns)', 'خادم بريد احتياطي'),
                  },
                  {
                    value: 'remote',
                    label: bi(locale, 'Remote mail exchanger (do not deliver locally)', 'خادم بريد خارجي (عدم التسليم محلياً)'),
                  },
                ]}
              />
            )}
          </Field>
          <Switch
            checked={autoDraft}
            onCheckedChange={setAutoDraft}
            label={bi(locale, 'Allow automatic MX detection', 'السماح بالاكتشاف التلقائي لسجلات MX')}
          />
        </div>
      </Dialog>
    </div>
  );
}
