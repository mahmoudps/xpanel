import { CalendarDays, Download, Mail, Send } from 'lucide-react'
import { useMemo, useState, type FormEvent } from 'react'
import { Button } from '../../../components/Button.tsx'
import { Card, CardBody, CardHeader } from '../../../components/Card.tsx'
import { ErrorState } from '../../../components/ErrorState.tsx'
import { Field } from '../../../components/Field.tsx'
import { Input } from '../../../components/Input.tsx'
import { LiveFormNotice } from '../../../components/LiveFormNotice.tsx'
import { PageHeader } from '../../../components/PageHeader.tsx'
import { StatusBadge } from '../../../components/StatusBadge.tsx'
import { Tabs } from '../../../components/Tabs.tsx'
import { useToast } from '../../../components/Toast.tsx'
import { apiGet, apiPost } from '../../../lib/api-client.ts'
import { useLiveForm, useLiveResource } from '../../../lib/live-resource.ts'
import { formatNumber } from '../../../lib/formatters.ts'
import {
  bi,
  CopyButton,
  formatApiError,
  KeyValueRow,
  SettingsLoadError,
  SettingsLoadingCard,
  TechnicalValue,
  useXmailPageMeta,
  type WorkspacePageProps,
} from './shared.tsx'

interface MailClientEndpoint {
  readonly protocol: string
  readonly port: number
  readonly security: 'implicit-tls' | 'starttls' | string
}

interface DeviceSetupView {
  readonly mailbox: string
  readonly username: string
  readonly hostname: string | null
  readonly incoming: readonly MailClientEndpoint[]
  readonly outgoing: readonly MailClientEndpoint[]
  readonly pop3: 'not-offered'
  readonly authentication: 'password'
  readonly passwordIncluded: false
  readonly downloads: readonly {
    readonly kind: 'autoconfig' | 'apple'
    readonly path: string
    readonly filename: string
  }[]
}

interface WebmailDavConfigView {
  readonly mailbox: string
  readonly port: number
  readonly login: string
  readonly server: string | null
  readonly principal: string | null
  readonly calendar: string | null
  readonly addressBook: string | null
  readonly profile: string | null
  readonly authentication: string
  readonly discovery: string
}

export function ConnectDevicesPage(props: WorkspacePageProps) {
  const { locale, pageTitle, breadcrumbs } = useXmailPageMeta(props)
  const { pushToast } = useToast()

  const { data, loading, error, reload: loadConfig } = useLiveResource(async (signal) => {
    const [mailRes, davRes] = await Promise.allSettled([
      apiGet<DeviceSetupView>('/api/webmail/connect-devices', { signal }),
      apiGet<WebmailDavConfigView>('/api/webmail/dav-config', { signal }),
    ])
    if (mailRes.status === 'rejected') throw mailRes.reason
    return { mailSetup: mailRes.value, dav: davRes }
  })
  const mailSetup = data?.mailSetup ?? null
  const davSetup = data?.dav.status === 'fulfilled' ? data.dav.value : null
  const davError = data?.dav.status === 'rejected' ? formatApiError(data.dav.reason, locale) : null
  const loadError = error ? formatApiError(error, locale) : null

  const savedTarget = useMemo(() => (mailSetup ? { targetEmail: mailSetup.mailbox } : null), [mailSetup])
  const targetForm = useLiveForm(savedTarget, { targetEmail: '' })
  const { targetEmail } = targetForm.values
  const setTargetEmail = (value: string) => targetForm.set('targetEmail', value)
  const [sending, setSending] = useState(false)
  const [sendError, setSendError] = useState<string | null>(null)

  const notifyCopied = () => {
    pushToast({ title: bi(locale, 'Copied to clipboard', 'تم النسخ إلى الحافظة'), tone: 'ok' })
  }

  const handleSendInstructions = async (e: FormEvent) => {
    e.preventDefault()
    if (sending || targetForm.changedUnderneath) return
    const trimmed = targetEmail.trim()
    if (!trimmed) {
      setSendError(bi(locale, 'Enter a recipient email address.', 'أدخل عنوان بريد إلكتروني مستلم.'))
      return
    }
    setSending(true)
    setSendError(null)
    try {
      await apiPost('/api/webmail/connect-devices/send-instructions', { email: trimmed })
      pushToast({ title: bi(locale, 'Setup instructions sent', 'تم إرسال تعليمات الإعداد'), tone: 'ok' })
    } catch (err) {
      setSendError(formatApiError(err, locale).message)
    } finally {
      setSending(false)
    }
  }

  const primaryDownload = mailSetup?.downloads.find(d => d.kind === 'apple') ?? mailSetup?.downloads[0]
  const autoconfigDownload = mailSetup?.downloads.find(d => d.kind === 'autoconfig')

  const triggerDownload = (path: string) => {
    window.open(path, '_blank', 'noopener,noreferrer')
  }

  return (
    <div className="space-y-6">
      <PageHeader
        title={pageTitle}
        breadcrumbs={breadcrumbs}
        statusPill={
          mailSetup ? (
            <StatusBadge
              tone={mailSetup.hostname ? 'ok' : 'warn'}
              label={
                mailSetup.hostname
                  ? mailSetup.hostname
                  : bi(locale, 'Server hostname unavailable', 'اسم مضيف الخادم غير متاح')
              }
            />
          ) : undefined
        }
        primaryAction={{
          label: bi(locale, 'Download setup file', 'تنزيل ملف الإعداد'),
          icon: <Download className="size-4" />,
          disabled: loading || Boolean(loadError) || !primaryDownload,
          onClick: () => {
            if (primaryDownload) triggerDownload(primaryDownload.path)
          },
        }}
        secondaryActions={[
          ...(autoconfigDownload
            ? [
                {
                  id: 'download-autoconfig',
                  label: bi(locale, 'Download Thunderbird XML', 'تنزيل ملف Thunderbird XML'),
                  icon: <Download className="size-4" />,
                  onSelect: () => triggerDownload(autoconfigDownload.path),
                },
              ]
            : []),
          ...(davSetup?.profile
            ? [
                {
                  id: 'download-dav-profile',
                  label: bi(locale, 'Download CalDAV/CardDAV profile', 'تنزيل ملف CalDAV/CardDAV'),
                  icon: <CalendarDays className="size-4" />,
                  onSelect: () => {
                    if (davSetup.profile) triggerDownload(davSetup.profile)
                  },
                },
              ]
            : []),
        ]}
      />

      {loading ? (
        <SettingsLoadingCard rows={5} />
      ) : loadError ? (
        <SettingsLoadError error={loadError} onRetry={() => { void loadConfig() }} />
      ) : mailSetup ? (
        <Tabs
          items={[
            {
              value: 'mail',
              label: bi(locale, 'IMAP & SMTP Mail', 'البريد (IMAP وSMTP)'),
              content: (
                <div className="space-y-6">
                  {!mailSetup.hostname && (
                    <ErrorState
                      title={bi(locale, 'Server hostname not configured', 'اسم مضيف الخادم غير مُعد')}
                      message={bi(
                        locale,
                        'Ask the server administrator to save the server hostname before downloading device profiles.',
                        'اطلب من مسؤول الخادم حفظ اسم المضيف قبل تنزيل ملفات إعداد الأجهزة.',
                      )}
                    />
                  )}

                  <div className="grid grid-cols-1 lg:grid-cols-2 gap-6">
                    <Card>
                      <CardHeader
                        title={bi(locale, 'Connection credentials', 'بيانات الاتصال')}
                        actions={<Mail className="size-5 text-accent" aria-hidden="true" />}
                      />
                      <CardBody>
                        <KeyValueRow
                          label={bi(locale, 'Username', 'اسم المستخدم')}
                          value={<TechnicalValue value={mailSetup.username} />}
                          actions={<CopyButton value={mailSetup.username} label={bi(locale, 'Copy username', 'نسخ اسم المستخدم')} onCopied={notifyCopied} />}
                        />
                        <KeyValueRow
                          label={bi(locale, 'Mail server hostname', 'اسم خادم البريد')}
                          value={<TechnicalValue value={mailSetup.hostname} />}
                          actions={
                            mailSetup.hostname ? (
                              <CopyButton value={mailSetup.hostname} label={bi(locale, 'Copy hostname', 'نسخ اسم المضيف')} onCopied={notifyCopied} />
                            ) : undefined
                          }
                        />
                        <KeyValueRow
                          label={bi(locale, 'Authentication', 'المصادقة')}
                          value={bi(locale, 'Normal password (mailbox password)', 'كلمة مرور عادية (كلمة مرور صندوق البريد)')}
                        />
                        <KeyValueRow
                          label="POP3"
                          value={bi(locale, 'Not offered (use IMAP)', 'غير متاح (استخدم IMAP)')}
                        />
                      </CardBody>
                    </Card>

                    <Card>
                      <CardHeader title={bi(locale, 'Ports & encryption', 'المنافذ والتشفير')} />
                      <CardBody>
                        {mailSetup.incoming.map((ep, idx) => (
                          <KeyValueRow
                            key={`in-${idx}`}
                            label={bi(locale, 'Incoming (IMAP)', 'البريد الوارد (IMAP)')}
                            value={
                              <div className="flex flex-wrap items-center gap-2">
                                <TechnicalValue value={`${ep.protocol.toUpperCase()} : ${formatNumber(ep.port, locale)}`} />
                                <StatusBadge
                                  tone="ok"
                                  label={ep.security === 'implicit-tls' ? 'SSL/TLS' : 'STARTTLS'}
                                />
                              </div>
                            }
                          />
                        ))}
                        {mailSetup.outgoing.map((ep, idx) => (
                          <KeyValueRow
                            key={`out-${idx}`}
                            label={bi(locale, 'Outgoing (SMTP)', 'البريد الصادر (SMTP)')}
                            value={
                              <div className="flex flex-wrap items-center gap-2">
                                <TechnicalValue value={`${ep.protocol.toUpperCase()} : ${formatNumber(ep.port, locale)}`} />
                                <StatusBadge
                                  tone="ok"
                                  label={ep.security === 'implicit-tls' ? 'SSL/TLS' : 'STARTTLS'}
                                />
                              </div>
                            }
                          />
                        ))}
                      </CardBody>
                    </Card>
                  </div>

                  <Card>
                    <CardHeader
                      title={bi(locale, 'Email setup instructions', 'إرسال تعليمات الإعداد بالبريد')}
                      subtitle={bi(
                        locale,
                        'Send server settings (without passwords) to an email address.',
                        'أرسل إعدادات الخادم (دون كلمة المرور) إلى عنوان بريد إلكتروني.',
                      )}
                    />
                    <CardBody>
                      <form className="ds-form" onSubmit={(e) => { void handleSendInstructions(e) }} noValidate>
                        <LiveFormNotice form={targetForm} />
                        {sendError && <ErrorState message={sendError} />}
                        <div className="flex flex-wrap items-end gap-3">
                          <div className="min-w-0 grow basis-56">
                            <Field label={bi(locale, 'Recipient email', 'البريد المستلم')} required>
                              {({ id }) => (
                                <Input
                                  id={id}
                                  type="email"
                                  value={targetEmail}
                                  onChange={e => setTargetEmail(e.target.value)}
                                  technicalLtr
                                  disabled={sending || !mailSetup.hostname}
                                />
                              )}
                            </Field>
                          </div>
                          <Button
                            type="submit"
                            variant="primary"
                            leadingIcon={<Send className="size-4" />}
                            loading={sending}
                            disabled={sending || targetForm.changedUnderneath || !mailSetup.hostname}
                          >
                            {bi(locale, 'Send instructions', 'إرسال التعليمات')}
                          </Button>
                        </div>
                      </form>
                    </CardBody>
                  </Card>
                </div>
              ),
            },
            {
              value: 'dav',
              label: bi(locale, 'CalDAV & CardDAV', 'التقويم وجهات الاتصال (DAV)'),
              content: davSetup ? (
                <Card>
                  <CardHeader
                    title={bi(locale, 'Calendar & contacts sync', 'مزامنة التقويم وجهات الاتصال')}
                    actions={
                      davSetup.profile ? (
                        <Button
                          variant="secondary"
                          size="sm"
                          leadingIcon={<Download className="size-4" />}
                          onClick={() => {
                            if (davSetup.profile) triggerDownload(davSetup.profile)
                          }}
                        >
                          {bi(locale, 'Download Apple profile', 'تنزيل ملف Apple')}
                        </Button>
                      ) : undefined
                    }
                  />
                  <CardBody>
                    {!davSetup.server ? (
                      <ErrorState
                        title={bi(locale, 'No HTTPS certificate covers this domain', 'لا توجد شهادة HTTPS تغطي هذا النطاق')}
                        message={bi(
                          locale,
                          'Install an SSL/TLS certificate for your domain to enable CalDAV and CardDAV endpoints.',
                          'ثبّت شهادة SSL/TLS لنطاقك لتفعيل روابط CalDAV وCardDAV.',
                        )}
                      />
                    ) : (
                      <>
                        <KeyValueRow
                          label={bi(locale, 'Login', 'اسم الدخول')}
                          value={<TechnicalValue value={davSetup.login} />}
                          actions={<CopyButton value={davSetup.login} label={bi(locale, 'Copy login', 'نسخ اسم الدخول')} onCopied={notifyCopied} />}
                        />
                        <KeyValueRow
                          label={bi(locale, 'Server URL', 'رابط الخادم')}
                          value={<TechnicalValue value={davSetup.server} />}
                          actions={<CopyButton value={davSetup.server} label={bi(locale, 'Copy server URL', 'نسخ رابط الخادم')} onCopied={notifyCopied} />}
                        />
                        {davSetup.calendar && (
                          <KeyValueRow
                            label={bi(locale, 'CalDAV calendar URL', 'رابط تقويم CalDAV')}
                            value={<TechnicalValue value={davSetup.calendar} />}
                            actions={<CopyButton value={davSetup.calendar} label={bi(locale, 'Copy CalDAV URL', 'نسخ رابط CalDAV')} onCopied={notifyCopied} />}
                          />
                        )}
                        {davSetup.addressBook && (
                          <KeyValueRow
                            label={bi(locale, 'CardDAV address book URL', 'رابط جهات اتصال CardDAV')}
                            value={<TechnicalValue value={davSetup.addressBook} />}
                            actions={<CopyButton value={davSetup.addressBook} label={bi(locale, 'Copy CardDAV URL', 'نسخ رابط CardDAV')} onCopied={notifyCopied} />}
                          />
                        )}
                      </>
                    )}
                  </CardBody>
                </Card>
              ) : (
                <ErrorState
                  tone="warn"
                  title={bi(locale, 'CalDAV and CardDAV details are unavailable for this mailbox.', 'بيانات CalDAV وCardDAV غير متاحة لهذا الصندوق.')}
                  message={davError?.message ?? ''}
                  unknownOutcome={davError?.unknownOutcome}
                  hostGated={davError?.hostGated}
                  onRetry={loadConfig}
                />
              ),
            },
          ]}
        />
      ) : null}
    </div>
  )
}
