import { useSecurityText } from '../i18n.ts'
import '../messages.ts'
import type { Level } from './waf.ts'

export function useLevelNames(): Readonly<Record<Level, string>> {
  const { t } = useSecurityText()
  return {
    off: t('xwhmSecurity.protection.siteOff'), watch: t('xwhmSecurity.protection.siteWatch'), adaptive: t('xwhmSecurity.protection.siteAdaptive'),
    normal: t('xwhmSecurity.protection.siteNormal'), strict: t('xwhmSecurity.protection.siteStrict'),
  }
}
