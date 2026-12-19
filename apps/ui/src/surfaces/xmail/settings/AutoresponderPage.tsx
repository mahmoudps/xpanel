import { Code2, Save } from 'lucide-react'
import { useMemo, useState, type FormEvent } from 'react'
import { Button } from '../../../components/Button.tsx'
import { Card, CardBody, CardHeader } from '../../../components/Card.tsx'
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
  bi,
  formatApiError,
  RoutingBadge,
  SettingsLoadError,
  SettingsLoadingCard,
  useXmailPageMeta,
  type MailRoutingRecordState,
  type WorkspacePageProps,
} from './shared.tsx'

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
      subject: vac ? vac.subject : bi(locale, 'Out of Office', 'خارج المكتب'),
      body: vac ? vac.body : bi(locale, 'I am currently away from my email.', 'أنا خارج المكتب حاليًا ولا أتابع بريدي الإلكتروني.'),
      htmlBody: vac ? vac.htmlBody : '',
      startLocal: vac ? isoToLocalInput(vac.startDate) : '',
      endLocal: vac ? isoToLocalInput(vac.endDate) : '',
      replyIntervalHours: vac ? String(vac.replyIntervalHours) : '24',
      revision: view.revision,
    }
  }, [view, locale])
  const vacationForm = useLiveForm(savedVacation, {
    enabled: false,
    subject: bi(locale, 'Out of Office', 'خارج المكتب'),
    body: bi(locale, 'I am currently away from my email.', 'أنا خارج المكتب حاليًا ولا أتابع بريدي الإلكتروني.'),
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
        message: bi(
          locale,
          'An enabled autoresponder requires both a subject and a message body.',
          'يتطلب تفعيل الرد التلقائي إدخال الموضوع ونص الرسالة.',
        ),
        unknownOutcome: false,
      })
      return
    }

    const interval = Number(replyIntervalHours.trim())
    if (!Number.isInteger(interval) || interval < 1 || interval > 8760) {
      setSaveError({
        message: bi(
          locale,
          'Reply interval must be a whole number between 1 and 8760 hours.',
          'يجب أن تكون فترة تكرار الرد عددًا صحيحًا بين 1 و 8760 ساعة.',
        ),
        unknownOutcome: false,
      })
      return
    }

    const startDate = localInputToUtcIso(startLocal)
    const endDate = localInputToUtcIso(endLocal)
    if (startLocal.trim() && !startDate) {
      setSaveError({ message: bi(locale, 'Start date is invalid.', 'تاريخ البدء غير صالح.'), unknownOutcome: false })
      return
    }
    if (endLocal.trim() && !endDate) {
      setSaveError({ message: bi(locale, 'End date is invalid.', 'تاريخ الانتهاء غير صالح.'), unknownOutcome: false })
      return
    }
    if (startDate && endDate && endDate <= startDate) {
      setSaveError({
        message: bi(locale, 'End date must be later than start date.', 'يجب أن يكون تاريخ الانتهاء بعد تاريخ البدء.'),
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
      pushToast({ title: bi(locale, 'Autoresponder saved', 'تم حفظ الرد التلقائي'), tone: 'ok' })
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
                  label: bi(locale, 'View compiled Sieve', 'عرض نص Sieve المجمّع'),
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
            title={bi(locale, 'Vacation reply schedule & message', 'جدول ورسالة الرد التلقائي')}
            subtitle={view?.application.reason ?? undefined}
          />
          <CardBody>
            <form className="ds-form" onSubmit={(e) => { void handleSave(e) }} noValidate>
              <LiveFormNotice form={vacationForm} />
              {saveError && <ErrorState message={saveError.message} unknownOutcome={saveError.unknownOutcome} />}

              <Switch
                label={bi(locale, 'Enable vacation autoresponder', 'تفعيل الرد التلقائي أثناء الإجازة')}
                description={bi(
                  locale,
                  'Automatically replies once per interval to incoming messages.',
                  'يرسل ردًا تلقائيًا مرة واحدة لكل فترة زمنية للرسائل الواردة.',
                )}
                checked={enabled}
                onCheckedChange={setEnabled}
                disabled={saving}
              />

              <div className="grid grid-cols-1 sm:grid-cols-2 gap-4">
                <Field label={bi(locale, 'Reply subject', 'موضوع الرد')} required={enabled}>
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
                  label={bi(locale, 'Minimum hours between replies', 'الحد الأدنى للساعات بين الردود')}
                  hint={bi(locale, 'Between 1 and 8760 hours (e.g. 24).', 'بين 1 و 8760 ساعة (مثل 24).')}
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
                  label={bi(locale, 'Start date & time (optional)', 'تاريخ ووقت البدء (اختياري)')}
                  hint={bi(locale, 'Leave empty to start immediately when enabled.', 'اتركه فارغًا للبدء فورًا عند التفعيل.')}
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
                        <Button variant="ghost" size="sm" onClick={() => setStartLocal('')} disabled={saving}>
                          {t('common.clear')}
                        </Button>
                      )}
                    </div>
                  )}
                </Field>

                <Field
                  label={bi(locale, 'End date & time (optional)', 'تاريخ ووقت الانتهاء (اختياري)')}
                  hint={bi(locale, 'Leave empty to keep active until turned off.', 'اتركه فارغًا للاستمرار حتى إيقافه يدويًا.')}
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
                        <Button variant="ghost" size="sm" onClick={() => setEndLocal('')} disabled={saving}>
                          {t('common.clear')}
                        </Button>
                      )}
                    </div>
                  )}
                </Field>
              </div>

              <Field label={bi(locale, 'Plain text message', 'الرسالة النصية')} required={enabled && !htmlBody.trim()}>
                {({ id }) => (
                  <textarea
                    id={id}
                    value={body}
                    onChange={e => setBody(e.target.value)}
                    disabled={saving}
                    className="ds-input min-h-[140px]"
                  />
                )}
              </Field>

              <Field
                label={bi(locale, 'HTML message (optional)', 'رسالة HTML (اختياري)')}
                hint={bi(locale, 'Optional multipart/alternative HTML body.', 'محتوى HTML بديل اختياري.')}
              >
                {({ id }) => (
                  <textarea
                    id={id}
                    dir="ltr"
                    value={htmlBody}
                    onChange={e => setHtmlBody(e.target.value)}
                    disabled={saving}
                    className="ds-input min-h-[110px] font-mono"
                  />
                )}
              </Field>
            </form>
          </CardBody>
        </Card>
      )}

      <Dialog
        open={sieveOpen}
        onOpenChange={setSieveOpen}
        title={bi(locale, 'Compiled Sieve vacation script', 'نص Sieve المجمّع للرد التلقائي')}
        footer={
          <Button variant="secondary" onClick={() => setSieveOpen(false)}>
            {t('common.close')}
          </Button>
        }
      >
        <pre
          dir="ltr"
          className="max-h-96 overflow-auto rounded-control bg-code text-code-text p-4 text-[13px] leading-[20px] font-mono"
        >
          {view?.vacation?.compiledSieve ?? ''}
        </pre>
      </Dialog>
    </div>
  )
}
