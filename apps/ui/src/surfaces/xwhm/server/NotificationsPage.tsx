import { Bell, KeyRound, RefreshCw, RotateCcw, Save, Send } from 'lucide-react'
import { useCallback, useEffect, useState } from 'react'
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
import {
  bi,
  extractErrorInfo,
  formatTimestamp,
  parseCommaOrLineList,
  usePageIdentity,
  type WorkspacePageProps,
} from './shared.tsx'

interface NotificationsResponse {
  readonly state: string
  readonly settings: {
    readonly recipients: readonly string[]
    readonly events: readonly string[]
    readonly webhook: {
      readonly enabled: boolean
      readonly url: string
    }
    readonly emailMinimumSeverity?: string
    readonly telegram?: {
      readonly enabled: boolean
      readonly botToken?: string
      readonly chatId?: string
    }
  }
  readonly revision: string
  readonly events: readonly { readonly id: string; readonly label?: string; readonly severity?: string }[]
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
  readonly variables: readonly string[]
  readonly en: { readonly subject: string; readonly body: string }
  readonly ar: { readonly subject: string; readonly body: string }
}

interface NotificationTemplatesResponse {
  readonly revision: string
  readonly events: readonly TemplateEventRow[]
}

export default function NotificationsPage(props: WorkspacePageProps) {
  const { locale, t, pageTitle, breadcrumbs, capabilityState } = usePageIdentity(props)
  const { pushToast } = useToast()

  const [loading, setLoading] = useState(true)
  const [error, setError] = useState<{ message: string; unknownOutcome: boolean } | null>(null)
  const [data, setData] = useState<NotificationsResponse | null>(null)
  const [templatesData, setTemplatesData] = useState<NotificationTemplatesResponse | null>(null)

  const [recipientsText, setRecipientsText] = useState('')
  const [selectedEvents, setSelectedEvents] = useState<string[]>([])
  const [emailMinSeverity, setEmailMinSeverity] = useState('warning')
  const [webhookEnabled, setWebhookEnabled] = useState(false)
  const [webhookUrl, setWebhookUrl] = useState('')

  const [saving, setSaving] = useState(false)
  const [testing, setTesting] = useState(false)
  const [rotatingKey, setRotatingKey] = useState(false)
  const [revealedKey, setRevealedKey] = useState<string | null>(null)
  const [resetOpen, setResetOpen] = useState(false)

  const [selectedTemplateEvent, setSelectedTemplateEvent] = useState('')
  const [tplEnSubject, setTplEnSubject] = useState('')
  const [tplEnBody, setTplEnBody] = useState('')
  const [tplArSubject, setTplArSubject] = useState('')
  const [tplArBody, setTplArBody] = useState('')
  const [savingTemplate, setSavingTemplate] = useState(false)

  const applyNotifications = useCallback((res: NotificationsResponse) => {
    setData(res)
    setRecipientsText(res.settings.recipients.join('\n'))
    setSelectedEvents([...res.settings.events])
    setEmailMinSeverity(res.settings.emailMinimumSeverity ?? 'warning')
    setWebhookEnabled(res.settings.webhook.enabled)
    setWebhookUrl(res.settings.webhook.url)
  }, [])

  const selectTemplate = useCallback((row: TemplateEventRow | undefined) => {
    if (!row) return
    setSelectedTemplateEvent(row.event)
    setTplEnSubject(row.en.subject)
    setTplEnBody(row.en.body)
    setTplArSubject(row.ar.subject)
    setTplArBody(row.ar.body)
  }, [])

  const loadAll = useCallback(async () => {
    setLoading(true)
    setError(null)
    try {
      const [notifRes, tplRes] = await Promise.all([
        apiGet<NotificationsResponse>('/api/server/panel/notifications'),
        apiGet<NotificationTemplatesResponse>('/api/server/notification-templates').catch(() => null),
      ])
      applyNotifications(notifRes)
      setTemplatesData(tplRes)
      if (tplRes?.events.length) {
        selectTemplate(tplRes.events[0])
      }
    } catch (err) {
      setError(extractErrorInfo(err, locale))
    } finally {
      setLoading(false)
    }
  }, [applyNotifications, locale, selectTemplate])

  useEffect(() => {
    void loadAll()
  }, [loadAll])

  const handleSaveSettings = async () => {
    if (!data) return
    setSaving(true)
    try {
      const res = await apiPut<NotificationsResponse>('/api/server/panel/notifications', {
        recipients: parseCommaOrLineList(recipientsText),
        events: selectedEvents,
        emailMinimumSeverity: emailMinSeverity,
        webhook: {
          enabled: webhookEnabled,
          url: webhookUrl.trim(),
        },
        expectedRevision: data.revision,
      })
      applyNotifications(res)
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
      applyNotifications(res)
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
    const res = await apiPost<NotificationsResponse>('/api/server/panel/notifications/reset', {
      expectedRevision: data.revision,
    })
    applyNotifications(res)
    pushToast({
      tone: 'ok',
      title: bi(locale, 'Notification settings reset', 'تمت إعادة ضبط إعدادات الإشعارات'),
    })
  }

  const handleSaveTemplate = async () => {
    if (!templatesData || !selectedTemplateEvent) return
    setSavingTemplate(true)
    try {
      const res = await apiPost<NotificationTemplatesResponse>('/api/server/notification-templates/save', {
        event: selectedTemplateEvent,
        en: { subject: tplEnSubject, body: tplEnBody },
        ar: { subject: tplArSubject, body: tplArBody },
        expectedRevision: templatesData.revision,
      })
      setTemplatesData(res)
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
                              { value: 'info', label: bi(locale, 'Info & above', 'معلومات فأعلى') },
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
                            key={ev.id}
                            checked={selectedEvents.includes(ev.id)}
                            onCheckedChange={(checked) =>
                              setSelectedEvents((prev) =>
                                checked ? [...new Set([...prev, ev.id])] : prev.filter((item) => item !== ev.id),
                              )
                            }
                            label={ev.label ?? ev.id}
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
                            label: e.label || e.event,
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
          'Clear recipients, webhook endpoint, and restore default alert settings?',
          'هل تريد مسح المستلمين ونقطة Webhook واستعادة الإعدادات الافتراضية؟',
        )}
        confirmLabel={bi(locale, 'Reset', 'إعادة ضبط')}
        destructive
        onConfirm={handleResetSettings}
      />
    </div>
  )
}
