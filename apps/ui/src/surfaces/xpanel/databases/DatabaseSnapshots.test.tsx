import type { ReactNode } from 'react'
import { renderToStaticMarkup } from 'react-dom/server'
import { afterEach, describe, expect, it, vi } from 'vitest'
import { ToastProvider } from '../../../components/Toast.tsx'
import { I18nProvider } from '../../../lib/i18n.tsx'
import { DatabaseSnapshots } from './DatabaseSnapshots.tsx'
import type { DatabaseSnapshot, DatabaseSnapshotsView } from './types.ts'

const live = vi.hoisted(() => ({ view: null as unknown }))
vi.mock('../../../lib/live-resource.ts', async original => ({
  ...await original<typeof import('../../../lib/live-resource.ts')>(),
  useLiveResource: () => ({ data: live.view, stale: false, loading: false, error: null, reload: vi.fn() }),
}))
vi.mock('../../../lib/jobs.ts', async original => ({
  ...await original<typeof import('../../../lib/jobs.ts')>(),
  useJobRun: () => ({ job: null, follow: vi.fn(), clear: vi.fn() }),
  useRunningJobs: () => [],
}))
vi.mock('../../../lib/auth-context.tsx', () => ({ useAuth: () => ({ surface: 'xpanel', me: {}, principal: {} }) }))
// Render the portal inline so the drawer's text is in the markup, without the overlay, whose
// scroll lock needs a document.
vi.mock('@radix-ui/react-dialog', async original => ({
  ...await original<typeof import('@radix-ui/react-dialog')>(),
  Portal: ({ children }: { children: ReactNode }) => children,
  Overlay: () => null,
}))

const snapshot = (id: string, more: Partial<DatabaseSnapshot> = {}): DatabaseSnapshot => ({
  id, createdAt: '2026-12-16T02:00:00Z', label: null, reason: 'manual', bytes: 2048, ...more,
})
const drawer = (view: Partial<DatabaseSnapshotsView>, locale = 'en') => {
  live.view = { databaseId: 'd1', name: 'alice_shop', schedule: null, lastFailure: null, maxManual: 10, busy: false, snapshots: [], ...view }
  vi.stubGlobal('window', { location: { search: `?lang=${locale}` } })
  return renderToStaticMarkup(
    <I18nProvider><ToastProvider>
      <DatabaseSnapshots database={{ id: 'd1', name: 'alice_shop' }} onClose={() => {}} />
    </ToastProvider></I18nProvider>,
  )
}
/** The opening tag of the button with this label. */
const button = (html: string, label: string) => html.slice(0, html.indexOf(label)).match(/<button[^>]*>(?!.*<button)/s)?.[0] ?? ''

afterEach(() => { vi.unstubAllGlobals() })

describe('database snapshots', () => {
  it.each([
    ['en', 'Before the update', 'Automatic', 'Before an import', 'Restore', 'Delete'],
    ['ar', 'Before the update', 'لقطة تلقائية', 'قبل الاستيراد', 'استعادة', 'حذف'],
  ])('names each snapshot by its label or its reason in %s', (locale, ...texts) => {
    const html = drawer({
      snapshots: [
        snapshot('3', { label: 'Before the update' }),
        snapshot('2', { reason: 'schedule' }),
        snapshot('1', { reason: 'import' }),
      ],
    }, locale)
    for (const text of ['alice_shop', '2026-12-16 02:00', ...texts]) expect(html).toContain(text)
  })

  it('shows how many snapshots the saved schedule keeps, and asks for no number while it is off', () => {
    const keep = (html: string) => html.match(/<input[^>]*type="number"[^>]*>/)?.[0]
    const weekly = keep(drawer({ schedule: { every: 'weekly', keep: 4 } }))
    expect(weekly).toContain('value="4"')
    expect(weekly).not.toContain('disabled')
    expect(keep(drawer({}))).toContain('disabled=""')
  })

  it('says why the last automatic snapshot was not taken', () => {
    const html = drawer({ schedule: { every: 'daily', keep: 7 }, lastFailure: { at: '2026-12-16T02:00:00Z', message: 'No room is left.' } })
    expect(html).toContain('No room is left.')
    expect(html).toContain('2026-12-16 02:00')
    expect(drawer({})).not.toContain('No room is left.')
  })

  it('takes no snapshot by hand beyond the limit, and says why', () => {
    const manual = Array.from({ length: 10 }, (_, i) => snapshot(String(i)))
    const full = drawer({ snapshots: manual })
    expect(full).toContain('already has 10 snapshots taken by hand')
    expect(button(full, 'Take a snapshot</')).toContain('disabled')
    const open = drawer({ snapshots: [...manual.slice(1), snapshot('s', { reason: 'schedule' })] })
    expect(button(open, 'Take a snapshot</')).not.toContain('disabled=""')
  })

  it('starts nothing while other backup work of the account runs', () => {
    const html = drawer({ busy: true, snapshots: [snapshot('1')] })
    for (const label of ['Take a snapshot</', 'Restore</', 'Delete</']) expect(button(html, label)).toContain('disabled=""')
  })
})
