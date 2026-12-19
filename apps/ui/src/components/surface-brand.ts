import { Mail, PanelsTopLeft, Server } from 'lucide-react'
import { useAuth } from '../lib/auth-context.tsx'
import { useI18n } from '../lib/i18n.tsx'

export const surfaceIcon = { xpanel: PanelsTopLeft, xwhm: Server, xmail: Mail }

export function useSurfaceName() {
  const { surface } = useAuth()
  const { t } = useI18n()
  return surface === 'xwhm' ? t('shell.surfaceXwhm') : surface === 'xmail' ? t('shell.surfaceXmail') : t('shell.surfaceXpanel')
}
