import { Code2, Save } from 'lucide-react'
import { useMemo, useState, type FormEvent } from 'react'
import { Button } from '../../../components/Button.tsx'
import { Form } from '../../../components/Form.tsx'
import { Card, CardBody, CardHeader } from '../../../components/Card.tsx'
import { CodeBlock } from '../../../components/CodeBlock.tsx'
import { Dialog } from '../../../components/Dialog.tsx'
import { ErrorState } from '../../../components/ErrorState.tsx'
import { Field } from '../../../components/Field.tsx'
import { Input } from '../../../components/Input.tsx'
import { LiveFormNotice } from '../../../components/LiveFormNotice.tsx'
import { PageHeader } from '../../../components/PageHeader.tsx'
import { Switch } from '../../../components/Switch.tsx'
import { useToast } from '../../../components/Toast.tsx'
import { apiGet, apiPut } from '../../../lib/api-client.ts'
import { useLiveForm, useLiveResource } from '../../../lib/live-resource.ts'
import {
  formatApiError,
  RoutingBadge,
  SettingsLoadError,
  SettingsLoadingCard,
  useXmailPageMeta,
  type MailRoutingRecordState,
  type WorkspacePageProps,
} from './shared.tsx'
import { translate } from '../../../lib/i18n.tsx'
import './messages.ts'

interface VacationConfig {
  readonly mailbox: string
  readonly enabled: boolean
  readonly subject: string
  readonly body: string
  readonly htmlBody: string
  readonly startDate: string | null
  readonly endDate: string | null
  readonly replyIntervalHours: number
  readonly compiledSieve: string
  readonly updatedAt: string
}

interface VacationResponse {
  readonly context?: { readonly mailbox: string }
  readonly vacation: VacationConfig | null
  readonly revision: string
  readonly application: MailRoutingRecordState
}

function isoToLocalInput(iso: string | null | undefined): string {
  if (!iso) return ''
  const date = new Date(iso)
  if (Number.isNaN(date.getTime())) return ''
  const pad = (n: number) => String(n).padStart(2, '0')
  return `${date.getFullYear()}-${pad(date.getMonth() + 1)}-${pad(date.getDate())}T${pad(date.getHours())}:${pad(date.getMinutes())}`
}

function localInputToUtcIso(value: string): string | null {
  const trimmed = value.trim()
  if (!trimmed) return null
  const date = new Date(trimmed)
  if (Number.isNaN(date.getTime())) return null
  return `${date.toISOString().slice(0, 19)}.000Z`
}

export function AutoresponderPage(props: WorkspacePageProps) {
  const { locale, t, pageTitle, breadcrumbs } = useXmailPageMeta(props)
  const { pushToast } = useToast()

  const { data: view, loading, error, reload: loadVacation } = useLiveResource((signal) =>
    apiGet<VacationResponse>('/api/webmail/vacation', { signal }),
  )
  const loadError = error ? formatApiError(error, locale) : null

  const savedVacation = useMemo(() => {
    if (!view) return null
    const vac = view.vacation
    return {
      enabled: vac ? vac.enabled : false,
      subject: vac ? vac.subject : translate(locale, 'xmailSettings.autoresponder.outOffice'),
      body: vac ? vac.body : translate(locale, 'xmailSettings.autoresponder.iAmCurrentlyAwayMy'),
      htmlBody: vac ? vac.htmlBody : '',
      startLocal: vac ? isoToLocalInput(vac.startDate) : '',
      endLocal: vac ? isoToLocalInput(vac.endDate) : '',
      replyIntervalHours: vac ? String(vac.replyIntervalHours) : '24',
      revision: view.revision,
    }
  }, [view, locale])
  const vacationForm = useLiveForm(savedVacation, {
    enabled: false,
    subject: translate(locale, 'xmailSettings.autoresponder.outOffice'),
    body: translate(locale, 'xmailSettings.autoresponder.iAmCurrentlyAwayMy'),
    htmlBody: '',
    startLocal: '',
    endLocal: '',
    replyIntervalHours: '24',
    revision: '',
  })
  const { enabled, subject, body, htmlBody, startLocal, endLocal, replyIntervalHours } = vacationForm.values
  const setEnabled = (value: boolean) => vacationForm.set('enabled', value)
  const setSubject = (value: string) => vacationForm.set('subject', value)
  const setBody = (value: string) => vacationForm.set('body', value)
  const setHtmlBody = (value: string) => vacationForm.set('htmlBody', value)
  const setStartLocal = (value: string) => vacationForm.set('startLocal', value)
  const setEndLocal = (value: string) => vacationForm.set('endLocal', value)
  const setReplyIntervalHours = (value: string) => vacationForm.set('replyIntervalHours', value)

  const [saving, setSaving] = useState(false)
  const [saveError, setSaveError] = useState<{ message: string; unknownOutcome: boolean } | null>(null)
  const [sieveOpen, setSieveOpen] = useState(false)

  const handleSave = async (e?: FormEvent) => {
    e?.preventDefault()
    if (saving || !view) return
    setSaveError(null)

    const trimmedSubject = subject.trim()
    if (enabled && (!trimmedSubject || (!body.trim() && !htmlBody.trim()))) {
      setSaveError({
        message: translate(locale, 'xmailSettings.autoresponder.enabledAutoresponderRequiresBothSubject'),
        unknownOutcome: false,
      })
      return
    }

    const interval = Number(replyIntervalHours.trim())
    if (!Number.isInteger(interval) || interval < 1 || interval > 8760) {
      setSaveError({
        message: translate(locale, 'xmailSettings.autoresponder.replyIntervalMustWholeNumber'),
        unknownOutcome: false,
      })
      return
    }

    const startDate = localInputToUtcIso(startLocal)
    const endDate = localInputToUtcIso(endLocal)
    if (startLocal.trim() && !startDate) {
      setSaveError({ message: translate(locale, 'xmailSettings.autoresponder.startDateInvalid'), unknownOutcome: false })
      return
    }
    if (endLocal.trim() && !endDate) {
      setSaveError({ message: translate(locale, 'xmailSettings.autoresponder.endDateInvalid'), unknownOutcome: false })
      return
    }
    if (startDate && endDate && endDate <= startDate) {
      setSaveError({
        message: translate(locale, 'xmailSettings.autoresponder.endDateMustLaterStart'),
        unknownOutcome: false,
      })
      return
    }

    setSaving(true)
    try {
      await apiPut<VacationResponse>('/api/webmail/vacation', {
        enabled,
        subject: trimmedSubject,
        body,
        htmlBody,
        startDate,
        endDate,
        replyIntervalHours: interval,
        expectedRevision: vacationForm.values.revision,
      })
      vacationForm.markSaved()
      await loadVacation()
      pushToast({ title: translate(locale, 'xmailSettings.autoresponder.autoresponderSaved'), tone: 'ok' })
    } catch (err) {
      setSaveError(formatApiError(err, locale))
    } finally {
      setSaving(false)
    }
  }

  return (
    <div className="space-y-6">
      <PageHeader
        title={pageTitle}
        breadcrumbs={breadcrumbs}
        statusPill={view ? <RoutingBadge state={view.application.state} locale={locale} /> : undefined}
        primaryAction={{
          label: saving ? t('common.saving') : t('common.save'),
          icon: <Save className="size-4" />,
          disabled: loading || Boolean(loadError) || saving,
          onClick: () => {
            void handleSave()
          },
        }}
        secondaryActions={
          view?.vacation?.compiledSieve
            ? [
                {
                  id: 'view-vacation-sieve',
                  label: translate(locale, 'xmailSettings.common.viewCompiledSieve'),
                  icon: <Code2 className="size-4" />,
                  onSelect: () => setSieveOpen(true),
                },
              ]
            : []
        }
      />

      {loading ? (
        <SettingsLoadingCard rows={5} />
      ) : loadError ? (
        <SettingsLoadError error={loadError} onRetry={() => { void loadVacation() }} />
      ) : (
        <Card>
          <CardHeader
            title={translate(locale, 'xmailSettings.autoresponder.vacationReplyScheduleMessage')}
            subtitle={view?.application.reason ?? undefined}
          />
          <CardBody>
            <Form className="ds-form" onSubmit={(e) => { void handleSave(e) }}>
              <LiveFormNotice form={vacationForm} />
              {saveError && <ErrorState failedAction={t('common.save')} message={saveError.message} unknownOutcome={saveError.unknownOutcome} />}

              <Switch
                label={translate(locale, 'xmailSettings.autoresponder.enableVacationAutoresponder')}
                description={translate(locale, 'xmailSettings.autoresponder.automaticallyRepliesOncePerInterval')}
                checked={enabled}
                onCheckedChange={setEnabled}
                disabled={saving}
              />

              <div className="grid grid-cols-1 sm:grid-cols-2 gap-4">
                <Field label={translate(locale, 'xmailSettings.autoresponder.replySubject')} required={enabled}>
                  {({ id }) => (
                    <Input
                      id={id}
                      value={subject}
                      onChange={e => setSubject(e.target.value)}
                      maxLength={256}
                      disabled={saving}
                    />
                  )}
                </Field>

                <Field
                  label={translate(locale, 'xmailSettings.autoresponder.minimumHoursBetweenReplies')}
                  hint={translate(locale, 'xmailSettings.autoresponder.between18760HoursE')}
                  required
                >
                  {({ id }) => (
                    <Input
                      id={id}
                      type="number"
                      min={1}
                      max={8760}
                      step={1}
                      value={replyIntervalHours}
                      onChange={e => setReplyIntervalHours(e.target.value)}
                      disabled={saving}
                      technicalLtr
                    />
                  )}
                </Field>
              </div>

              <div className="grid grid-cols-1 sm:grid-cols-2 gap-4">
                <Field
                  label={translate(locale, 'xmailSettings.autoresponder.startDateTimeOptional')}
                  hint={translate(locale, 'xmailSettings.autoresponder.leaveEmptyStartImmediatelyWhen')}
                >
                  {({ id }) => (
                    <div className="flex items-center gap-2">
                      <Input
                        id={id}
                        type="datetime-local"
                        value={startLocal}
                        onChange={e => setStartLocal(e.target.value)}
                        disabled={saving}
                        technicalLtr
                      />
                      {startLocal && (
                        <Button variant="ghost" size="sm" className="shrink-0" onClick={() => setStartLocal('')} disabled={saving}>
                          {t('common.clear')}
                        </Button>
                      )}
                    </div>
                  )}
                </Field>

                <Field
                  label={translate(locale, 'xmailSettings.autoresponder.endDateTimeOptional')}
                  hint={translate(locale, 'xmailSettings.autoresponder.leaveEmptyKeepActiveUntil')}
                >
                  {({ id }) => (
                    <div className="flex items-center gap-2">
                      <Input
                        id={id}
                        type="datetime-local"
                        value={endLocal}
                        onChange={e => setEndLocal(e.target.value)}
                        disabled={saving}
                        technicalLtr
                      />
                      {endLocal && (
                        <Button variant="ghost" size="sm" className="shrink-0" onClick={() => setEndLocal('')} disabled={saving}>
                          {t('common.clear')}
                        </Button>
                      )}
                    </div>
                  )}
                </Field>
              </div>

              <Field label={translate(locale, 'xmailSettings.autoresponder.plainTextMessage')} required={enabled && !htmlBody.trim()}>
                {({ id }) => (
                  <textarea
                    id={id}
                    value={body}
                    onChange={e => setBody(e.target.value)}
                    disabled={saving}
                    rows={6}
                    className="ds-input"
                  />
                )}
              </Field>

              <Field
                label={translate(locale, 'xmailSettings.autoresponder.htmlMessageOptional')}
                hint={translate(locale, 'xmailSettings.autoresponder.optionalMultipartAlternativeHtmlBody')}
              >
                {({ id }) => (
                  <textarea
                    id={id}
                    dir="ltr"
                    value={htmlBody}
                    onChange={e => setHtmlBody(e.target.value)}
                    disabled={saving}
                    rows={4}
                    className="ds-input font-mono"
                  />
                )}
              </Field>
            </Form>
          </CardBody>
        </Card>
      )}

      <Dialog
        open={sieveOpen}
        onOpenChange={setSieveOpen}
        title={translate(locale, 'xmailSettings.autoresponder.compiledSieveVacationScript')}
        footer={
          <Button variant="secondary" onClick={() => setSieveOpen(false)}>
            {t('common.close')}
          </Button>
        }
      >
        <CodeBlock title={translate(locale, 'xmailSettings.autoresponder.automaticReply')} language="Sieve" code={view?.vacation?.compiledSieve ?? ''} />
      </Dialog>
    </div>
  )
}
