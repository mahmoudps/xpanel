import { describe, expect, it } from 'vitest'
import { getSurfaceManifest } from '../surfaces/manifests.ts'
import { missingService } from '../surfaces/ServiceMissing.tsx'
import type { MissingService, Surface } from '../lib/types.ts'

const all: readonly MissingService[] = ['mail', 'ftp', 'dns']
const pagesOf = (surface: Surface, service: MissingService) => getSurfaceManifest(surface).sections.flatMap(section =>
  section.pages.filter(page => missingService(all, surface, section.id, page.id) === service).map(page => page.id))

describe('missingService', () => {
  it('names the service on every page that needs it', () => {
    expect(pagesOf('xmail', 'mail')).toEqual(expect.arrayContaining(['inbox', 'compose', 'folders', 'autoresponder', 'connect-devices']))
    expect(pagesOf('xpanel', 'mail')).toContain('email-accounts')
    expect(pagesOf('xwhm', 'mail')).toContain('mail-server')
    expect(pagesOf('xpanel', 'ftp')).toEqual(['ftp'])
    expect(pagesOf('xwhm', 'ftp')).toEqual(['ftp-server', 'ftp-log-analysis'])
    expect(pagesOf('xpanel', 'dns')).toEqual(['zone-editor', 'dynamic-dns'])
    expect(pagesOf('xwhm', 'dns')).toEqual(['dns-zones', 'dns-cluster', 'dns-server'])
  })

  it('leaves alone what works without it', () => {
    expect(missingService(all, 'xpanel', 'email', 'calendars-contacts')).toBeNull()
    expect(missingService(all, 'xmail', 'calendar-contacts', 'calendar')).toBeNull()
    expect(missingService(['ftp'], 'xmail', 'mail', 'inbox')).toBeNull()
    expect(missingService(undefined, 'xmail', 'mail', 'inbox')).toBeNull()
  })
})
