import type { ComponentType } from 'react'
import type { WorkspaceViewProps } from '../../WorkspaceView.tsx'
import { CalendarContactSettingsPage } from './CalendarContactSettingsPage.tsx'
import { CalendarPage } from './CalendarPage.tsx'
import { ContactsPage } from './ContactsPage.tsx'

export type WorkspacePageProps = WorkspaceViewProps

export const xmailPimPages: Record<string, ComponentType<WorkspacePageProps>> = {
  calendar: CalendarPage,
  contacts: ContactsPage,
  'calendar-contact-settings': CalendarContactSettingsPage,
}

export { CalendarContactSettingsPage } from './CalendarContactSettingsPage.tsx'
export { CalendarPage } from './CalendarPage.tsx'
export { ContactsPage } from './ContactsPage.tsx'
