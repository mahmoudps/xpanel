import type { ReactNode } from 'react'
import { renderToStaticMarkup } from 'react-dom/server'
import { MemoryRouter } from 'react-router'
import { afterEach, describe, expect, it, vi } from 'vitest'
import { ToastProvider } from '../../../components/Toast.tsx'
import { I18nProvider } from '../../../lib/i18n.tsx'
import { RenameDialog, RenamePlanView, type RenamePlan, type RenameStatus } from './RenameDialog.tsx'

const view = vi.hoisted(() => ({ data: null as unknown }))
vi.mock('../../../lib/live-resource.ts', () => ({
  useLiveResource: () => ({ data: view.data, stale: false, loading: false, error: null, reload: vi.fn() }),
}))
vi.mock('../../../lib/jobs.ts', async original => ({
  ...await original<typeof import('../../../lib/jobs.ts')>(),
  useJobRun: () => ({ job: null, follow: vi.fn(), clear: vi.fn() }),
  useRunningJobs: () => [],
}))
vi.mock('@radix-ui/react-dialog', async original => ({
  ...await original<typeof import('@radix-ui/react-dialog')>(),
  Portal: ({ children }: { children: ReactNode }) => children,
  Overlay: () => null,
}))

const render = (node: ReactNode) => renderToStaticMarkup(
  <MemoryRouter><I18nProvider><ToastProvider>{node}</ToastProvider></I18nProvider></MemoryRouter>,
)
const inLanguage = (locale: string) => vi.stubGlobal('window', { location: { search: `?lang=${locale}` } })
const dialog = (status: RenameStatus) => {
  view.data = status
  return render(<RenameDialog account={{ id: 'a1', username: 'newname' }} onClose={() => {}} onChanged={() => {}} />)
}
const last = { from: 'oldname', to: 'newname', startedAt: '2026-01-02T00:00:00Z', error: null }

const plan: RenamePlan = {
  from: { username: 'oldname', home: '/home/oldname' }, to: { username: 'newname', home: '/home/newname' },
  changes: {
    databases: [false, true].map(user => ({ engine: 'mariadb', user, from: 'oldname_shop', to: 'newname_shop' })),
    files: ['/home/newname/public_html/wp-config.php'], sites: 2, mailboxes: 3, fileLogins: 1, tasks: 4, backups: 5,
  },
  keptDatabaseNames: ['oldname_kept'],
  leftFiles: [{ path: '/home/newname/cache.bin', reason: 'serialized' }],
  stays: ['uid', 'history'], customer: ['signIn', 'leftFiles'], expected: 'under_a_minute',
}

afterEach(() => { vi.unstubAllGlobals() })

describe('the change of a user name', () => {
  it.each([
    ['en', 'under a minute', 'The user name for the panel, SFTP and SSH', 'The numeric user id'],
    ['ar', 'أقل من دقيقة', 'اسم المستخدم للوحة', 'رقم المستخدم في النظام'],
  ])('names in the plan everything that changes, stays and needs a hand in %s', (locale, expected, customer, stays) => {
    inLanguage(locale)
    const shown = render(<RenamePlanView plan={plan} />)
    for (const text of ['/home/oldname → /home/newname', 'oldname_shop → newname_shop', 'wp-config.php', 'oldname_kept', 'cache.bin', expected, customer, stays]) {
      expect(shown).toContain(text)
    }
    expect(shown).not.toContain('xwhmAccounts.')
    expect(shown.split('oldname_shop → newname_shop')).toHaveLength(2)
  })

  it('offers the plan first, and the way back only while it is possible', () => {
    inLanguage('en')
    const fresh = dialog({ last: null, canUndo: false })
    expect(fresh).toContain('Show the plan')
    expect(fresh).not.toContain('Return to the old name')
    expect(dialog({ last: { ...last, phase: 'done' }, canUndo: true })).toContain('Return to the old name')
    expect(dialog({ last: { ...last, phase: 'done' }, canUndo: false })).not.toContain('Return to the old name')
  })

  it('starts nothing while a change runs, and offers only the way back of one that stopped', () => {
    inLanguage('en')
    const running = dialog({ last: { ...last, phase: 'running' }, canUndo: false })
    expect(running).not.toContain('Show the plan')
    const halfway = dialog({ last: { ...last, phase: 'attention', error: 'the home is busy' }, canUndo: true })
    expect(halfway).toContain('Finish the way back')
    expect(halfway).toContain('the home is busy')
    expect(halfway).not.toContain('Show the plan')
  })
})
