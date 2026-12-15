import type { ComponentType } from 'react'
import { CloudflarePage } from './CloudflarePage.tsx'
import { DomainsPage } from './DomainsPage.tsx'
import { DynamicDnsPage } from './DynamicDnsPage.tsx'
import { RedirectsPage } from './RedirectsPage.tsx'
import { ReverseProxyPage } from './ReverseProxyPage.tsx'
import { SitePublisherPage } from './SitePublisherPage.tsx'
import { SiteSettingsPage } from './SiteSettingsPage.tsx'
import { StagingPage } from './StagingPage.tsx'
import type { WorkspacePageProps } from './types.ts'
import { ZoneEditorPage } from './ZoneEditorPage.tsx'

export type { WorkspacePageProps } from './types.ts'

export const domainPages: Record<string, ComponentType<WorkspacePageProps>> = {
  domains: DomainsPage,
  'site-settings': SiteSettingsPage,
  staging: StagingPage,
  redirects: RedirectsPage,
  'reverse-proxy': ReverseProxyPage,
  'zone-editor': ZoneEditorPage,
  'dynamic-dns': DynamicDnsPage,
  cloudflare: CloudflarePage,
  'site-publisher': SitePublisherPage,
}
