import { Bell, KeyRound, RefreshCw, RotateCcw, Save, Send } from 'lucide-react'
import { useMemo, useState } from 'react'
import type { LocaleCode } from '../../../lib/types.ts'
import {
  Bdi,
  Button,
  Card,
  CardBody,
  CardFooter,
  CardHeader,
  ConfirmDialog,
  Dialog,
  ErrorState,
  Field,
  Input,
  LiveFormNotice,
  LiveReadState,
  PageHeader,
  Select,
  Skeleton,
  StatusBadge,
  Switch,
  Tabs,
  useToast,
} from '../../../components/index.ts'
import { apiGet, apiPost, apiPut } from '../../../lib/api-client.ts'
import { useLiveForm, useLiveResource } from '../../../lib/live-resource.ts'
import { SystemMailCard } from './SystemMailCard.tsx'
import { TemplateActions } from './TemplateActions.tsx'
import {
  bi,
  extractErrorInfo,
  formatTimestamp,
  parseCommaOrLineList,
  usePageIdentity,
  type WorkspacePageProps,
} from './shared.tsx'

interface NotificationsResponse {
  readonly state: 'default' | 'saved' | 'invalid'
  readonly settings: {
    readonly recipients: readonly string[]
    readonly events: readonly string[]
    readonly webhook: {
      readonly enabled: boolean
      readonly url: string
    } | null
    readonly emailMinimumSeverity?: string
    readonly telegram?: {
      readonly enabled: boolean
      readonly chatId: string
      readonly tokenSet: boolean
    } | null
  } | null
  readonly revision: string
  readonly events: readonly string[]
  readonly signingKey: {
    readonly fingerprint: string
    readonly createdAt: string
    readonly createdBy: string
  } | null
  readonly createdSigningKey?: string
}

interface TemplateEventRow {
  readonly event: string
  readonly label: string
  readonly state: string
  readonly variables: string
  readonly en: { readonly subject: string; readonly body: string }
  readonly ar: { readonly subject: string; readonly body: string }
}

interface NotificationTemplatesResponse {
  readonly revision: string
  readonly events: readonly TemplateEventRow[]
}

/** The editable text of one event's template, with the templates revision it was read at. */
function templateFields(row: TemplateEventRow, revision: string) {
  return {
    tplEnSubject: row.en.subject,
    tplEnBody: row.en.body,
    tplArSubject: row.ar.subject,
    tplArBody: row.ar.body,
    revision,
  }
}

// The server names events by their audit action; people read these words instead.
const EVENT_LABELS: Record<string, readonly [string, string]> = {
  'monitoring.alert': ['Monitoring alert', 'تنبيه مراقبة'],
  'auth.lockout': ['Sign-in locked after failed attempts', 'قفل الدخول بعد محاولات فاشلة'],
  'auth.login_failed': ['Failed sign-in', 'محاولة دخول فاشلة'],
  'auth.2fa_disabled': ['Two-factor authentication turned off', 'إيقاف التحقق بخطوتين'],
  'reconcile.failed': ['Applying configuration failed', 'فشل تطبيق الإعدادات'],
  'reconcile.rolled_back': ['Configuration rolled back', 'التراجع عن الإعدادات'],
  'upgrade.handoff_failed': ['Upgrade not confirmed', 'لم يُؤكَّد التحديث'],
  'agent.internal_error': ['Server agent error', 'خطأ في وكيل الخادم'],
  'api.internal_error': ['Panel internal error', 'خطأ داخلي في اللوحة'],
  'account.provisioned': ['Account created', 'إنشاء حساب'],
  'account.suspended': ['Account suspended', 'إيقاف حساب'],
  'account.unsuspended': ['Account reactivated', 'إعادة تفعيل حساب'],
  'quota.warning': ['Disk quota warning', 'تحذير مساحة القرص'],
  'ssl.renewal': ['Certificate renewal report', 'تقرير تجديد الشهادات'],
  'mail.outbound_hold': ['Outgoing mail held', 'حجز البريد الصادر'],
}

function eventLabel(locale: LocaleCode, event: string): string {
  const pair = EVENT_LABELS[event]
  return pair ? bi(locale, pair[0], pair[1]) : event
}

export default function NotificationsPage(props: WorkspacePageProps) {
  const { locale, t, pageTitle, breadcrumbs, capabilityState } = usePageIdentity(props)
  const { pushToast } = useToast()

  const { data: loaded, loading, error: loadError, reload: loadAll } = useLiveResource(async (signal) => {
    const [notifRes, tplRes] = await Promise.all([
      apiGet<NotificationsResponse>('/api/server/panel/notifications', { signal }),
      apiGet<NotificationTemplatesResponse>('/api/server/notification-templates', { signal }).catch(() => null),
    ])
    return { notifications: notifRes, templates: tplRes }
  })
  const data = loaded?.notifications ?? null
  const templatesData = loaded?.templates ?? null
  const error = loadError ? extractErrorInfo(loadError, locale) : null

  const savedSettings = useMemo(
    () =>
      data
        ? {
            recipientsText: (data.settings?.recipients ?? []).join('\n'),
            selectedEvents: [...(data.settings?.events ?? [])],
            emailMinSeverity: data.settings?.emailMinimumSeverity ?? 'warning',
            webhookEnabled: data.settings?.webhook?.enabled ?? false,
            webhookUrl: data.settings?.webhook?.url ?? '',
            revision: data.revision,
          }
        : null,
    [data],
  )
  const settingsForm = useLiveForm(savedSettings, {
    recipientsText: '',
    selectedEvents: [] as string[],
    emailMinSeverity: 'warning',
    webhookEnabled: false,
    webhookUrl: '',
    revision: '',
  })
  const { recipientsText, selectedEvents, emailMinSeverity, webhookEnabled, webhookUrl } = settingsForm.values
  const setRecipientsText = (value: string) => settingsForm.set('recipientsText', value)
  const setSelectedEvents = (update: (prev: string[]) => string[]) =>
    settingsForm.setValues((current) => ({ ...current, selectedEvents: update(current.selectedEvents) }))
  const setEmailMinSeverity = (value: string) => settingsForm.set('emailMinSeverity', value)
  const setWebhookEnabled = (value: boolean) => settingsForm.set('webhookEnabled', value)
  const setWebhookUrl = (value: string) => settingsForm.set('webhookUrl', value)

  const [saving, setSaving] = useState(false)
  const [testing, setTesting] = useState(false)
  const [rotatingKey, setRotatingKey] = useState(false)
  const [revealedKey, setRevealedKey] = useState<string | null>(null)
  const [resetOpen, setResetOpen] = useState(false)

  const [templateChoice, setSelectedTemplateEvent] = useState('')
  const selectedTemplateRow =
    templatesData?.events.find((e) => e.event === templateChoice) ?? templatesData?.events[0] ?? null
  const selectedTemplateEvent = selectedTemplateRow?.event ?? ''
  const savedTemplate = useMemo(
    () => (selectedTemplateRow && templatesData ? templateFields(selectedTemplateRow, templatesData.revision) : null),
    [selectedTemplateRow, templatesData],
  )
  const templateForm = useLiveForm(savedTemplate, {
    tplEnSubject: '',
    tplEnBody: '',
    tplArSubject: '',
    tplArBody: '',
    revision: '',
  })
  const { tplEnSubject, tplEnBody, tplArSubject, tplArBody } = templateForm.values
  const setTplEnSubject = (value: string) => templateForm.set('tplEnSubject', value)
  const setTplEnBody = (value: string) => templateForm.set('tplEnBody', value)
  const setTplArSubject = (value: string) => templateForm.set('tplArSubject', value)
  const setTplArBody = (value: string) => templateForm.set('tplArBody', value)
  const [savingTemplate, setSavingTemplate] = useState(false)

  // Switching events loads that event's saved text; the form then tracks it like any saved value.
  const selectTemplate = (row: TemplateEventRow | undefined) => {
    if (!row || !templatesData) return
    setSelectedTemplateEvent(row.event)
    templateForm.setValues(templateFields(row, templatesData.revision))
  }

  const handleSaveSettings = async () => {
    if (!data) return
    setSaving(true)
    try {
      await apiPut<NotificationsResponse>('/api/server/panel/notifications', {
        recipients: parseCommaOrLineList(recipientsText),
        events: selectedEvents,
        emailMinimumSeverity: emailMinSeverity,
        webhook: webhookUrl.trim() ? { enabled: webhookEnabled, url: webhookUrl.trim() } : null,
        expectedRevision: settingsForm.values.revision,
      })
      settingsForm.markSaved()
      await loadAll()
      pushToast({
        tone: 'ok',
        title: bi(locale, 'Notification settings saved', 'تم حفظ إعدادات الإشعارات'),
      })
    } catch (err) {
      const parsed = extractErrorInfo(err, locale)
      pushToast({
        tone: parsed.unknownOutcome ? 'warn' : 'bad',
        title: bi(locale, 'Failed to save notifications', 'تعذر حفظ الإشعارات'),
        description: parsed.message,
      })
    } finally {
      setSaving(false)
    }
  }

  const handleRotateWebhookKey = async () => {
    setRotatingKey(true)
    try {
      const res = await apiPost<NotificationsResponse>('/api/server/panel/notifications/webhook-key')
      await loadAll()
      if (res.createdSigningKey) {
        setRevealedKey(res.createdSigningKey)
      }
      pushToast({
        tone: 'ok',
        title: bi(locale, 'Webhook signing key generated', 'تم إنشاء مفتاح توقيع Webhook'),
      })
    } catch (err) {
      const parsed = extractErrorInfo(err, locale)
      pushToast({
        tone: parsed.unknownOutcome ? 'warn' : 'bad',
        title: bi(locale, 'Failed to rotate key', 'تعذر تدوير المفتاح'),
        description: parsed.message,
      })
    } finally {
      setRotatingKey(false)
    }
  }

  const handleSendTest = async () => {
    setTesting(true)
    try {
      await apiPost('/api/server/panel/notifications/test')
      pushToast({
        tone: 'ok',
        title: bi(locale, 'Test notification dispatched', 'تم إرسال إشعار تجريبي'),
      })
    } catch (err) {
      const parsed = extractErrorInfo(err, locale)
      pushToast({
        tone: parsed.unknownOutcome ? 'warn' : 'bad',
        title: bi(locale, 'Test dispatch failed', 'فشل إرسال الإشعار التجريبي'),
        description: parsed.message,
      })
    } finally {
      setTesting(false)
    }
  }

  const handleResetSettings = async () => {
    if (!data) return
    await apiPost<NotificationsResponse>('/api/server/panel/notifications/reset', {
      expectedRevision: data.revision,
    })
    // The reset replaces the settings on purpose: let the form take the reset values.
    settingsForm.markSaved()
    await loadAll()
    pushToast({
      tone: 'ok',
      title: bi(locale, 'Notification settings reset', 'تمت إعادة ضبط إعدادات الإشعارات'),
    })
  }

  const handleSaveTemplate = async () => {
    if (!templatesData || !selectedTemplateEvent) return
    setSavingTemplate(true)
    try {
      await apiPost<NotificationTemplatesResponse>('/api/server/notification-templates/save', {
        event: selectedTemplateEvent,
        en: { subject: tplEnSubject, body: tplEnBody },
        ar: { subject: tplArSubject, body: tplArBody },
        expectedRevision: templateForm.values.revision,
      })
      templateForm.markSaved()
      await loadAll()
      pushToast({
        tone: 'ok',
        title: bi(locale, 'Notification template saved', 'تم حفظ قالب الإشعار'),
      })
    } catch (err) {
      const parsed = extractErrorInfo(err, locale)
      pushToast({
        tone: parsed.unknownOutcome ? 'warn' : 'bad',
        title: bi(locale, 'Failed to save template', 'تعذر حفظ القالب'),
        description: parsed.message,
      })
    } finally {
      setSavingTemplate(false)
    }
  }

  return (
    <div className="space-y-6">
      <PageHeader
        title={pageTitle}
        breadcrumbs={breadcrumbs}
        statusPill={<LiveReadState state={capabilityState} />}
        primaryAction={{
          label: bi(locale, 'Save alert channels', 'حفظ قنوات التنبيه'),
          icon: <Save className="size-4" />,
          onClick: () => void handleSaveSettings(),
          disabled: loading || saving || !data,
        }}
        secondaryActions={[
          {
            id: 'send-test',
            label: bi(locale, 'Send test alert', 'إرسال تنبيه تجريبي'),
            icon: <Send className="size-4" />,
            onSelect: () => void handleSendTest(),
            disabled: loading || testing || !data,
          },
          {
            id: 'reset',
            label: bi(locale, 'Reset defaults', 'إعادة للافتراضي'),
            icon: <RotateCcw className="size-4" />,
            onSelect: () => setResetOpen(true),
            disabled: loading || !data,
          },
          {
            id: 'refresh',
            label: t('common.refresh'),
            icon: <RefreshCw className="size-4" />,
            onSelect: () => void loadAll(),
          },
        ]}
      />

      {loading ? (
        <Skeleton heightClass="h-60" />
      ) : error ? (
        <ErrorState
          message={error.message}
          unknownOutcome={error.unknownOutcome}
          onRetry={() => void loadAll()}
        />
      ) : (
        <Tabs
          defaultValue="channels"
          items={[
            {
              value: 'channels',
              label: bi(locale, 'Alert channels & events', 'قنوات التنبيه والأحداث'),
              content: (
                <div className="grid grid-cols-1 lg:grid-cols-12 gap-6">
                  <Card className="lg:col-span-7">
                    <CardHeader
                      title={bi(locale, 'Email & webhook routing', 'توجيه البريد الإلكتروني و Webhook')}
                      actions={<Bell className="size-4 text-text-2" />}
                    />
                    <CardBody className="ds-form">
                      <LiveFormNotice form={settingsForm} />
                      <Field label={bi(locale, 'Alert recipient emails (one per line)', 'عناوين البريد المستلمة (واحد لكل سطر)')}>
                        {({ id }) => (
                          <textarea
                            id={id}
                            rows={4}
                            dir="ltr"
                            value={recipientsText}
                            onChange={(e) => setRecipientsText(e.target.value)}
                            placeholder="ops@example.com"
                            className="ds-input font-mono"
                          />
                        )}
                      </Field>

                      <Field label={bi(locale, 'Minimum email severity', 'الحد الأدنى لخطورة البريد')}>
                        {({ id }) => (
                          <Select
                            id={id}
                            value={emailMinSeverity}
                            onValueChange={setEmailMinSeverity}
                            options={[
                              { value: 'all', label: bi(locale, 'Info & above', 'معلومات فأعلى') },
                              { value: 'warning', label: bi(locale, 'Warning & above', 'تحذير فأعلى') },
                              { value: 'critical', label: bi(locale, 'Critical only', 'حرج فقط') },
                            ]}
                          />
                        )}
                      </Field>

                      <Switch
                        checked={webhookEnabled}
                        onCheckedChange={setWebhookEnabled}
                        label={bi(locale, 'Enable signed webhook delivery', 'تفعيل إرسال Webhook الموقع')}
                      />

                      {webhookEnabled ? (
                        <Field label={bi(locale, 'Webhook endpoint URL', 'رابط نقطة نهاية Webhook')} required>
                          {({ id }) => (
                            <Input
                              id={id}
                              type="url"
                              technicalLtr
                              value={webhookUrl}
                              onChange={(e) => setWebhookUrl(e.target.value)}
                              placeholder="https://alerts.example.com/hook"
                            />
                          )}
                        </Field>
                      ) : null}

                      <div className="space-y-3 pt-2 border-t border-border-1">
                        <div className="text-[14px] font-medium">
                          {bi(locale, 'Subscribed system events', 'أحداث النظام المشترك بها')}
                        </div>
                        {(data?.events ?? []).map((ev) => (
                          <Switch
                            key={ev}
                            checked={selectedEvents.includes(ev)}
                            onCheckedChange={(checked) =>
                              setSelectedEvents((prev) =>
                                checked ? [...new Set([...prev, ev])] : prev.filter((item) => item !== ev),
                              )
                            }
                            label={eventLabel(locale, ev)}
                          />
                        ))}
                      </div>
                    </CardBody>
                    <CardFooter>
                      <Button
                        variant="primary"
                        leadingIcon={<Save className="size-4" />}
                        loading={saving}
                        onClick={() => void handleSaveSettings()}
                      >
                        {bi(locale, 'Save alert channels', 'حفظ القنوات')}
                      </Button>
                    </CardFooter>
                  </Card>

                  <Card className="lg:col-span-5">
                    <CardHeader
                      title={bi(locale, 'HMAC signing key', 'مفتاح التوقيع HMAC')}
                      actions={
                        <StatusBadge
                          tone={data?.signingKey ? 'ok' : 'neutral'}
                          label={data?.signingKey ? bi(locale, 'Active', 'نشط') : bi(locale, 'Not generated', 'غير منشأ')}
                        />
                      }
                    />
                    <CardBody className="space-y-3 text-[14px]">
                      <div className="flex items-center justify-between gap-2">
                        <span className="text-text-2">{bi(locale, 'Fingerprint', 'البصمة')}</span>
                        <span className="font-mono text-[13px]">
                          <Bdi>{data?.signingKey?.fingerprint ?? '—'}</Bdi>
                        </span>
                      </div>
                      <div className="flex items-center justify-between gap-2">
                        <span className="text-text-2">{bi(locale, 'Created', 'تاريخ الإنشاء')}</span>
                        <Bdi>{formatTimestamp(data?.signingKey?.createdAt, locale)}</Bdi>
                      </div>
                    </CardBody>
                    <CardFooter>
                      <Button
                        variant="secondary"
                        leadingIcon={<KeyRound className="size-4" />}
                        loading={rotatingKey}
                        onClick={() => void handleRotateWebhookKey()}
                      >
                        {data?.signingKey
                          ? bi(locale, 'Rotate signing key', 'تدوير مفتاح التوقيع')
                          : bi(locale, 'Generate signing key', 'إنشاء مفتاح توقيع')}
                      </Button>
                    </CardFooter>
                  </Card>
                </div>
              ),
            },
            {
              value: 'templates',
              label: bi(locale, 'Bilingual templates', 'قوالب الإشعارات الثنائية'),
              content: (
                <Card>
                  <CardHeader
                    title={bi(locale, 'Customize notification message templates', 'تخصيص قوالب رسائل الإشعارات')}
                    subtitle={bi(
                      locale,
                      'Edit English and Arabic subjects and bodies per system event.',
                      'عدّل عناوين ونصوص الرسائل بالعربية والإنجليزية لكل حدث نظام.',
                    )}
                  />
                  <CardBody className="ds-form">
                    <LiveFormNotice form={templateForm} />
                    <Field label={bi(locale, 'Event template', 'قالب الحدث')}>
                      {({ id }) => (
                        <Select
                          id={id}
                          value={selectedTemplateEvent}
                          onValueChange={(val) => {
                            const found = templatesData?.events.find((e) => e.event === val)
                            selectTemplate(found)
                          }}
                          options={(templatesData?.events ?? []).map((e) => ({
                            value: e.event,
                            label: eventLabel(locale, e.event),
                          }))}
                        />
                      )}
                    </Field>

                    <div className="grid grid-cols-1 md:grid-cols-2 gap-4">
                      <Field label={bi(locale, 'English subject', 'الموضوع بالإنجليزية')}>
                        {({ id }) => (
                          <Input id={id} dir="ltr" value={tplEnSubject} onChange={(e) => setTplEnSubject(e.target.value)} />
                        )}
                      </Field>
                      <Field label={bi(locale, 'Arabic subject', 'الموضوع بالعربية')}>
                        {({ id }) => (
                          <Input id={id} dir="rtl" value={tplArSubject} onChange={(e) => setTplArSubject(e.target.value)} />
                        )}
                      </Field>
                    </div>

                    <div className="grid grid-cols-1 md:grid-cols-2 gap-4">
                      <Field label={bi(locale, 'English body', 'المحتوى بالإنجليزية')}>
                        {({ id }) => (
                          <textarea
                            id={id}
                            rows={6}
                            dir="ltr"
                            value={tplEnBody}
                            onChange={(e) => setTplEnBody(e.target.value)}
                            className="ds-input"
                          />
                        )}
                      </Field>
                      <Field label={bi(locale, 'Arabic body', 'المحتوى بالعربية')}>
                        {({ id }) => (
                          <textarea
                            id={id}
                            rows={6}
                            dir="rtl"
                            value={tplArBody}
                            onChange={(e) => setTplArBody(e.target.value)}
                            className="ds-input"
                          />
                        )}
                      </Field>
                    </div>
                  </CardBody>
                  <CardFooter>
                    <TemplateActions
                      event={selectedTemplateEvent}
                      revision={templateForm.values.revision}
                      dirty={templateForm.dirty}
                      onReset={async () => {
                        templateForm.markSaved()
                        await loadAll()
                      }}
                    />
                    <Button
                      variant="primary"
                      leadingIcon={<Save className="size-4" />}
                      loading={savingTemplate}
                      disabled={!templatesData || !selectedTemplateEvent}
                      onClick={() => void handleSaveTemplate()}
                    >
                      {bi(locale, 'Save template', 'حفظ القالب')}
                    </Button>
                  </CardFooter>
                </Card>
              ),
            },
            {
              value: 'system-mail',
              label: bi(locale, 'System mail', 'بريد النظام'),
              content: <SystemMailCard />,
            },
          ]}
        />
      )}

      <Dialog
        open={revealedKey !== null}
        onOpenChange={(open) => {
          if (!open) setRevealedKey(null)
        }}
        title={bi(locale, 'Webhook HMAC signing secret', 'سر توقيع Webhook')}
        footer={
          <Button variant="primary" onClick={() => setRevealedKey(null)}>
            {t('common.close')}
          </Button>
        }
      >
        <div className="space-y-3 text-[14px]">
          <p className="text-text-2">
            {bi(
              locale,
              'Store this secret securely now. It is displayed only once and cannot be retrieved later.',
              'احفظ هذا المفتاح السري الآن في مكان آمن. يُعرض لمرة واحدة فقط ولا يمكن استرجاعه لاحقاً.',
            )}
          </p>
          <pre dir="ltr" className="ds-code text-[13px] break-all whitespace-pre-wrap">
            {revealedKey ?? ''}
          </pre>
        </div>
      </Dialog>

      <ConfirmDialog
        open={resetOpen}
        onOpenChange={setResetOpen}
        title={bi(locale, 'Reset notification settings', 'إعادة ضبط إعدادات الإشعارات')}
        description={bi(
          locale,
          'The recipients and the webhook address are deleted and the alerts return to their defaults. This cannot be undone.',
          'يُحذف المستلمون وعنوان Webhook وتعود التنبيهات إلى القيم الافتراضية. لا يمكن التراجع.',
        )}
        confirmLabel={bi(locale, 'Reset', 'إعادة ضبط')}
        destructive
        onConfirm={handleResetSettings}
      />
    </div>
  )
}
