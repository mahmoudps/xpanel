import { KeyRound, RefreshCw } from 'lucide-react';
import { useState, type FormEvent } from 'react';
import {
  Bdi,
  Button,
  ConfirmDialog,
  DataTable,
  Dialog,
  ErrorState,
  Field,
  Form,
  Input,
  StatusBadge,
  TableSkeleton,
  useToast,
  type DataTableColumn,
  type RowAction,
} from '../../../components/index.ts';
import { apiGet, apiPost, apiPut } from '../../../lib/api-client.ts';
import { formatNumber } from '../../../lib/formatters.ts';
import { translate, useI18n } from '../../../lib/i18n.tsx';
import { useLiveResource } from '../../../lib/live-resource.ts';
import { extractErrorMessage } from './shared.tsx';
import './messages.ts';

interface ServerMailingList {
  readonly id: string;
  readonly address: string;
  readonly account: string | null;
  readonly passwordSet: boolean;
  readonly members: number;
}

/** Every mailing list on the server: reset a list's moderator password, restart delivery. */
export function MailingListsSection() {
  const { locale, t } = useI18n();
  const { pushToast } = useToast();
  const { data, error: loadError, reload } = useLiveResource((signal) =>
    apiGet<{ lists: ServerMailingList[] }>('/api/server/mailing-lists', { signal }),
  );
  const [target, setTarget] = useState<ServerMailingList | null>(null);
  const [password, setPassword] = useState('');
  const [saving, setSaving] = useState(false);
  const [problem, setProblem] = useState<{ message: string } | null>(null);
  const [confirmRestart, setConfirmRestart] = useState(false);

  const close = () => {
    setTarget(null);
    setPassword('');
    setProblem(null);
  };
  const savePassword = async (event: FormEvent) => {
    event.preventDefault();
    if (!target || saving) return;
    setSaving(true);
    setProblem(null);
    try {
      await apiPut(`/api/server/mailing-lists/${target.id}/password`, { password });
      pushToast({ tone: 'ok', title: translate(locale, 'xwhmMail.mailingListsSection.listPasswordChanged'), description: target.address });
      close();
      await reload();
    } catch (err) {
      setProblem(extractErrorMessage(err, locale));
    } finally {
      setSaving(false);
    }
  };
  const restart = async () => {
    await apiPost('/api/server/mailing-lists/restart');
    pushToast({ tone: 'ok', title: translate(locale, 'xwhmMail.mailingListsSection.listDeliveryRestarted') });
  };

  if (!data) {
    return loadError ? (
      <ErrorState message={extractErrorMessage(loadError, locale).message} onRetry={() => void reload()} />
    ) : (
      <TableSkeleton rows={4} columns={4} />
    );
  }

  const columns: DataTableColumn<ServerMailingList>[] = [
    { id: 'address', header: translate(locale, 'xwhmMail.mailingListsSection.list'), mobileRole: 'primary', sortValue: (row) => row.address, cell: (row) => <Bdi className="font-medium">{row.address}</Bdi> },
    { id: 'account', header: translate(locale, 'xwhmMail.common.account'), mobileRole: 'secondary', sortValue: (row) => row.account ?? '', cell: (row) => <Bdi>{row.account ?? '-'}</Bdi> },
    { id: 'members', header: translate(locale, 'xwhmMail.mailingListsSection.subscribers'), align: 'end', numeric: true, mobileRole: 'metric', sortValue: (row) => row.members, cell: (row) => formatNumber(row.members, locale) },
    {
      id: 'password',
      header: translate(locale, 'xwhmMail.mailingListsSection.moderatorPassword'),
      cell: (row) => (
        <StatusBadge tone={row.passwordSet ? 'ok' : 'neutral'} label={row.passwordSet ? translate(locale, 'xwhmMail.mailingListsSection.set') : translate(locale, 'xwhmMail.mailingListsSection.notSet')} />
      ),
    },
  ];

  const rowActions: readonly RowAction<ServerMailingList>[] = [
    {
      id: 'password',
      action: row => (
        <Button size="sm" variant="secondary" leadingIcon={<KeyRound className="size-4" />} onClick={() => setTarget(row)}>
          {translate(locale, 'xwhmMail.mailingListsSection.changePassword')}
        </Button>
      ),
    },
  ];

  return (
    <>
      <DataTable
        rows={data.lists}
        columns={columns}
        rowActions={rowActions}
        getRowId={(row) => row.id}
        getRowLabel={(row) => row.address}
        searchable
        searchMatcher={(row, query) => `${row.address} ${row.account ?? ''}`.toLowerCase().includes(query.toLowerCase())}
        toolbarExtra={
          <Button variant="secondary" leadingIcon={<RefreshCw className="size-4" />} onClick={() => setConfirmRestart(true)}>
            {translate(locale, 'xwhmMail.mailingListsSection.restartDelivery')}
          </Button>
        }
        emptyTitle={translate(locale, 'xwhmMail.mailingListsSection.noMailingLists')}
        emptyDescription={translate(locale, 'xwhmMail.mailingListsSection.accountsCreateTheirListsXpanel')}
      />
      <Dialog
        open={target !== null}
        onOpenChange={(open) => { if (!open) close(); }}
        busy={saving}
        title={translate(locale, 'xwhmMail.mailingListsSection.changeListPassword')}
        description={target?.address}
        footer={
          <>
            <Button variant="secondary" disabled={saving} onClick={close}>{t('common.cancel')}</Button>
            <Button type="submit" form="list-password-form" variant="primary" loading={saving}>{t('common.save')}</Button>
          </>
        }
      >
        <Form id="list-password-form" className="ds-form" onSubmit={(event) => void savePassword(event)}>
          {problem && <ErrorState message={problem.message} />}
          <Field label={translate(locale, 'xwhmMail.mailingListsSection.newPassword')} hint={translate(locale, 'xwhmMail.mailingListsSection.least8Characters')} required>
            {({ id, describedBy }) => (
              <Input id={id} aria-describedby={describedBy} type="password" autoComplete="new-password" minLength={8} technicalLtr value={password} onChange={(event) => setPassword(event.target.value)} onGenerate={setPassword} />
            )}
          </Field>
        </Form>
      </Dialog>
      <ConfirmDialog
        targetLabel={t('mailingLists.delivery')}
        reversible={false}
        open={confirmRestart}
        onOpenChange={setConfirmRestart}
        title={translate(locale, 'xwhmMail.mailingListsSection.restartListDelivery')}
        description={translate(locale, 'xwhmMail.mailingListsSection.mailServerRestartsMailWaits')}
        confirmLabel={translate(locale, 'xwhmMail.mailingListsSection.restart')}
        onConfirm={restart}
      />
    </>
  );
}
