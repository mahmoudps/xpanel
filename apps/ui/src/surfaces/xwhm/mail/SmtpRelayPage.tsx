import { Check } from 'lucide-react';
import { useMemo, useState } from 'react';
import {
  Button,
  Card,
  CardBody,
  CardFooter,
  CardHeader,
  ErrorState,
  Field,
  LiveFormNotice,
  Input,
  PageHeader,
  Skeleton,
  StatusBadge,
  Switch,
  useToast,
} from '../../../components/index.ts';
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

interface RelayPolicy {
  enabled: boolean;
  host: string | null;
  port: number;
  username: string | null;
  passwordSet: boolean;
}

export function SmtpRelayPage({ surface, section, page }: WorkspacePageProps) {
  const { locale, t, tPage, tSection } = useI18n();
  const { pushToast } = useToast();

  const relay = useLiveResource((signal) =>
    apiGet<MailxSectionResponse<RelayPolicy>>('/api/server/mailx/relay', { signal }),
  );
  const { data, loading, reload: loadData } = relay;
  const error = relay.error ? extractErrorMessage(relay.error, locale).message : null;

  const savedForm = useMemo(
    () =>
      data
        ? {
            enabled: data.policy.enabled,
            host: data.policy.host ?? '',
            port: String(data.policy.port || 587),
            username: data.policy.username ?? '',
            revision: data.revision,
          }
        : null,
    [data],
  );
  const form = useLiveForm(savedForm, { enabled: false, host: '', port: '587', username: '', revision: '' });
  const { enabled, host, port, username } = form.values;
  const setEnabled = (value: boolean) => form.set('enabled', value);
  const setHost = (value: string) => form.set('host', value);
  const setPort = (value: string) => form.set('port', value);
  const setUsername = (value: string) => form.set('username', value);
  const [password, setPassword] = useState('');
  const [saving, setSaving] = useState(false);
  const [applying, setApplying] = useState(false);

  const handleSave = async () => {
    if (!data) return;
    const portNum = Number.parseInt(port, 10);
    if (!Number.isFinite(portNum) || portNum < 1 || portNum > 65535 || portNum === 465) {
      pushToast({
        tone: 'bad',
        title: bi(locale, 'Invalid relay port', 'منفذ ترحيل غير صالح'),
        description: bi(
          locale,
          'Use a valid TCP port (typically 587 STARTTLS or 2525). Port 465 implicit TLS is not supported for Postfix relayhost.',
          'استخدم منفذ TCP صالحاً (عادة 587 STARTTLS أو 2525). المنفذ 465 غير مدعوم في ترحيل Postfix.',
        ),
      });
      return;
    }

    if (enabled && !host.trim()) {
      pushToast({
        tone: 'bad',
        title: bi(locale, 'Relay host is required', 'مضيف الترحيل مطلوب'),
      });
      return;
    }

    setSaving(true);
    try {
      const updated = await apiPut<MailxSectionResponse<RelayPolicy>>('/api/server/mailx/relay', {
        expectedRevision: form.values.revision,
        policy: {
          enabled,
          host: host.trim() || null,
          port: portNum,
          username: username.trim() || null,
        },
        password: password.trim() ? password.trim() : null,
      });
      form.markSaved();
      setPassword('');
      pushToast(describeMailxApplication(updated.application, locale));
      await loadData();
    } catch (err) {
      pushToast({
        tone: 'bad',
        title: bi(locale, 'Failed to save SMTP relay', 'تعذر حفظ مرحل SMTP'),
        description: extractErrorMessage(err, locale).message,
      });
    } finally {
      setSaving(false);
    }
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

  const pageTitle = tPage(surface, page.id, page.name);
  const sectionTitle = tSection(surface, section.id, section.name);

  return (
    <div className="space-y-6">
      <PageHeader
        title={pageTitle}
        subtitle={bi(
          locale,
          'Configure authenticated outbound SMTP smarthost forwarding.',
          'إعداد توجيه البريد الصادر عبر مزود مرحل SMTP موثق.',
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
          label: bi(locale, 'Apply relay', 'تطبيق المرحل'),
          icon: <Check className="size-4" />,
          onClick: () => void handleApply(),
          disabled: applying || !data,
        }}
        secondaryActions={[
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
          title={bi(locale, 'Unable to load SMTP relay configuration', 'تعذر تحميل إعدادات مرحل SMTP')}
          message={error}
          onRetry={() => void loadData()}
        />
      ) : loading && !data ? (
        <Skeleton heightClass="h-48" />
      ) : (
        <Card>
          <CardHeader
            title={bi(locale, 'Outbound SMTP relay host', 'مضيف ترحيل SMTP الصادر')}
            subtitle={bi(
              locale,
              'Route outbound server mail through an authenticated upstream relay provider (STARTTLS on port 587 or 2525).',
              'وجّه البريد الصادر عبر مزود ترحيل موثق (STARTTLS على المنفذ 587 أو 2525).',
            )}
            actions={
              data?.policy.passwordSet ? (
                <StatusBadge tone="ok" label={bi(locale, 'Password stored', 'كلمة المرور محفوظة')} />
              ) : (
                <StatusBadge tone="neutral" label={bi(locale, 'No password stored', 'لا توجد كلمة مرور محفوظة')} />
              )
            }
          />
          <CardBody>
            <div className="space-y-4">
              <LiveFormNotice form={form} className="mb-4" />
              <Switch
                checked={enabled}
                onCheckedChange={setEnabled}
                label={bi(locale, 'Enable outbound SMTP relay', 'تفعيل مرحل SMTP الصادر')}
              />
              <div className="grid grid-cols-1 sm:grid-cols-2 gap-4">
                <Field label={bi(locale, 'Relay hostname', 'اسم مضيف المرحل')} required={enabled}>
                  {({ id, describedBy }) => (
                    <Input
                      id={id}
                      aria-describedby={describedBy}
                      technicalLtr
                      value={host}
                      onChange={(e) => setHost(e.target.value)}
                      placeholder="smtp.provider.example"
                    />
                  )}
                </Field>
                <Field label={bi(locale, 'Relay port', 'منفذ المرحل')} required>
                  {({ id, describedBy }) => (
                    <Input
                      id={id}
                      aria-describedby={describedBy}
                      technicalLtr
                      type="number"
                      min={1}
                      max={65535}
                      value={port}
                      onChange={(e) => setPort(e.target.value)}
                    />
                  )}
                </Field>
                <Field label={bi(locale, 'SMTP username', 'اسم مستخدم SMTP')}>
                  {({ id, describedBy }) => (
                    <Input
                      id={id}
                      aria-describedby={describedBy}
                      technicalLtr
                      value={username}
                      onChange={(e) => setUsername(e.target.value)}
                      placeholder="apikey"
                    />
                  )}
                </Field>
                <Field
                  label={bi(locale, 'SMTP password', 'كلمة مرور SMTP')}
                  hint={
                    data?.policy.passwordSet
                      ? bi(locale, 'Leave blank to keep the saved password.', 'اتركه فارغاً للاحتفاظ بكلمة المرور المحفوظة.')
                      : undefined
                  }
                >
                  {({ id, describedBy }) => (
                    <Input
                      id={id}
                      aria-describedby={describedBy}
                      type="password"
                      allowPasswordToggle
                      value={password}
                      onChange={(e) => setPassword(e.target.value)}
                    />
                  )}
                </Field>
              </div>
            </div>
          </CardBody>
          <CardFooter>
            <Button variant="primary" loading={saving} onClick={() => void handleSave()}>
              {t('common.save')}
            </Button>
          </CardFooter>
        </Card>
      )}
    </div>
  );
}
