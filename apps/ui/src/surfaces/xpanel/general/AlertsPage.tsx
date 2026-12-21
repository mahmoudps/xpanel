import { useMemo } from 'react'
import { useI18n } from '../../../lib/i18n.tsx'
import { AlertingWorkspace } from '../../alerting/AlertingWorkspace.tsx'
import { buildBreadcrumbs, type WorkspacePageProps } from './shared.tsx'

export default function AlertsPage({ surface, section, page }: WorkspacePageProps) {
  const { tPage, tSection } = useI18n()
  const title = tPage(surface, page.id, page.name)
  const sectionTitle = tSection(surface, section.id, section.name)
  const breadcrumbs = useMemo(
    () => buildBreadcrumbs(surface, sectionTitle, title, page.route),
    [surface, sectionTitle, title, page.route],
  )
  return <AlertingWorkspace scope="account" title={title} breadcrumbs={breadcrumbs} />
}
