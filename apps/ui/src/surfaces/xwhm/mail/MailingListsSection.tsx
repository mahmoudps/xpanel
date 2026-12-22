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
  Input,
  StatusBadge,
  TableSkeleton,
  useToast,
  type DataTableColumn,
} from '../../../components/index.ts';
import { apiGet, apiPost, apiPut } from '../../../lib/api-client.ts';
import { formatNumber } from '../../../lib/formatters.ts';
import { useI18n } from '../../../lib/i18n.tsx';
import { useLiveResource } from '../../../lib/live-resource.ts';
import { bi, extractErrorMessage } from './shared.tsx';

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
      pushToast({ tone: 'ok', title: bi(locale, 'List password changed', 'تغيّرت كلمة مرور القائمة'), description: target.address });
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
    pushToast({ tone: 'ok', title: bi(locale, 'List delivery restarted', 'أعيد تشغيل تسليم القوائم') });
  };

  if (!data) {
    return loadError ? (
      <ErrorState message={extractErrorMessage(loadError, locale).message} onRetry={() => void reload()} />
    ) : (
      <TableSkeleton rows={4} columns={4} />
    );
  }

  const columns: DataTableColumn<ServerMailingList>[] = [
    { id: 'address', header: bi(locale, 'List', 'القائمة'), mobileRole: 'primary', sortValue: (row) => row.address, cell: (row) => <Bdi className="font-medium">{row.address}</Bdi> },
    { id: 'account', header: bi(locale, 'Account', 'الحساب'), mobileRole: 'secondary', sortValue: (row) => row.account ?? '', cell: (row) => <Bdi>{row.account ?? '-'}</Bdi> },
    { id: 'members', header: bi(locale, 'Subscribers', 'المشتركون'), align: 'end', numeric: true, mobileRole: 'metric', sortValue: (row) => row.members, cell: (row) => formatNumber(row.members, locale) },
    {
      id: 'password',
      header: bi(locale, 'Moderator password', 'كلمة مرور المشرف'),
      cell: (row) => (
        <StatusBadge tone={row.passwordSet ? 'ok' : 'neutral'} label={row.passwordSet ? bi(locale, 'Set', 'محددة') : bi(locale, 'Not set', 'غير محددة')} />
      ),
    },
    {
      id: 'actions',
      header: t('common.actions'),
      align: 'end',
      mobileRole: 'actions',
      cell: (row) => (
        <Button size="sm" variant="secondary" leadingIcon={<KeyRound className="size-4" />} onClick={() => setTarget(row)}>
          {bi(locale, 'Change password', 'تغيير كلمة المرور')}
        </Button>
      ),
    },
  ];

  return (
    <>
      <DataTable
        rows={data.lists}
        columns={columns}
        getRowId={(row) => row.id}
        getRowLabel={(row) => row.address}
        searchable
        searchMatcher={(row, query) => `${row.address} ${row.account ?? ''}`.toLowerCase().includes(query.toLowerCase())}
        toolbarExtra={
          <Button variant="secondary" leadingIcon={<RefreshCw className="size-4" />} onClick={() => setConfirmRestart(true)}>
            {bi(locale, 'Restart delivery', 'إعادة تشغيل التسليم')}
          </Button>
        }
        emptyTitle={bi(locale, 'No mailing lists', 'لا توجد قوائم بريدية')}
        emptyDescription={bi(locale, 'Accounts create their lists in xPanel.', 'تنشئ الحسابات قوائمها من xPanel.')}
      />
      <Dialog
        open={target !== null}
        onOpenChange={(open) => { if (!open) close(); }}
        busy={saving}
        title={bi(locale, 'Change list password', 'تغيير كلمة مرور القائمة')}
        description={target?.address}
        footer={
          <>
            <Button variant="secondary" disabled={saving} onClick={close}>{t('common.cancel')}</Button>
            <Button type="submit" form="list-password-form" variant="primary" loading={saving}>{t('common.save')}</Button>
          </>
        }
      >
        <form id="list-password-form" className="ds-form" noValidate onSubmit={(event) => void savePassword(event)}>
          {problem && <ErrorState message={problem.message} />}
          <Field label={bi(locale, 'New password', 'كلمة المرور الجديدة')} hint={bi(locale, 'At least 8 characters.', '8 أحرف على الأقل.')} required>
            {({ id, describedBy }) => (
              <Input id={id} aria-describedby={describedBy} type="password" autoComplete="new-password" minLength={8} technicalLtr value={password} onChange={(event) => setPassword(event.target.value)} onGenerate={setPassword} />
            )}
          </Field>
        </form>
      </Dialog>
      <ConfirmDialog
        targetLabel={t('mailingLists.delivery')}
        reversible={false}
        open={confirmRestart}
        onOpenChange={setConfirmRestart}
        title={bi(locale, 'Restart list delivery', 'إعادة تشغيل تسليم القوائم')}
        description={bi(locale, 'The mail server restarts. Mail waits a few seconds and nothing is lost.', 'يُعاد تشغيل خادم البريد. ينتظر البريد ثواني قليلة ولا يُفقد شيء.')}
        confirmLabel={bi(locale, 'Restart', 'إعادة التشغيل')}
        onConfirm={restart}
      />
    </>
  );
}
