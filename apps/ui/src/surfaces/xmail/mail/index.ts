import type { ComponentType } from 'react'
import { ComposePage } from './ComposePage.tsx'
import { FoldersPage } from './FoldersPage.tsx'
import { InboxPage } from './InboxPage.tsx'
import { MailLaterPage } from './MailLaterPage.tsx'
import type { WorkspacePageProps } from './types.ts'

export { ComposePage } from './ComposePage.tsx'
export { FoldersPage } from './FoldersPage.tsx'
export { InboxPage } from './InboxPage.tsx'
export { MailLaterPage } from './MailLaterPage.tsx'
export type { WorkspacePageProps } from './types.ts'

export const xmailMailPages: Record<string, ComponentType<WorkspacePageProps>> = {
  inbox: InboxPage,
  compose: ComposePage,
  folders: FoldersPage,
  'mail-later': MailLaterPage,
}
