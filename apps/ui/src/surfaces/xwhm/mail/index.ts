import type { ComponentType } from 'react';
import type { WorkspacePageProps } from './shared.tsx';
import DnsClusterPage from './DnsClusterPage.tsx';
import DnsProvidersPage from './DnsProvidersPage.tsx';
import DnsZonesPage from './DnsZonesPage.tsx';
import DomainsPage from './DomainsPage.tsx';
import InstallSslPage from './InstallSslPage.tsx';
import SslCertificatesPage from './SslCertificatesPage.tsx';
import { DeliveryReportsPage } from './DeliveryReportsPage.tsx';
import { InboundSpamPage } from './InboundSpamPage.tsx';
import { MailBccPage } from './MailBccPage.tsx';
import { MailMarketingPage } from './MailMarketingPage.tsx';
import { MailMonitorPage } from './MailMonitorPage.tsx';
import { MailQualityPage } from './MailQualityPage.tsx';
import { MailQueuePage } from './MailQueuePage.tsx';
import { MailRoutingPage } from './MailRoutingPage.tsx';
import { MailServerPage } from './MailServerPage.tsx';
import { MailboxMaintenancePage } from './MailboxMaintenancePage.tsx';
import { OutboundSpamPage } from './OutboundSpamPage.tsx';
import { SmtpRelayPage } from './SmtpRelayPage.tsx';

export const whmDomainMailPages: Record<string, ComponentType<WorkspacePageProps>> = {
  // Domains & DNS (6)
  domains: DomainsPage,
  'dns-zones': DnsZonesPage,
  'ssl-certificates': SslCertificatesPage,
  'install-ssl': InstallSslPage,
  'cloudflare-dns-providers': DnsProvidersPage,
  'dns-cluster': DnsClusterPage,

  // Email Admin (12)
  'mail-monitor': MailMonitorPage,
  'mail-queue': MailQueuePage,
  'delivery-reports': DeliveryReportsPage,
  'outbound-spam': OutboundSpamPage,
  'inbound-spam': InboundSpamPage,
  'mail-quality': MailQualityPage,
  'mail-routing': MailRoutingPage,
  'smtp-relay': SmtpRelayPage,
  'mail-server': MailServerPage,
  'mailbox-maintenance': MailboxMaintenancePage,
  'mail-bcc': MailBccPage,
  'mail-marketing': MailMarketingPage,
};
