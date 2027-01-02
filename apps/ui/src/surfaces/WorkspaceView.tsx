import { createElement, lazy, type ComponentType, type LazyExoticComponent } from 'react'
import { ErrorState } from '../components/ErrorState.tsx'
import { useAuth } from '../lib/auth-context.tsx'
import { useI18n } from '../lib/i18n.tsx'
import { PageReadsContext, usePageReads } from '../lib/page-reads.ts'
import type { RoutePageDef, RouteSectionDef, Surface } from '../lib/types.ts'
import { missingService, ServiceMissing } from './ServiceMissing.tsx'

export interface WorkspaceViewProps {
  readonly surface: Surface
  readonly section: RouteSectionDef
  readonly page: RoutePageDef
}

type PageRegistry = Record<string, ComponentType<WorkspaceViewProps>>
type LazyPageComponent = LazyExoticComponent<ComponentType<WorkspaceViewProps>>

function registerDomainBarrel(
  surface: Surface,
  pageIds: readonly string[],
  loadBarrel: () => Promise<PageRegistry>,
): Record<string, LazyPageComponent> {
  const entries: Record<string, LazyPageComponent> = {}
  for (const id of pageIds) {
    entries[`${surface}:${id}`] = lazy(async () => {
      const registry = await loadBarrel()
      const Component = registry[id]
      if (!Component) {
        throw new Error(`Missing workspace page component for ${surface}:${id}`)
      }
      if (typeof Component !== 'function') {
        const ExoticWrapper: ComponentType<WorkspaceViewProps> = props => createElement(Component, props)
        return { default: ExoticWrapper }
      }
      return { default: Component }
    })
  }
  return entries
}

const loadXpanelGeneral = () => import('./xpanel/general/index.ts').then(m => m.generalPages)
const loadXpanelDomains = () => import('./xpanel/domains/index.ts').then(m => m.domainPages)
const loadXpanelFiles = () => import('./xpanel/files/index.ts').then(m => m.filePages)
const loadXpanelDatabases = () => import('./xpanel/databases/index.ts').then(m => m.databasePages)
const loadXpanelEmail = () => import('./xpanel/email/index.ts').then(m => m.emailPages)
const loadXpanelOps = () => import('./xpanel/ops/index.ts').then(m => m.opsPages)
const loadAppCatalog = () => import('./xpanel/ops/AppCatalogPage.tsx').then(m => ({ 'app-installer': m.AppCatalogPage }))
const loadWordPress = () => import('./xpanel/ops/WordPressPage.tsx').then(m => ({ wordpress: m.WordPressPage }))

const loadWhmMonitoring = () => import('./xwhm/monitoring/index.ts').then(m => m.whmMonitoringPages)
const loadWhmAccounts = () => import('./xwhm/accounts/index.ts').then(m => m.whmAccountPages)
const loadWhmMail = () => import('./xwhm/mail/index.ts').then(m => m.whmDomainMailPages)
const loadWhmSoftware = () => import('./xwhm/software/index.ts').then(m => m.whmDbSoftwarePages)
const loadWhmSecurity = () => import('./xwhm/security/index.ts').then(m => m.whmServiceSecurityPages)
const loadWhmServer = () => import('./xwhm/server/index.ts').then(m => m.whmServerPanelPages)

const loadXmailMail = () => import('./xmail/mail/index.ts').then(m => m.xmailMailPages)
const loadXmailPim = () => import('./xmail/pim/index.ts').then(m => m.xmailPimPages)
const loadXmailSettings = () => import('./xmail/settings/index.ts').then(m => m.xmailSettingsPages)

const PAGE_COMPONENTS: Readonly<Record<string, LazyPageComponent>> = {
  // xPanel (68 pages)
  ...registerDomainBarrel('xpanel', [
    'home',
    'resources',
    'site-health',
    'server-information',
    'account-preferences',
    'language',
    'user-manager',
    'manage-team',
    'alerts',
  ], loadXpanelGeneral),
  ...registerDomainBarrel('xpanel', [
    'domains',
    'site-settings',
    'staging',
    'redirects',
    'reverse-proxy',
    'zone-editor',
    'dynamic-dns',
    'cloudflare',
    'site-publisher',
  ], loadXpanelDomains),
  ...registerDomainBarrel('xpanel', [
    'file-manager',
    'trash',
    'directory-privacy',
    'web-disk',
    'ftp',
    'backup',
    'git',
  ], loadXpanelFiles),
  ...registerDomainBarrel('xpanel', [
    'phpmyadmin',
    'mariadb',
    'database-insights',
    'remote-database-access',
    'postgresql',
    'phppgadmin',
  ], loadXpanelDatabases),
  ...registerDomainBarrel('xpanel', [
    'email-accounts',
    'forwarders',
    'mailing-lists',
    'email-filters',
    'deliverability',
    'spam-filters',
    'spam-quarantine',
    'email-archive',
    'encryption',
    'calendars-contacts',
  ], loadXpanelEmail),
  ...registerDomainBarrel('xpanel', [
    'traffic',
    'logs',
    'web-statistics',
    'ssl',
    'issue-certificate',
    'certificate-files',
    'account-security',
    'waf',
    'ip-blocker',
    'hotlink-protection',
    'ssh-access',
    'virus-scanner',
    'php',
    'applications',
    'containers',
    'cache',
    'htaccess',
    'optimize-website',
    'packages',
    'terminal',
    'cron',
    'network-tools',
    'indexes',
    'error-pages',
    'apache-handlers',
    'mime-types',
    'api-shell',
  ], loadXpanelOps),
  ...registerDomainBarrel('xpanel', ['app-installer'], loadAppCatalog),
  ...registerDomainBarrel('xpanel', ['wordpress'], loadWordPress),

  // xWHM (116 pages)
  ...registerDomainBarrel('xwhm', [
    'dashboard',
    'jobs',
    'audit-log',
    'support',
    'server-health',
    'alerts',
    'repair-center',
    'performance-history',
    'traffic-monitor',
    'io-monitor',
    'resource-limits',
    'processes',
    'disk-usage',
    'logs',
    'web-status',
    'server-information',
    'performance-benchmark',
  ], loadWhmMonitoring),
  ...registerDomainBarrel('xwhm', [
    'accounts',
    'create-account',
    'account-health',
    'bandwidth',
    'announcements',
    'templates',
    'plans',
    'feature-lists',
    'account-enhancements',
    'resellers',
    'reseller-privileges',
    'reseller-ips-nameservers',
  ], loadWhmAccounts),
  ...registerDomainBarrel('xwhm', [
    'domains',
    'dns-zones',
    'ssl-certificates',
    'install-ssl',
    'cloudflare-dns-providers',
    'dns-cluster',
    'mail-monitor',
    'mail-queue',
    'delivery-reports',
    'outbound-spam',
    'inbound-spam',
    'mail-quality',
    'mail-routing',
    'smtp-relay',
    'mail-server',
    'mailbox-maintenance',
    'mail-bcc',
    'mail-marketing',
  ], loadWhmMail),
  ...registerDomainBarrel('xwhm', [
    'databases',
    'database-users',
    'phpmyadmin',
    'database-tuning',
    'database-processes',
    'database-use',
    'database-servers',
    'database-upgrade',
    'redis',
    'mongodb',
    'php',
    'app-runtimes',
    'software-catalog',
    'site-software',
    'module-installers',
    'addon-services',
    'containers',
    'container-engine',
    'system-updates',
    'application-deployments',
    'application-projects',
    'composer',
  ], loadWhmSoftware),
  ...registerDomainBarrel('xwhm', [
    'services',
    'web-server',
    'config-health',
    'ftp-server',
    'dns-server',
    'service-certificates',
    'ftp-log-analysis',
    'default-index',
    'nginx-proxy',
    'security-advisor',
    'firewall',
    'intrusion-detection',
    'flood-protection',
    'waf',
    'account-isolation',
    'antivirus',
    'site-cleaner',
    'ssh',
    'panel-access',
    'sign-in',
  ], loadWhmSecurity),
  ...registerDomainBarrel('xwhm', [
    'backups',
    'backup-destinations',
    'restore-accounts',
    'restore-files',
    'recovery',
    'transfer-tool',
    'move-server',
    'convert-addon',
    'server-migration',
    'standby',
    'terminal',
    'file-sharing',
    'setup',
    'networking',
    'ip-addresses',
    'trusted-proxies',
    'scheduled-tasks',
    'server-nodes',
    'server-role',
    'server-tuning',
    'server-assistant',
    'upgrade',
    'panel-settings',
    'panel-data',
    'branding',
    'languages',
    'notifications',
    'integrations',
    'whmcs',
    'api-tokens',
    'developer-tools',
    'my-preferences',
  ], loadWhmServer),

  // xMail (19 pages)
  ...registerDomainBarrel('xmail', [
    'inbox',
    'compose',
    'folders',
    'mail-later',
  ], loadXmailMail),
  ...registerDomainBarrel('xmail', [
    'calendar',
    'contacts',
    'calendar-contact-settings',
  ], loadXmailPim),
  ...registerDomainBarrel('xmail', [
    'filters',
    'spam',
    'autoresponder',
    'forwarders',
    'overview',
    'disk-usage',
    'connect-devices',
    'track-delivery',
    'mailing-lists',
    'preferences',
    'identities',
    'security',
  ], loadXmailSettings),
}

/** Whether a page of the route manifest has a view to render. */
export function hasWorkspaceView(surface: Surface, pageId: string): boolean {
  return `${surface}:${pageId}` in PAGE_COMPONENTS
}

export default function WorkspaceView({ surface, section, page }: WorkspaceViewProps) {
  const { t } = useI18n()
  const reads = usePageReads()
  const missing = missingService(useAuth().me?.missingServices, surface, section.id, page.id)
  const Component = PAGE_COMPONENTS[`${surface}:${page.id}`]
  if (!Component) {
    return (
      <ErrorState
        title={t('workspace.viewMissing', { view: `${surface}:${page.id}` })}
      />
    )
  }
  // The page template names the first-screen budget the page answers to (docs/DESIGN-SYSTEM.md 4.3).
  return (
    <div className="contents" data-ds-template={page.template}>
      <PageReadsContext value={reads}>
        {missing && <ServiceMissing service={missing} surface={surface} />}
        {/* Nothing of a mailbox can be read without the mail service; the other pages still show what is saved. */}
        {!(missing && surface === 'xmail') && <Component surface={surface} section={section} page={page} />}
      </PageReadsContext>
    </div>
  )
}
