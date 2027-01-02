import { Link } from 'react-router'
import { ErrorState } from '../components/ErrorState.tsx'
import { useAuth } from '../lib/auth-context.tsx'
import { useI18n } from '../lib/i18n.tsx'
import type { MissingService, Surface } from '../lib/types.ts'

const SECTIONS: Readonly<Record<string, MissingService>> = {
  'xpanel:email': 'mail',
  'xwhm:email': 'mail',
  'xmail:mail': 'mail',
  'xmail:rules-spam': 'mail',
  'xmail:mailbox': 'mail',
}
/** A page that differs from its section; null for one that works without the service. */
const PAGES: Readonly<Record<string, MissingService | null>> = {
  'xpanel:calendars-contacts': null,
  'xpanel:ftp': 'ftp',
  'xwhm:ftp-server': 'ftp',
  'xwhm:ftp-log-analysis': 'ftp',
  'xpanel:zone-editor': 'dns',
  'xpanel:dynamic-dns': 'dns',
  'xwhm:dns-zones': 'dns',
  'xwhm:dns-cluster': 'dns',
  'xwhm:dns-server': 'dns',
}

/** The service a page needs and this server was installed without. */
export function missingService(
  missing: readonly MissingService[] | undefined, surface: Surface, sectionId: string, pageId: string,
): MissingService | null {
  const page = PAGES[`${surface}:${pageId}`]
  const service = page === undefined ? SECTIONS[`${surface}:${sectionId}`] : page
  return service && missing?.includes(service) ? service : null
}

/** Says which service is missing and who adds it: root from the Software center, anyone else through the administrator. */
export function ServiceMissing({ service, surface }: { readonly service: MissingService; readonly surface: Surface }) {
  const { t } = useI18n()
  const { principal } = useAuth()
  const installs = service !== 'dns' && surface === 'xwhm' && principal?.kind === 'root'
  const ask = service === 'dns' || installs ? '' : ` ${t('missingService.ask')}`
  return (
    <ErrorState
      hostGated
      className="mb-4"
      title={t(`missingService.${service}.title`)}
      message={t(`missingService.${service}.body`) + ask}
      action={installs && (
        <Link to="/whm/software/catalog" className="ds-btn ds-btn--primary ds-btn--sm">{t('missingService.install')}</Link>
      )}
    />
  )
}
