import { useState } from 'react'
import { useAuth } from '../lib/auth-context.tsx'
import { useI18n } from '../lib/i18n.tsx'
import { LicenseDialog, REPOSITORY } from './LicenseDialog.tsx'

const MAKER = 'https://atyaf.co'

/**
 * The line under every page: the product with the release this server runs, who makes it, and the
 * license. NOTICE makes the maker's line a term of the license, so no setting hides it. Before sign-in
 * the release is left out, so the login page tells a stranger nothing about the server.
 */
export function PanelFooter() {
  const { t } = useI18n()
  const { me } = useAuth()
  const [licenseOpen, setLicenseOpen] = useState(false)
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
      <button type="button" className="ds-footer__license" aria-haspopup="dialog" onClick={() => setLicenseOpen(true)}>{t('shell.license.title')}</button>
      <LicenseDialog open={licenseOpen} onOpenChange={setLicenseOpen} />
    </footer>
  )
}
