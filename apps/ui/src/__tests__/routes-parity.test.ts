import { describe, expect, it } from 'vitest'
import catalogManifest from '../../../../rust/crates/xpanel-core/src/catalog_manifest.json' with { type: 'json' }
import arMessages from '../lib/locales/ar.json' with { type: 'json' }
import enMessages from '../lib/locales/en.json' with { type: 'json' }
import type { CapabilityState, Surface, SurfaceRouteManifest } from '../lib/types.ts'
import { findRouteMatch, getDefaultHomeRoute, getSurfaceManifest } from '../surfaces/manifests.ts'
import { hasWorkspaceView } from '../surfaces/WorkspaceView.tsx'
import { xmailManifest } from '../surfaces/xmail/routes.ts'
import { xpanelManifest } from '../surfaces/xpanel/routes.ts'
import { xwhmManifest } from '../surfaces/xwhm/routes.ts'

interface CatalogPage {
  readonly id: string
  readonly name: string
  readonly route: string
  readonly template: string
  readonly primaryAction: string | null
  readonly roles: readonly string[]
}

interface CatalogSection {
  readonly id: string
  readonly name: string
  readonly icon: string
  readonly pages: readonly CatalogPage[]
}

interface CatalogSurface {
  readonly surface: Surface
  readonly sections: readonly CatalogSection[]
}

interface CatalogAlias {
  readonly route: string
  readonly parentRoute: string
}

type CatalogDisposition = 'live' | 'host-gated' | 'unavailable'

interface CatalogManifest {
  readonly navigation: readonly CatalogSurface[]
  readonly aliases: readonly CatalogAlias[]
  readonly pageDispositions: Readonly<Record<string, CatalogDisposition>>
}

function toCapabilityState(raw: CatalogDisposition | undefined): CapabilityState {
  if (raw === 'host-gated' || raw === 'unavailable') return raw
  return 'verified'
}

function lookupTranslation(tree: Record<string, unknown>, dottedKey: string): string | null {
  let current: unknown = tree
  for (const part of dottedKey.split('.')) {
    if (!current || typeof current !== 'object' || Array.isArray(current)) return null
    current = (current as Record<string, unknown>)[part]
  }
  return typeof current === 'string' && current.trim().length > 0 ? current : null
}

describe('SPA route manifest parity with rust/crates/xpanel-core/src/catalog_manifest.json', () => {
  const manifest = catalogManifest as unknown as CatalogManifest
  const catalogSurfaces = manifest.navigation
  const catalogAliases = manifest.aliases
  const catalogDispositions = manifest.pageDispositions
  const manifests: readonly SurfaceRouteManifest[] = [xpanelManifest, xwhmManifest, xmailManifest]

  it('covers 100% of the 204 canonical pages across xpanel, xwhm, and xmail with zero duplicates or orphans', () => {
    expect(catalogSurfaces.map(s => s.surface)).toEqual(['xpanel', 'xwhm', 'xmail'])

    const catalogPages = catalogSurfaces.flatMap(surface =>
      surface.sections.flatMap(section =>
        section.pages.map(page => ({ surface: surface.surface, section, page })),
      ),
    )
    expect(catalogPages).toHaveLength(204)

    const spaPages = manifests.flatMap(manifest =>
      manifest.sections.flatMap(section =>
        section.pages.map(page => ({ surface: manifest.surface, section, page })),
      ),
    )
    expect(spaPages).toHaveLength(204)
    expect(manifests.map(m => m.sections.flatMap(s => s.pages).length)).toEqual([69, 116, 19])

    const allSpaRoutes = spaPages.map(entry => entry.page.route)
    expect(new Set(allSpaRoutes).size).toBe(204)

    for (const manifest of manifests) {
      const catSurface = catalogSurfaces.find(s => s.surface === manifest.surface)
      expect(catSurface).toBeDefined()
      expect(getSurfaceManifest(manifest.surface)).toBe(manifest)

      expect(manifest.sections.map(s => s.id)).toEqual(catSurface!.sections.map(s => s.id))

      const surfaceIds = manifest.sections.flatMap(s => s.pages.map(p => p.id))
      expect(new Set(surfaceIds).size).toBe(surfaceIds.length)

      for (let sIdx = 0; sIdx < catSurface!.sections.length; sIdx++) {
        const catSec = catSurface!.sections[sIdx]!
        const spaSec = manifest.sections[sIdx]!
        expect(spaSec.name).toBe(catSec.name)
        expect(spaSec.icon).toBe(catSec.icon)
        expect(spaSec.pages).toHaveLength(catSec.pages.length)

        for (let pIdx = 0; pIdx < catSec.pages.length; pIdx++) {
          const catPage = catSec.pages[pIdx]!
          const spaPage = spaSec.pages[pIdx]!
          expect(spaPage.id).toBe(catPage.id)
          expect(spaPage.name).toBe(catPage.name)
          expect(spaPage.route).toBe(catPage.route)
          expect(spaPage.template).toBe(catPage.template)
          expect(spaPage.primaryAction).toBe(catPage.primaryAction)
          expect(spaPage.roles).toEqual(catPage.roles)

          const expectedDisposition = toCapabilityState(catalogDispositions[catPage.route])
          expect(spaPage.disposition ?? 'verified', catPage.route).toBe(expectedDisposition)
        }
      }
    }
  })

  it('covers all 18 registered document aliases with exact parentRoute bindings and zero duplicates', () => {
    expect(catalogAliases).toHaveLength(18)
    expect(new Set(catalogAliases.map(a => a.route)).size).toBe(18)

    const spaAliases = manifests.flatMap(manifest =>
      manifest.aliases.map(alias => ({ surface: manifest.surface, ...alias })),
    )
    expect(spaAliases).toHaveLength(18)
    expect(new Set(spaAliases.map(a => a.route)).size).toBe(18)

    const allCanonicalRoutes = new Set(
      manifests.flatMap(m => m.sections.flatMap(s => s.pages.map(p => p.route))),
    )

    for (const catAlias of catalogAliases) {
      expect(allCanonicalRoutes.has(catAlias.route)).toBe(false)
      expect(allCanonicalRoutes.has(catAlias.parentRoute)).toBe(true)

      const spaMatch = spaAliases.find(a => a.route === catAlias.route)
      expect(spaMatch, `Missing SPA alias ${catAlias.route}`).toBeDefined()
      expect(spaMatch!.parentRoute).toBe(catAlias.parentRoute)

      const resolved = findRouteMatch(spaMatch!.surface, catAlias.route)
      expect(resolved).not.toBeNull()
      expect(resolved!.isAlias).toBe(true)
      expect(resolved!.canonicalRoute).toBe(catAlias.parentRoute)
    }

    expect(allCanonicalRoutes.size + spaAliases.length).toBe(222)
  })

  it('resolves default home routes and bilingual EN/AR nav translation keys for all 204 pages and 27 sections', () => {
    expect(getDefaultHomeRoute('xpanel')).toBe('/home')
    expect(getDefaultHomeRoute('xwhm')).toBe('/whm')
    expect(getDefaultHomeRoute('xmail')).toBe('/mail/inbox')

    for (const manifest of manifests) {
      expect(findRouteMatch(manifest.surface, getDefaultHomeRoute(manifest.surface))?.isAlias).toBe(false)
      expect(findRouteMatch(manifest.surface, '/nonexistent-spa-route')).toBeNull()

      for (const section of manifest.sections) {
        const secKey = `nav.sections.${manifest.surface}.${section.id}`
        expect(lookupTranslation(enMessages, secKey), `en ${secKey}`).not.toBeNull()
        expect(lookupTranslation(arMessages, secKey), `ar ${secKey}`).not.toBeNull()

        for (const page of section.pages) {
          expect(page.summaryKey).toBe(`nav.pages.${manifest.surface}.${page.id}`)
          expect(lookupTranslation(enMessages, page.summaryKey), `en ${page.summaryKey}`).not.toBeNull()
          expect(lookupTranslation(arMessages, page.summaryKey), `ar ${page.summaryKey}`).not.toBeNull()
        }
      }
    }
  })

  it('gives every page of every surface a view to render', () => {
    const missing = (['xpanel', 'xwhm', 'xmail'] as const).flatMap(surface =>
      getSurfaceManifest(surface).sections.flatMap(section => section.pages)
        .filter(page => !hasWorkspaceView(surface, page.id))
        .map(page => `${surface}:${page.id}`))
    expect(missing).toEqual([])
  })
})
