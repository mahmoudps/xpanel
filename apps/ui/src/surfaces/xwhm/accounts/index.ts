import type { ComponentType } from 'react'
import AccountEnhancementsPage from './AccountEnhancementsPage.tsx'
import AccountHealthPage from './AccountHealthPage.tsx'
import AccountsPage from './AccountsPage.tsx'
import AnnouncementsPage from './AnnouncementsPage.tsx'
import BandwidthPage from './BandwidthPage.tsx'
import CreateAccountPage from './CreateAccountPage.tsx'
import FeatureListsPage from './FeatureListsPage.tsx'
import PlansPage from './PlansPage.tsx'
import ResellerIpsNameserversPage from './ResellerIpsNameserversPage.tsx'
import ResellerPrivilegesPage from './ResellerPrivilegesPage.tsx'
import ResellersPage from './ResellersPage.tsx'
import TemplatesPage from './TemplatesPage.tsx'
import type { WorkspacePageProps } from './shared.tsx'

export const whmAccountPages: Record<string, ComponentType<WorkspacePageProps>> = {
  accounts: AccountsPage,
  'create-account': CreateAccountPage,
  'account-health': AccountHealthPage,
  bandwidth: BandwidthPage,
  announcements: AnnouncementsPage,
  templates: TemplatesPage,
  plans: PlansPage,
  'feature-lists': FeatureListsPage,
  'account-enhancements': AccountEnhancementsPage,
  resellers: ResellersPage,
  'reseller-privileges': ResellerPrivilegesPage,
  'reseller-ips-nameservers': ResellerIpsNameserversPage,
}
