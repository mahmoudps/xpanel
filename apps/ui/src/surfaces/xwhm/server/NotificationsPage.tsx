import { RefreshCw, Save } from 'lucide-react'
import { useMemo, useState } from 'react'
import type { LocaleCode } from '../../../lib/types.ts'
import {
  Button,
  Card,
  CardBody,
  CardFooter,
  CardHeader,
  ErrorState,
  Field,
  Input,
  LiveFormNotice,
  LiveReadState,
  PageHeader,
  Select,
  Skeleton,
  Tabs,
  useToast,
} from '../../../components/index.ts'
import { apiGet, apiPost } from '../../../lib/api-client.ts'
import { useLiveForm, useLiveResource } from '../../../lib/live-resource.ts'
import { SystemMailCard } from './SystemMailCard.tsx'
import { TemplateActions } from './TemplateActions.tsx'
import {
  bi,
  extractErrorInfo,
  usePageIdentity,
  type WorkspacePageProps,
} from './shared.tsx'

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

  const { data: templatesData, loading, error: loadError, reload: loadAll } = useLiveResource((signal) =>
    apiGet<NotificationTemplatesResponse>('/api/server/notification-templates', { signal }))
  const error = loadError ? extractErrorInfo(loadError, locale) : null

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
        secondaryActions={[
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
          defaultValue="templates"
          items={[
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
    </div>
  )
}
