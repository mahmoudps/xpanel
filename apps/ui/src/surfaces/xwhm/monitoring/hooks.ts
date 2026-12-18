import { useMemo } from 'react'
import { useI18n } from '../../../lib/i18n.tsx'
import { getDefaultHomeRoute } from '../../manifests.ts'
import type { WorkspacePageProps } from './types.ts'

export function useWhmPageMeta({ surface, section, page }: WorkspacePageProps) {
  const { tPage, tSection } = useI18n()
  const title = tPage(surface, page.id, page.name)
  const sectionTitle = tSection(surface, section.id, section.name)
  const homeRoute = getDefaultHomeRoute(surface)
  const capabilityState = page.disposition ?? 'verified'

  const breadcrumbs = useMemo(() => {
    if (page.route === homeRoute) {
      return [{ label: title }]
    }
    return [{ label: sectionTitle }, { label: title }]
  }, [page.route, homeRoute, sectionTitle, title])

  return { title, sectionTitle, breadcrumbs, capabilityState }
}
