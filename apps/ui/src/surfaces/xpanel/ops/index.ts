import { Suspense, createElement, lazy, type ComponentType } from 'react'
import { Skeleton } from '../../../components/Skeleton.tsx'
import type { WorkspacePageProps } from './shared.tsx'
import { LogsPage, TrafficPage, WebStatisticsPage } from './MetricsPages.tsx'
import {
  AccountSecurityPage,
  CertificateFilesPage,
  HotlinkProtectionPage,
  IpBlockerPage,
  IssueCertificatePage,
  SshAccessPage,
  SslPage,
  VirusScannerPage,
  WafPage,
} from './SecurityPages.tsx'
import {
  AppInstallerPage,
  ApplicationsPage,
  CachePage,
  ContainersPage,
  HtaccessPage,
  OptimizeWebsitePage,
  PackagesPage,
  PhpPage,
} from './SoftwarePages.tsx'
import {
  ApacheHandlersPage,
  ApiShellPage,
  CronPage,
  ErrorPagesPage,
  IndexesPage,
  MimeTypesPage,
  NetworkToolsPage,
} from './AdvancedPages.tsx'

const LazyTerminalPage = lazy(() => import('./TerminalPage.tsx'))

function TerminalRouteWrapper(props: WorkspacePageProps) {
  const fallback = createElement(
    'div',
    { className: 'space-y-4', 'aria-busy': true },
    createElement(Skeleton, { heightClass: 'h-16' }),
    createElement(Skeleton, { heightClass: 'h-96' }),
  )
  return createElement(Suspense, { fallback }, createElement(LazyTerminalPage, props))
}

export type { WorkspacePageProps } from './shared.tsx'

export const opsPages: Record<string, ComponentType<WorkspacePageProps>> = {
  // Metrics (3)
  traffic: TrafficPage,
  logs: LogsPage,
  'web-statistics': WebStatisticsPage,

  // Security (9)
  ssl: SslPage,
  'issue-certificate': IssueCertificatePage,
  'certificate-files': CertificateFilesPage,
  'account-security': AccountSecurityPage,
  waf: WafPage,
  'ip-blocker': IpBlockerPage,
  'hotlink-protection': HotlinkProtectionPage,
  'ssh-access': SshAccessPage,
  'virus-scanner': VirusScannerPage,

  // Software (8)
  php: PhpPage,
  'app-installer': AppInstallerPage,
  applications: ApplicationsPage,
  containers: ContainersPage,
  cache: CachePage,
  htaccess: HtaccessPage,
  'optimize-website': OptimizeWebsitePage,
  packages: PackagesPage,

  // Advanced (8)
  terminal: TerminalRouteWrapper,
  cron: CronPage,
  'network-tools': NetworkToolsPage,
  indexes: IndexesPage,
  'error-pages': ErrorPagesPage,
  'apache-handlers': ApacheHandlersPage,
  'mime-types': MimeTypesPage,
  'api-shell': ApiShellPage,
}
