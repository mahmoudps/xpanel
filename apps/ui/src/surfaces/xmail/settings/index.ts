import type { ComponentType } from 'react'
import { AutoresponderPage } from './AutoresponderPage.tsx'
import { ConnectDevicesPage } from './ConnectDevicesPage.tsx'
import { DiskUsagePage } from './DiskUsagePage.tsx'
import { FiltersPage } from './FiltersPage.tsx'
import { ForwardersPage } from './ForwardersPage.tsx'
import { IdentitiesPage } from './IdentitiesPage.tsx'
import { MailingListsPage } from './MailingListsPage.tsx'
import { OverviewPage } from './OverviewPage.tsx'
import { PreferencesPage } from './PreferencesPage.tsx'
import { SecurityPage } from './SecurityPage.tsx'
import { SpamPage } from './SpamPage.tsx'
import { TrackDeliveryPage } from './TrackDeliveryPage.tsx'
import type { WorkspacePageProps } from './shared.tsx'

export type { WorkspacePageProps } from './shared.tsx'

export {
  AutoresponderPage,
  ConnectDevicesPage,
  DiskUsagePage,
  FiltersPage,
  ForwardersPage,
  IdentitiesPage,
  MailingListsPage,
  OverviewPage,
  PreferencesPage,
  SecurityPage,
  SpamPage,
  TrackDeliveryPage,
}

export const xmailSettingsPages: Record<string, ComponentType<WorkspacePageProps>> = {
  filters: FiltersPage,
  spam: SpamPage,
  autoresponder: AutoresponderPage,
  forwarders: ForwardersPage,
  overview: OverviewPage,
  'disk-usage': DiskUsagePage,
  'connect-devices': ConnectDevicesPage,
  'track-delivery': TrackDeliveryPage,
  'mailing-lists': MailingListsPage,
  preferences: PreferencesPage,
  identities: IdentitiesPage,
  security: SecurityPage,
}
