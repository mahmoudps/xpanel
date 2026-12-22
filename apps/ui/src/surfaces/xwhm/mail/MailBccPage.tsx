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
  type RowAction,
} from '../../../components/index.ts';
import { Bdi } from '../../../components/Bdi.tsx';
import { apiGet, apiPost, apiPut } from '../../../lib/api-client.ts';
import { useLiveForm, useLiveResource } from '../../../lib/live-resource.ts';
import { isEmail } from '../../../lib/form-rules.ts';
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
import './messages.ts';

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
        title: translate(locale, 'xwhmMail.mailBcc.failedSaveBccPolicy'),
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
        title: translate(locale, 'xwhmMail.common.applyFailed'),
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
      header: translate(locale, 'xwhmMail.mailBcc.direction'),
      sortValue: (r) => r.direction,
      cell: (r) => (
        <StatusBadge
          tone={r.direction === 'sender' ? 'info' : 'neutral'}
          label={
            r.direction === 'sender'
              ? translate(locale, 'xwhmMail.mailBcc.senderBcc')
              : translate(locale, 'xwhmMail.mailBcc.recipientBcc')
          }
        />
      ),
    },
    {
      id: 'match',
      header: translate(locale, 'xwhmMail.mailBcc.matchAddressDomain'),
      sortValue: (r) => r.match,
      cell: (r) => <Bdi>{r.match}</Bdi>,
    },
    {
      id: 'copyTo',
      header: translate(locale, 'xwhmMail.mailBcc.copyAddress'),
      sortValue: (r) => r.copyTo,
      cell: (r) => <Bdi>{r.copyTo}</Bdi>,
    },
  ];

  const rowActions: readonly RowAction<CombinedBccRow>[] = [
    {
      id: 'delete',
      action: r => (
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
        subtitle={translate(locale, 'xwhmMail.mailBcc.configurePostfixAlwaysBccSender')}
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
          label: translate(locale, 'xwhmMail.mailBcc.addBccRule'),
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
            label: translate(locale, 'xwhmMail.mailBcc.applyBccPolicy'),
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
          title={translate(locale, 'xwhmMail.mailBcc.unableLoadBccRules')}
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
            rowActions={rowActions}
            getRowId={(r) => `${r.direction}:${r.match}`}
            searchable
            searchPlaceholder={translate(locale, 'xwhmMail.mailBcc.searchMatchArchiveAddress')}
            searchMatcher={(r, q) =>
              r.match.toLowerCase().includes(q) || r.copyTo.toLowerCase().includes(q)
            }
            emptyTitle={translate(locale, 'xwhmMail.mailBcc.noPeraddressBccRules')}
            emptyDescription={translate(locale, 'xwhmMail.mailBcc.addSenderBccMapsRecipient')}
          />

          <Card>
            <CardHeader
              title={translate(locale, 'xwhmMail.mailBcc.globalAlwaysBccTarget')}
              subtitle={translate(locale, 'xwhmMail.mailBcc.optionalServerwideArchiveMailboxReceiving')}
            />
            <CardBody>
              <LiveFormNotice form={alwaysBccForm} className="mb-4" />
              <Field label={translate(locale, 'xwhmMail.mailBcc.archiveEmailAddressLeaveBlank')}>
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
        title={translate(locale, 'xwhmMail.mailBcc.addBccArchiveRule')}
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
          <Field label={translate(locale, 'xwhmMail.mailBcc.ruleDirection')}>
            {({ id, describedBy }) => (
              <Select
                id={id}
                ariaDescribedBy={describedBy}
                value={newDirection}
                onValueChange={(val) => setNewDirection(val as 'sender' | 'recipient')}
                options={[
                  { value: 'sender', label: translate(locale, 'xwhmMail.mailBcc.senderSenderBccMaps') },
                  { value: 'recipient', label: translate(locale, 'xwhmMail.mailBcc.recipientRecipientBccMaps') },
                ]}
              />
            )}
          </Field>
          <Field
            label={translate(locale, 'xwhmMail.mailBcc.matchAddressDomainLabel')}
            required
            problem={newMatch.includes('@') ? null : translate(locale, 'xwhmMail.mailBcc.provideUserDomainDomainMatch')}
          >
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
          <Field
            label={translate(locale, 'xwhmMail.mailBcc.copyDestinationAddress')}
            required
            problem={!isEmail(newCopyTo.trim()) ? t('forms.email')
              : newCopyTo.trim().toLowerCase() === newMatch.trim().toLowerCase() ? translate(locale, 'xwhmMail.mailBcc.copyAddressMustDiffer') : null}
          >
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
