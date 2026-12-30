import { lazy, type ComponentType } from 'react'
import { AccountIsolationPage } from './AccountIsolationPage.tsx'
import { AntivirusPage } from './AntivirusPage.tsx'
import { ConfigHealthPage } from './ConfigHealthPage.tsx'
import { DefaultIndexPage } from './DefaultIndexPage.tsx'
import { DnsServerPage } from './DnsServerPage.tsx'
import { FtpLogAnalysisPage } from './FtpLogAnalysisPage.tsx'
import { FtpServerPage } from './FtpServerPage.tsx'
import { IntrusionDetectionPage } from './IntrusionDetectionPage.tsx'
import { NginxProxyPage } from './NginxProxyPage.tsx'
import { SecurityAdvisorPage } from './SecurityAdvisorPage.tsx'
import { ServiceCertificatesPage } from './ServiceCertificatesPage.tsx'
import { ServicesPage } from './ServicesPage.tsx'
import { SshPage } from './SshPage.tsx'
import type { WorkspacePageProps } from './types.ts'

// Load the large pages only when requested.
const CleanerPage = lazy(async () => ({ default: (await import('./cleaner/CleanerPage.tsx')).CleanerPage }))
const FirewallPage = lazy(async () => ({ default: (await import('./FirewallPage.tsx')).FirewallPage }))
const PanelAccessPage = lazy(async () => ({ default: (await import('./PanelAccessPage.tsx')).PanelAccessPage }))
const SignInPage = lazy(async () => ({ default: (await import('./SignInPage.tsx')).SignInPage }))
const WafPage = lazy(async () => ({ default: (await import('./WafPage.tsx')).WafPage }))
const WebServerPage = lazy(async () => ({ default: (await import('./WebServerPage.tsx')).WebServerPage }))

export type { WorkspacePageProps } from './types.ts'

export const whmServiceSecurityPages: Record<string, ComponentType<WorkspacePageProps>> = {
  // Services (9)
  services: ServicesPage,
  'web-server': WebServerPage,
  'config-health': ConfigHealthPage,
  'ftp-server': FtpServerPage,
  'dns-server': DnsServerPage,
  'service-certificates': ServiceCertificatesPage,
  'ftp-log-analysis': FtpLogAnalysisPage,
  'default-index': DefaultIndexPage,
  'nginx-proxy': NginxProxyPage,
  // Security
  'security-advisor': SecurityAdvisorPage,
  firewall: FirewallPage,
  'intrusion-detection': IntrusionDetectionPage,
  'flood-protection': FirewallPage,
  waf: WafPage,
  'account-isolation': AccountIsolationPage,
  antivirus: AntivirusPage,
  'site-cleaner': CleanerPage,
  ssh: SshPage,
  'panel-access': PanelAccessPage,
  'sign-in': SignInPage,
}
