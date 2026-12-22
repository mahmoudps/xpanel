import { useAuth } from '../lib/auth-context.tsx'
import { useI18n } from '../lib/i18n.tsx'

const REPOSITORY = 'https://github.com/mahmoudps/xpanel'
const MAKER = 'https://atyaf.co'

/**
 * The line under every page: the product with the release this server runs, and who
 * makes it. Before sign-in the release is left out, so the login page tells a stranger nothing about
 * the server. Branding that hides the maker's line hides all of it.
 */
export function PanelFooter() {
  const { t } = useI18n()
  const { me, context } = useAuth()
  if (context.branding.hidePoweredBy) return null
  const newTab = <span className="sr-only"> {t('shell.opensInNewTab')}</span>
  return (
    <footer className="ds-footer">
      <a className="ds-footer__product" href={REPOSITORY} target="_blank" rel="noopener noreferrer">
        <bdi dir="ltr">
          xPanel{me?.release && <span className="ds-footer__release"> v{me.release}</span>}
        </bdi>
        {newTab}
      </a>
      <p className="ds-footer__maker">
        {t('shell.technologyBy')}{' '}
        <a href={MAKER} target="_blank" rel="noopener noreferrer"><bdi dir="ltr">ATYAF</bdi>{newTab}</a>
      </p>
    </footer>
  )
}
