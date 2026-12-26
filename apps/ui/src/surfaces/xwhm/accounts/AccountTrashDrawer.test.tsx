import type { ReactNode } from 'react'
import { renderToStaticMarkup } from 'react-dom/server'
import { MemoryRouter } from 'react-router'
import { afterEach, describe, expect, it, vi } from 'vitest'
import { ToastProvider } from '../../../components/Toast.tsx'
import { I18nProvider } from '../../../lib/i18n.tsx'
import { findRouteMatch } from '../../manifests.ts'
import { AccountTrashDrawer, DeletionConfirm, type RetainedAccount } from './AccountTrashDrawer.tsx'
import PlansPage from './PlansPage.tsx'

const view = vi.hoisted(() => ({ data: null as unknown }))
vi.mock('../../../lib/live-resource.ts', () => ({
  useLiveResource: () => ({ data: view.data, stale: false, loading: false, error: null, reload: vi.fn() }),
}))
vi.mock('../../../lib/jobs.ts', async original => ({
  ...await original<typeof import('../../../lib/jobs.ts')>(),
  useJobRun: () => ({ job: null, follow: vi.fn(), clear: vi.fn() }),
  useRunningJobs: () => [],
}))
vi.mock('../../../lib/auth-context.tsx', () => ({
  useAuth: () => ({ surface: 'xwhm', me: {}, principal: { kind: 'root' }, canAccessRoles: () => true }),
}))
// Render the portals inline so the drawer's and the dialog's text is in the markup, without the
// overlay, whose scroll lock needs a document.
vi.mock('@radix-ui/react-dialog', async original => ({
  ...await original<typeof import('@radix-ui/react-dialog')>(),
  Portal: ({ children }: { children: ReactNode }) => children,
  Overlay: () => null,
}))

const account: RetainedAccount = {
  id: '00000000-0000-4000-8000-000000000001', username: 'testacct', primaryDomain: 'example.test',
  movedAt: '2026-01-02T00:00:00Z', retainedImports: 0, restorePending: false, wasSuspended: false,
}

const render = (node: ReactNode) => renderToStaticMarkup(
  <MemoryRouter><I18nProvider><ToastProvider>{node}</ToastProvider></I18nProvider></MemoryRouter>,
)
const drawer = (accounts: readonly RetainedAccount[]) => {
  view.data = { accounts, revision: 3 }
  return render(<AccountTrashDrawer open onOpenChange={() => {}} onChanged={() => {}} />)
}
const inLanguage = (locale: string) => vi.stubGlobal('window', { location: { search: `?lang=${locale}` } })

afterEach(() => { vi.unstubAllGlobals() })

describe('account trash', () => {
  it.each([
    ['en', 'Restore', 'Delete permanently', 'Empty trash'],
    ['ar', 'استعادة', 'حذف نهائي', 'إفراغ السلة'],
  ])('offers restoration and permanent deletion of each account in %s', (locale, restore, remove, empty) => {
    inLanguage(locale)
    const held = drawer([account])
    for (const label of [account.username, restore, remove, empty]) expect(held).toContain(label)
    const none = drawer([])
    expect(none).not.toContain(remove)
    expect(none).not.toContain(empty)
  })

  it('names what a permanent deletion takes and keeps, and that it cannot be undone', () => {
    inLanguage('en')
    const confirm = (names: readonly string[]) => render(
      <DeletionConfirm accounts={names.map(username => ({ username }))} onClose={() => {}} onConfirm={async () => {}} />,
    )
    const one = confirm(['testacct'])
    expect(one).toContain('Delete account permanently')
    expect(one).toContain('>testacct<')
    expect(one).toContain('Backup archives stay on the server; Restore accounts can give them to a new account of the same name.')
    expect(one).toContain('Cannot be undone')
    const all = confirm(['testacct', 'otheracct'])
    expect(all).toContain('Empty account trash')
    expect(all).toContain('testacct, otheracct')
    expect(confirm([])).not.toContain('Delete')
  })

  it('shows on a plan the accounts in the Trash that hold it', () => {
    inLanguage('en')
    const route = findRouteMatch('xwhm', '/whm/plans')
    if (!route) throw new Error('Missing test route')
    const plan = {
      id: 'p1', name: 'Starter', ownerId: null, featureListId: 'f1', dedicatedIp: false, shell: 'none',
      defaultMailboxQuotaMb: 1024, caps: {},
      resources: { diskMb: 1024, bandwidthMbMonth: 1024, memoryMb: 512, cpuPercent: 100 },
    }
    const page = (trashedAccounts: readonly string[]) => {
      view.data = { plans: [{ ...plan, trashedAccounts }], featureLists: [], accounts: [], resellers: [] }
      return render(<PlansPage surface="xwhm" page={route.page} section={route.section} />)
    }
    expect(page(['testacct'])).toContain('In the Trash: 1')
    expect(page([])).not.toContain('In the Trash')
  })
})
