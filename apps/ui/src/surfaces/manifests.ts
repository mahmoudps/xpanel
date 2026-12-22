import type { RoutePageDef, RouteSectionDef, Surface, SurfaceRouteManifest } from '../lib/types.ts'
import { xmailManifest } from './xmail/routes.ts'
import { xpanelManifest } from './xpanel/routes.ts'
import { xwhmManifest } from './xwhm/routes.ts'

const MANIFESTS: Record<Surface, SurfaceRouteManifest> = {
  xpanel: xpanelManifest,
  xwhm: xwhmManifest,
  xmail: xmailManifest,
}

export function getSurfaceManifest(surface: Surface): SurfaceRouteManifest {
  return MANIFESTS[surface]
}

export function getDefaultHomeRoute(surface: Surface): string {
  if (surface === 'xwhm') return '/whm'
  if (surface === 'xmail') return '/mail/inbox'
  return '/home'
}

export interface ResolvedRouteMatch {
  readonly section: RouteSectionDef
  readonly page: RoutePageDef
}

export function findRouteMatch(surface: Surface, pathname: string): ResolvedRouteMatch | null {
  for (const section of MANIFESTS[surface].sections) {
    const page = section.pages.find(p => p.route === pathname)
    if (page) return { section, page }
  }
  return null
}
