import { useSecurityText } from '../i18n.ts'
import '../messages.ts'
import type { SiteState, Way } from './cleaner.ts'

/** The words for what the cleaner tells in codes. */
export function useCleanerWords() {
  const { t } = useSecurityText()
  const states: Readonly<Record<SiteState, string>> = {
    infected: t('xwhmSecurity.cleaner.stateInfected'), look: t('xwhmSecurity.cleaner.stateLook'), cleaned: t('xwhmSecurity.cleaner.stateCleaned'),
    unchecked: t('xwhmSecurity.cleaner.stateUnchecked'), clean: t('xwhmSecurity.cleaner.stateClean'),
  }
  const reasons: Readonly<Record<string, string>> = {
    'picture-program': t('xwhmSecurity.cleaner.pictureProgram'),
    'disguised-program': t('xwhmSecurity.cleaner.disguisedProgram'),
    'hidden-code': t('xwhmSecurity.cleaner.hiddenCode'),
    'visitor-redirect': t('xwhmSecurity.cleaner.visitorRedirect'),
    'hidden-loader': t('xwhmSecurity.cleaner.hiddenLoader'),
    'core-changed': t('xwhmSecurity.cleaner.coreChanged'),
    'core-unknown': t('xwhmSecurity.cleaner.coreUnknown'),
    'database-script': t('xwhmSecurity.cleaner.databaseScript'),
    'own-rule': t('xwhmSecurity.cleaner.ownRule'),
    'old-version': t('xwhmSecurity.cleaner.oldVersion'),
  }
  const ways: Readonly<Record<Way, string>> = {
    original: t('xwhmSecurity.cleaner.wayOriginal'), cut: t('xwhmSecurity.cleaner.wayCut'), taken: t('xwhmSecurity.cleaner.wayTaken'),
    script: t('xwhmSecurity.cleaner.wayScript'), updated: t('xwhmSecurity.cleaner.wayUpdated'),
  }
  const problems: Readonly<Record<string, string>> = {
    changed: t('xwhmSecurity.cleaner.problemChanged'),
    gone: t('xwhmSecurity.cleaner.problemGone'),
    not_loaded: t('xwhmSecurity.cleaner.problemNotLoaded'),
    not_readable: t('xwhmSecurity.cleaner.problemPhp'),
    not_verified: t('xwhmSecurity.cleaner.problemNotVerified'),
    original_missing: t('xwhmSecurity.cleaner.problemNoOriginal'),
    packed_value: t('xwhmSecurity.cleaner.problemSetting'),
    php_missing: t('xwhmSecurity.cleaner.problemNoPhp'),
    site_stopped: t('xwhmSecurity.cleaner.problemSiteStopped'),
    site_worse: t('xwhmSecurity.cleaner.problemSiteWorse'),
    too_large: t('xwhmSecurity.cleaner.problemTooLarge'),
  }
  return {
    state: (state: SiteState) => states[state],
    reason: (reason: string) => reasons[reason] ?? t('xwhmSecurity.cleaner.hiddenCode'),
    way: (way: Way) => ways[way],
    problem: (reason: string) => problems[reason] ?? t('xwhmSecurity.cleaner.problemOther'),
  }
}
