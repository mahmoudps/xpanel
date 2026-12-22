import { Link } from 'react-router'
import { Bdi } from '../../components/Bdi.tsx'
import { useAuth } from '../../lib/auth-context.tsx'
import { useI18n } from '../../lib/i18n.tsx'

// One panel at the head of the webmail home's last column: the signed-in mailbox and its account tools.
export const MAILBOX_INFO_HEIGHT = 174

export function MailboxInfo() {
  const { t } = useI18n()
  const { mailbox, principal } = useAuth()
  const address = mailbox ?? principal?.login ?? principal?.username ?? ''

  return (
    <section className="tg-panel" aria-labelledby="tg-mailbox-general">
      <h2 id="tg-mailbox-general" className="tg-panel__title">{t('toolsGrid.info.general')}</h2>
      <dl className="tg-facts">
        <div className="tg-fact">
          <dt>{t('toolsGrid.mail.emailAddress')}</dt>
          <dd><Bdi>{address}</Bdi></dd>
        </div>
      </dl>
      <ul className="tg-panel__links">
        <li><Link to="/mail/overview">{t('toolsGrid.mail.mailboxOverview')}</Link></li>
        <li><Link to="/mail/tools/connect-devices">{t('toolsGrid.mail.configureClient')}</Link></li>
      </ul>
    </section>
  )
}
