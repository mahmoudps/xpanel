import { CalendarDays, Download, Mail, Send } from 'lucide-react'
import { useMemo, useState, type FormEvent } from 'react'
import { Button } from '../../../components/Button.tsx'
import { Form } from '../../../components/Form.tsx'
import { Card, CardBody, CardHeader } from '../../../components/Card.tsx'
import { Columns } from '../../../components/Columns.tsx'
import { ErrorState } from '../../../components/ErrorState.tsx'
import { Field } from '../../../components/Field.tsx'
import { Input } from '../../../components/Input.tsx'
import { LiveFormNotice } from '../../../components/LiveFormNotice.tsx'
import { PageHeader } from '../../../components/PageHeader.tsx'
import { StatusBadge } from '../../../components/StatusBadge.tsx'
import { Tabs } from '../../../components/Tabs.tsx'
import { useToast } from '../../../components/Toast.tsx'
import { apiGet, apiPost } from '../../../lib/api-client.ts'
import { isEmail } from '../../../lib/form-rules.ts'
import { useLiveForm, useLiveResource } from '../../../lib/live-resource.ts'
import {
  CopyButton,
  formatApiError,
  KeyValueRow,
  SettingsLoadError,
  SettingsLoadingCard,
  TechnicalValue,
  useXmailPageMeta,
  type WorkspacePageProps,
} from './shared.tsx'
import { translate } from '../../../lib/i18n.tsx'
import { MailSendingBadge, MailSendingNotice, type MailSending } from '../../MailSending.tsx'
import './messages.ts'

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
  readonly sending: MailSending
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
    pushToast({ title: translate(locale, 'xmailSettings.connectDevices.copiedClipboard'), tone: 'ok' })
  }

  const handleSendInstructions = async (e: FormEvent) => {
    e.preventDefault()
    if (sending || targetForm.changedUnderneath) return
    setSending(true)
    setSendError(null)
    try {
      await apiPost('/api/webmail/connect-devices/send-instructions', { email: targetEmail.trim() })
      pushToast({ title: translate(locale, 'xmailSettings.connectDevices.setupInstructionsSent'), tone: 'ok' })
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
                  : translate(locale, 'xmailSettings.connectDevices.serverHostnameUnavailable')
              }
            />
          ) : undefined
        }
        primaryAction={{
          label: translate(locale, 'xmailSettings.connectDevices.downloadSetupFile'),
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
                  label: translate(locale, 'xmailSettings.connectDevices.downloadThunderbirdXml'),
                  icon: <Download className="size-4" />,
                  onSelect: () => triggerDownload(autoconfigDownload.path),
                },
              ]
            : []),
          ...(davSetup?.profile
            ? [
                {
                  id: 'download-dav-profile',
                  label: translate(locale, 'xmailSettings.connectDevices.downloadCaldavCarddavProfile'),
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
              label: translate(locale, 'xmailSettings.connectDevices.imapSmtpMail'),
              content: (
                <div className="space-y-6">
                  {!mailSetup.hostname && (
                    <ErrorState
                      title={translate(locale, 'xmailSettings.connectDevices.serverHostnameNotConfigured')}
                      message={translate(locale, 'xmailSettings.connectDevices.askServerAdministratorSaveServer')}
                    />
                  )}

                  <MailSendingNotice sending={mailSetup.sending} />

                  <Columns peers>
                    <Card>
                      <CardHeader
                        title={translate(locale, 'xmailSettings.connectDevices.connectionCredentials')}
                        actions={<Mail className="size-5 text-accent" aria-hidden="true" />}
                      />
                      <CardBody>
                        <KeyValueRow
                          label={translate(locale, 'xmailSettings.connectDevices.username')}
                          value={<TechnicalValue value={mailSetup.username} />}
                          actions={<CopyButton value={mailSetup.username} label={translate(locale, 'xmailSettings.connectDevices.copyUsername')} onCopied={notifyCopied} />}
                        />
                        <KeyValueRow
                          label={translate(locale, 'xmailSettings.connectDevices.mailServerHostname')}
                          value={<TechnicalValue value={mailSetup.hostname} />}
                          actions={
                            mailSetup.hostname ? (
                              <CopyButton value={mailSetup.hostname} label={translate(locale, 'xmailSettings.connectDevices.copyHostname')} onCopied={notifyCopied} />
                            ) : undefined
                          }
                        />
                        <KeyValueRow
                          label={translate(locale, 'xmailSettings.connectDevices.authentication')}
                          value={translate(locale, 'xmailSettings.connectDevices.normalPasswordMailboxPassword')}
                        />
                        <KeyValueRow
                          label="POP3"
                          value={translate(locale, 'xmailSettings.connectDevices.notOfferedUseImap')}
                        />
                      </CardBody>
                    </Card>

                    <Card>
                      <CardHeader title={translate(locale, 'xmailSettings.connectDevices.portsEncryption')} />
                      <CardBody>
                        {mailSetup.incoming.map((ep, idx) => (
                          <KeyValueRow
                            key={`in-${idx}`}
                            label={translate(locale, 'xmailSettings.connectDevices.incomingImap')}
                            value={
                              <div className="flex flex-wrap items-center gap-2">
                                <TechnicalValue value={`${ep.protocol.toUpperCase()} : ${String(ep.port)}`} />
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
                            label={translate(locale, 'xmailSettings.connectDevices.outgoingSmtp')}
                            value={
                              <div className="flex flex-wrap items-center gap-2">
                                <TechnicalValue value={`${ep.protocol.toUpperCase()} : ${String(ep.port)}`} />
                                <StatusBadge
                                  tone={mailSetup.sending.state === 'open' ? 'ok' : 'neutral'}
                                  label={ep.security === 'implicit-tls' ? 'SSL/TLS' : 'STARTTLS'}
                                />
                              </div>
                            }
                          />
                        ))}
                        <KeyValueRow
                          label={translate(locale, 'mailSending.label')}
                          value={<MailSendingBadge sending={mailSetup.sending} />}
                        />
                      </CardBody>
                    </Card>
                  </Columns>

                  <Card>
                    <CardHeader
                      title={translate(locale, 'xmailSettings.connectDevices.emailSetupInstructions')}
                      subtitle={translate(locale, 'xmailSettings.connectDevices.sendServerSettingsWithoutPasswords')}
                    />
                    <CardBody>
                      <Form className="ds-form" onSubmit={(e) => { void handleSendInstructions(e) }}>
                        <LiveFormNotice form={targetForm} />
                        {sendError && <ErrorState failedAction={translate(locale, 'xmailSettings.connectDevices.sendInstructions')} message={sendError} />}
                        <div className="flex flex-wrap items-end gap-3">
                          <div className="min-w-0 grow basis-56">
                            <Field
                              label={translate(locale, 'xmailSettings.connectDevices.recipientEmail')}
                              required
                              problem={isEmail(targetEmail.trim()) ? null : translate(locale, 'forms.email')}
                            >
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
                            {translate(locale, 'xmailSettings.connectDevices.sendInstructions')}
                          </Button>
                        </div>
                      </Form>
                    </CardBody>
                  </Card>
                </div>
              ),
            },
            {
              value: 'dav',
              label: translate(locale, 'xmailSettings.connectDevices.caldavCarddav'),
              content: davSetup ? (
                <Card>
                  <CardHeader
                    title={translate(locale, 'xmailSettings.connectDevices.calendarContactsSync')}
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
                          {translate(locale, 'xmailSettings.connectDevices.downloadAppleProfile')}
                        </Button>
                      ) : undefined
                    }
                  />
                  <CardBody>
                    {!davSetup.server ? (
                      <ErrorState
                        title={translate(locale, 'xmailSettings.connectDevices.noHttpsCertificateCoversDomain')}
                        message={translate(locale, 'xmailSettings.connectDevices.installSslTlsCertificateDomain')}
                      />
                    ) : (
                      <div className="grid gap-x-8 @min-[50rem]/page:grid-cols-2 @min-[50rem]/page:[&>:nth-child(odd):nth-last-child(2)]:border-b-0">
                        <KeyValueRow
                          label={translate(locale, 'xmailSettings.connectDevices.login')}
                          value={<TechnicalValue value={davSetup.login} />}
                          actions={<CopyButton value={davSetup.login} label={translate(locale, 'xmailSettings.connectDevices.copyLogin')} onCopied={notifyCopied} />}
                        />
                        <KeyValueRow
                          label={translate(locale, 'xmailSettings.connectDevices.serverUrl')}
                          value={<TechnicalValue value={davSetup.server} />}
                          actions={<CopyButton value={davSetup.server} label={translate(locale, 'xmailSettings.connectDevices.copyServerUrl')} onCopied={notifyCopied} />}
                        />
                        {davSetup.calendar && (
                          <KeyValueRow
                            label={translate(locale, 'xmailSettings.connectDevices.caldavCalendarUrl')}
                            value={<TechnicalValue value={davSetup.calendar} />}
                            actions={<CopyButton value={davSetup.calendar} label={translate(locale, 'xmailSettings.connectDevices.copyCaldavUrl')} onCopied={notifyCopied} />}
                          />
                        )}
                        {davSetup.addressBook && (
                          <KeyValueRow
                            label={translate(locale, 'xmailSettings.connectDevices.carddavAddressBookUrl')}
                            value={<TechnicalValue value={davSetup.addressBook} />}
                            actions={<CopyButton value={davSetup.addressBook} label={translate(locale, 'xmailSettings.connectDevices.copyCarddavUrl')} onCopied={notifyCopied} />}
                          />
                        )}
                      </div>
                    )}
                  </CardBody>
                </Card>
              ) : (
                <ErrorState
                  tone="warn"
                  title={translate(locale, 'xmailSettings.connectDevices.caldavCarddavDetailsUnavailableMailbox')}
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
