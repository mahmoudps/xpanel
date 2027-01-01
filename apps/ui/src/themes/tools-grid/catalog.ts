// Information architecture of the tools-grid theme: which group every page of the route
// manifests belongs to, in which order. It follows the tool groups hosting users already know
// from account panels; pages a typical panel lacks sit beside the tool a user would look at
// first. `catalog.test.ts` fails when a manifest page has no place here, so a new page cannot ship
// without a home. docs/TOOLS-GRID-THEME.md explains every placement.

import { ACCOUNT_PASSWORD_ROUTE } from '../../lib/password-settings.ts'
import type { Surface } from '../../lib/types.ts'

export interface ToolGroupDef {
  readonly id: string
  // Catalog key of the group heading.
  readonly labelKey: string
  readonly icon: string
  // Page ids from the surface manifest, or a key of CORE_ROUTE_TOOLS, in display order.
  readonly tools: readonly string[]
}

// Destinations owned by the core router rather than a surface manifest.
export const CORE_ROUTE_TOOLS: Readonly<Record<string, { readonly route: string; readonly labelKey: string }>> = {
  'account-password': { route: ACCOUNT_PASSWORD_ROUTE, labelKey: 'toolsGrid.tools.passwordSecurity' },
}

// Account panel (:2083) home: the nine tool groups, in the order a hosting user expects.
export const PANEL_GROUPS: readonly ToolGroupDef[] = [
  {
    id: 'email',
    labelKey: 'nav.sections.xpanel.email',
    icon: 'email',
    tools: [
      'email-accounts',
      'forwarders',
      'mailing-lists',
      'email-filters',
      'deliverability',
      'spam-filters',
      'spam-quarantine',
      'encryption',
      'email-archive',
      'calendars-contacts',
    ],
  },
  {
    id: 'files',
    labelKey: 'nav.sections.xpanel.files',
    icon: 'files',
    tools: ['file-manager', 'directory-privacy', 'web-disk', 'ftp', 'backup', 'git', 'trash'],
  },
  {
    id: 'databases',
    labelKey: 'nav.sections.xpanel.databases',
    icon: 'databases',
    tools: ['phpmyadmin', 'mariadb', 'remote-database-access', 'postgresql', 'phppgadmin', 'database-insights'],
  },
  {
    id: 'domains',
    labelKey: 'nav.sections.xpanel.domains',
    icon: 'domains',
    tools: [
      'site-publisher',
      'domains',
      'site-settings',
      'staging',
      'redirects',
      'reverse-proxy',
      'zone-editor',
      'cloudflare',
      'dynamic-dns',
    ],
  },
  {
    id: 'metrics',
    labelKey: 'nav.sections.xpanel.metrics',
    icon: 'metrics',
    tools: ['logs', 'site-health', 'alerts', 'traffic', 'web-statistics', 'resources'],
  },
  {
    id: 'security',
    labelKey: 'nav.sections.xpanel.security',
    icon: 'security',
    tools: [
      'ssh-access',
      'ip-blocker',
      'ssl',
      'issue-certificate',
      'certificate-files',
      'account-security',
      'hotlink-protection',
      'waf',
    ],
  },
  {
    id: 'software',
    labelKey: 'nav.sections.xpanel.software',
    icon: 'software',
    tools: ['packages', 'app-installer', 'wordpress', 'optimize-website', 'applications', 'php', 'containers', 'cache', 'htaccess'],
  },
  {
    id: 'advanced',
    labelKey: 'nav.sections.xpanel.advanced',
    icon: 'advanced',
    tools: [
      'terminal',
      'cron',
      'network-tools',
      'indexes',
      'error-pages',
      'apache-handlers',
      'mime-types',
      'virus-scanner',
      'api-shell',
    ],
  },
  {
    id: 'preferences',
    labelKey: 'nav.sections.xpanel.preferences',
    icon: 'preferences',
    tools: ['account-preferences', 'account-password', 'language', 'user-manager', 'manage-team'],
  },
]

// Account panel pages reached from the General Information column rather than a tool group.
export const PANEL_INFO_PAGES: readonly string[] = ['home', 'server-information']

// Server panel (:2087) menu tree, in the section order server administrators expect.
export const WHM_GROUPS: readonly ToolGroupDef[] = [
  {
    id: 'server-configuration',
    labelKey: 'toolsGrid.whm.serverConfiguration',
    icon: 'server',
    tools: ['setup', 'server-tuning', 'panel-settings', 'scheduled-tasks', 'server-nodes', 'server-role', 'server-assistant', 'terminal', 'file-sharing', 'panel-data'],
  },
  { id: 'support', labelKey: 'toolsGrid.whm.support', icon: 'support', tools: ['support'] },
  {
    id: 'networking',
    labelKey: 'toolsGrid.whm.networking',
    icon: 'networking',
    tools: ['networking', 'trusted-proxies'],
  },
  {
    id: 'security-center',
    labelKey: 'toolsGrid.whm.securityCenter',
    icon: 'security',
    tools: [
      'security-advisor',
      'sign-in',
      'ssh',
      'panel-access',
      'firewall',
      'intrusion-detection',
      'flood-protection',
      'waf',
      'account-isolation',
      'antivirus',
      'site-cleaner',
      'audit-log',
    ],
  },
  { id: 'server-contacts', labelKey: 'toolsGrid.whm.serverContacts', icon: 'contacts', tools: ['notifications'] },
  {
    id: 'resellers',
    labelKey: 'toolsGrid.whm.resellers',
    icon: 'accounts',
    tools: ['resellers', 'reseller-privileges', 'reseller-ips-nameservers'],
  },
  {
    id: 'service-configuration',
    labelKey: 'toolsGrid.whm.serviceConfiguration',
    icon: 'services',
    tools: [
      'services',
      'web-server',
      'default-index',
      'nginx-proxy',
      'mail-server',
      'ftp-server',
      'ftp-log-analysis',
      'dns-server',
      'service-certificates',
      'config-health',
    ],
  },
  { id: 'locales', labelKey: 'toolsGrid.whm.locales', icon: 'locales', tools: ['languages', 'my-preferences'] },
  {
    id: 'backup',
    labelKey: 'toolsGrid.whm.backup',
    icon: 'backup',
    tools: ['backups', 'backup-destinations', 'restore-accounts', 'restore-files', 'recovery'],
  },
  { id: 'clusters', labelKey: 'toolsGrid.whm.clusters', icon: 'clusters', tools: ['dns-cluster'] },
  {
    id: 'server-status',
    labelKey: 'toolsGrid.whm.serverStatus',
    icon: 'status',
    tools: ['dashboard', 'web-status', 'server-information', 'jobs'],
  },
  {
    id: 'account-information',
    labelKey: 'toolsGrid.whm.accountInformation',
    icon: 'accounts',
    tools: ['accounts', 'account-enhancements', 'account-health', 'bandwidth'],
  },
  {
    id: 'account-functions',
    labelKey: 'toolsGrid.whm.accountFunctions',
    icon: 'accountFunctions',
    tools: ['create-account', 'templates'],
  },
  {
    id: 'transfers',
    labelKey: 'toolsGrid.whm.transfers',
    icon: 'transfers',
    tools: ['convert-addon', 'transfer-tool', 'move-server', 'server-migration', 'standby'],
  },
  { id: 'themes', labelKey: 'toolsGrid.whm.themes', icon: 'themes', tools: ['branding'] },
  { id: 'packages', labelKey: 'toolsGrid.whm.packages', icon: 'packages', tools: ['plans', 'feature-lists'] },
  {
    id: 'dns-functions',
    labelKey: 'toolsGrid.whm.dnsFunctions',
    icon: 'domains',
    tools: ['domains', 'dns-zones', 'cloudflare-dns-providers'],
  },
  {
    id: 'database-services',
    labelKey: 'toolsGrid.whm.databaseServices',
    icon: 'databases',
    tools: [
      'databases',
      'database-users',
      'phpmyadmin',
      'database-processes',
      'database-use',
      'database-tuning',
      'database-servers',
      'database-upgrade',
      'redis',
      'mongodb',
    ],
  },
  { id: 'ip-functions', labelKey: 'toolsGrid.whm.ipFunctions', icon: 'ip', tools: ['ip-addresses'] },
  {
    id: 'software',
    labelKey: 'toolsGrid.whm.software',
    icon: 'software',
    tools: [
      'php',
      'software-catalog',
      'site-software',
      'module-installers',
      'system-updates',
      'app-runtimes',
      'containers',
      'container-engine',
      'application-deployments',
      'application-projects',
      'composer',
    ],
  },
  {
    id: 'email',
    labelKey: 'toolsGrid.whm.email',
    icon: 'email',
    tools: [
      'mail-queue',
      'delivery-reports',
      'mail-monitor',
      'mail-routing',
      'smtp-relay',
      'outbound-spam',
      'inbound-spam',
      'mail-quality',
      'mailbox-maintenance',
      'mail-bcc',
      'mail-marketing',
    ],
  },
  {
    id: 'system-health',
    labelKey: 'toolsGrid.whm.systemHealth',
    icon: 'health',
    tools: [
      'server-health',
      'alerts',
      'repair-center',
      'processes',
      'disk-usage',
      'resource-limits',
      'performance-history',
      'traffic-monitor',
      'io-monitor',
      'logs',
      'performance-benchmark',
    ],
  },
  { id: 'panel', labelKey: 'toolsGrid.whm.panel', icon: 'panel', tools: ['upgrade', 'announcements'] },
  {
    id: 'ssl-tls',
    labelKey: 'toolsGrid.whm.sslTls',
    icon: 'ssl',
    tools: ['ssl-certificates', 'install-ssl'],
  },
  {
    id: 'development',
    labelKey: 'toolsGrid.whm.development',
    icon: 'development',
    tools: ['api-tokens', 'developer-tools'],
  },
  {
    id: 'plugins',
    labelKey: 'toolsGrid.whm.plugins',
    icon: 'plugins',
    tools: ['integrations', 'whmcs', 'addon-services'],
  },
]

// Webmail (:2096) home: the mail apps first, then the mailbox tools.
export const MAIL_GROUPS: readonly ToolGroupDef[] = [
  {
    id: 'mail',
    labelKey: 'toolsGrid.mail.webmail',
    icon: 'email',
    tools: ['inbox', 'compose', 'folders', 'mail-later'],
  },
  {
    id: 'calendars-contacts',
    labelKey: 'toolsGrid.mail.calendarsContacts',
    icon: 'calendar',
    tools: ['calendar', 'contacts', 'calendar-contact-settings'],
  },
  {
    id: 'email',
    labelKey: 'toolsGrid.mail.emailTools',
    icon: 'mailTools',
    tools: [
      'forwarders',
      'autoresponder',
      'filters',
      'spam',
      'track-delivery',
      'mailing-lists',
      'connect-devices',
      'disk-usage',
      'overview',
    ],
  },
  {
    id: 'preferences',
    labelKey: 'toolsGrid.mail.preferences',
    icon: 'preferences',
    tools: ['security', 'identities', 'preferences'],
  },
]

export const SURFACE_GROUPS: Readonly<Record<Surface, readonly ToolGroupDef[]>> = {
  xpanel: PANEL_GROUPS,
  xwhm: WHM_GROUPS,
  xmail: MAIL_GROUPS,
}

// Routes that show the theme's tools home instead of the routed page. `?view=overview` on a
// home route shows the surface's own overview page, which the home links to.
// The core router already redirects `/` to the xPanel and xWHM home routes; xMail's `/` and `/mail`
// redirect to the inbox, so the webmail home claims them.
export const TOOLS_HOME_ROUTES: Readonly<Record<Surface, readonly string[]>> = {
  xpanel: ['/home'],
  xwhm: ['/whm'],
  xmail: ['/', '/mail'],
}

export const TOOLS_HOME_LINK: Readonly<Record<Surface, string>> = {
  xpanel: '/home',
  xwhm: '/whm',
  xmail: '/mail',
}

export const OVERVIEW_VIEW = 'overview'
