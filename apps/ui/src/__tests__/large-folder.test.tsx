import { renderToStaticMarkup } from 'react-dom/server'
import { MemoryRouter } from 'react-router'
import { afterEach, describe, expect, it, vi } from 'vitest'
import { ToastProvider } from '../components/Toast.tsx'
import { I18nProvider } from '../lib/i18n.tsx'
import { findRouteMatch } from '../surfaces/manifests.ts'
import { FileManagerPage } from '../surfaces/xpanel/files/FileManagerPage.tsx'
import { renderLoaded } from './live-loaders.ts'

vi.mock('../lib/live-resource.ts', async original =>
  (await import('./live-loaders.ts')).withRecordedLoaders(await original()))
vi.mock('../lib/auth-context.tsx', async original => ({
  ...await original<typeof import('../lib/auth-context.tsx')>(),
  useAuth: () => ({ me: { disabledFeatures: [] }, principal: { username: 'alice' }, canAccessPage: () => true }),
}))

const asked: unknown[] = []
const messages = Array.from({ length: 25 }, (_, i) => `message-${i + 10}`)
/** The text of the page for a folder whose answer is these files, `total` and `paged`. */
async function folder(total: number, paged: boolean, names: readonly string[] = messages) {
  const entries = names.map(name => ({
    name, path: name, kind: 'file', sizeBytes: 900, mode: 0o600, mtime: '2026-12-29T08:00:00.000Z',
  }))
  vi.spyOn(globalThis, 'fetch').mockImplementation(async (input, init) => {
    const files = String(input).endsWith('/api/accounts/alice/files')
    if (files) asked.push(JSON.parse(String(init?.body)))
    return new Response(JSON.stringify(files ? { entries, total, paged } : { code: 'NOT_FOUND' }), {
      status: files ? 200 : 404, headers: { 'Content-Type': 'application/json' },
    })
  })
  const route = findRouteMatch('xpanel', '/files/manager')!
  const html = await renderLoaded(() => renderToStaticMarkup(
    <MemoryRouter initialEntries={['/files/manager']}>
      <I18nProvider><ToastProvider><FileManagerPage surface="xpanel" page={route.page} section={route.section} /></ToastProvider></I18nProvider>
    </MemoryRouter>,
  ))
  return html.replaceAll(/<[^>]+>/g, '')
}

afterEach(() => {
  asked.length = 0
  vi.restoreAllMocks()
})

describe('the file manager', () => {
  it('shows a folder too large for one answer page by page, with the number of all its items', async () => {
    const text = await folder(30_340, true)
    expect(asked).toEqual([{ op: 'browse', path: '', showHidden: true, search: '', page: 1, pageSize: 25 }])
    expect(text).toContain('30,340 items')
    expect(text).toContain('message-10')
    expect(text).toContain('message-34')
    // The pages of the table are the folder's, not those of the 25 items that arrived.
    expect(text).toMatch(/1,214/)
  })

  it('pages a folder that arrived whole by itself', async () => {
    const text = await folder(25, false)
    expect(text).toContain('25 items')
    expect(text).not.toMatch(/1,214/)
  })

  it('shows a name that is not UTF-8 as people read it, and says what is wrong with it', async () => {
    const text = await folder(3, false, ['\u{10FFD5}\u{10FFE6}\u{10FFD1}\u{10FFC9}.jpg', 'Icon\u{10FF0D}', 'صورة.png'])
    expect(text).toContain('صورة.jpg')
    expect(text.match(/Old encoding/g)).toHaveLength(1)
    expect(text.match(/Hidden character/g)).toHaveLength(1)
    expect(text).not.toMatch(/[\u{10FF00}-\u{10FFFF}]/u)
  })
})
