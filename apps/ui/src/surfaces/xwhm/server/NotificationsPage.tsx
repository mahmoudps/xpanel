import { RefreshCw, Save } from 'lucide-react'
import { useMemo, useState } from 'react'
import { Link } from 'react-router'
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
  Switch,
  Tabs,
  useToast,
} from '../../../components/index.ts'
import { apiGet, apiPost } from '../../../lib/api-client.ts'
import { useLiveForm, useLiveResource } from '../../../lib/live-resource.ts'
import { SystemMailCard } from './SystemMailCard.tsx'
import { TemplateActions } from './TemplateActions.tsx'
import {
  extractErrorInfo,
  usePageIdentity,
  type WorkspacePageProps,
} from './shared.tsx'
import { translate } from '../../../lib/i18n.tsx'
import './messages.ts'

interface TemplateEventRow {
  readonly event: string
  readonly label: string
  readonly state: string
  /** Whether it is mailed; null where another setting decides that. */
  readonly sent: boolean | null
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
    sent: row.sent ?? false,
    revision,
  }
}

// The server names events by their audit action; people read these words instead.
const EVENT_LABELS: Record<string, string> = {
  'account.provisioned': 'xwhmServer.notifications.eventLabels.accountProvisioned',
  'account.suspended': 'xwhmServer.notifications.eventLabels.accountSuspended',
  'account.unsuspended': 'xwhmServer.notifications.eventLabels.accountUnsuspended',
  'account.deleted': 'xwhmServer.notifications.eventLabels.accountDeleted',
  'ssl.renewal': 'xwhmServer.notifications.eventLabels.sslRenewal',
  'mail.outbound_hold': 'xwhmServer.notifications.eventLabels.mailOutboundHold',
  'account.weekly_report': 'xwhmServer.notifications.eventLabels.accountWeeklyReport',
}

function eventLabel(locale: LocaleCode, event: string): string {
  const key = EVENT_LABELS[event]
  return key ? translate(locale, key) : event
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
    sent: false,
    revision: '',
  })
  const { tplEnSubject, tplEnBody, tplArSubject, tplArBody, sent } = templateForm.values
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
        ...(selectedTemplateRow?.sent == null ? {} : { sent }),
        expectedRevision: templateForm.values.revision,
      })
      templateForm.markSaved()
      await loadAll()
      pushToast({
        tone: 'ok',
        title: translate(locale, 'xwhmServer.notifications.notificationTemplateSaved'),
      })
    } catch (err) {
      const parsed = extractErrorInfo(err, locale)
      pushToast({
        tone: parsed.unknownOutcome ? 'warn' : 'bad',
        title: translate(locale, 'xwhmServer.notifications.failedSaveTemplate'),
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
              label: translate(locale, 'xwhmServer.notifications.bilingualTemplates'),
              content: (
                <Card>
                  <CardHeader
                    title={translate(locale, 'xwhmServer.notifications.customizeNotificationMessageTemplates')}
                    subtitle={translate(locale, 'xwhmServer.notifications.editEnglishArabicSubjectsBodies')}
                  />
                  <CardBody className="ds-form">
                    <LiveFormNotice form={templateForm} />
                    <Field label={translate(locale, 'xwhmServer.notifications.eventTemplate')}>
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

                    {selectedTemplateRow?.sent === null ? (
                      <p className="text-[13px] leading-[20px] text-text-2">
                        {translate(locale, 'xwhmServer.notifications.sentByAutoSsl')}{' '}
                        <Link to="/whm/ssl" className="text-accent underline underline-offset-2">{translate(locale, 'xwhmServer.notifications.openAutoSsl')}</Link>
                      </p>
                    ) : (
                      <Switch
                        checked={sent}
                        onCheckedChange={value => templateForm.set('sent', value)}
                        label={translate(locale, 'xwhmServer.notifications.mailNotice')}
                        description={translate(locale, 'xwhmServer.notifications.mailNoticeTo')}
                      />
                    )}

                    <div className="grid grid-cols-1 md:grid-cols-2 gap-4">
                      <Field label={translate(locale, 'xwhmServer.notifications.englishSubject')}>
                        {({ id }) => (
                          <Input id={id} dir="ltr" value={tplEnSubject} onChange={(e) => setTplEnSubject(e.target.value)} />
                        )}
                      </Field>
                      <Field label={translate(locale, 'xwhmServer.notifications.arabicSubject')}>
                        {({ id }) => (
                          <Input id={id} dir="rtl" value={tplArSubject} onChange={(e) => setTplArSubject(e.target.value)} />
                        )}
                      </Field>
                    </div>

                    <div className="grid grid-cols-1 md:grid-cols-2 gap-4">
                      <Field label={translate(locale, 'xwhmServer.notifications.englishBody')}>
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
                      <Field label={translate(locale, 'xwhmServer.notifications.arabicBody')}>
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
                      label={eventLabel(locale, selectedTemplateEvent)}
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
                      {translate(locale, 'xwhmServer.notifications.saveTemplate')}
                    </Button>
                  </CardFooter>
                </Card>
              ),
            },
            {
              value: 'system-mail',
              label: translate(locale, 'xwhmServer.notifications.systemMail'),
              content: <SystemMailCard />,
            },
          ]}
        />
      )}
    </div>
  )
}
