import { ErrorState } from '../components/ErrorState.tsx'
import { StatusBadge } from '../components/StatusBadge.tsx'
import { isolate } from '../lib/formatters.ts'
import { loadNamespace, useI18n } from '../lib/i18n.tsx'

await loadNamespace('mailSending')

/** Whether mail programs outside this server can send now, and the name that still needs a trusted certificate. */
export interface MailSending {
  readonly state: 'open' | 'closed' | 'untrusted' | 'unknown'
  readonly missingName: string | null
}

const TONES = { open: 'ok', closed: 'warn', untrusted: 'warn', unknown: 'neutral' } as const

export function MailSendingBadge({ sending }: { readonly sending: MailSending }) {
  const { t } = useI18n()
  return <StatusBadge tone={TONES[sending.state]} label={t(`mailSending.state.${sending.state}`)} />
}

/** What is missing for mail programs to send; nothing where they can. */
export function MailSendingNotice({ sending }: { readonly sending: MailSending }) {
  const { locale, t } = useI18n()
  if (sending.state === 'open') return null
  const name = isolate(sending.missingName ?? '', locale)
  const [title, message] = sending.state === 'unknown'
    ? [t('mailSending.unknown'), t('mailSending.unknownWhy')]
    : sending.state === 'untrusted'
      ? [t('mailSending.untrusted'), t('mailSending.untrustedUntil', { name })]
      : [t('mailSending.closed'), sending.missingName ? t('mailSending.closedUntil', { name }) : t('mailSending.closedReady')]
  return <ErrorState tone="warn" title={title} message={message} />
}
