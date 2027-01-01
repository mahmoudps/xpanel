import { translate } from '../../../lib/i18n.tsx'
import type { LocaleCode } from '../../../lib/types.ts'
import './messages.ts'

/** The kinds of settings a transfer does not carry, as the source names them. */
const LEFT_KINDS: Readonly<Record<string, Parameters<typeof translate>[1]>> = {
  'web-extras': 'xwhmServer.transferSessionWizard.kindWebExtras',
  'installed-apps': 'xwhmServer.transferSessionWizard.kindInstalledApps',
  'nginx-cache': 'xwhmServer.transferSessionWizard.kindNginxCache',
  'leech-protection': 'xwhmServer.transferSessionWizard.kindLeechProtection',
  'proxy-projects': 'xwhmServer.transferSessionWizard.kindProxyProjects',
  'proxy-rules': 'xwhmServer.transferSessionWizard.kindProxyRules',
  'git': 'xwhmServer.transferSessionWizard.kindGit',
  'team': 'xwhmServer.transferSessionWizard.kindTeam',
  'staging': 'xwhmServer.transferSessionWizard.kindStaging',
  'mail-archive': 'xwhmServer.transferSessionWizard.kindMailArchive',
  'mail-domains': 'xwhmServer.transferSessionWizard.kindMailDomains',
  'applications': 'xwhmServer.transferSessionWizard.kindApplications',
  'web-directives': 'xwhmServer.transferSessionWizard.kindWebDirectives',
  'boxtrapper': 'xwhmServer.transferSessionWizard.kindBoxtrapper',
  'remote-database-hosts': 'xwhmServer.transferSessionWizard.kindRemoteDatabaseHosts',
  'shell': 'xwhmServer.transferSessionWizard.kindShell',
  'server-php': 'xwhmServer.transferSessionWizard.kindServerPhp',
}

export function settingKinds(kinds: readonly string[], locale: LocaleCode): string {
  return new Intl.ListFormat(locale, { style: 'short', type: 'unit' })
    .format(kinds.map(kind => LEFT_KINDS[kind] ? translate(locale, LEFT_KINDS[kind]) : kind))
}
