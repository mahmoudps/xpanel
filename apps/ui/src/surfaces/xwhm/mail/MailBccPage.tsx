import { Plus } from 'lucide-react';
import { useMemo, useState } from 'react';
import {
  Button,
  Card,
  CardBody,
  CardFooter,
  CardHeader,
  DataTable,
  Dialog,
  ErrorState,
  Field,
  LiveFormNotice,
  Input,
  PageHeader,
  Select,
  StatusBadge,
  TableSkeleton,
  useToast,
  type DataTableColumn,
} from '../../../components/index.ts';
import { Bdi } from '../../../components/Bdi.tsx';
import { apiGet, apiPost, apiPut } from '../../../lib/api-client.ts';
import { useLiveForm, useLiveResource } from '../../../lib/live-resource.ts';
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

interface BccRule {
  match: string;
  copyTo: string;
}

interface BccPolicy {
  alwaysBcc: string | null;
  recipient: BccRule[];
  sender: BccRule[];
}

interface CombinedBccRow extends BccRule {
  direction: 'sender' | 'recipient';
}

export function MailBccPage({ surface, section, page }: WorkspacePageProps) {
  const { locale, t, tPage, tSection } = useI18n();
  const { pushToast } = useToast();

  const bcc = useLiveResource((signal) =>
    apiGet<MailxSectionResponse<BccPolicy>>('/api/server/mailx/bcc', { signal }),
  );
  const { data, loading, reload: loadData } = bcc;
  const error = bcc.error ? extractErrorMessage(bcc.error, locale).message : null;

  const savedAlwaysBcc = useMemo(
    () => (data ? { alwaysBcc: data.policy.alwaysBcc ?? '', revision: data.revision } : null),
    [data],
  );
  const alwaysBccForm = useLiveForm(savedAlwaysBcc, { alwaysBcc: '', revision: '' });
  const alwaysBccDraft = alwaysBccForm.values.alwaysBcc;
  const setAlwaysBccDraft = (value: string) => alwaysBccForm.set('alwaysBcc', value);
  const [saving, setSaving] = useState(false);
  const [applying, setApplying] = useState(false);

  const [addOpen, setAddOpen] = useState(false);
  // The policy revision the add dialog opened on: a concurrent change is refused, not overwritten.
  const [addRevision, setAddRevision] = useState('');
  const [newDirection, setNewDirection] = useState<'sender' | 'recipient'>('sender');
  const [newMatch, setNewMatch] = useState('');
  const [newCopyTo, setNewCopyTo] = useState('');

  // Each caller sends the revision its edits were based on (row delete: latest data; add dialog:
  // the revision it opened on; always_bcc form: its form revision).
  const savePolicy = async (nextPolicy: BccPolicy, expectedRevision: string, onSaved?: () => void) => {
    if (!data) return;
    setSaving(true);
    try {
      const updated = await apiPut<MailxSectionResponse<BccPolicy>>('/api/server/mailx/bcc', {
        expectedRevision,
        policy: nextPolicy,
      });
      onSaved?.();
      pushToast(describeMailxApplication(updated.application, locale));
      await loadData();
    } catch (err) {
      pushToast({
        tone: 'bad',
        title: bi(locale, 'Failed to save BCC policy', 'تعذر حفظ سياسة النسخة المخفية'),
        description: extractErrorMessage(err, locale).message,
      });
    } finally {
      setSaving(false);
    }
  };

  const handleAddRule = () => {
    if (!data) return;
    const match = newMatch.trim().toLowerCase();
    const copyTo = newCopyTo.trim().toLowerCase();
    if (!match || !copyTo || !copyTo.includes('@') || match === copyTo) {
      pushToast({
        tone: 'bad',
        title: bi(locale, 'Invalid BCC rule', 'قاعدة BCC غير صالحة'),
        description: bi(
          locale,
          'Provide user@domain or @domain for match, and a distinct full email address for archive copy.',
          'أدخل user@domain أو @domain للمطابقة، وبريداً إلكترونياً مختلفاً لنسخة الأرشفة.',
        ),
      });
      return;
    }

    const nextPolicy: BccPolicy = {
      ...data.policy,
      sender:
        newDirection === 'sender'
          ? [...data.policy.sender.filter((r) => r.match !== match), { match, copyTo }]
          : data.policy.sender,
      recipient:
        newDirection === 'recipient'
          ? [...data.policy.recipient.filter((r) => r.match !== match), { match, copyTo }]
          : data.policy.recipient,
    };
    setAddOpen(false);
    setNewMatch('');
    setNewCopyTo('');
    void savePolicy(nextPolicy, addRevision);
  };

  const handleApply = async () => {
    const rev = data?.compositeRevision;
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

  const combinedRows: CombinedBccRow[] = [
    ...(data?.policy.sender ?? []).map((r) => ({ ...r, direction: 'sender' as const })),
    ...(data?.policy.recipient ?? []).map((r) => ({ ...r, direction: 'recipient' as const })),
  ];

  const columns: DataTableColumn<CombinedBccRow>[] = [
    {
      id: 'direction',
      header: bi(locale, 'Direction', 'الاتجاه'),
      sortValue: (r) => r.direction,
      cell: (r) => (
        <StatusBadge
          tone={r.direction === 'sender' ? 'info' : 'neutral'}
          label={
            r.direction === 'sender'
              ? bi(locale, 'Sender BCC', 'نسخة مخفية للمرسل')
              : bi(locale, 'Recipient BCC', 'نسخة مخفية للمستلم')
          }
        />
      ),
    },
    {
      id: 'match',
      header: bi(locale, 'Match address or @domain', 'العنوان أو النطاق المطابق'),
      sortValue: (r) => r.match,
      cell: (r) => <Bdi>{r.match}</Bdi>,
    },
    {
      id: 'copyTo',
      header: bi(locale, 'Copy to address', 'نسخ إلى البريد'),
      sortValue: (r) => r.copyTo,
      cell: (r) => <Bdi>{r.copyTo}</Bdi>,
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
            if (!data) return;
            const nextPolicy: BccPolicy = {
              ...data.policy,
              sender:
                r.direction === 'sender'
                  ? data.policy.sender.filter((item) => item.match !== r.match)
                  : data.policy.sender,
              recipient:
                r.direction === 'recipient'
                  ? data.policy.recipient.filter((item) => item.match !== r.match)
                  : data.policy.recipient,
            };
            void savePolicy(nextPolicy, data.revision);
          }}
        >
          {t('common.delete')}
        </Button>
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
          'Configure Postfix always_bcc, sender_bcc_maps, and recipient_bcc_maps archival copies.',
          'إعداد قواعد الأرشفة بالنسخة المخفية الشاملة وللمرسلين والمستلمين في Postfix.',
        )}
        breadcrumbs={buildBreadcrumbs(surface, sectionTitle, pageTitle, page.route)}
        statusPill={
          data ? (
            <StatusBadge
              tone={mailxStateTone(data.state)}
              label={mailxStateLabel(data.state, locale)}
            />
          ) : undefined
        }
        primaryAction={{
          label: bi(locale, 'Add BCC rule', 'إضافة قاعدة BCC'),
          icon: <Plus className="size-4" />,
          onClick: () => {
            setAddRevision(data?.revision ?? '');
            setAddOpen(true);
          },
          disabled: !data,
        }}
        secondaryActions={[
          {
            id: 'apply-bcc',
            label: bi(locale, 'Apply BCC policy', 'تطبيق سياسة BCC'),
            onSelect: () => void handleApply(),
            disabled: applying || !data,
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
          title={bi(locale, 'Unable to load BCC rules', 'تعذر تحميل قواعد النسخة المخفية')}
          message={error}
          onRetry={() => void loadData()}
        />
      ) : loading && !data ? (
        <TableSkeleton rows={5} columns={4} />
      ) : (
        <div className="space-y-6">
          <DataTable
            rows={combinedRows}
            columns={columns}
            getRowId={(r) => `${r.direction}:${r.match}`}
            searchable
            searchPlaceholder={bi(locale, 'Search match or archive address', 'ابحث بالعنوان المطابق أو بريد الأرشفة')}
            searchMatcher={(r, q) =>
              r.match.toLowerCase().includes(q) || r.copyTo.toLowerCase().includes(q)
            }
            emptyTitle={bi(locale, 'No per-address BCC rules', 'لا توجد قواعد BCC مخصصة')}
            emptyDescription={bi(
              locale,
              'Add sender_bcc_maps or recipient_bcc_maps rules for specific mailboxes or @domains.',
              'أضف قواعد نسخ مخفية للمرسلين أو المستلمين لصناديق بريد أو نطاقات محددة.',
            )}
          />

          <Card>
            <CardHeader
              title={bi(locale, 'Global always_bcc target', 'النسخة المخفية الشاملة (always_bcc)')}
              subtitle={bi(
                locale,
                'Optional server-wide archive mailbox receiving a copy of all messages processed by Postfix.',
                'صندوق بريد أرشفة اختياري على مستوى الخادم يستقبل نسخة من كل الرسائل.',
              )}
            />
            <CardBody>
              <LiveFormNotice form={alwaysBccForm} className="mb-4" />
              <Field label={bi(locale, 'Archive email address (leave blank to disable)', 'عنوان بريد الأرشفة (اتركه فارغاً للتعطيل)')}>
                {({ id, describedBy }) => (
                  <Input
                    id={id}
                    aria-describedby={describedBy}
                    technicalLtr
                    value={alwaysBccDraft}
                    onChange={(e) => setAlwaysBccDraft(e.target.value)}
                    placeholder="archive@example.com"
                  />
                )}
              </Field>
            </CardBody>
            <CardFooter>
              <Button
                variant="primary"
                loading={saving}
                onClick={() => {
                  if (!data) return;
                  void savePolicy(
                    {
                      ...data.policy,
                      alwaysBcc: alwaysBccDraft.trim() ? alwaysBccDraft.trim().toLowerCase() : null,
                    },
                    alwaysBccForm.values.revision,
                    alwaysBccForm.markSaved,
                  );
                }}
              >
                {t('common.save')}
              </Button>
            </CardFooter>
          </Card>
        </div>
      )}

      <Dialog
        open={addOpen}
        onOpenChange={setAddOpen}
        title={bi(locale, 'Add BCC archive rule', 'إضافة قاعدة أرشفة BCC')}
        footer={
          <div className="flex flex-wrap items-center gap-2">
            <Button variant="ghost" onClick={() => setAddOpen(false)}>
              {t('common.cancel')}
            </Button>
            <Button variant="primary" loading={saving} onClick={handleAddRule}>
              {t('common.save')}
            </Button>
          </div>
        }
      >
        <div className="space-y-4">
          <Field label={bi(locale, 'Rule direction', 'اتجاه القاعدة')}>
            {({ id, describedBy }) => (
              <Select
                id={id}
                ariaDescribedBy={describedBy}
                value={newDirection}
                onValueChange={(val) => setNewDirection(val as 'sender' | 'recipient')}
                options={[
                  { value: 'sender', label: bi(locale, 'Sender (sender_bcc_maps)', 'المرسل (sender_bcc_maps)') },
                  { value: 'recipient', label: bi(locale, 'Recipient (recipient_bcc_maps)', 'المستلم (recipient_bcc_maps)') },
                ]}
              />
            )}
          </Field>
          <Field label={bi(locale, 'Match address or @domain', 'العنوان أو @النطاق المطابق')} required>
            {({ id, describedBy }) => (
              <Input
                id={id}
                aria-describedby={describedBy}
                technicalLtr
                value={newMatch}
                onChange={(e) => setNewMatch(e.target.value)}
                placeholder="@example.com"
              />
            )}
          </Field>
          <Field label={bi(locale, 'Copy destination address', 'عنوان الوجهة للنسخ')} required>
            {({ id, describedBy }) => (
              <Input
                id={id}
                aria-describedby={describedBy}
                technicalLtr
                value={newCopyTo}
                onChange={(e) => setNewCopyTo(e.target.value)}
                placeholder="compliance@example.com"
              />
            )}
          </Field>
        </div>
      </Dialog>
    </div>
  );
}
