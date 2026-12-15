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
  readonly canonicalRoute: string
  readonly isAlias: boolean
}

export function findRouteMatch(surface: Surface, pathname: string): ResolvedRouteMatch | null {
  const manifest = MANIFESTS[surface]
  const alias = manifest.aliases.find(item => item.route === pathname)
  const targetRoute = alias ? alias.parentRoute : pathname

  for (const section of manifest.sections) {
    const page = section.pages.find(p => p.route === targetRoute)
    if (page) {
      return {
        section,
        page,
        canonicalRoute: page.route,
        isAlias: Boolean(alias),
      }
    }
  }
  return null
}
