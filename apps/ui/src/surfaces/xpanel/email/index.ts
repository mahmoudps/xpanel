import type { ComponentType } from 'react'
import { CalendarsContactsPage } from './CalendarsContactsPage.tsx'
import { DeliverabilityPage } from './DeliverabilityPage.tsx'
import { EmailAccountsPage } from './EmailAccountsPage.tsx'
import { EmailArchivePage } from './EmailArchivePage.tsx'
import { EmailFiltersPage } from './EmailFiltersPage.tsx'
import { EncryptionPage } from './EncryptionPage.tsx'
import { ForwardersPage } from './ForwardersPage.tsx'
import { MailingListsPage } from './MailingListsPage.tsx'
import { SpamFiltersPage } from './SpamFiltersPage.tsx'
import { SpamQuarantinePage } from './SpamQuarantinePage.tsx'
import type { WorkspacePageProps } from './types.ts'

export {
  CalendarsContactsPage,
  DeliverabilityPage,
  EmailAccountsPage,
  EmailArchivePage,
  EmailFiltersPage,
  EncryptionPage,
  ForwardersPage,
  MailingListsPage,
  SpamFiltersPage,
  SpamQuarantinePage,
}
export type { WorkspacePageProps } from './types.ts'

export const emailPages: Record<string, ComponentType<WorkspacePageProps>> = {
  'email-accounts': EmailAccountsPage,
  'forwarders': ForwardersPage,
  'mailing-lists': MailingListsPage,
  'email-filters': EmailFiltersPage,
  'deliverability': DeliverabilityPage,
  'spam-filters': SpamFiltersPage,
  'spam-quarantine': SpamQuarantinePage,
  'email-archive': EmailArchivePage,
  'encryption': EncryptionPage,
  'calendars-contacts': CalendarsContactsPage,
}
