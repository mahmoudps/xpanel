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
} from '../../../components/index.ts';
import { Bdi } from '../../../components/Bdi.tsx';
import { apiGet, apiPost, apiPut } from '../../../lib/api-client.ts';
import { useLiveForm, useLiveResource } from '../../../lib/live-resource.ts';
import { useI18n } from '../../../lib/i18n.tsx';
import {
  Textarea,
  bi,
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
  observedAt: string;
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
        title: bi(locale, 'Preview failed', 'فشلت المعاينة'),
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
        title: bi(locale, 'Failed to save server settings', 'تعذر حفظ إعدادات الخادم'),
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
        title: bi(locale, 'Failed to save advanced settings', 'تعذر حفظ الإعدادات المتقدمة'),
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
        title: bi(locale, 'Configuration backup created', 'تم إنشاء نسخة احتياطية للإعدادات'),
      });
      void loadAll();
    } catch (err) {
      pushToast({
        tone: 'bad',
        title: bi(locale, 'Backup creation failed', 'فشل إنشاء النسخة الاحتياطية'),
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
          title: bi(locale, 'Mail policy restored from backup', 'تمت استعادة سياسة البريد من النسخة الاحتياطية'),
        });
      } else {
        await apiPost('/api/server/mailx-config/reset', {
          type: confirmAction.resetType,
          expectedRevision: backupsRes.compositeRevision,
        });
        pushToast({
          tone: 'ok',
          title: bi(locale, 'Mail configuration reset completed', 'تمت إعادة ضبط إعدادات البريد'),
        });
      }
      setConfirmAction(null);
      void loadAll();
    } catch (err) {
      pushToast({
        tone: 'bad',
        title: bi(locale, 'Configuration action failed', 'فشل إجراء الإعدادات'),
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
        title: bi(locale, 'Apply failed', 'فشل التطبيق'),
        description: extractErrorMessage(err, locale).message,
      });
    } finally {
      setApplying(false);
    }
  };

  const certOptions = [
    { value: 'default', label: bi(locale, 'Server default certificate', 'شهادة الخادم الافتراضية') },
    ...(serverRes?.choices?.certificates ?? []).map((c) => ({
      value: c.id,
      label: `${c.names[0] ?? c.id} (${formatTimestamp(c.notAfter, locale)})`,
    })),
  ];

  const observedColumns: DataTableColumn<ObservedSettingRow>[] = [
    {
      id: 'source',
      header: bi(locale, 'Daemon', 'الخدمة'),
      sortValue: (r) => r.source,
      cell: (r) => <StatusBadge tone="neutral" label={r.source} />,
    },
    {
      id: 'key',
      header: bi(locale, 'Parameter', 'المعامل'),
      sortValue: (r) => r.key,
      cell: (r) => <Bdi>{r.key}</Bdi>,
    },
    {
      id: 'observed',
      header: bi(locale, 'Live value', 'القيمة الحالية'),
      cell: (r) => <Bdi>{r.observed ?? '-'}</Bdi>,
    },
    {
      id: 'desired',
      header: bi(locale, 'Managed policy', 'السياسة المدارة'),
      cell: (r) => <Bdi>{r.desired ?? '-'}</Bdi>,
    },
    {
      id: 'state',
      header: bi(locale, 'State', 'الحالة'),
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
      header: bi(locale, 'Created', 'تاريخ الإنشاء'),
      sortValue: (r) => r.createdAt,
      cell: (r) => formatTimestamp(r.createdAt, locale),
    },
    {
      id: 'reason',
      header: bi(locale, 'Reason', 'السبب'),
      cell: (r) => <StatusBadge tone="info" label={r.reason} />,
    },
    {
      id: 'createdBy',
      header: bi(locale, 'Actor', 'المنفذ'),
      cell: (r) => <Bdi>{r.createdBy}</Bdi>,
    },
    {
      id: 'fingerprint',
      header: bi(locale, 'Fingerprint', 'البصمة'),
      cell: (r) => <Bdi>{r.fingerprint.slice(0, 16)}</Bdi>,
    },
    {
      id: 'actions',
      header: t('common.actions'),
      align: 'end',
      cell: (r) => (
        <Button
          size="sm"
          variant="secondary"
          onClick={() => setConfirmAction({ kind: 'restore', backup: r })}
        >
          {bi(locale, 'Restore', 'استعادة')}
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
          label: bi(locale, 'Apply configuration', 'تطبيق الإعدادات'),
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
          title={bi(locale, 'Unable to load mail server configuration', 'تعذر تحميل إعدادات خادم البريد')}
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
              label: bi(locale, 'Live daemon state', 'حالة الخدمات المباشرة'),
              content: (
                <div className="space-y-6">
                  <DataTable
                    rows={observed?.settings ?? []}
                    columns={observedColumns}
                    getRowId={(r) => `${r.source}:${r.key}`}
                    searchable
                    searchPlaceholder={bi(locale, 'Search Postfix or Dovecot parameter', 'ابحث في معاملات Postfix أو Dovecot')}
                    searchMatcher={(r, q) =>
                      r.key.toLowerCase().includes(q) ||
                      r.source.toLowerCase().includes(q) ||
                      (r.observed?.toLowerCase().includes(q) ?? false)
                    }
                    emptyTitle={bi(locale, 'No parameters read', 'لم تُقرأ معاملات')}
                    emptyDescription={bi(
                      locale,
                      'Postfix and Dovecot runtime parameters appear here when the host agent is connected.',
                      'تظهر معاملات تشغيل Postfix وDovecot هنا عند اتصال وكيل الخادم.',
                    )}
                  />

                  <Card>
                    <CardHeader
                      title={bi(locale, 'Postfix master.cf listeners', 'مستمعات Postfix master.cf')}
                      subtitle={
                        observed
                          ? bi(
                              locale,
                              `Observed ${formatTimestamp(observed.observedAt, locale)}`,
                              `آخر رصد ${formatTimestamp(observed.observedAt, locale)}`,
                            )
                          : undefined
                      }
                    />
                    <CardBody>
                      <div className="space-y-2">
                        {(observed?.services ?? []).map((svc) => (
                          <div key={svc.service} className="flex items-center justify-between gap-2">
                            <div className="space-y-2">
                              <Bdi>{svc.service}</Bdi>
                              <span className="text-muted text-[12px]">
                                <Bdi>{svc.observed ?? '-'}</Bdi>
                              </span>
                            </div>
                            <StatusBadge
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
              label: bi(locale, 'Postfix, Dovecot & TLS', 'Postfix وDovecot وTLS'),
              content: (
                <Card>
                  <CardHeader
                    title={bi(locale, 'Core mail server configuration', 'إعدادات خادم البريد الأساسية')}
                    subtitle={bi(
                      locale,
                      'Manage main.cf parameters, Dovecot protocols, DNSBL RBL hosts, and TLS service certificates.',
                      'إدارة معاملات main.cf وبروتوكولات Dovecot وقوائم الحظر RBL وشهادات TLS.',
                    )}
                  />
                  <CardBody>
                    <div className="space-y-4">
                      <LiveFormNotice form={serverForm} className="mb-4" />
                      <div className="grid grid-cols-1 sm:grid-cols-2 gap-4">
                        <Field label={bi(locale, 'Dovecot protocols', 'بروتوكولات Dovecot')}>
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
                        <Field label={bi(locale, 'Dovecot minimum TLS', 'أدنى بروتوكول TLS في Dovecot')}>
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
                        <Field label={bi(locale, 'SMTP port 25 certificate', 'شهادة منفذ SMTP 25')}>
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
                        <Field label={bi(locale, 'Submission (587) certificate', 'شهادة منفذ Submission 587')}>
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
                        <Field label={bi(locale, 'IMAP/POP3 certificate', 'شهادة IMAP/POP3')}>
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

                      <Field label={bi(locale, 'Managed Postfix main.cf keys (key = value)', 'مفاتيح Postfix main.cf المدارة (key = value)')}>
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

                      <Field label={bi(locale, 'DNSBL / RBL domains (one per line)', 'نطاقات RBL / DNSBL (سطر لكل نطاق)')}>
                        {({ id, describedBy }) => (
                          <Textarea
                            id={id}
                            aria-describedby={describedBy}
                            technicalLtr
                            rows={4}
                            value={rblText}
                            onChange={(e) => setRblText(e.target.value)}
                            placeholder="zen.spamhaus.org"
                          />
                        )}
                      </Field>
                    </div>
                  </CardBody>
                  <CardFooter>
                    <div className="flex flex-wrap items-center gap-2">
                      <Button variant="secondary" loading={saving} onClick={() => void handlePreviewServer()}>
                        {bi(locale, 'Preview diff', 'معاينة الفروقات')}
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
              value: 'advanced',
              label: bi(locale, 'Advanced Postfix', 'إعدادات Postfix المتقدمة'),
              content: (
                <Card>
                  <CardHeader
                    title={bi(locale, 'Advanced main.cf overrides', 'تجاوزات main.cf المتقدمة')}
                    subtitle={bi(
                      locale,
                      'Additional Postfix main.cf directives (one key = value per line). Removing a line restores the Postfix default.',
                      'توجيهات إضافية في Postfix main.cf (سطر لكل مفتاح = قيمة). إزالة سطر تعيد القيمة الافتراضية.',
                    )}
                  />
                  <CardBody>
                    <LiveFormNotice form={advancedForm} className="mb-4" />
                    <Field label={bi(locale, 'Directives', 'التوجيهات')}>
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
              label: bi(locale, 'Backups & reset', 'النسخ الاحتياطي وإعادة الضبط'),
              content: (
                <div className="space-y-6">
                  <DataTable
                    rows={backupsRes?.backups ?? []}
                    columns={backupColumns}
                    getRowId={(r) => r.id}
                    toolbarExtra={
                      <div className="flex flex-wrap items-center gap-2">
                        <Button variant="secondary" loading={saving} onClick={() => void handleCreateBackup()}>
                          {bi(locale, 'Create backup', 'إنشاء نسخة احتياطية')}
                        </Button>
                        <Button
                          variant="danger"
                          onClick={() => setConfirmAction({ kind: 'reset', resetType: 'advanced' })}
                        >
                          {bi(locale, 'Reset advanced', 'إعادة ضبط المتقدم')}
                        </Button>
                        <Button
                          variant="danger"
                          onClick={() => setConfirmAction({ kind: 'reset', resetType: 'full' })}
                        >
                          {bi(locale, 'Full reset', 'إعادة ضبط كامل')}
                        </Button>
                      </div>
                    }
                    emptyTitle={bi(locale, 'No configuration backups', 'لا توجد نسخ احتياطية للإعدادات')}
                    emptyDescription={bi(
                      locale,
                      'Create a snapshot before making major Postfix or Dovecot changes.',
                      'أنشئ لقطة احتياطية قبل إجراء تغييرات كبيرة على Postfix أو Dovecot.',
                    )}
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
        title={bi(locale, 'Rendered configuration diff', 'معاينة التغييرات المولدة')}
        footer={
          <div className="flex flex-wrap items-center gap-2">
            <Button variant="ghost" onClick={() => setPreviewChanges(null)}>
              {t('common.cancel')}
            </Button>
            <Button variant="primary" loading={saving} onClick={() => void handleSaveServer()}>
              {bi(locale, 'Save & apply', 'حفظ وتطبيق')}
            </Button>
          </div>
        }
      >
        {previewChanges && previewChanges.length === 0 ? (
          <p className="text-muted">
            {bi(locale, 'No rendered Postfix or Dovecot changes.', 'لا توجد تغييرات في ملفات Postfix أو Dovecot.')}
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
            ? bi(locale, 'Restore mail policy backup', 'استعادة نسخة احتياطية')
            : bi(locale, 'Reset mail configuration', 'إعادة ضبط إعدادات البريد')
        }
        description={
          confirmAction?.kind === 'restore'
            ? bi(
                locale,
                `The mail settings saved at ${formatTimestamp(confirmAction.backup.createdAt, locale)} replace the current ones. The current settings are backed up first, and you can restore them to go back.`,
                `تحل إعدادات البريد المحفوظة في ${formatTimestamp(confirmAction.backup.createdAt, locale)} محل الإعدادات الحالية. تُحفظ الإعدادات الحالية أولًا، ويمكنك استعادتها للرجوع.`,
              )
            : confirmAction?.kind === 'reset'
              ? bi(
                  locale,
                  `${confirmAction.resetType === 'full' ? 'All mail settings' : 'The advanced mail settings'} return to the defaults. The current settings are backed up first, and you can restore them to go back.`,
                  `تعود ${confirmAction.resetType === 'full' ? 'جميع إعدادات البريد' : 'إعدادات البريد المتقدمة'} إلى القيم الافتراضية. تُحفظ الإعدادات الحالية أولًا، ويمكنك استعادتها للرجوع.`,
                )
              : ''
        }
        confirmLabel={confirmAction?.kind === 'restore' ? bi(locale, 'Restore', 'استعادة') : bi(locale, 'Reset', 'إعادة الضبط')}
      />
    </div>
  );
}
