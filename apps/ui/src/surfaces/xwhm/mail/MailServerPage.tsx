import { Check } from 'lucide-react';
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
  type RowAction,
} from '../../../components/index.ts';
import { Bdi, DateCell } from '../../../components/Bdi.tsx';
import { apiGet, apiPost, apiPut } from '../../../lib/api-client.ts';
import { useLiveForm, useLiveResource } from '../../../lib/live-resource.ts';
import { translate, useI18n } from '../../../lib/i18n.tsx';
import { SecureDelivery } from './SecureDelivery.tsx';
import {
  Textarea,
  buildBreadcrumbs,
  describeMailxApplication,
  extractErrorMessage,
  formatTimestamp,
  mailxStateLabel,
  mailxStateTone,
  type MailxApplicationResult,
  type MailxSectionResponse,
  type WorkspacePageProps,
} from './shared.tsx';
import { stateLabel } from '../../../lib/state-labels.ts'
import './messages.ts'

interface ObservedSettingRow {
  source: 'postfix' | 'dovecot';
  key: string;
  observed: string | null;
  desired: string | null;
  state: 'match' | 'drift' | 'not-managed' | 'unknown';
}

interface ObservedServiceRow {
  service: string;
  observed: string | null;
  desired: string | null;
  state: string;
  options: Record<string, string>;
  otherOptions: string[];
}

interface MailServerObservedResponse {
  host: string;
  observedAt: string | null;
  sources: {
    postfix: string;
    master: string;
    dovecot: string;
    desired: string;
  };
  settings: ObservedSettingRow[];
  services: ObservedServiceRow[];
}

interface MailServerPolicy {
  postfix: Record<string, string>;
  dovecot: Record<string, string>;
  rbl: string[] | null;
  certificates: {
    smtp: string | null;
    submission: string | null;
    imap: string | null;
  };
}

interface MailAdvancedPolicy {
  postfix: Record<string, string>;
}

interface MailBackupItem {
  id: string;
  createdAt: string;
  createdBy: string;
  reason: 'manual' | 'before-restore' | 'before-reset';
  fingerprint: string;
}

interface MailBackupsResponse {
  backups: MailBackupItem[];
  compositeRevision: string;
  fingerprint: string;
  limit: number;
}

interface PreviewChange {
  target: string;
  key: string;
  before: string | null;
  after: string | null;
}

function recordToLines(record: Record<string, string>): string {
  return Object.entries(record)
    .map(([k, v]) => `${k} = ${v}`)
    .join('\n');
}

function linesToRecord(text: string): Record<string, string> {
  const out: Record<string, string> = {};
  for (const rawLine of text.split('\n')) {
    const trimmed = rawLine.trim();
    if (!trimmed || trimmed.startsWith('#')) continue;
    const eq = trimmed.indexOf('=');
    if (eq <= 0) continue;
    const key = trimmed.slice(0, eq).trim();
    const val = trimmed.slice(eq + 1).trim();
    if (key) out[key] = val;
  }
  return out;
}

export function MailServerPage({ surface, section, page }: WorkspacePageProps) {
  const { locale, t, tPage, tSection } = useI18n();
  const { pushToast } = useToast();

  const [activeTab, setActiveTab] = useState('observed');
  const mailServer = useLiveResource(
    async (signal) => {
      const [observed, server, advanced, backups] = await Promise.all([
        apiGet<MailServerObservedResponse>('/api/server/mail-server/server', { signal }),
        apiGet<MailxSectionResponse<MailServerPolicy>>('/api/server/mailx/server', { signal }),
        apiGet<MailxSectionResponse<MailAdvancedPolicy>>('/api/server/mailx/advanced', { signal }),
        apiGet<MailBackupsResponse>('/api/server/mailx-config/backups', { signal }),
      ]);
      return { observed, server, advanced, backups };
    },
    { topics: ['state', 'job', 'host:services'] },
  );
  const { loading, reload: loadAll } = mailServer;
  const error = mailServer.error ? extractErrorMessage(mailServer.error, locale).message : null;
  const observed = mailServer.data?.observed ?? null;
  const serverRes = mailServer.data?.server ?? null;
  const advancedRes = mailServer.data?.advanced ?? null;
  const backupsRes = mailServer.data?.backups ?? null;

  const savedServer = useMemo(
    () =>
      serverRes
        ? {
            postfixText: recordToLines(serverRes.policy.postfix),
            dovecotProtocols: serverRes.policy.dovecot.protocols ?? '',
            dovecotSslMin: serverRes.policy.dovecot.ssl_min_protocol ?? '',
            rblText: (serverRes.policy.rbl ?? []).join('\n'),
            certSmtp: serverRes.policy.certificates.smtp ?? 'default',
            certSubmission: serverRes.policy.certificates.submission ?? 'default',
            certImap: serverRes.policy.certificates.imap ?? 'default',
            revision: serverRes.revision,
          }
        : null,
    [serverRes],
  );
  const serverForm = useLiveForm(savedServer, {
    postfixText: '',
    dovecotProtocols: '',
    dovecotSslMin: '',
    rblText: '',
    certSmtp: 'default',
    certSubmission: 'default',
    certImap: 'default',
    revision: '',
  });
  const { postfixText, dovecotProtocols, dovecotSslMin, rblText, certSmtp, certSubmission, certImap } =
    serverForm.values;
  const setPostfixText = (value: string) => serverForm.set('postfixText', value);
  const setDovecotProtocols = (value: string) => serverForm.set('dovecotProtocols', value);
  const setDovecotSslMin = (value: string) => serverForm.set('dovecotSslMin', value);
  const setRblText = (value: string) => serverForm.set('rblText', value);
  const setCertSmtp = (value: string) => serverForm.set('certSmtp', value);
  const setCertSubmission = (value: string) => serverForm.set('certSubmission', value);
  const setCertImap = (value: string) => serverForm.set('certImap', value);

  const savedAdvanced = useMemo(
    () =>
      advancedRes
        ? { text: recordToLines(advancedRes.policy.postfix), revision: advancedRes.revision }
        : null,
    [advancedRes],
  );
  const advancedForm = useLiveForm(savedAdvanced, { text: '', revision: '' });
  const advancedText = advancedForm.values.text;
  const setAdvancedText = (value: string) => advancedForm.set('text', value);
  const [previewChanges, setPreviewChanges] = useState<PreviewChange[] | null>(null);
  const [saving, setSaving] = useState(false);
  const [applying, setApplying] = useState(false);

  const [confirmAction, setConfirmAction] = useState<
    | { kind: 'restore'; backup: MailBackupItem }
    | { kind: 'reset'; resetType: 'advanced' | 'full' }
    | null
  >(null);

  const buildServerPolicyDraft = (): MailServerPolicy => {
    const dovecot: Record<string, string> = { ...(serverRes?.policy.dovecot ?? {}) };
    if (dovecotProtocols.trim()) dovecot.protocols = dovecotProtocols.trim();
    if (dovecotSslMin.trim()) dovecot.ssl_min_protocol = dovecotSslMin.trim();

    const rblLines = rblText
      .split('\n')
      .map((line) => line.trim())
      .filter(Boolean);

    return {
      postfix: linesToRecord(postfixText),
      dovecot,
      rbl: rblLines.length > 0 ? rblLines : null,
      certificates: {
        smtp: certSmtp === 'default' ? null : certSmtp,
        submission: certSubmission === 'default' ? null : certSubmission,
        imap: certImap === 'default' ? null : certImap,
      },
    };
  };

  const handlePreviewServer = async () => {
    if (!serverRes) return;
    setSaving(true);
    try {
      const res = await apiPost<{ section: string; changes: PreviewChange[] }>(
        '/api/server/mailx/server/preview',
        {
          expectedRevision: serverForm.values.revision,
          policy: buildServerPolicyDraft(),
        },
      );
      setPreviewChanges(res.changes);
    } catch (err) {
      pushToast({
        tone: 'bad',
        title: translate(locale, 'xwhmMail.mailServer.previewFailed'),
        description: extractErrorMessage(err, locale).message,
      });
    } finally {
      setSaving(false);
    }
  };

  const handleSaveServer = async () => {
    if (!serverRes) return;
    setSaving(true);
    try {
      const updated = await apiPut<MailxSectionResponse<MailServerPolicy>>(
        '/api/server/mailx/server',
        {
          expectedRevision: serverForm.values.revision,
          policy: buildServerPolicyDraft(),
        },
      );
      serverForm.markSaved();
      setPreviewChanges(null);
      pushToast(describeMailxApplication(updated.application, locale));
      await loadAll();
    } catch (err) {
      pushToast({
        tone: 'bad',
        title: translate(locale, 'xwhmMail.mailServer.failedSaveServerSettings'),
        description: extractErrorMessage(err, locale).message,
      });
    } finally {
      setSaving(false);
    }
  };

  const handleSaveAdvanced = async () => {
    if (!advancedRes) return;
    setSaving(true);
    try {
      const updated = await apiPut<MailxSectionResponse<MailAdvancedPolicy>>(
        '/api/server/mailx/advanced',
        {
          expectedRevision: advancedForm.values.revision,
          policy: { postfix: linesToRecord(advancedText) },
        },
      );
      advancedForm.markSaved();
      pushToast(describeMailxApplication(updated.application, locale));
      await loadAll();
    } catch (err) {
      pushToast({
        tone: 'bad',
        title: translate(locale, 'xwhmMail.mailServer.failedSaveAdvancedSettings'),
        description: extractErrorMessage(err, locale).message,
      });
    } finally {
      setSaving(false);
    }
  };

  const handleCreateBackup = async () => {
    setSaving(true);
    try {
      await apiPost('/api/server/mailx-config/backups', {});
      pushToast({
        tone: 'ok',
        title: translate(locale, 'xwhmMail.mailServer.configurationBackupCreated'),
      });
      void loadAll();
    } catch (err) {
      pushToast({
        tone: 'bad',
        title: translate(locale, 'xwhmMail.mailServer.backupCreationFailed'),
        description: extractErrorMessage(err, locale).message,
      });
    } finally {
      setSaving(false);
    }
  };

  const handleConfirmBackupOrReset = async () => {
    if (!confirmAction || !backupsRes) return;
    try {
      if (confirmAction.kind === 'restore') {
        await apiPost('/api/server/mailx-config/restore', {
          backup: confirmAction.backup.id,
          expectedRevision: backupsRes.compositeRevision,
        });
        pushToast({
          tone: 'ok',
          title: translate(locale, 'xwhmMail.mailServer.mailPolicyRestoredBackup'),
        });
      } else {
        await apiPost('/api/server/mailx-config/reset', {
          type: confirmAction.resetType,
          expectedRevision: backupsRes.compositeRevision,
        });
        pushToast({
          tone: 'ok',
          title: translate(locale, 'xwhmMail.mailServer.mailConfigurationResetCompleted'),
        });
      }
      setConfirmAction(null);
      void loadAll();
    } catch (err) {
      pushToast({
        tone: 'bad',
        title: translate(locale, 'xwhmMail.mailServer.configurationActionFailed'),
        description: extractErrorMessage(err, locale).message,
      });
    }
  };

  const handleApply = async () => {
    const rev = backupsRes?.compositeRevision ?? serverRes?.compositeRevision;
    if (!rev) return;
    setApplying(true);
    try {
      const res = await apiPost<{ application: MailxApplicationResult }>(
        '/api/server/mailx/apply',
        { expectedRevision: rev },
      );
      pushToast(describeMailxApplication(res.application, locale));
      void loadAll();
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

  const certOptions = [
    { value: 'default', label: translate(locale, 'xwhmMail.mailServer.serverDefaultCertificate') },
    ...(serverRes?.choices?.certificates ?? []).map((c) => ({
      value: c.id,
      label: `${c.names[0] ?? c.id} (${formatTimestamp(c.notAfter, locale)})`,
    })),
  ];

  const observedColumns: DataTableColumn<ObservedSettingRow>[] = [
    {
      id: 'source',
      header: translate(locale, 'xwhmMail.mailServer.daemon'),
      sortValue: (r) => r.source,
      cell: (r) => <StatusBadge tone="neutral" label={r.source} />,
    },
    {
      id: 'key',
      header: translate(locale, 'xwhmMail.mailServer.parameter'),
      sortValue: (r) => r.key,
      cell: (r) => <Bdi>{r.key}</Bdi>,
    },
    {
      id: 'observed',
      header: translate(locale, 'xwhmMail.mailServer.liveValue'),
      cell: (r) => <Bdi>{r.observed ?? '-'}</Bdi>,
    },
    {
      id: 'desired',
      header: translate(locale, 'xwhmMail.mailServer.managedPolicy'),
      cell: (r) => <Bdi>{r.desired ?? '-'}</Bdi>,
    },
    {
      id: 'state',
      header: translate(locale, 'xwhmMail.common.state'),
      sortValue: (r) => r.state,
      cell: (r) => (
        <StatusBadge
          tone={r.state === 'match' ? 'ok' : r.state === 'drift' ? 'warn' : 'neutral'}
          label={stateLabel(locale, r.state)}
        />
      ),
    },
  ];

  const backupColumns: DataTableColumn<MailBackupItem>[] = [
    {
      id: 'createdAt',
      header: translate(locale, 'xwhmMail.mailServer.created'),
      sortValue: (r) => r.createdAt,
      cell: (r) => <DateCell>{formatTimestamp(r.createdAt, locale)}</DateCell>,
    },
    {
      id: 'reason',
      header: translate(locale, 'xwhmMail.mailServer.reason'),
      cell: (r) => <StatusBadge tone="info" label={stateLabel(locale, r.reason)} />,
    },
    {
      id: 'createdBy',
      header: translate(locale, 'xwhmMail.mailServer.actor'),
      cell: (r) => <Bdi>{r.createdBy}</Bdi>,
    },
    {
      id: 'fingerprint',
      header: translate(locale, 'xwhmMail.mailServer.fingerprint'),
      cell: (r) => <Bdi>{r.fingerprint.slice(0, 16)}</Bdi>,
    },
  ];

  const backupActions: readonly RowAction<MailBackupItem>[] = [
    {
      id: 'restore',
      action: r => (
        <Button
          size="sm"
          variant="secondary"
          onClick={() => setConfirmAction({ kind: 'restore', backup: r })}
        >
          {translate(locale, 'xwhmMail.mailServer.restore')}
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
        breadcrumbs={buildBreadcrumbs(surface, sectionTitle, pageTitle, page.route)}
        statusPill={
          serverRes ? (
            <StatusBadge
              tone={mailxStateTone(serverRes.state)}
              label={mailxStateLabel(serverRes.state, locale)}
            />
          ) : undefined
        }
        primaryAction={{
          label: translate(locale, 'xwhmMail.mailServer.applyConfiguration'),
          icon: <Check className="size-4" />,
          onClick: () => void handleApply(),
          disabled: applying || (!backupsRes && !serverRes),
        }}
        secondaryActions={[
          {
            id: 'refresh',
            label: t('common.refresh'),
            onSelect: () => void loadAll(),
            disabled: loading,
          },
        ]}
      />

      {error ? (
        <ErrorState
          title={translate(locale, 'xwhmMail.mailServer.unableLoadMailServerConfiguration')}
          message={error}
          onRetry={() => void loadAll()}
        />
      ) : loading && !observed ? (
        <TableSkeleton rows={6} columns={5} />
      ) : (
        <Tabs
          value={activeTab}
          onValueChange={setActiveTab}
          items={[
            {
              value: 'observed',
              label: translate(locale, 'xwhmMail.mailServer.liveDaemonState'),
              content: (
                <div className="space-y-6">
                  <DataTable
                    rows={observed?.settings ?? []}
                    columns={observedColumns}
                    getRowId={(r) => `${r.source}:${r.key}`}
                    searchable
                    searchPlaceholder={translate(locale, 'xwhmMail.mailServer.searchPostfixDovecotParameter')}
                    searchMatcher={(r, q) =>
                      r.key.toLowerCase().includes(q) ||
                      r.source.toLowerCase().includes(q) ||
                      (r.observed?.toLowerCase().includes(q) ?? false)
                    }
                    emptyTitle={translate(locale, 'xwhmMail.mailServer.noParametersRead')}
                    emptyDescription={translate(locale, 'xwhmMail.mailServer.postfixDovecotRuntimeParametersAppear')}
                  />

                  <Card>
                    <CardHeader
                      title={translate(locale, 'xwhmMail.mailServer.postfixMasterCfListeners')}
                      subtitle={
                        observed?.observedAt
                          ? translate(locale, 'xwhmMail.common.observedObservedat', { observedAt: formatTimestamp(observed.observedAt, locale) })
                          : undefined
                      }
                    />
                    <CardBody>
                      <div className="grid gap-x-16 gap-y-2 @min-[50rem]/page:grid-cols-2">
                        {(observed?.services ?? []).map((svc) => (
                          <div key={svc.service} className="flex items-center justify-between gap-2">
                            <div className="flex min-w-0 flex-wrap items-baseline gap-x-2">
                              <Bdi>{svc.service}</Bdi>
                              <span className="text-muted text-[12px]">
                                <Bdi>{svc.observed ?? '-'}</Bdi>
                              </span>
                            </div>
                            <StatusBadge
                              className="shrink-0"
                              tone={svc.state === 'match' ? 'ok' : svc.state === 'drift' ? 'warn' : 'neutral'}
                              label={stateLabel(locale, svc.state)}
                            />
                          </div>
                        ))}
                      </div>
                    </CardBody>
                  </Card>
                </div>
              ),
            },
            {
              value: 'policy',
              label: translate(locale, 'xwhmMail.mailServer.postfixDovecotTls'),
              content: (
                <Card>
                  <CardHeader
                    title={translate(locale, 'xwhmMail.mailServer.coreMailServerConfiguration')}
                    subtitle={translate(locale, 'xwhmMail.mailServer.manageMainCfParametersDovecot')}
                  />
                  <CardBody>
                    <div className="space-y-4">
                      <LiveFormNotice form={serverForm} className="mb-4" />
                      <div className="grid grid-cols-1 sm:grid-cols-2 gap-4">
                        <Field label={translate(locale, 'xwhmMail.mailServer.dovecotProtocols')}>
                          {({ id, describedBy }) => (
                            <Input
                              id={id}
                              aria-describedby={describedBy}
                              technicalLtr
                              value={dovecotProtocols}
                              onChange={(e) => setDovecotProtocols(e.target.value)}
                              placeholder="imap pop3 lmtp sieve"
                            />
                          )}
                        </Field>
                        <Field label={translate(locale, 'xwhmMail.mailServer.dovecotMinimumTls')}>
                          {({ id, describedBy }) => (
                            <Select
                              id={id}
                              ariaDescribedBy={describedBy}
                              value={dovecotSslMin || 'TLSv1.2'}
                              onValueChange={setDovecotSslMin}
                              options={[
                                { value: 'TLSv1.2', label: 'TLSv1.2' },
                                { value: 'TLSv1.3', label: 'TLSv1.3' },
                                { value: 'TLSv1.1', label: 'TLSv1.1' },
                              ]}
                            />
                          )}
                        </Field>
                      </div>
                      <div className="grid grid-cols-1 sm:grid-cols-3 gap-4">
                        <Field label={translate(locale, 'xwhmMail.mailServer.smtpPort25Certificate')}>
                          {({ id, describedBy }) => (
                            <Select
                              id={id}
                              ariaDescribedBy={describedBy}
                              value={certSmtp}
                              onValueChange={setCertSmtp}
                              options={certOptions}
                            />
                          )}
                        </Field>
                        <Field label={translate(locale, 'xwhmMail.mailServer.submission587Certificate')}>
                          {({ id, describedBy }) => (
                            <Select
                              id={id}
                              ariaDescribedBy={describedBy}
                              value={certSubmission}
                              onValueChange={setCertSubmission}
                              options={certOptions}
                            />
                          )}
                        </Field>
                        <Field label={translate(locale, 'xwhmMail.mailServer.imapPop3Certificate')}>
                          {({ id, describedBy }) => (
                            <Select
                              id={id}
                              ariaDescribedBy={describedBy}
                              value={certImap}
                              onValueChange={setCertImap}
                              options={certOptions}
                            />
                          )}
                        </Field>
                      </div>
                      <div className="grid grid-cols-1 sm:grid-cols-2 gap-4">
                        <Field label={translate(locale, 'xwhmMail.mailServer.managedPostfixMainCfKeys')}>
                          {({ id, describedBy }) => (
                            <Textarea
                              id={id}
                              aria-describedby={describedBy}
                              technicalLtr
                              rows={8}
                              value={postfixText}
                              onChange={(e) => setPostfixText(e.target.value)}
                            />
                          )}
                        </Field>
                        <Field label={translate(locale, 'xwhmMail.mailServer.dnsblRblDomainsOnePer')}>
                          {({ id, describedBy }) => (
                            <Textarea
                              id={id}
                              aria-describedby={describedBy}
                              technicalLtr
                              rows={8}
                              value={rblText}
                              onChange={(e) => setRblText(e.target.value)}
                              placeholder="zen.spamhaus.org"
                            />
                          )}
                        </Field>
                      </div>
                    </div>
                  </CardBody>
                  <CardFooter>
                    <div className="flex flex-wrap items-center gap-2">
                      <Button variant="secondary" loading={saving} onClick={() => void handlePreviewServer()}>
                        {translate(locale, 'xwhmMail.mailServer.previewDiff')}
                      </Button>
                      <Button variant="primary" loading={saving} onClick={() => void handleSaveServer()}>
                        {t('common.save')}
                      </Button>
                    </div>
                  </CardFooter>
                </Card>
              ),
            },
            {
              value: 'delivery',
              label: t('xwhmMail.secureDelivery.title'),
              content: <SecureDelivery />,
            },
            {
              value: 'advanced',
              label: translate(locale, 'xwhmMail.mailServer.advancedPostfix'),
              content: (
                <Card>
                  <CardHeader
                    title={translate(locale, 'xwhmMail.mailServer.advancedMainCfOverrides')}
                    subtitle={translate(locale, 'xwhmMail.mailServer.additionalPostfixMainCfDirectives')}
                  />
                  <CardBody>
                    <LiveFormNotice form={advancedForm} className="mb-4" />
                    <Field label={translate(locale, 'xwhmMail.mailServer.directives')}>
                      {({ id, describedBy }) => (
                        <Textarea
                          id={id}
                          aria-describedby={describedBy}
                          technicalLtr
                          rows={10}
                          value={advancedText}
                          onChange={(e) => setAdvancedText(e.target.value)}
                          placeholder="maximal_queue_lifetime = 5d"
                        />
                      )}
                    </Field>
                  </CardBody>
                  <CardFooter>
                    <Button variant="primary" loading={saving} onClick={() => void handleSaveAdvanced()}>
                      {t('common.save')}
                    </Button>
                  </CardFooter>
                </Card>
              ),
            },
            {
              value: 'backups',
              label: translate(locale, 'xwhmMail.mailServer.backupsReset'),
              content: (
                <div className="space-y-6">
                  <DataTable
                    rows={backupsRes?.backups ?? []}
                    columns={backupColumns}
                    rowActions={backupActions}
                    getRowId={(r) => r.id}
                    toolbarExtra={
                      <div className="flex flex-wrap items-center gap-2">
                        <Button variant="secondary" loading={saving} onClick={() => void handleCreateBackup()}>
                          {translate(locale, 'xwhmMail.mailServer.createBackup')}
                        </Button>
                        <Button
                          variant="danger"
                          onClick={() => setConfirmAction({ kind: 'reset', resetType: 'advanced' })}
                        >
                          {translate(locale, 'xwhmMail.mailServer.resetAdvanced')}
                        </Button>
                        <Button
                          variant="danger"
                          onClick={() => setConfirmAction({ kind: 'reset', resetType: 'full' })}
                        >
                          {translate(locale, 'xwhmMail.mailServer.fullReset')}
                        </Button>
                      </div>
                    }
                    emptyTitle={translate(locale, 'xwhmMail.mailServer.noConfigurationBackups')}
                    emptyDescription={translate(locale, 'xwhmMail.mailServer.createSnapshotBeforeMakingMajor')}
                  />
                </div>
              ),
            },
          ]}
        />
      )}

      <Dialog
        open={previewChanges !== null}
        onOpenChange={(open) => {
          if (!open) setPreviewChanges(null);
        }}
        title={translate(locale, 'xwhmMail.mailServer.renderedConfigurationDiff')}
        footer={
          <div className="flex flex-wrap items-center gap-2">
            <Button variant="ghost" onClick={() => setPreviewChanges(null)}>
              {t('common.cancel')}
            </Button>
            <Button variant="primary" loading={saving} onClick={() => void handleSaveServer()}>
              {translate(locale, 'xwhmMail.mailServer.saveApply')}
            </Button>
          </div>
        }
      >
        {previewChanges && previewChanges.length === 0 ? (
          <p className="text-muted">
            {translate(locale, 'xwhmMail.mailServer.noRenderedPostfixDovecotChanges')}
          </p>
        ) : (
          <div className="space-y-2">
            {(previewChanges ?? []).map((item, idx) => (
              <div key={`${item.target}-${item.key}-${idx}`} className="ds-card p-4 space-y-2">
                <Bdi>{`${item.target}: ${item.key}`}</Bdi>
                <span className="text-muted text-[12px]">
                  <Bdi>{`${item.before ?? '(unset)'} -> ${item.after ?? '(unset)'}`}</Bdi>
                </span>
              </div>
            ))}
          </div>
        )}
      </Dialog>

      <ConfirmDialog
        targetLabel={confirmAction?.kind === 'restore' ? formatTimestamp(confirmAction.backup.createdAt, locale) : confirmAction?.kind === 'reset' ? t(`mailReset.${confirmAction.resetType}`) : ''}
        reversible
        open={confirmAction !== null}
        onOpenChange={(open) => {
          if (!open) setConfirmAction(null);
        }}
        onConfirm={handleConfirmBackupOrReset}
        destructive
        title={
          confirmAction?.kind === 'restore'
            ? translate(locale, 'xwhmMail.mailServer.restoreMailPolicyBackup')
            : translate(locale, 'xwhmMail.mailServer.resetMailConfiguration')
        }
        description={
          confirmAction?.kind === 'restore'
            ? translate(locale, 'xwhmMail.mailServer.mailSettingsSavedCreatedatReplace', { createdAt: formatTimestamp(confirmAction.backup.createdAt, locale) })
            : confirmAction?.kind === 'reset'
              ? translate(locale, confirmAction.resetType === 'full'
                ? 'xwhmMail.mailServer.resetAllDescription'
                : 'xwhmMail.mailServer.resetAdvancedDescription')
              : ''
        }
        confirmLabel={confirmAction?.kind === 'restore' ? translate(locale, 'xwhmMail.mailServer.restore') : translate(locale, 'xwhmMail.mailServer.reset')}
      />
    </div>
  );
}
